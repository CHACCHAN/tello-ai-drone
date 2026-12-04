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

/// 推論に使う GPU。
#[derive(Debug, Clone)]
pub struct Gpu {
    pub name: String,
    /// PCI の会社の番号（NVIDIA 0x10DE・AMD 0x1002・Intel 0x8086 など）。Windows ML で GPU の会社の部品を選ぶのに使う。Mac は 0
    #[cfg_attr(not(windows), allow(dead_code))]
    pub vendor_id: u32,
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
    /// None は推論なし（Linux の開発用だけ）
    pub gpu: Option<Gpu>,
}

/// GPU が使えるメモリの下限（MB）。
const MIN_GPU_MEMORY_MB: u64 = 2048;
/// PC のメモリの下限（MB）。
const MIN_SYSTEM_MEMORY_MB: u64 = 4096;

/// この PC を調べ、上の条件と比べる。Err は足りない事の一覧。
pub fn check() -> Result<Machine, Vec<String>> {
    let machine = imp::probe()?;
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
