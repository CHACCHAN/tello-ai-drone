//! Windows: OS の版・PC のメモリ・DirectX 12 の GPU を調べる。コンソールの色と、閉じる前の待ち。

use std::io::{BufRead, Write};

use windows::Wdk::System::SystemServices::RtlGetVersion;
use windows::Win32::Foundation::LUID;
use windows::Win32::Globalization::GetOEMCP;
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
use windows::Win32::Graphics::Direct3D12::{D3D12CreateDevice, ID3D12Device};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE, IDXGIAdapter1, IDXGIFactory6,
};
use windows::Win32::System::Console::{
    CONSOLE_MODE, ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode, GetConsoleOutputCP, GetConsoleProcessList,
    GetStdHandle, STD_ERROR_HANDLE, SetConsoleMode,
};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX, OSVERSIONINFOW};

use super::{Gpu, MB, Machine};

/// Windows 11（ビルド 22000）。Windows 10 は 2026 年 10 月で延長サポートも終わった。
const MIN_BUILD: u32 = 22000;
/// GPU の会社の実行の部品（Windows ML の EP の目録）を使える版。Windows 11 24H2。
pub const VENDOR_EP_BUILD: u32 = 26100;

fn os_version() -> (u32, u32, u32) {
    let mut info = OSVERSIONINFOW { dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32, ..Default::default() };
    // GetVersionEx と違い、互換モードの偽の版を返さない
    let _ = unsafe { RtlGetVersion(&mut info) };
    (info.dwMajorVersion, info.dwMinorVersion, info.dwBuildNumber)
}

fn system_memory_mb() -> u64 {
    let mut status = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    match unsafe { GlobalMemoryStatusEx(&mut status) } {
        Ok(()) => status.ullTotalPhys / MB,
        Err(_) => 0,
    }
}

/// DirectX 12 を使えるハードウェアの GPU を、速さを優先する順に並べる（先頭が、[gpu] name が空の時に使う物。
/// ONNX Runtime の DirectML の「速さ優先・GPU だけ」と同じ選び方）。
fn gpus() -> Result<Vec<Gpu>, String> {
    let factory: IDXGIFactory6 =
        unsafe { CreateDXGIFactory1() }.map_err(|e| format!("DirectX（DXGI）を使えません: {}", e.message()))?;
    // ONNX Runtime の DirectML に渡す番号は、EnumAdapters1 の順（速さ優先の順とは違う）。LUID で突き合わせる
    let dml_order: Vec<(u32, LUID)> = (0..)
        .map_while(|i| unsafe { factory.EnumAdapters1(i) }.ok().map(|a| (i, a)))
        .filter_map(|(i, a)| Some((i, unsafe { a.GetDesc1() }.ok()?.AdapterLuid)))
        .collect();
    let mut seen = Vec::new();
    let mut found = Vec::new();
    for index in 0.. {
        let Ok(adapter) = (unsafe {
            factory.EnumAdapterByGpuPreference::<IDXGIAdapter1>(index, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE)
        }) else {
            break;
        };
        let Ok(desc) = (unsafe { adapter.GetDesc1() }) else { continue };
        let end = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
        let name = String::from_utf16_lossy(&desc.Description[..end]).trim().to_owned();
        if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
            seen.push(format!("{name}（ソフトウェア）"));
            continue;
        }
        // 結果を受け取らずに呼ぶと、作れるかどうかだけを確かめる
        let ok =
            unsafe { D3D12CreateDevice::<_, ID3D12Device>(&adapter, D3D_FEATURE_LEVEL_11_0, std::ptr::null_mut()) };
        if ok.is_err() {
            seen.push(format!("{name}（DirectX 12 に非対応）"));
            continue;
        }
        let luid = desc.AdapterLuid;
        let Some(&(dml_index, _)) =
            dml_order.iter().find(|(_, l)| l.LowPart == luid.LowPart && l.HighPart == luid.HighPart)
        else {
            continue;
        };
        let dedicated = desc.DedicatedVideoMemory as u64 / MB;
        let shared = desc.SharedSystemMemory as u64 / MB;
        found.push(Gpu {
            name,
            vendor_id: desc.VendorId,
            device_id: desc.DeviceId,
            dml_index,
            memory_mb: dedicated + shared,
            detail: format!("専用のメモリ {dedicated} MB・共有のメモリ {shared} MB"),
        });
    }
    if !found.is_empty() {
        return Ok(found);
    }
    let seen = if seen.is_empty() { "なし".to_owned() } else { seen.join("、") };
    Err(format!(
        "DirectX 12（機能レベル 11_0 以上）で使える GPU が見つかりません（見つかった物: {seen}）。GPU のドライバーを新しくしてください"
    ))
}

pub fn probe() -> Result<Machine, Vec<String>> {
    let (major, minor, build) = os_version();
    let name = if build >= MIN_BUILD { "Windows 11" } else { "Windows 10 か、それより前" };
    let os = format!("{name}（{major}.{minor}.{build}）");
    if build < MIN_BUILD {
        return Err(vec![format!("この Windows（{os}）では動きません。Windows 11 にしてください")]);
    }
    let gpus = gpus().map_err(|p| vec![p])?;
    Ok(Machine { os, os_build: build, system_memory_mb: system_memory_mb(), gpus, gpu: None })
}

/// コンソールで色の符号（ANSI）を使えるようにする。使えなければ false。
pub fn enable_console_colors() -> bool {
    unsafe {
        let Ok(handle) = GetStdHandle(STD_ERROR_HANDLE) else { return false };
        let mut mode = CONSOLE_MODE::default();
        if GetConsoleMode(handle, &mut mode).is_err() {
            return false;
        }
        SetConsoleMode(handle, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING).is_ok()
    }
}

/// ダブルクリックで開いた窓（このプロセスだけがコンソールにいる）なら、Enter を押すまで待つ
/// （エラーで終わる時に、窓がすぐ閉じて理由を読めないことを防ぐ）。
pub fn pause_if_own_console() {
    let mut list = [0u32; 4];
    let count = unsafe { GetConsoleProcessList(&mut list) };
    if count == 1 {
        eprint!("\nEnter を押すと閉じます。");
        let _ = std::io::stderr().flush();
        let _ = std::io::stdin().lock().read_line(&mut String::new());
    }
}

/// UTF-8 でない文を、コンソールの出力の文字コードで読む（子はこのプロセスのコンソールを継ぐ。コンソールが
/// 無ければ OEM の文字コード）。この実行ファイルは manifest で ANSI の文字コードを UTF-8 にしている（build.rs）が、
/// コンソールの文字コードは別（日本語の Windows では 932）。
pub fn decode_legacy(bytes: &[u8]) -> std::borrow::Cow<'_, str> {
    let code_page = match unsafe { GetConsoleOutputCP() } {
        0 => unsafe { GetOEMCP() },
        cp => cp,
    };
    decode_as(bytes, code_page)
}

/// 文字コードの番号（932 など）で読む。知らない番号なら UTF-8 として読む（読めない所は �）。
fn decode_as(bytes: &[u8], code_page: u32) -> std::borrow::Cow<'_, str> {
    let encoding: Option<&'static encoding_rs::Encoding> =
        u16::try_from(code_page).ok().and_then(codepage::to_encoding);
    match encoding {
        Some(encoding) => encoding.decode_without_bom_handling(bytes).0,
        None => String::from_utf8_lossy(bytes),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_text_in_the_console_code_page() {
        // 「パラメーターが間違っています。」の CP932（2026-12-05 に DirectML の誤りの文で、化けて出た物）
        let cp932 = encoding_rs::SHIFT_JIS.encode("パラメーターが間違っています。").0;
        assert_eq!(decode_as(&cp932, 932), "パラメーターが間違っています。");
        assert_eq!(decode_as("UTF-8 の文".as_bytes(), 65001), "UTF-8 の文");
        assert_eq!(decode_as(b"abc", 0), "abc");
    }
}
