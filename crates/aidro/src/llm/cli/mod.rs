//! 使う人がログインした CLI で LLM を呼ぶ（[llm] backend = "claude"・"codex"・"antigravity"）。
//!
//! 1 回ごとに空の作業フォルダーを作り、そこで CLI を 1 回動かす（会話は持たせず、記憶は文に書いて渡す）。
//! 道具（シェル・ファイルの書き込み・ウェブ）は使わせない。返事の形は schema.rs の JSON スキーマで頼み、コードで確かめる。
//! CLI は、使う人自身のアカウント（サブスクリプション）で動く。API の料金にならないよう、API キーの環境変数は渡さない。
//!
//! - `claude`: Claude Code（`claude -p`）
//! - `codex`: OpenAI Codex CLI（`codex exec`）
//! - `agy`: Google Antigravity CLI（`agy -p`）
//! - `process`: 動かし方（時間切れで子と孫を止める・環境変数を消す・窓を出さない）

mod agy;
mod claude;
mod codex;
mod process;

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;

use super::{Error, Request};
use crate::system;
use process::{Invocation, Output, RunError};

/// ログインを確かめる時に待つ上限。agy usage はネットで残りを聞くので、少し長めに
const LOGIN_CHECK_TIMEOUT: Duration = Duration::from_secs(20);
/// 失敗の文に出す、CLI の文の長さの上限（字）
const MESSAGE_MAX_CHARS: usize = 200;
/// 渡す文の長さの上限（UTF-16 の数）。agy は文を引数で渡すので、Windows のコマンドラインの上限（32767）に収める
const PROMPT_MAX_UNITS: usize = 30_000;

/// どの CLI か。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    Claude,
    Codex,
    Antigravity,
}

impl Tool {
    /// 画面とログに出す名前。
    pub fn name(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code",
            Self::Codex => "Codex CLI",
            Self::Antigravity => "Antigravity CLI",
        }
    }

    /// 実行ファイルの名前（拡張子なし）。
    fn exe(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Antigravity => "agy",
        }
    }

    /// 1 回の問い合わせを待つ上限。CLI は起動が遅い（測った例: claude 約 3〜6 秒・codex 約 4〜7 秒・agy 約 8〜20 秒。
    /// docs/rust-port.md）ので、API の 45 秒に起動の分を足す。agy は遅く、画像を道具で読む 1 往復も増えるので長め
    fn timeout(self) -> Duration {
        match self {
            Self::Claude | Self::Codex => Duration::from_secs(60),
            Self::Antigravity => Duration::from_secs(90),
        }
    }

    /// 子に渡さない環境変数（あると、ログインではなく API キーの料金で動く）。
    fn billing_env(self) -> &'static [&'static str] {
        match self {
            Self::Claude => &["ANTHROPIC_API_KEY"],
            Self::Codex => &["OPENAI_API_KEY", "CODEX_API_KEY"],
            Self::Antigravity => &[],
        }
    }

    /// 入れ方（見つからない時）。
    fn install_hint(self) -> &'static str {
        match self {
            Self::Claude => {
                "Claude Code を入れてください（Windows は PowerShell で irm https://claude.ai/install.ps1 | iex、\
                 Mac はターミナルで curl -fsSL https://claude.ai/install.sh | bash）"
            }
            Self::Codex => {
                "OpenAI Codex CLI を入れてください（https://developers.openai.com/codex/cli の手順。npm なら npm install -g @openai/codex）"
            }
            Self::Antigravity => "Google Antigravity CLI（agy）を入れてください（https://antigravity.google の手順）",
        }
    }

    /// ログインのしかた（ログインしていない時）。
    fn login_hint(self) -> &'static str {
        match self {
            Self::Claude => "ターミナルで一度 claude auth login を実行し、Claude のアカウントでログインしてください",
            Self::Codex => "ターミナルで一度 codex login を実行し、ChatGPT のアカウントでログインしてください",
            Self::Antigravity => "ターミナルで一度 agy を引数なしで起動し、Google のアカウントでログインしてください",
        }
    }

    fn not_installed(self) -> Error {
        Error::unavailable(format!("{}（{}）が見つかりません。{}", self.name(), self.exe(), self.install_hint()))
    }

    fn not_logged_in(self) -> Error {
        Error::unavailable(format!("{} にログインしていません。{}", self.name(), self.login_hint()))
    }

    /// CLI の失敗（文は stderr などから選んだ 1 行）。
    fn failed(self, line: &str) -> Error {
        Error::failed(format!("{} のエラー: {}", self.name(), shorten(line)))
    }

    fn run_error(self, e: RunError, timeout: Duration) -> Error {
        match e {
            RunError::NotFound => self.not_installed(),
            RunError::Timeout => {
                Error::timeout(format!("{} の応答が {} 秒で返らないので止めました", self.name(), timeout.as_secs()))
            }
            RunError::Io(e) => Error::failed(format!("{} を動かせません: {e}", self.name())),
        }
    }
}

/// CLI の呼び方 1 つ。
pub(super) struct Cli {
    tool: Tool,
    /// モデルの名前。空なら CLI の既定
    model: String,
    /// 実行ファイル。None なら呼ぶたびに探す（起動の後に入れても使える）
    program: Option<PathBuf>,
    timeout: Duration,
    /// 試験で子に足す環境変数（消す決まりが勝つかを見る）
    #[cfg(test)]
    extra_env: Vec<(String, String)>,
}

impl Cli {
    pub fn new(tool: Tool, model: &str) -> Self {
        Self {
            tool,
            model: model.trim().to_owned(),
            program: None,
            timeout: tool.timeout(),
            #[cfg(test)]
            extra_env: Vec::new(),
        }
    }

    #[cfg(all(test, unix))]
    pub fn with_program(mut self, program: PathBuf, timeout: Duration) -> Self {
        self.program = Some(program);
        self.timeout = timeout;
        self
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    pub async fn complete(&self, request: &Request<'_>) -> Result<Value, Error> {
        let tool = self.tool;
        let program = match &self.program {
            Some(p) => p.clone(),
            None => find(tool).ok_or_else(|| tool.not_installed())?,
        };
        let dir = tempfile::Builder::new()
            .prefix("aidro-llm-")
            .tempdir()
            .map_err(|e| Error::failed(format!("{} の作業フォルダーを作れません: {e}", tool.name())))?;
        let model = Some(self.model.as_str()).filter(|m| !m.is_empty());
        let write = |e: std::io::Error| Error::failed(format!("{} に渡すファイルを書けません: {e}", tool.name()));
        let mut invocation = match tool {
            Tool::Claude => claude::invocation(request, dir.path(), model).map_err(write)?,
            Tool::Codex => codex::invocation(request, dir.path(), model).map_err(write)?,
            Tool::Antigravity => agy::invocation(request, dir.path(), model, self.timeout).map_err(write)?,
        };
        invocation.env_remove.extend(tool.billing_env());
        #[cfg(test)]
        invocation.env.extend(self.extra_env.iter().map(|(k, v)| (k.into(), v.into())));
        tracing::debug!("{} を呼びます: {} {}", tool.name(), program.display(), shown_args(&invocation));
        let output = process::run(&program, &invocation, dir.path(), self.timeout)
            .await
            .map_err(|e| tool.run_error(e, self.timeout))?;
        match tool {
            Tool::Claude => claude::read(&output),
            Tool::Codex => codex::read(&output, dir.path()),
            Tool::Antigravity => agy::read(&output),
        }
    }
}

/// 使えるか（見つかるか・ログインしているか）。だめなら、使う人がすること込みの理由。
pub(super) async fn check(tool: Tool) -> Result<(), String> {
    let program = find(tool).ok_or_else(|| tool.not_installed().to_string())?;
    tracing::info!("{}: {}", tool.name(), program.display());
    for key in tool.billing_env() {
        if std::env::var_os(key).is_some() {
            tracing::warn!(
                "環境変数 {key} があります。API キーの料金にならないよう、{} には渡しません（ログインで動かします）",
                tool.name()
            );
        }
    }
    login(tool, &program).await.map_err(|e| e.to_string())
}

/// CLI で使えるモデル 1 つ（設定の対話で選ばせる）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Model {
    /// config.toml の [llm] model に書く名前
    pub id: String,
    /// 見せる名前
    pub label: String,
}

/// Claude Code には一覧のコマンドが無いので、`claude --help` の --model に書かれた別名（いつもその種類の最新を指す）。
const CLAUDE_ALIASES: [(&str, &str); 4] =
    [("fable", "Fable（最新）"), ("opus", "Opus（最新）"), ("sonnet", "Sonnet（最新）"), ("haiku", "Haiku（最新）")];

/// その CLI で使えるモデルの一覧（codex は `codex debug models`、agy は `agy models`。モデルは呼ばない）。
pub(super) async fn models(tool: Tool) -> Result<Vec<Model>, String> {
    let args: &[&str] = match tool {
        Tool::Claude => {
            return Ok(CLAUDE_ALIASES.map(|(id, label)| Model { id: id.to_owned(), label: label.to_owned() }).to_vec());
        }
        Tool::Codex => &["debug", "models"],
        Tool::Antigravity => &["models"],
    };
    let program = find(tool).ok_or_else(|| tool.not_installed().to_string())?;
    let mut invocation = Invocation::default();
    invocation.args(args);
    invocation.env_remove.extend(tool.billing_env());
    let dir = tempfile::Builder::new()
        .prefix("aidro-llm-")
        .tempdir()
        .map_err(|e| format!("{} の作業フォルダーを作れません: {e}", tool.name()))?;
    let output = process::run(&program, &invocation, dir.path(), LOGIN_CHECK_TIMEOUT)
        .await
        .map_err(|e| tool.run_error(e, LOGIN_CHECK_TIMEOUT).to_string())?;
    if output.code != Some(0) {
        let text = format!("{}\n{}", system::decode(&output.stdout), system::decode(&output.stderr));
        if looks_logged_out(&text) {
            return Err(tool.not_logged_in().to_string());
        }
        return Err(tool.failed(&error_line(&output.stderr, &output.stdout)).to_string());
    }
    let models = match tool {
        Tool::Codex => codex::models(&output.stdout),
        Tool::Antigravity => agy::models(&output.stdout),
        Tool::Claude => unreachable!("Claude Code は上で返した"),
    };
    if models.is_empty() {
        return Err(format!("{} のモデルの一覧を読めません（CLI の版で形が変わったかもしれません）", tool.name()));
    }
    Ok(models)
}

/// ログインしているかを、CLI の確かめのコマンドで見る（モデルは呼ばない）。
async fn login(tool: Tool, program: &Path) -> Result<(), Error> {
    let mut invocation = Invocation::default();
    match tool {
        // ログインしていなければ 1 で終わる
        Tool::Claude => invocation.args(["auth", "status"]),
        // 「Logged in using ChatGPT」なら 0、していなければ 1（文は stderr）
        Tool::Codex => invocation.args(["login", "status"]),
        // ログインを確かめるコマンドが無い。残りの量を聞く usage が、していなければ「Please sign in」で 1 で終わる
        Tool::Antigravity => invocation.args(["usage", "--output-format", "json"]),
    };
    invocation.env_remove.extend(tool.billing_env());
    let dir = tempfile::Builder::new()
        .prefix("aidro-llm-")
        .tempdir()
        .map_err(|e| Error::failed(format!("{} の作業フォルダーを作れません: {e}", tool.name())))?;
    let output = process::run(program, &invocation, dir.path(), LOGIN_CHECK_TIMEOUT)
        .await
        .map_err(|e| tool.run_error(e, LOGIN_CHECK_TIMEOUT))?;
    if output.code == Some(0) {
        return Ok(());
    }
    let text = format!("{}\n{}", system::decode(&output.stdout), system::decode(&output.stderr));
    // agy の 1 は「入力の誤り」にも使うので、文で見分ける
    if looks_logged_out(&text) || (output.code == Some(1) && tool != Tool::Antigravity) {
        return Err(tool.not_logged_in());
    }
    Err(tool.failed(&error_line(&output.stderr, &output.stdout)))
}

/// 実行ファイルを探す。まず PATH、次に入れ方ごとの決まった場所（Mac で Finder から開くと、シェルの PATH が無い）。
pub(super) fn find(tool: Tool) -> Option<PathBuf> {
    let path = std::env::var_os("PATH");
    let dirs: Vec<PathBuf> = path.iter().flat_map(std::env::split_paths).collect();
    find_in(&names(tool), &dirs).or_else(|| known_places(tool).into_iter().find(|p| is_program(p)))
}

/// PATH の中で探す名前（Windows は .exe、npm で入れた物は .cmd。agy は .exe だけ）。
fn names(tool: Tool) -> Vec<String> {
    let exe = tool.exe();
    if cfg!(windows) {
        match tool {
            Tool::Antigravity => vec![format!("{exe}.exe")],
            Tool::Claude | Tool::Codex => vec![format!("{exe}.exe"), format!("{exe}.cmd")],
        }
    } else {
        vec![exe.to_owned()]
    }
}

fn find_in(names: &[String], dirs: &[PathBuf]) -> Option<PathBuf> {
    dirs.iter().flat_map(|dir| names.iter().map(move |n| dir.join(n))).find(|p| is_program(p))
}

/// 入れ方ごとの決まった場所。
fn known_places(tool: Tool) -> Vec<PathBuf> {
    let var = |name: &str| std::env::var_os(name).map(PathBuf::from);
    if cfg!(windows) {
        let home = var("USERPROFILE");
        let local = var("LOCALAPPDATA");
        let roaming = var("APPDATA");
        let mut places = Vec::new();
        match tool {
            Tool::Claude => {
                places.extend(home.map(|h| h.join(r".local\bin\claude.exe")));
                places.extend(roaming.map(|r| r.join(r"npm\claude.cmd")));
            }
            Tool::Codex => {
                places.extend(local.map(|l| l.join(r"Programs\OpenAI\Codex\bin\codex.exe")));
                places.extend(roaming.map(|r| r.join(r"npm\codex.cmd")));
            }
            Tool::Antigravity => places.extend(local.map(|l| l.join(r"agy\bin\agy.exe"))),
        }
        places
    } else {
        let exe = tool.exe();
        let mut places: Vec<PathBuf> = var("HOME").map(|h| h.join(".local/bin").join(exe)).into_iter().collect();
        if tool == Tool::Claude {
            // 前の入れ方（npm を ~/.claude/local に入れた物）
            places.extend(var("HOME").map(|h| h.join(".claude/local/claude")));
        }
        places.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(|d| Path::new(d).join(exe)));
        places
    }
}

fn is_program(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else { return false };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

/// CLI に渡す、会話の記憶と最後の利用者の文（CLI は 1 回ごとなので、記憶は文に書く）。
fn conversation(request: &Request<'_>) -> String {
    let mut text = String::new();
    if !request.history.is_empty() {
        text.push_str("[これまでの会話（古い順。画像は含まない）]\n");
        for turn in request.history {
            text.push_str(&format!("ユーザー: {}\nあなた: {}\n", turn.user, turn.assistant));
        }
        text.push('\n');
    }
    text.push_str(request.user);
    text
}

/// 長すぎる時は、古い記憶から外して収める（Windows のコマンドラインの上限）。
fn fit(request: &Request<'_>, extra: usize) -> String {
    let mut history = request.history;
    loop {
        let text = conversation(&Request { history, ..*request });
        if text.encode_utf16().count() + extra <= PROMPT_MAX_UNITS || history.is_empty() {
            return text;
        }
        history = &history[1..];
    }
}

/// 失敗の文に使う 1 行。「ERROR」「Error」「error」を含む最後の行、無ければ最初の空でない行（stderr、無ければ stdout）。
fn error_line(stderr: &[u8], stdout: &[u8]) -> String {
    let pick = |bytes: &[u8]| {
        let text = system::decode(bytes);
        let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        lines
            .iter()
            .rev()
            .find(|l| l.contains("ERROR") || l.contains("Error") || l.contains("error"))
            .or_else(|| lines.first())
            .map(|l| (*l).to_owned())
    };
    pick(stderr).or_else(|| pick(stdout)).unwrap_or_else(|| "（何も出力されませんでした）".to_owned())
}

/// ログインしていない時の文か（CLI ごとの言い方）。
fn looks_logged_out(text: &str) -> bool {
    let lower = text.to_lowercase();
    [
        "not logged in",
        "/login",
        "please sign in",
        "authentication required",
        "authentication failed",
        "401",
        "unauthorized",
    ]
    .iter()
    .any(|w| lower.contains(w))
}

fn shorten(text: &str) -> String {
    let text = text.trim();
    if text.chars().count() <= MESSAGE_MAX_CHARS {
        text.to_owned()
    } else {
        format!("{}…", text.chars().take(MESSAGE_MAX_CHARS).collect::<String>())
    }
}

/// ログに出す引数（長い物は縮める。文やスキーマを全部は出さない）。
fn shown_args(invocation: &Invocation) -> String {
    invocation
        .args
        .iter()
        .map(|a| {
            let a = a.to_string_lossy();
            if a.chars().count() > 60 { format!("<{} 字>", a.chars().count()) } else { a.into_owned() }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// 終わりの番号と出力の様子を、CLI の失敗の文にする（返事を読めなかった時）。
fn unreadable(tool: Tool, output: &Output) -> Error {
    if output.code != Some(0) {
        let text = format!("{}\n{}", system::decode(&output.stdout), system::decode(&output.stderr));
        if looks_logged_out(&text) {
            return tool.not_logged_in();
        }
        return tool.failed(&error_line(&output.stderr, &output.stdout));
    }
    Error::reply(format!("{} の出力を読めませんでした", tool.name()))
}

#[cfg(test)]
mod tests;
