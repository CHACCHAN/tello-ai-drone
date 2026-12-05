//! 設定。人が変える値だけを置く。
//!
//! - config.toml（置き場の中）: LLM の呼び方とモデル・Tello の IP・画面のポート。無ければ既定の内容で書き出す。
//! - .env（置き場の中）: LLM の接続先と API キー（LLM_BASE_URL・LLM_API_KEY）だけ（呼び方が "api" の時に使う）。
//!   同じ名前の環境変数があれば、そちらを使う（.env を書き換えずに試すため）。
//!
//! それ以外の値（安全の上限・間隔・モデルの取得元など）は、使う所のコードの定数にする。
//! 誤りは .env と config.toml の両方を見てから、まとめて返す（main が一覧を出して終わる）。

use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::net::Ipv4Addr;
use std::num::NonZeroU16;
use std::path::Path;

use serde::Deserialize;

pub const FILE: &str = "config.toml";
pub const DOTENV: &str = ".env";
/// 既定の config.toml（実行ファイルに埋め込み、無い時に書き出す）。
pub const DEFAULT: &str = include_str!("../defaults/config.toml");
pub const BASE_URL: &str = "LLM_BASE_URL";
pub const API_KEY: &str = "LLM_API_KEY";

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub llm: Llm,
    pub tello: Tello,
    pub web: Web,
    /// 前の版の config.toml には無いので、無ければ自動（いちばん速い GPU）
    #[serde(default)]
    pub gpu: GpuChoice,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Llm {
    /// LLM の呼び方。前の版の config.toml には無いので、無ければ "api"
    #[serde(default)]
    pub backend: Backend,
    /// 使うモデルの名前。CLI の呼び方では、空ならその CLI の既定のモデル
    pub model: String,
    /// 接続先（.env の LLM_BASE_URL。"api" だけが使う）
    #[serde(skip)]
    pub base_url: Option<String>,
    /// API キー（.env の LLM_API_KEY。"api" だけが使う）
    #[serde(skip)]
    pub api_key: Option<String>,
}

/// LLM の呼び方（[llm] backend）。CLI の 3 つは、使う人自身のログイン（サブスクリプション）で動く。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    /// OpenAI 互換の API（.env の LLM_BASE_URL・LLM_API_KEY）
    #[default]
    Api,
    /// Claude Code の CLI（claude）
    Claude,
    /// OpenAI Codex の CLI（codex）
    Codex,
    /// Google Antigravity の CLI（agy）
    Antigravity,
}

impl Backend {
    pub const ALL: [Self; 4] = [Self::Api, Self::Claude, Self::Codex, Self::Antigravity];

    /// config.toml に書く名前。
    pub fn key(self) -> &'static str {
        match self {
            Self::Api => "api",
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Antigravity => "antigravity",
        }
    }
}

impl Llm {
    /// 設定がそろっているか。"api" は接続先と API キーの両方。CLI は .env に書く物が無いので、いつもそろっている
    /// （CLI が入っているか・ログインしているかは、起動の時に llm::check が確かめる）。
    pub fn configured(&self) -> bool {
        match self.backend {
            Backend::Api => self.base_url.is_some() && self.api_key.is_some(),
            Backend::Claude | Backend::Codex | Backend::Antigravity => true,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tello {
    pub host: Ipv4Addr,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Web {
    pub port: NonZeroU16,
    /// ほかの PC からも開けるようにする（HTTPS・ポートは port + 1・起動ごとのパスワード）。前の版の config.toml には無いので、無ければ false
    #[serde(default)]
    pub lan: bool,
}

impl Web {
    /// ほかの PC から開く HTTPS のポート（port + 1）。port が 65535 の時は無い
    pub fn lan_port(&self) -> Option<u16> {
        self.port.get().checked_add(1)
    }
}

/// 推論に使う GPU（[gpu]）。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GpuChoice {
    /// GPU の名前（Windows の「デバイス マネージャー」の名前。aidro --setup で選ぶ）。空なら、いちばん速い GPU
    #[serde(default)]
    pub name: String,
}

/// 読んだ設定と、読んだ時の様子（起動のログ用）。
pub struct Loaded {
    pub config: Config,
    /// config.toml が無かったので書き出した
    pub written: bool,
    pub dotenv_found: bool,
}

/// 設定の誤りの一覧。
#[derive(Debug)]
pub struct ConfigError(pub Vec<String>);

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "設定に誤りがあるため起動できません: {} 件", self.0.len())?;
        for problem in &self.0 {
            writeln!(f, "  - {problem}")?;
        }
        write!(f, "  直してから、もう一度起動してください。各項目の説明は {FILE} のコメントにあります。")
    }
}

impl std::error::Error for ConfigError {}

impl Config {
    /// base の .env と config.toml を読む（config.toml が無ければ書き出す）。
    pub fn load(base: &Path) -> Result<Loaded, ConfigError> {
        let vars = [BASE_URL, API_KEY].into_iter().filter_map(|n| Some((n, std::env::var(n).ok()?))).collect();
        load_with(base, &vars)
    }
}

fn load_with(base: &Path, vars: &HashMap<&str, String>) -> Result<Loaded, ConfigError> {
    let mut problems = Vec::new();
    let dotenv = read_dotenv(&base.join(DOTENV), &mut problems);
    let path = base.join(FILE);
    let written = !path.exists() && write_default(&path, &mut problems);
    let config = read(&path, &mut problems);
    match config {
        Some(mut config) if problems.is_empty() => {
            // 環境変数 > .env。空白だけの値は「無い」
            let pick = |name: &str| {
                vars.get(name).or(dotenv.values.get(name)).map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())
            };
            config.llm.base_url = pick(BASE_URL);
            config.llm.api_key = pick(API_KEY);
            Ok(Loaded { config, written, dotenv_found: dotenv.found })
        }
        _ => Err(ConfigError(problems)),
    }
}

struct Dotenv {
    found: bool,
    values: HashMap<String, String>,
}

/// .env の行を読む。Windows のメモ帳が頭に付ける BOM は除く（付いたままだと、1 つ目の名前が違う名前になる）。
pub fn dotenv_items(path: &Path) -> Result<dotenvy::Iter<std::io::Cursor<Vec<u8>>>, dotenvy::Error> {
    let mut bytes = fs::read(path).map_err(dotenvy::Error::Io)?;
    if bytes.starts_with(b"\xEF\xBB\xBF") {
        bytes.drain(..3);
    }
    Ok(dotenvy::from_read_iter(std::io::Cursor::new(bytes)))
}

/// .env を読む。書けるのは LLM_BASE_URL と LLM_API_KEY だけ。無くてもよい。
fn read_dotenv(path: &Path, problems: &mut Vec<String>) -> Dotenv {
    let items = match dotenv_items(path) {
        Ok(items) => items,
        Err(e) if e.not_found() => return Dotenv { found: false, values: HashMap::new() },
        Err(e) => {
            problems.push(format!("{DOTENV} を読めません: {e}"));
            return Dotenv { found: true, values: HashMap::new() };
        }
    };
    let mut values = HashMap::new();
    for item in items {
        match item {
            Ok((key, value)) if key == BASE_URL || key == API_KEY => {
                values.insert(key, value);
            }
            Ok((key, _)) => problems.push(format!(
                "{DOTENV} の {key} は使えません。{DOTENV} に書くのは {BASE_URL} と {API_KEY} だけです（ほかの設定は {FILE}）"
            )),
            // 秘密の値を出さないよう、行の中身は出さない
            Err(_) => {
                problems.push(format!(
                    "{DOTENV} の書き方に誤りがあります（中身はここに出しません）。1 行に 1 つ、{API_KEY}=… の形で書いてください"
                ));
                break;
            }
        }
    }
    Dotenv { found: true, values }
}

fn write_default(path: &Path, problems: &mut Vec<String>) -> bool {
    match fs::write(path, DEFAULT) {
        Ok(()) => true,
        Err(e) => {
            problems.push(format!("{FILE} を書き出せません（{}）: {e}", path.display()));
            false
        }
    }
}

fn read(path: &Path, problems: &mut Vec<String>) -> Option<Config> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) => {
            problems.push(format!("{FILE} を読めません: {e}"));
            return None;
        }
    };
    let Ok(text) = String::from_utf8(bytes) else {
        problems.push(format!("{FILE} は UTF-8 で保存してください"));
        return None;
    };
    // メモ帳の「UTF-8（BOM 付き）」でも読めるように
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    match toml::from_str::<Config>(text) {
        Ok(config) => {
            if config.llm.model.trim().is_empty() && config.llm.backend == Backend::Api {
                problems.push(format!(
                    "{FILE} の [llm] model が空です。使うモデルの名前を書いてください（空にできるのは、backend が CLI の時だけです）"
                ));
            }
            if config.web.lan && config.web.lan_port().is_none() {
                problems.push(format!(
                    "{FILE} の [web] lan = true では、ほかの PC から開くのに port の次の番号を使うので、port を 65534 以下にしてください"
                ));
            }
            if let Some((cli, owner)) = foreign_model(config.llm.backend, config.llm.model.trim()) {
                problems.push(format!(
                    "{FILE} の [llm] model \"{}\" は {owner} のモデルなので、backend = \"{cli}\" では使えません。{cli} のモデルの名前にするか、空（\"\"。{cli} の既定のモデル）にしてください",
                    config.llm.model.trim()
                ));
            }
            Some(config)
        }
        Err(e) => {
            problems.push(describe(&e, text));
            None
        }
    }
}

/// CLI では使えない、ほかの会社のモデルの名前か（呼び方だけ変えて、モデルを API の物のままにした取り違え。
/// 既定の config.toml の model は API 用）。返すのは CLI の名前と、モデルの持ち主。
/// はっきり分かる物だけを見る（Antigravity は、ほかの会社のモデルも選べるので見ない）。
pub fn foreign_model(backend: Backend, model: &str) -> Option<(&'static str, &'static str)> {
    let m = model.to_ascii_lowercase();
    let openai = m.starts_with("gpt-") || (m.starts_with('o') && m[1..].starts_with(|c: char| c.is_ascii_digit()));
    let anthropic = m.starts_with("claude") || ["haiku", "sonnet", "opus", "fable"].contains(&m.as_str());
    let google = m.starts_with("gemini");
    match backend {
        Backend::Claude if openai => Some(("claude", "OpenAI")),
        Backend::Claude if google => Some(("claude", "Google")),
        Backend::Codex if anthropic => Some(("codex", "Anthropic")),
        Backend::Codex if google => Some(("codex", "Google")),
        _ => None,
    }
}

/// TOML と型の誤りの説明。場所は「何行目の何文字目」にし、行の中身は出さない（秘密の値を書いた時のため）。
fn describe(e: &toml::de::Error, text: &str) -> String {
    let at = e
        .span()
        .map(|span| {
            let before = &text[..span.start.min(text.len())];
            let line = before.matches('\n').count() + 1;
            let col = before.rsplit('\n').next().unwrap_or("").chars().count() + 1;
            format!("{line} 行目 {col} 文字目: ")
        })
        .unwrap_or_default();
    let message = e.message().trim();
    let secret = ["key", "token", "secret", "password", "url"];
    let hint = if message.starts_with("unknown field") && secret.iter().any(|s| message.to_lowercase().contains(s)) {
        format!("（接続先と API キーは {DOTENV} の {BASE_URL}・{API_KEY} に書きます）")
    } else {
        String::new()
    };
    format!("{FILE} の {at}{message}{hint}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn load(base: &Path, vars: &[(&'static str, &str)]) -> Result<Loaded, ConfigError> {
        load_with(base, &vars.iter().map(|(k, v)| (*k, (*v).to_owned())).collect())
    }

    #[test]
    fn default_is_valid() {
        let config: Config = toml::from_str(DEFAULT).unwrap();
        assert_eq!(config.llm.backend, Backend::Api);
        assert!(!config.llm.model.is_empty());
        assert_eq!(config.web.port.get(), 5000);
    }

    #[test]
    fn backend_is_chosen_by_name_and_defaults_to_api() {
        let tmp = tempfile::tempdir().unwrap();
        // 前の版の config.toml（backend が無い）は、そのまま "api" で読める
        fs::write(tmp.path().join(FILE), DEFAULT.replace("backend = \"api\"\n", "")).unwrap();
        assert_eq!(load(tmp.path(), &[]).unwrap().config.llm.backend, Backend::Api);

        // CLI では model を空にでき（その CLI の既定のモデル）、.env が無くても「そろっている」
        fs::write(tmp.path().join(FILE), DEFAULT.replace("\"api\"", "\"claude\"").replace("\"gpt-6-luna\"", "\"\""))
            .unwrap();
        let llm = load(tmp.path(), &[]).unwrap().config.llm;
        assert_eq!(llm.backend, Backend::Claude);
        assert!(llm.model.is_empty());
        assert!(llm.configured());
        for (name, backend) in [("codex", Backend::Codex), ("antigravity", Backend::Antigravity)] {
            fs::write(tmp.path().join(FILE), DEFAULT.replace("\"api\"", &format!("\"{name}\""))).unwrap();
            assert_eq!(load(tmp.path(), &[]).unwrap().config.llm.backend, backend);
        }

        // 呼び方だけ claude にして、モデルを API の物のままにした
        fs::write(tmp.path().join(FILE), DEFAULT.replace("\"api\"", "\"claude\"")).unwrap();
        let text = load(tmp.path(), &[]).err().unwrap().to_string();
        assert!(
            text.contains("\"gpt-6-luna\" は OpenAI のモデルなので、backend = \"claude\" では使えません"),
            "{text}"
        );
        for (name, model) in [("codex", "sonnet"), ("codex", "gemini-4-hydrogen-low")] {
            let text = DEFAULT.replace("\"api\"", &format!("\"{name}\"")).replace("gpt-6-luna", model);
            fs::write(tmp.path().join(FILE), text).unwrap();
            assert!(load(tmp.path(), &[]).is_err(), "{name} {model}");
        }
        for (name, model) in [
            ("claude", "haiku"),
            ("claude", "claude-opus-5-5"),
            ("codex", "o4-mini"),
            ("antigravity", "claude-sonnet-5-5"),
        ] {
            let text = DEFAULT.replace("\"api\"", &format!("\"{name}\"")).replace("gpt-6-luna", model);
            fs::write(tmp.path().join(FILE), text).unwrap();
            assert!(load(tmp.path(), &[]).is_ok(), "{name} {model}");
        }

        fs::write(tmp.path().join(FILE), DEFAULT.replace("\"api\"", "\"gemini\"")).unwrap();
        let text = load(tmp.path(), &[]).err().unwrap().to_string();
        assert!(text.contains("config.toml の 14 行目"), "{text}");
        assert!(text.contains("`api`, `claude`, `codex`, `antigravity`"), "{text}");
    }

    #[test]
    fn writes_default_on_first_start_and_reads_it() {
        let tmp = tempfile::tempdir().unwrap();
        let first = load(tmp.path(), &[]).unwrap();
        assert!(first.written);
        assert!(!first.dotenv_found);
        assert!(!first.config.llm.configured());
        assert_eq!(fs::read_to_string(tmp.path().join(FILE)).unwrap(), DEFAULT);
        assert!(!load(tmp.path(), &[]).unwrap().written, "2 回目は書かない");
    }

    #[test]
    fn secrets_come_from_dotenv_and_env_wins() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join(DOTENV), "LLM_BASE_URL=https://example.invalid/v1\nLLM_API_KEY= \n").unwrap();
        let loaded = load(tmp.path(), &[]).unwrap();
        assert!(loaded.dotenv_found);
        assert!(!loaded.config.llm.configured(), "空白だけの値は無いのと同じ");
        let loaded = load(tmp.path(), &[(API_KEY, "k")]).unwrap();
        assert!(loaded.config.llm.configured());
        assert_eq!(loaded.config.llm.base_url.as_deref(), Some("https://example.invalid/v1"));
    }

    #[test]
    fn a_dotenv_saved_with_a_bom_is_read() {
        // Windows のメモ帳で保存した .env（頭に BOM）
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join(DOTENV), "\u{feff}LLM_BASE_URL=https://example.invalid/v1\nLLM_API_KEY=k\n").unwrap();
        let loaded = load(tmp.path(), &[]).unwrap();
        assert_eq!(loaded.config.llm.base_url.as_deref(), Some("https://example.invalid/v1"));
    }

    #[test]
    fn reports_every_problem_without_showing_values() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join(DOTENV), "LLM_API_KEY=k\nWEB_PORT=5100\n").unwrap();
        fs::write(tmp.path().join(FILE), DEFAULT.replace("port = 5000", "port = 5000\napi_key = \"sk-secret\""))
            .unwrap();
        let text = load(tmp.path(), &[]).err().unwrap().to_string();
        assert!(text.starts_with("設定に誤りがあるため起動できません: 2 件"), "{text}");
        assert!(text.contains(".env の WEB_PORT は使えません"), "{text}");
        assert!(text.contains("config.toml の 27 行目 1 文字目: unknown field `api_key`"), "{text}");
        assert!(text.contains("API キーは .env"), "{text}");
        assert!(!text.contains("sk-secret"), "{text}");
    }

    #[test]
    fn checks_types() {
        let tmp = tempfile::tempdir().unwrap();
        let bad = DEFAULT.replace("port = 5000", "port = 0").replace("\"192.168.10.1\"", "\"tello\"");
        fs::write(tmp.path().join(FILE), bad).unwrap();
        let text = load(tmp.path(), &[]).err().unwrap().to_string();
        assert!(text.contains("config.toml の 22 行目"), "{text}");
        fs::write(tmp.path().join(FILE), DEFAULT.replace("gpt-6-luna", " ")).unwrap();
        let text = load(tmp.path(), &[]).err().unwrap().to_string();
        assert!(text.contains("[llm] model が空です"), "{text}");
    }
}
