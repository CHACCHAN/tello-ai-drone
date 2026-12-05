//! AI.dro（Rust 版）の入り口。
//!
//! 起動の流れ（docs/rust-port.md）:
//! 1. 置き場（実行ファイルの隣）を決め、ログを始める
//! 2. .env と config.toml を読む。config.toml が無ければ、端末なら対話で決め（setup.rs）、そうでなければ
//!    既定の内容で書き出す。--setup では、いつも対話で決め直す
//! 3. この PC（OS・GPU・メモリ）を確かめ、使う GPU を選ぶ（[gpu] name）。足りなければ止まる
//! 4. 同じポートでもう動いていないか確かめる
//! 5. 推論のモデルが無ければダウンロードする
//! 6. モデルを GPU に載せる。載らなければ止まる
//! 7. Web サーバーを始める
//!
//! 終わりの番号: 0 正常 / 1 そのほか / 2 設定の誤り / 3 もう動いている / 4 この PC では動かせない / 5 ファイルを揃えられない

mod approach;
mod config;
mod inference;
mod limits;
mod llm;
mod logging;
mod models;
#[cfg_attr(
    not(any(windows, target_os = "macos")),
    allow(dead_code, reason = "載らない時の調べ（inference.rs）は Windows・Mac と試験だけが使う")
)]
mod onnx;
mod paths;
mod pilot;
mod prepare;
mod setup;
mod system;
mod tello;
mod video;
#[cfg_attr(
    not(any(windows, target_os = "macos")),
    allow(dead_code, reason = "Linux は推論なしで起動する（モデルを載せる所は、Windows・Mac と試験だけが使う）")
)]
mod vision;
mod web;
#[cfg(windows)]
mod winml;

use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use config::Config;

const VERSION: &str = env!("CARGO_PKG_VERSION");
/// 動いている間の印（置き場の中）。消してもよい（OS のロックで見分ける）
const LOCK_FILE: &str = "aidro.lock";

/// 止まる理由。logged ならログに出してある（ログを始める前の誤りは、画面にだけ出す）。
struct Fatal {
    code: u8,
    message: String,
    logged: bool,
}

impl Fatal {
    fn plain(code: u8, message: impl Into<String>) -> Self {
        Self { code, message: message.into(), logged: false }
    }

    /// 見出しと、1 件ずつの理由を記録に出す。
    fn list(code: u8, title: &str, problems: &[String]) -> Self {
        report(title, problems);
        Self { code, message: String::new(), logged: true }
    }

    fn logged(code: u8, message: impl Into<String>) -> Self {
        tracing::error!("{}", message.into());
        Self { code, message: String::new(), logged: true }
    }
}

/// 見出しと、1 件ずつの理由を記録に出す。
fn report(title: &str, problems: &[String]) {
    tracing::error!("{title}: {} 件", problems.len());
    for p in problems {
        tracing::error!("  - {p}");
    }
}

const HELP: &str = "\
AI.dro: DJI Tello を声と字と AI で操縦する

使い方: aidro [--setup | --check | --version | --help]

  （なし）   起動する。設定・モデルが無ければ用意してから、Web の画面（http://localhost:5000 など）を開く
             （はじめての起動では、AI の呼び方などを対話で聞く）
  --setup    設定（AI の呼び方・モデル・API キー・GPU・Tello の IP・画面のポート）を対話で決め直してから起動する
  --check    設定・この PC（OS・GPU・メモリ）・推論の実行環境を確かめるだけで終わる（ダウンロードはしない）
  --version  版を出す
  --help     この説明を出す

置き場は実行ファイルの隣（config.toml・.env・models/・logs/）。";

/// 起動のしかた（引数）。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Start,
    Setup,
    Check,
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mode = match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        [] => Mode::Start,
        ["--setup"] => Mode::Setup,
        ["--check"] => Mode::Check,
        ["--version" | "-V"] => {
            println!("aidro {VERSION}");
            return ExitCode::SUCCESS;
        }
        ["--help" | "-h"] => {
            println!("{HELP}");
            return ExitCode::SUCCESS;
        }
        _ => {
            eprintln!("知らない引数です: {}\n\n{HELP}", args.join(" "));
            return ExitCode::from(2);
        }
    };
    match run(mode) {
        Ok(()) => ExitCode::SUCCESS,
        Err(fatal) => {
            if !fatal.logged {
                eprintln!("{}", fatal.message);
            }
            system::pause_if_own_console();
            ExitCode::from(fatal.code)
        }
    }
}

fn run(mode: Mode) -> Result<(), Fatal> {
    let check_only = mode == Mode::Check;
    let base = paths::init().map_err(|e| Fatal::plain(1, format!("置き場のフォルダーを用意できません: {e}")))?;
    let log_dir = logging::init(base).map_err(|e| Fatal::plain(1, format!("ログを始められません: {e:#}")))?;
    tracing::info!("AI.dro {VERSION}（{}）", base.display());
    tracing::info!("ログ: {}/（1 日 1 つ）", paths::show(&log_dir));

    // はじめての起動（config.toml が無い）は、端末なら対話で決める（CI や、端末でない所からの起動は、既定の内容）
    let first = !base.join(config::FILE).exists();
    if mode == Mode::Setup || (mode == Mode::Start && first && setup::interactive()) {
        if !setup::interactive() {
            return Err(Fatal::logged(
                2,
                "--setup は、端末（PowerShell・コマンド プロンプト・ターミナル）で動かしてください",
            ));
        }
        if first {
            tracing::info!("はじめての起動なので、設定を対話で決めます（あとで aidro --setup で決め直せます）");
        }
        match setup::run(base) {
            Ok(setup::Outcome::Saved) => {}
            Ok(setup::Outcome::Cancelled) => {
                tracing::info!("設定をやめました（何も書き換えていません）");
                return Ok(());
            }
            Err(e) => return Err(Fatal::logged(2, format!("設定を決められません: {e:#}"))),
        }
    }

    let loaded = Config::load(base).map_err(|e| {
        report("設定に誤りがあるため起動できません", &e.0);
        tracing::error!(
            "直してから、もう一度起動してください（aidro --setup で、対話で決め直すこともできます）。各項目の説明は {} のコメントにあります",
            config::FILE
        );
        Fatal { code: 2, message: String::new(), logged: true }
    })?;
    if loaded.written {
        tracing::info!("{} が無かったので、既定の内容で書き出しました", config::FILE);
    }
    let config = loaded.config;
    if !config.llm.configured() {
        let where_ = if loaded.dotenv_found { " に " } else { "（まだ無い）を作り、" };
        tracing::warn!(
            "LLM が未設定です。{}{where_}LLM_BASE_URL と LLM_API_KEY を書いてください（aidro --setup で、対話で書けます）",
            config::DOTENV
        );
    }

    let machine = system::check(&config.gpu.name);
    match &machine {
        Ok(m) => {
            tracing::info!("OS: {}・メモリ {} MB", m.os, m.system_memory_mb);
            match &m.gpu {
                Some(gpu) => tracing::info!("GPU: {}（{}）", gpu.name, gpu.detail),
                None => tracing::warn!("GPU を確かめていません。推論なしで動きます（開発用）"),
            }
            if m.gpus.len() > 1 {
                let names: Vec<&str> = m.gpus.iter().map(|g| g.name.as_str()).collect();
                tracing::info!(
                    "GPU は {} つあります（{}）。使う GPU は aidro --setup で選べます",
                    names.len(),
                    names.join("、")
                );
            }
        }
        Err(problems) if check_only => {
            // --check は、PC が足りなくても実行環境の読み込みまで確かめる（CI の GPU の無い機械で、zip の中身を確かめるため）
            report("この PC では動かせません", problems);
        }
        Err(_) => {}
    }
    if check_only {
        match inference::probe() {
            Ok(devices) if devices.is_empty() => tracing::info!("推論の実行環境: なし（開発用）"),
            Ok(devices) => tracing::info!("推論の実行環境を読み込めました。使える部品: {}", devices.join("、")),
            Err(e) => return Err(Fatal::logged(4, format!("推論の実行環境を読み込めません: {e:#}"))),
        }
        return match machine {
            Ok(_) => {
                tracing::info!("確かめ終わりました（--check）");
                Ok(())
            }
            Err(_) => Err(Fatal { code: 4, message: String::new(), logged: true }), // 理由は上で記録した
        };
    }
    let machine = machine.map_err(|p| Fatal::list(4, "この PC では動かせません", &p))?;

    // 同じ置き場で 2 つ動かさない（同時に起動すると、どちらもポートの確かめを通り、同じモデルを取り合う）。
    // 印は終わるまで持つ。OS のファイルのロックなので、落ちても残らない
    let _running = lock_home(base)?;
    // ほかの PC 用（HTTPS）も同じく確かめる（Windows では 0.0.0.0 も 2 つのプロセスが待ち受けられてしまう）
    let ports = [Some(config.web.port.get()), config.web.lan.then(|| config.web.lan_port()).flatten()];
    if let Some(port) = ports.into_iter().flatten().find(|&p| already_running(p)) {
        return Err(Fatal::logged(
            3,
            format!(
                "ポート {port} を、もう AI.dro かほかのアプリが使っています。前の AI.dro のターミナルで Ctrl+C を押して止めるか、{} の [web] port を変えてください（Mac では「AirPlay レシーバー」が 5000 を使うことがあります）",
                config::FILE
            ),
        ));
    }

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| Fatal::logged(1, format!("非同期の実行環境を始められません: {e}")))?;
    runtime.block_on(start(base, Arc::new(config), machine))
}

async fn start(base: &'static Path, config: Arc<Config>, machine: system::Machine) -> Result<(), Fatal> {
    // LLM が使えるか（CLI は、見つかるか・ログインしているか）。使えなくても止まらない（画面とログで知らせる。
    // CLI は、使えない間は見直す）。API の未設定は、設定を読んだ所でログに出した
    let llm = llm::check(&config.llm).await;
    match &llm.reason {
        None => tracing::info!("LLM: {}", llm.label),
        Some(_) if config.llm.backend == config::Backend::Api => {}
        Some(reason) => tracing::warn!("{} を使えません: {reason}", llm.label),
    }

    prepare::ensure(&prepare::items(base)).await.map_err(|p| Fatal::list(5, "推論のモデルを揃えられません", &p))?;

    let inference = tokio::task::spawn_blocking(move || inference::init(base, &machine))
        .await
        .map_err(|e| Fatal::logged(1, format!("推論の用意が途中で止まりました: {e}")))?
        .map_err(|e| Fatal::logged(4, format!("GPU で推論できません: {e:#}")))?;
    let parts = match inference {
        Some(inf) => Some(vision_parts(base, inf).await?),
        None => None,
    };

    web::serve(base, config, parts, llm).await.map_err(|e| Fatal::logged(1, format!("{e:#}")))
}

/// GPU に載せたモデルから、見る部品（言葉・検出・追尾・深度）を作る。
async fn vision_parts(
    base: &'static Path,
    inference: inference::Inference,
) -> Result<Arc<pilot::approach::Parts>, Fatal> {
    tracing::info!("推論の用意ができました（{}）", inference.provider);
    #[cfg(any(windows, target_os = "macos"))]
    {
        let vision = tokio::task::spawn_blocking(move || vision::Vision::new(inference.models, base))
            .await
            .map_err(|e| Fatal::logged(1, format!("見る部品の用意が途中で止まりました: {e}")))?
            .map_err(|e| Fatal::logged(4, format!("見る部品を用意できません: {e:#}")))?;
        Ok(Arc::new(pilot::approach::Parts::new(vision)))
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        // Linux は推論なしで起動する（inference::init が None を返す）ので、ここには来ない
        let _ = base;
        Err(Fatal::logged(4, "この OS では推論を使えません"))
    }
}

/// 置き場の印（aidro.lock）のファイルにロックをかける。もう動いていれば 3 で終わる。
fn lock_home(base: &Path) -> Result<std::fs::File, Fatal> {
    let path = base.join(LOCK_FILE);
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(|e| Fatal::logged(1, format!("{} を作れません: {e}", paths::show(&path))))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(std::fs::TryLockError::WouldBlock) => Err(Fatal::logged(
            3,
            format!(
                "この置き場（{}）で、AI.dro がもう動いています。前の AI.dro のターミナルで Ctrl+C を押して止めてください",
                base.display()
            ),
        )),
        Err(std::fs::TryLockError::Error(e)) => {
            Err(Fatal::logged(1, format!("{} をロックできません: {e}", paths::show(&path))))
        }
    }
}

/// 同じポートで、もう何かが待ち受けているか。
///
/// Windows では同じポートを 2 つのプロセスが待ち受けられてしまい、画面の操作がどちらに届くか定まらない
/// （2026-12-04 に Python 版が 2 つ同時に動き、両方が機体に問い合わせを送った）。
fn already_running(port: u16) -> bool {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    TcpStream::connect_timeout(&addr, Duration::from_millis(500)).is_ok()
}
