//! この PC で動かせるかを確かめる（OS・GPU・メモリ）。足りなければ、理由を並べて止まる。
//!
//! - Windows: Windows 11・DirectX 12（機能レベル 11_0 以上）のハードウェアの GPU
//! - Mac: macOS 13.4 以降・Metal の GPU（Apple Silicon）
//! - Linux: 開発用。GPU は確かめず、推論なしで動く
//!
//! 数で決める条件（GPU のメモリ・PC のメモリ）は下の定数。追尾と深度の 2 つのモデルを GPU に載せて動かせる目安。

#[cfg(target_os = "macos")]
mod mac;
#[cfg(not(any(windows, target_os = "macos")))]
mod other;
#[cfg(windows)]
mod win;

#[cfg(target_os = "macos")]
use mac as imp;
#[cfg(not(any(windows, target_os = "macos")))]
use other as imp;
#[cfg(windows)]
use win as imp;
#[cfg(windows)]
pub use win::VENDOR_EP_BUILD;

pub use imp::{enable_console_colors, pause_if_own_console};

/// ほかのプログラム（LLM の CLI など）が出した文を読む。UTF-8 でなければ、Windows ではコンソールの文字コード
/// （日本語の Windows では CP932。npm で入れた CLI の .cmd が cmd.exe で出す「'node' は、内部コマンドまたは…」など）
/// として読む。Mac・Linux は UTF-8 だけ（読めない所は �）。
pub fn decode(bytes: &[u8]) -> std::borrow::Cow<'_, str> {
    match std::str::from_utf8(bytes) {
        Ok(text) => std::borrow::Cow::Borrowed(text),
        Err(_) => imp::decode_legacy(bytes),
    }
}

/// 推論に使う GPU。
#[derive(Debug, Clone, Default)]
#[cfg_attr(not(windows), allow(dead_code))]
pub struct Gpu {
    pub name: String,
    /// PCI の会社の番号（NVIDIA 0x10DE・AMD 0x1002・Intel 0x8086 など）。Windows ML で GPU の会社の部品を選ぶのに使う。Mac は 0
    pub vendor_id: u32,
    /// PCI の機器の番号（同じ会社の GPU が 2 つある時に見分ける。ONNX Runtime の機器の番号と同じ）。Mac は 0
    pub device_id: u32,
    /// ONNX Runtime の DirectML に渡す番号（DXGI の EnumAdapters1 の順）。Mac は 0
    pub dml_index: u32,
    /// GPU が使えるメモリ（MB）。Windows は専用と共有の合計、Mac は recommendedMaxWorkingSetSize
    pub memory_mb: u64,
    /// 表示用の詳しい説明
    pub detail: String,
}

#[derive(Debug, Clone)]
pub struct Machine {
    pub os: String,
    /// Windows のビルド番号（ほかの OS は 0）
    #[cfg_attr(not(windows), allow(dead_code))]
    pub os_build: u32,
    pub system_memory_mb: u64,
    /// 推論に使える GPU。速さを優先する順（Windows は DXGI の「速さ優先」の順。Mac は 1 つ。Linux は無し）
    pub gpus: Vec<Gpu>,
    /// 推論に使う GPU（gpus の 1 つ）。None は推論なし（Linux の開発用だけ）
    pub gpu: Option<Gpu>,
}

impl Machine {
    /// 使う GPU を名前で選ぶ（config.toml の [gpu] name）。空なら、いちばん速い GPU。
    /// 名前の GPU が無ければ（外付けの GPU を外した時など）、いちばん速い GPU にし、ログで知らせる。
    fn choose(&mut self, wanted: &str) {
        let wanted = wanted.trim();
        let found = (!wanted.is_empty())
            .then(|| self.gpus.iter().find(|g| g.name.trim().eq_ignore_ascii_case(wanted)))
            .flatten();
        if !wanted.is_empty() && found.is_none() {
            let names: Vec<&str> = self.gpus.iter().map(|g| g.name.as_str()).collect();
            tracing::warn!(
                "config.toml の [gpu] name \"{wanted}\" の GPU が見つからないので、いちばん速い GPU を使います（見つかった GPU: {}。選び直すには aidro --setup）",
                if names.is_empty() { "なし".to_owned() } else { names.join("、") }
            );
        }
        self.gpu = found.or(self.gpus.first()).cloned();
    }
}

/// この PC の、推論に使える GPU の一覧（速さを優先する順）。調べられなければ空。
pub fn gpus() -> Vec<Gpu> {
    imp::probe().map(|m| m.gpus).unwrap_or_default()
}

/// GPU が使えるメモリの下限（MB）。
const MIN_GPU_MEMORY_MB: u64 = 2048;
/// PC のメモリの下限（MB）。
const MIN_SYSTEM_MEMORY_MB: u64 = 4096;

/// この PC を調べ、使う GPU を名前で選び（空ならいちばん速い物）、上の条件と比べる。Err は足りない事の一覧。
pub fn check(gpu: &str) -> Result<Machine, Vec<String>> {
    let mut machine = imp::probe()?;
    machine.choose(gpu);
    let mut problems = Vec::new();
    let min_system = MIN_SYSTEM_MEMORY_MB;
    if machine.system_memory_mb < min_system {
        problems.push(format!(
            "PC のメモリが足りません（{} MB。{min_system} MB 以上が要ります）",
            machine.system_memory_mb
        ));
    }
    let min_gpu = MIN_GPU_MEMORY_MB;
    if let Some(gpu) = &machine.gpu
        && gpu.memory_mb < min_gpu
    {
        problems.push(format!(
            "GPU（{}）が使えるメモリが足りません（{} MB。{min_gpu} MB 以上が要ります）",
            gpu.name, gpu.memory_mb
        ));
    }
    if problems.is_empty() { Ok(machine) } else { Err(problems) }
}

const MB: u64 = 1024 * 1024;

#[cfg(test)]
mod tests {
    use super::*;

    fn machine(names: &[&str]) -> Machine {
        Machine {
            os: String::new(),
            os_build: 0,
            system_memory_mb: 0,
            gpus: names.iter().map(|n| Gpu { name: (*n).to_owned(), ..Gpu::default() }).collect(),
            gpu: None,
        }
    }

    #[test]
    fn chooses_the_gpu_by_name_or_the_fastest() {
        let mut m = machine(&["NVIDIA GeForce RTX 5070 Laptop GPU", "AMD Radeon(TM) Graphics"]);
        m.choose("");
        assert_eq!(m.gpu.as_ref().unwrap().name, "NVIDIA GeForce RTX 5070 Laptop GPU");
        // 大文字と小文字・前後の空白は見ない
        m.choose(" amd radeon(tm) graphics ");
        assert_eq!(m.gpu.as_ref().unwrap().name, "AMD Radeon(TM) Graphics");
        // 無い名前は、いちばん速い GPU
        m.choose("Intel Arc");
        assert_eq!(m.gpu.as_ref().unwrap().name, "NVIDIA GeForce RTX 5070 Laptop GPU");

        let mut none = machine(&[]);
        none.choose("AMD");
        assert!(none.gpu.is_none());
    }
}
