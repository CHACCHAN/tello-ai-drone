//! LLM: 指示を読んで操作を決める・映像を見るかを決める・目標を探し直す・止めてほしい発話かを決める。
//!
//! 決まりは docs/behavior.md の「LLM とのやり取り」と「LLM の出力を確かめる」（Python 版
//! `c9191e6:src/tello_llm/llm_agent.py`）。呼び方は config.toml の [llm] backend で選ぶ:
//!
//! - `api`: OpenAI 互換の chat.completions（`api.rs`。.env の LLM_BASE_URL・LLM_API_KEY）
//! - `claude`・`codex`・`antigravity`: 使う人がログインした CLI を、1 回ごとに空の作業フォルダーで動かす（`cli/`）
//!
//! どれでも返事はコードで確かめ、範囲に収める（`plan.rs`）。LLM の出力は信用しない。
//!
//! - `prompt`: プロンプトと機体の状態の文
//! - `plan`: 返事の読み方・操作の確かめと範囲（Plan・Step・Command）
//! - `schema`: CLI に渡す JSON スキーマ（strict）
//! - `memory`: 会話の記憶（4 往復）と前回の実行結果

mod api;
mod cli;
mod memory;
mod plan;
mod prompt;
mod schema;

use std::fmt;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::Value;

use crate::config::{self, Backend as Choice};
pub use cli::Model;
use memory::Memory;
pub use memory::{Outcome, Turn, summarize};
pub use plan::{Box1000, Command, Flip, Move, Plan, RejectKind, Rejected, Rotate, Step, Target, extract_json};
pub use prompt::{Control, State};

/// 操作の後に、結果を確かめさせる回数の上限（Python 版の verify_rounds）
pub const VERIFY_ROUNDS: u32 = 2;
/// 映像が届いていないのに look だけが返った時の返事
const NO_VIDEO_REPLY: &str = "映像が届いていないので、いまは見られません。";
/// 映像が無い時に断る操作の訳（安全ルール 7。プロンプトで頼むだけでなく、コードでも守る）
const NO_VIDEO_TARGET: &str = "映像が届いていないので、宙返り・接近・追従はしません";
/// その操作と同じ計画のほかの操作を断る訳（離陸だけして、映像の要る操作をしないまま浮かない）
const NO_VIDEO_WITH: &str = "映像の要る操作と一緒の指示なので、実行しません";

/// 映像が無いのに、宙返り・接近・追従を含む計画: 計画の操作を全部、実行せずに断る。
/// wants_image は、LLM が返した操作に宙返り・接近・追従があったか（形が不正で断った物も含む。
/// 「離陸・不正な接近」で、離陸だけをしない）。
fn refuse_without_video(plan: &mut Plan, wants_image: bool) {
    let needs_video = |s: &Step| matches!(s.command, Command::Flip(_) | Command::Target(_));
    if !wants_image && !plan.commands.iter().any(needs_video) {
        return;
    }
    tracing::warn!("映像が無いのに、宙返り・接近・追従を返したので、計画を実行しません");
    let refused = std::mem::take(&mut plan.commands).into_iter().map(|s| Rejected {
        reason: if needs_video(&s) { NO_VIDEO_TARGET } else { NO_VIDEO_WITH }.to_owned(),
        command: s.command.to_wire(),
        kind: RejectKind::Invalid,
    });
    let rest = std::mem::take(&mut plan.rejected);
    plan.rejected = refused.chain(rest).collect();
}

/// LLM に見せる 1 枚（JPEG）。映像の側が、幅 640・品質 75 に縮めて作る（video::VideoHub::llm_snapshot）。
#[derive(Debug, Clone, Copy)]
pub struct Image<'a> {
    pub jpeg: &'a [u8],
}

/// カメラの映像の様子。
#[derive(Debug, Clone, Copy)]
pub enum Camera<'a> {
    /// 映像が届いていない（look は使わせない）
    Missing,
    /// 映像は届いているが、付けていない（LLM は look: true で「見てから決めたい」と言える）
    Available,
    /// いちばん新しい映像を付けた
    Attached(Image<'a>),
}

/// 止めてほしい発話かの判断。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StopJudgement {
    pub stop: bool,
    /// 止める時の短い返事（読み上げる。無ければ空）
    pub reply: String,
}

/// LLM を使えるか（起動の時に確かめる。画面の agent.available と、その理由）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Status {
    pub available: bool,
    /// 使えない理由（使う人がすること込み）
    pub reason: Option<String>,
    /// 呼び方とモデル（「Claude Code（haiku）」など）
    pub label: String,
}

/// LLM の失敗。文は使う人に見せてよい（秘密の値を含めない）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub kind: ErrorKind,
    message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    /// 使えるようになっていない（API が未設定・CLI が無い・ログインしていない）。/api/instruct は 503
    Unavailable,
    /// 決めた時間で返らなかった
    Timeout,
    /// 呼べたが失敗した（接続・API・CLI のエラー）
    Failed,
    /// 返事が読めない・形が合わない
    Reply,
}

impl Error {
    pub(crate) fn unavailable(message: impl Into<String>) -> Self {
        Self { kind: ErrorKind::Unavailable, message: message.into() }
    }

    pub(crate) fn timeout(message: impl Into<String>) -> Self {
        Self { kind: ErrorKind::Timeout, message: message.into() }
    }

    pub(crate) fn failed(message: impl Into<String>) -> Self {
        Self { kind: ErrorKind::Failed, message: message.into() }
    }

    pub(crate) fn reply(message: impl Into<String>) -> Self {
        Self { kind: ErrorKind::Reply, message: message.into() }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

/// 何を聞くか（CLI に渡すスキーマを選ぶ）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Plan,
    Locate,
    Stop,
}

/// 1 回の問い合わせ（呼び方によらない形）。
struct Request<'a> {
    kind: Kind,
    system: &'a str,
    /// 会話の記憶（古い順）
    history: &'a [Turn],
    /// 最後の利用者の文（状態の文と指示）
    user: &'a str,
    image: Option<Image<'a>>,
}

impl Request<'_> {
    fn schema(&self) -> &'static Value {
        match self.kind {
            Kind::Plan => &schema::PLAN,
            Kind::Locate => &schema::LOCATE,
            Kind::Stop => &schema::STOP,
        }
    }
}

enum Backend {
    Api(api::Api),
    Cli(cli::Cli),
}

impl Backend {
    async fn complete(&self, request: &Request<'_>) -> Result<Value, Error> {
        match self {
            Self::Api(api) => api.complete(request).await,
            Self::Cli(cli) => cli.complete(request).await,
        }
    }

    fn timeout(&self) -> Duration {
        match self {
            Self::Api(api) => api.timeout(),
            Self::Cli(cli) => cli.timeout(),
        }
    }
}

/// LLM との窓口。会話の記憶を持つ。指示は 1 件ずつ（呼ぶ側が並べない）。止めるかの判断と探し直しは、並んで呼んでよい。
pub struct Agent {
    backend: Backend,
    memory: Mutex<Memory>,
}

impl Agent {
    pub fn new(config: &config::Llm) -> Self {
        let backend = match config.backend {
            Choice::Api => Backend::Api(api::Api::new(config)),
            Choice::Claude => Backend::Cli(cli::Cli::new(cli::Tool::Claude, &config.model)),
            Choice::Codex => Backend::Cli(cli::Cli::new(cli::Tool::Codex, &config.model)),
            Choice::Antigravity => Backend::Cli(cli::Cli::new(cli::Tool::Antigravity, &config.model)),
        };
        Self { backend, memory: Mutex::new(Memory::default()) }
    }

    /// 1 回の問い合わせを待つ上限（操作の後の確かめを待つ時の上限にも使う）。
    pub fn timeout(&self) -> Duration {
        self.backend.timeout()
    }

    /// 指示から計画を立てる。remember が false（操作の後の確かめ）なら、会話の記憶に残さない。
    ///
    /// 映像を見るか（docs/behavior.md の「映像を見るか（look）」）:
    /// - camera が Available の時、LLM が look: true を返すか、映像を見ずに接近・追従・宙返りを返したら、
    ///   look: true の計画（操作は空）を返す。呼ぶ側は、いちばん新しい映像を Attached で付けて、同じ指示でもう一度呼ぶ。
    /// - Attached・Missing の時の look は無視する（聞くのは 2 回まで）。Missing で操作も返事も無ければ、返事を決まった文にする。
    /// - look の計画は記憶に残さない。
    pub async fn think(
        &self,
        instruction: &str,
        state: &State,
        camera: Camera<'_>,
        remember: bool,
    ) -> Result<Plan, Error> {
        let (history, last_outcome) = {
            let mut memory = self.memory();
            memory.follow(state.session);
            (memory.turns(), memory.last_outcome())
        };
        let (line, image) = match camera {
            Camera::Missing => (prompt::Camera::Missing, None),
            Camera::Available => (prompt::Camera::Available, None),
            Camera::Attached(image) => (prompt::Camera::Attached, Some(image)),
        };
        let text = prompt::request(&prompt::state(state, line, last_outcome.as_deref()), instruction);
        let request = Request { kind: Kind::Plan, system: &prompt::SYSTEM, history: &history, user: &text, image };
        let started = Instant::now();
        let value = self.backend.complete(&request).await?;
        let parsed = plan::parse(&value)?;
        let seconds = started.elapsed().as_secs_f64();
        let mut plan = parsed.plan;
        if line == prompt::Camera::Available && (plan.look || parsed.wants_image) {
            tracing::info!("AI が映像を見ると決めました（{seconds:.1} 秒）: {}", or_dash(&plan.thought));
            return Ok(Plan { look: true, commands: Vec::new(), rejected: Vec::new(), ..plan });
        }
        if plan.look {
            plan.look = false;
            if plan.commands.is_empty() && plan.reply.is_empty() && line == prompt::Camera::Missing {
                plan.reply = NO_VIDEO_REPLY.to_owned();
            }
        }
        if line == prompt::Camera::Missing {
            refuse_without_video(&mut plan, parsed.wants_image);
        }
        let commands: Vec<Value> = plan.commands.iter().map(|s| s.command.to_wire()).collect();
        let commands = serde_json::to_string(&commands).unwrap_or_default();
        let seen = if image.is_some() { "見た" } else { "見ていない" };
        tracing::info!("LLM の計画（{seconds:.1} 秒・映像を{seen}）: {commands}");
        tracing::info!("AI の考え: {} ／ 返事: {}", or_dash(&plan.thought), or_dash(&plan.reply));
        if remember {
            self.memory().remember(instruction, plan.to_memory());
        }
        Ok(plan)
    }

    /// 動いた後に、指示どおりになったかを確かめさせる（安全ルール 11。記憶には残さない）。
    /// 映像を見るかは、ふつうの指示と同じく LLM が決める（look なら、映像を付けてもう一度呼ぶ）。
    pub async fn verify(
        &self,
        round: u32,
        instruction: &str,
        outcome: &str,
        state: &State,
        camera: Camera<'_>,
    ) -> Result<Plan, Error> {
        self.think(&prompt::verify(round, VERIFY_ROUNDS, instruction, outcome), state, camera, false).await
    }

    /// 操作が失敗した・断られた時に、何が起きたかをユーザーに話す文を作らせる（安全ルール 12。記憶には残さない）。
    /// 返すのは返事だけ。LLM が操作を返しても使わない（失敗の後に、勝手に動かさない）。映像は見せない。
    pub async fn explain(&self, instruction: &str, outcome: &str, state: &State, video: bool) -> Result<String, Error> {
        // 映像が届いているかは、そのまま伝える（映像が無いのが失敗の訳の事がある）
        let camera = if video { prompt::Camera::Available } else { prompt::Camera::Missing };
        let text = prompt::request(&prompt::state(state, camera, None), &prompt::trouble(instruction, outcome));
        let history = self.memory().turns();
        let request =
            Request { kind: Kind::Plan, system: &prompt::SYSTEM, history: &history, user: &text, image: None };
        let started = Instant::now();
        let plan = plan::parse(&self.backend.complete(&request).await?)?.plan;
        if !plan.commands.is_empty() {
            tracing::info!("失敗の説明に操作が付いていたので、使いません（{} 個）", plan.commands.len());
        }
        tracing::info!("失敗の説明（{:.1} 秒）: {}", started.elapsed().as_secs_f64(), or_dash(&plan.reply));
        Ok(plan.reply)
    }

    /// いまの画像で目標を探し直す。見つからない・壊れた枠なら None。
    pub async fn locate(&self, label: &str, query: &str, image: Image<'_>) -> Result<Option<Box1000>, Error> {
        let system = prompt::locate(label, query);
        let user = prompt::locate_request(label);
        let request = Request { kind: Kind::Locate, system: &system, history: &[], user: &user, image: Some(image) };
        let started = Instant::now();
        let found = plan::located(&self.backend.complete(&request).await?);
        tracing::info!("目標の探し直し（{:.1} 秒）: {label}（{query}）→ {found:?}", started.elapsed().as_secs_f64());
        Ok(found)
    }

    /// 前の指示を処理している間に届いた発話が、止めてほしい発話か（画像・会話の記憶なし）。
    pub async fn judge_stop(&self, utterance: &str) -> Result<StopJudgement, Error> {
        let request =
            Request { kind: Kind::Stop, system: prompt::STOP_JUDGE, history: &[], user: utterance, image: None };
        let (stop, reply) = plan::stop_judgement(&self.backend.complete(&request).await?)?;
        Ok(StopJudgement { stop, reply })
    }

    /// 実行の結果を、次の指示の状態の文（前回の指示の実行結果）に入れる。
    pub fn record_outcome(&self, summary: String) {
        self.memory().record_outcome(summary);
    }

    fn memory(&self) -> std::sync::MutexGuard<'_, Memory> {
        // 記憶は文の並びだけなので、ほかの所が途中で落ちても、そのまま使ってよい
        self.memory.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// LLM を使えるかを確かめる（起動の時）。CLI は、見つかるか・ログインしているかを見る（数秒かかることがある）。
pub async fn check(config: &config::Llm) -> Status {
    let label = label(config);
    let reason = match config.backend {
        Choice::Api if config.configured() => None,
        Choice::Api => Some("未設定です。.env に LLM_BASE_URL と LLM_API_KEY を書いてください".to_owned()),
        Choice::Claude => cli::check(cli::Tool::Claude).await.err(),
        Choice::Codex => cli::check(cli::Tool::Codex).await.err(),
        Choice::Antigravity => cli::check(cli::Tool::Antigravity).await.err(),
    };
    Status { available: reason.is_none(), reason, label }
}

/// CLI の呼び方で使えるモデルの一覧（aidro --setup で選ばせる）。"api" は None。
pub async fn cli_models(backend: Choice) -> Option<Result<Vec<Model>, String>> {
    let tool = match backend {
        Choice::Api => return None,
        Choice::Claude => cli::Tool::Claude,
        Choice::Codex => cli::Tool::Codex,
        Choice::Antigravity => cli::Tool::Antigravity,
    };
    Some(cli::models(tool).await)
}

/// CLI の呼び方の、名前と、見つかった実行ファイル（aidro --setup で選ぶ時に見せる）。"api" は None。
pub fn cli_program(backend: Choice) -> Option<(&'static str, Option<std::path::PathBuf>)> {
    let tool = match backend {
        Choice::Api => return None,
        Choice::Claude => cli::Tool::Claude,
        Choice::Codex => cli::Tool::Codex,
        Choice::Antigravity => cli::Tool::Antigravity,
    };
    Some((tool.name(), cli::find(tool)))
}

/// 呼び方とモデルの名前（「Claude Code（haiku）」など）。
fn label(config: &config::Llm) -> String {
    let model = config.model.trim();
    let model = if model.is_empty() { "既定のモデル" } else { model };
    let name = match config.backend {
        Choice::Api => "OpenAI 互換 API",
        Choice::Claude => cli::Tool::Claude.name(),
        Choice::Codex => cli::Tool::Codex.name(),
        Choice::Antigravity => cli::Tool::Antigravity.name(),
    };
    format!("{name}（{model}）")
}

fn or_dash(text: &str) -> &str {
    if text.is_empty() { "-" } else { text }
}

#[cfg(test)]
pub(crate) mod fake;
#[cfg(test)]
mod tests;
