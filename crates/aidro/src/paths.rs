//! 置き場の基準のフォルダー。config.toml・.env・models/・logs/ は、ここからの相対で決める。
//!
//! - 配る版（release）: 実行ファイルの隣（作業フォルダーではない。Mac でダブルクリックすると、作業フォルダーはホームになるため）
//! - 開発の版（debug。cargo run）: リポジトリの .aidro/（target/ の中に設定やモデルを散らさない）

use std::io;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

static BASE: OnceLock<PathBuf> = OnceLock::new();

/// 基準のフォルダーを求めて覚える（2 回目からは覚えた物を返す）。
pub fn init() -> io::Result<&'static Path> {
    if let Some(base) = BASE.get() {
        return Ok(base);
    }
    let base = if cfg!(debug_assertions) { dev_dir() } else { exe_dir()? };
    std::fs::create_dir_all(&base)?;
    Ok(BASE.get_or_init(|| base))
}

/// リポジトリの .aidro/（crates/aidro の 2 つ上）。
fn dev_dir() -> PathBuf {
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    crate_dir.ancestors().nth(2).unwrap_or(crate_dir).join(".aidro")
}

fn exe_dir() -> io::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    // Windows の canonicalize は \\?\ の付いた形になり、表示や古い API に向かないので、そのまま使う
    #[cfg(not(windows))]
    let exe = exe.canonicalize().unwrap_or(exe);
    exe.parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "実行ファイルのフォルダーが分かりません"))
}

/// 表示用のパス。基準のフォルダーの中なら、そこからの相対（"models/x.onnx"）。
pub fn show(path: &Path) -> String {
    match BASE.get().and_then(|base| path.strip_prefix(base).ok()) {
        Some(rel) if !rel.as_os_str().is_empty() => rel.display().to_string(),
        _ => path.display().to_string(),
    }
}
