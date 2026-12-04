//! ログ（tracing）。画面（stderr）と、logs/ の日ごとのファイル（tracing-appender。7 日分を残す）に出す。
//! ファイルの名前の日付は UTC（tracing-appender の決まり。日本では朝 9 時に次のファイルへ移る）。中の時刻は、この PC の時刻。
//!
//! aidro の物は、画面には INFO から、ファイルには DEBUG から出す。ほかのクレート（hyper・reqwest・ort など）の物は
//! WARN からだけ（量が多く、接続先の URL も出るため）。

use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use tracing::level_filters::LevelFilter;
use tracing_appender::rolling::{Builder, Rotation};
use tracing_subscriber::filter::Targets;
use tracing_subscriber::fmt::format::Writer;
use tracing_subscriber::fmt::time::FormatTime;
use tracing_subscriber::prelude::*;

/// ログのファイルを置くフォルダー（置き場の中）。
pub const DIR: &str = "logs";
/// 残すファイルの数（1 日 1 つ）。
const KEEP_FILES: usize = 7;
const TIME: &str = "%Y-%m-%d %H:%M:%S%.3f";

/// ログの時刻（この PC の地域の時刻。jiff が OS の時間帯を読む）。
struct LocalTime;

impl FormatTime for LocalTime {
    fn format_time(&self, w: &mut Writer<'_>) -> std::fmt::Result {
        write!(w, "{}", jiff::Zoned::now().strftime(TIME))
    }
}

/// ログを始める。ファイルのフォルダーを返す。
pub fn init(base: &Path) -> Result<PathBuf> {
    let dir = base.join(DIR);
    // 無いと、tracing-appender が古いファイルを消す時に「読めない」と画面に出す
    std::fs::create_dir_all(&dir).with_context(|| format!("{} を作れません", dir.display()))?;
    let file = Builder::new()
        .rotation(Rotation::DAILY)
        .filename_prefix("aidro")
        .filename_suffix("log")
        .max_log_files(KEEP_FILES)
        .build(&dir)
        .with_context(|| format!("{} にログを書けません", dir.display()))?;
    let only = |aidro: LevelFilter| Targets::new().with_default(LevelFilter::WARN).with_target("aidro", aidro);
    let console = tracing_subscriber::fmt::layer()
        .with_writer(io::stderr)
        .with_ansi(io::stderr().is_terminal() && crate::system::enable_console_colors())
        .with_timer(LocalTime)
        .with_target(false)
        .with_filter(only(LevelFilter::INFO));
    let to_file = tracing_subscriber::fmt::layer()
        .with_writer(file)
        .with_ansi(false)
        .with_timer(LocalTime)
        .with_filter(only(LevelFilter::DEBUG));
    tracing_subscriber::registry().with(console).with(to_file).try_init()?;
    Ok(dir)
}
