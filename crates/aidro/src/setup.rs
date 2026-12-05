//! 対話で設定を決める（はじめての起動と aidro --setup）。質問に答えると、config.toml と .env を書く。
//!
//! - 聞くこと: AI（LLM）の呼び方・モデル・（"api" なら）接続先と API キー・GPU（2 つ以上ある時だけ）・
//!   Tello の IP・画面のポート。
//! - 既定の答えは、今の config.toml・.env（無ければ既定の内容）。Enter だけで、今のまま進む。
//! - config.toml は、コメントを残したまま値だけを書き換える（toml_edit）。.env に書くのは LLM_BASE_URL と
//!   LLM_API_KEY だけ（"api" を選んだ時だけ書く）。
//! - 最後に確かめてから書く。途中で止めた（Esc）時と、保存しないを選んだ時は、何も書き換えない。

use std::collections::HashMap;
use std::io::IsTerminal;
use std::net::Ipv4Addr;
use std::num::NonZeroU16;
use std::path::Path;

use anyhow::{Context, Result};
use dialoguer::theme::ColorfulTheme;
use dialoguer::{Confirm, Input, Password, Select};

use crate::config::{self, API_KEY, BASE_URL, Backend, Config};
use crate::{llm, paths, system};

/// "api" で、まだ接続先が無い時に勧める物（OpenAI の API）。
const DEFAULT_BASE_URL: &str = "https://api.openai.com/v1";

/// 対話できるか（入力と、問いを出す所が、どちらも端末）。
pub fn interactive() -> bool {
    std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
}

/// 終わり方。
pub enum Outcome {
    Saved,
    /// 途中で止めた・保存しないを選んだ（何も書き換えていない）
    Cancelled,
}

/// 答え。
#[derive(Debug, Clone, PartialEq)]
struct Answers {
    backend: Backend,
    model: String,
    /// "api" の時だけ
    api: Option<Api>,
    /// GPU の名前（空なら、いちばん速い GPU）
    gpu: String,
    host: Ipv4Addr,
    port: NonZeroU16,
    /// ほかの PC からも開く（[web] lan）
    lan: bool,
}

#[derive(Debug, Clone, PartialEq)]
struct Api {
    base_url: String,
    api_key: String,
}

/// 対話で決めて、書く。
pub fn run(base: &Path) -> Result<Outcome> {
    let path = base.join(config::FILE);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => Some(text.trim_start_matches('\u{feff}').to_owned()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e).with_context(|| format!("{} を読めません", paths::show(&path))),
    };
    // 今の値。読めなければ（誤りがある・無い）既定の内容から始める
    let current = text.as_deref().and_then(|t| toml::from_str::<Config>(t).ok()).unwrap_or_else(default_config);
    let dotenv = read_dotenv(&base.join(config::DOTENV));

    let theme = ColorfulTheme::default();
    eprintln!();
    eprintln!("AI.dro の設定（Enter で今の値のまま進みます。Esc で、何も書き換えずにやめます）");
    let Some(answers) = ask(&theme, &current, &dotenv)? else { return Ok(Outcome::Cancelled) };

    eprintln!();
    eprintln!("{}", summary(&answers));
    let save = Confirm::with_theme(&theme).with_prompt("この内容で保存しますか").default(true).interact_opt()?;
    if save != Some(true) {
        return Ok(Outcome::Cancelled);
    }
    // 今の config.toml の書き方（コメント）を残す。TOML として読めなければ、既定の内容に書く
    let template = text.filter(|t| t.parse::<toml_edit::DocumentMut>().is_ok());
    let toml = apply(template.as_deref().unwrap_or(config::DEFAULT), &answers)?;
    write(base, config::FILE, &toml)?;
    let mut written = vec![config::FILE];
    if let Some(api) = &answers.api {
        write(base, config::DOTENV, &dotenv_text(api))?;
        written.push(config::DOTENV);
    }
    tracing::info!("設定を保存しました（{}。置き場 {}）", written.join("・"), base.display());
    Ok(Outcome::Saved)
}

fn default_config() -> Config {
    toml::from_str(config::DEFAULT).expect("既定の config.toml は正しい（config の試験で確かめている）")
}

/// .env の今の値（LLM_BASE_URL・LLM_API_KEY だけ。読めない時は空）。
fn read_dotenv(path: &Path) -> HashMap<String, String> {
    let Ok(items) = config::dotenv_items(path) else { return HashMap::new() };
    items.filter_map(Result::ok).filter(|(k, _)| k == BASE_URL || k == API_KEY).collect()
}

/// 順に聞く。None は Esc でやめた。
fn ask(theme: &ColorfulTheme, current: &Config, dotenv: &HashMap<String, String>) -> Result<Option<Answers>> {
    // AI の呼び方。CLI は、見つかったかを並べて見せる
    let items: Vec<String> = Backend::ALL.iter().map(|&b| describe_backend(b)).collect();
    let default = Backend::ALL.iter().position(|&b| b == current.llm.backend).unwrap_or(0);
    let Some(index) =
        Select::with_theme(theme).with_prompt("AI（LLM）の呼び方").items(&items).default(default).interact_opt()?
    else {
        return Ok(None);
    };
    let backend = Backend::ALL[index];

    // モデル。呼び方を変えたら、その呼び方の既定（"api" は既定の config.toml の物、CLI は空 = その CLI の既定）
    let model_default = if backend == current.llm.backend {
        current.llm.model.trim().to_owned()
    } else if backend == Backend::Api {
        default_config().llm.model
    } else {
        String::new()
    };
    let model = if backend == Backend::Api {
        type_model(theme, backend, &model_default)?
    } else {
        let Some(model) = choose_cli_model(theme, backend, &model_default)? else { return Ok(None) };
        model
    };

    let api = if backend == Backend::Api { Some(ask_api(theme, dotenv)?) } else { None };
    if let Some((name, None)) = llm::cli_program(backend) {
        eprintln!(
            "  {name} がこの PC に見つかりません。入れてから AI.dro を起動してください（起動の時に、入れ方を出します）"
        );
    }

    let gpu = ask_gpu(theme, &current.gpu.name)?;
    let Some(gpu) = gpu else { return Ok(None) };

    let host: String = Input::with_theme(theme)
        .with_prompt("Tello の IP アドレス（Tello の Wi-Fi に直接つなぐ時は 192.168.10.1）")
        .default(current.tello.host.to_string())
        .validate_with(|h: &String| {
            h.trim().parse::<Ipv4Addr>().map(drop).map_err(|_| "192.168.10.1 のような IPv4 のアドレスを入れてください")
        })
        .interact_text()?;
    let Some(lan) = Confirm::with_theme(theme)
        .with_prompt("ほかの PC（同じ Wi-Fi・LAN）からも使えるようにしますか（HTTPS・パスワード付き）")
        .default(current.web.lan)
        .interact_opt()?
    else {
        return Ok(None);
    };
    let port: String = Input::with_theme(theme)
        .with_prompt(if lan {
            "画面のポート（http://localhost:ポート。ほかの PC からは、次の番号の https）"
        } else {
            "画面のポート（http://localhost:ポート）"
        })
        .default(current.web.port.to_string())
        .validate_with(|p: &String| match p.trim().parse::<NonZeroU16>() {
            Ok(p) if lan && p.get() == u16::MAX => {
                Err("ほかの PC から開くには次の番号も使うので、1〜65534 の数を入れてください")
            }
            Ok(_) => Ok(()),
            Err(_) => Err("1〜65535 の数を入れてください"),
        })
        .interact_text()?;

    Ok(Some(Answers {
        backend,
        model: model.trim().to_owned(),
        api,
        gpu,
        host: host.trim().parse().context("Tello の IP アドレス")?,
        port: port.trim().parse().context("画面のポート")?,
        lan,
    }))
}

/// モデルの名前を入れてもらう。
fn type_model(theme: &ColorfulTheme, backend: Backend, default: &str) -> Result<String> {
    let prompt = if backend == Backend::Api {
        "モデルの名前（画像を入力できるモデル）"
    } else {
        "モデルの名前（空なら、その CLI の既定のモデル）"
    };
    Ok(Input::with_theme(theme)
        .with_prompt(prompt)
        .default(default.to_owned())
        .show_default(!default.is_empty())
        .allow_empty(backend != Backend::Api)
        .validate_with(move |m: &String| check_model(backend, m))
        .interact_text()?)
}

/// CLI のモデルを、CLI が言う一覧から選んでもらう（一覧を取れなければ、名前を入れてもらう）。None は Esc でやめた。
fn choose_cli_model(theme: &ColorfulTheme, backend: Backend, current: &str) -> Result<Option<String>> {
    let Some((name, Some(_))) = llm::cli_program(backend) else {
        // 見つからない CLI には聞けない（見つからない事は、この後に入れ方と一緒に言う）
        return type_model(theme, backend, current).map(Some);
    };
    eprintln!("  {name} に、使えるモデルの一覧を聞いています…");
    // 対話は ONNX Runtime や画面より前（Tokio を始める前）なので、ここだけの小さな Tokio で CLI を動かす
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let models = match runtime.block_on(llm::cli_models(backend)) {
        Some(Ok(models)) => models,
        Some(Err(e)) => {
            eprintln!("  モデルの一覧を取れません（{e}）。名前を入れてください");
            return type_model(theme, backend, current).map(Some);
        }
        None => return type_model(theme, backend, current).map(Some),
    };
    let (items, default) = model_items(&models, current);
    let Some(index) =
        Select::with_theme(theme).with_prompt("モデル").items(&items).default(default).max_length(15).interact_opt()?
    else {
        return Ok(None);
    };
    Ok(Some(match index {
        0 => String::new(),
        i if i <= models.len() => models[i - 1].id.clone(),
        _ => type_model(theme, backend, current)?,
    }))
}

/// モデルの選び肢（頭に「CLI の既定」、終わりに「ほかの名前を入れる」）と、今の設定の位置。
fn model_items(models: &[llm::Model], current: &str) -> (Vec<String>, usize) {
    let width = models.iter().map(|m| m.id.chars().count()).max().unwrap_or(0);
    let mut items = vec!["CLI の既定のモデル（CLI が選ぶ）".to_owned()];
    items.extend(models.iter().map(|m| format!("{:<width$}  {}", m.id, m.label)));
    items.push("ほかの名前を入れる".to_owned());
    let default = if current.is_empty() {
        0
    } else {
        models.iter().position(|m| m.id == current).map_or(items.len() - 1, |i| i + 1)
    };
    (items, default)
}

/// その呼び方で使えるモデルの名前か（config.toml を読む時と同じ決まり）。
fn check_model(backend: Backend, model: &str) -> Result<(), String> {
    let model = model.trim();
    if model.is_empty() && backend == Backend::Api {
        return Err("\"api\" では、モデルの名前が要ります".to_owned());
    }
    match config::foreign_model(backend, model) {
        Some((cli, owner)) => Err(format!(
            "\"{model}\" は {owner} のモデルなので、{cli} では使えません。{cli} のモデルの名前にするか、空にしてください"
        )),
        None => Ok(()),
    }
}

/// 呼び方の選び肢の文。
fn describe_backend(backend: Backend) -> String {
    match llm::cli_program(backend) {
        None => format!("{:<12} OpenAI 互換の API（接続先と API キーを .env に書きます）", backend.key()),
        Some((name, program)) => {
            let found = if program.is_some() { "この PC にあります" } else { "見つかりません" };
            format!("{:<12} {name}（使う人のログインで動きます。{found}）", backend.key())
        }
    }
}

/// "api" の接続先と API キー。キーは画面に出さない（今のキーがあれば、空で今のまま）。
fn ask_api(theme: &ColorfulTheme, dotenv: &HashMap<String, String>) -> Result<Api> {
    let now =
        |name: &str| std::env::var(name).ok().or_else(|| dotenv.get(name).cloned()).filter(|v| !v.trim().is_empty());
    let base_url: String = Input::with_theme(theme)
        .with_prompt("API の接続先（LLM_BASE_URL）")
        .default(now(BASE_URL).unwrap_or_else(|| DEFAULT_BASE_URL.to_owned()))
        .validate_with(|u: &String| {
            let u = u.trim();
            if !(u.starts_with("https://") || u.starts_with("http://")) {
                return Err("https:// で始まるアドレスを入れてください");
            }
            if !safe_value(u) {
                return Err("空白・引用符・# は使えません");
            }
            Ok(())
        })
        .interact_text()?;
    let old_key = now(API_KEY);
    let prompt = if old_key.is_some() {
        "API キー（LLM_API_KEY。打った字は出ません。空なら今のキーのまま）"
    } else {
        "API キー（LLM_API_KEY。打った字は出ません）"
    };
    let key = Password::with_theme(theme)
        .with_prompt(prompt)
        .allow_empty_password(old_key.is_some())
        .validate_with(|k: &String| {
            if k.is_empty() || safe_value(k) { Ok(()) } else { Err("空白・引用符・# は使えません") }
        })
        .interact()?;
    let api_key = if key.is_empty() { old_key.unwrap_or_default() } else { key };
    Ok(Api { base_url: base_url.trim().to_owned(), api_key: api_key.trim().to_owned() })
}

/// .env にそのまま書ける値か（空白・引用符・# を含まない）。
fn safe_value(value: &str) -> bool {
    !value.chars().any(|c| c.is_whitespace() || matches!(c, '\'' | '"' | '#' | '\\'))
}

/// GPU。2 つ以上ある時だけ聞く（1 つなら今のまま）。None は Esc でやめた。
fn ask_gpu(theme: &ColorfulTheme, current: &str) -> Result<Option<String>> {
    let gpus = system::gpus();
    if gpus.len() < 2 {
        return Ok(Some(current.trim().to_owned()));
    }
    let mut items = vec![format!("自動（いちばん速い GPU。今は {}）", gpus[0].name)];
    items.extend(gpus.iter().map(|g| format!("{}（{}）", g.name, g.detail)));
    let default = gpus.iter().position(|g| g.name.trim().eq_ignore_ascii_case(current.trim())).map_or(0, |i| i + 1);
    let Some(index) =
        Select::with_theme(theme).with_prompt("推論に使う GPU").items(&items).default(default).interact_opt()?
    else {
        return Ok(None);
    };
    Ok(Some(if index == 0 { String::new() } else { gpus[index - 1].name.clone() }))
}

/// 保存する前に見せる内容（API キーは出さない）。
fn summary(a: &Answers) -> String {
    let model = if a.model.is_empty() { "（その CLI の既定）" } else { &a.model };
    let mut lines = vec![format!("  AI の呼び方: {}・モデル: {model}", a.backend.key())];
    if let Some(api) = &a.api {
        lines.push(format!("  API の接続先: {}・API キー: {} 字", api.base_url, api.api_key.chars().count()));
    }
    let gpu = if a.gpu.is_empty() { "自動（いちばん速い GPU）" } else { &a.gpu };
    lines.push(format!("  GPU: {gpu}"));
    lines.push(format!("  Tello: {}・画面: http://localhost:{}", a.host, a.port));
    lines.push(if a.lan {
        format!(
            "  ほかの PC から: https://（この PC の IP）:{}（パスワードは AI.dro のターミナルに出ます）",
            u32::from(a.port.get()) + 1
        )
    } else {
        "  ほかの PC から: 開けない（この PC だけ）".to_owned()
    });
    lines.join("\n")
}

/// config.toml の値を書き換える（コメントと並びは残す）。
fn apply(template: &str, a: &Answers) -> Result<String> {
    let mut doc: toml_edit::DocumentMut = template.parse().context("config.toml を TOML として読めません")?;
    set(&mut doc, "llm", "backend", toml_edit::value(a.backend.key()));
    set(&mut doc, "llm", "model", toml_edit::value(a.model.as_str()));
    set(&mut doc, "tello", "host", toml_edit::value(a.host.to_string()));
    set(&mut doc, "web", "port", toml_edit::value(i64::from(a.port.get())));
    set(&mut doc, "web", "lan", toml_edit::value(a.lan));
    set(&mut doc, "gpu", "name", toml_edit::value(a.gpu.as_str()));
    Ok(doc.to_string())
}

/// 表の値を 1 つ書き換える。値の後ろのコメントは残す。表や値が無ければ足す（前の版の config.toml には [gpu] が無い）。
fn set(doc: &mut toml_edit::DocumentMut, table: &str, key: &str, mut value: toml_edit::Item) {
    let table = doc.entry(table).or_insert_with(toml_edit::table);
    if let Some(old) = table.get(key).and_then(toml_edit::Item::as_value)
        && let Some(new) = value.as_value_mut()
    {
        *new.decor_mut() = old.decor().clone();
    }
    table[key] = value;
}

/// .env の中身（LLM_BASE_URL と LLM_API_KEY だけ）。値は safe_value で確かめた物。
fn dotenv_text(api: &Api) -> String {
    format!(
        "# AI.dro の LLM の接続先と API キー（aidro --setup が書きました。config.toml の [llm] backend が \"api\" の時に使います）。\n\
         # ここに書くのはこの 2 つだけです（ほかの設定は config.toml）。\n\
         {BASE_URL}='{}'\n{API_KEY}='{}'\n",
        api.base_url, api.api_key
    )
}

/// 置き場に書く。途中で止まっても前の中身が壊れないよう、隣に書いてから置き換える。
/// Unix では、.env（API キー）は本人だけが読める 600、ほかは umask のとおり（ふつう 644）。
fn write(base: &Path, name: &str, text: &str) -> Result<()> {
    use std::io::Write;
    let path = base.join(name);
    // Windows は、置き場のフォルダーの権限を継ぐ（変えない）
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if name == config::DOTENV { 0o600 } else { 0o666 };
        builder.permissions(std::fs::Permissions::from_mode(mode));
    }
    let mut file = builder.tempfile_in(base).with_context(|| format!("{name} を書けません"))?;
    file.write_all(text.as_bytes()).with_context(|| format!("{name} を書けません"))?;
    file.persist(&path).with_context(|| format!("{} を書けません", paths::show(&path)))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answers() -> Answers {
        Answers {
            backend: Backend::Claude,
            model: "haiku".to_owned(),
            api: None,
            gpu: "AMD Radeon RX 9070 XT".to_owned(),
            host: Ipv4Addr::new(192, 168, 0, 20),
            port: NonZeroU16::new(5050).unwrap(),
            lan: true,
        }
    }

    #[test]
    fn rewrites_values_and_keeps_the_comments() {
        let text = apply(config::DEFAULT, &answers()).unwrap();
        let config: Config = toml::from_str(&text).unwrap();
        assert_eq!(config.llm.backend, Backend::Claude);
        assert_eq!(config.llm.model, "haiku");
        assert_eq!(config.gpu.name, "AMD Radeon RX 9070 XT");
        assert_eq!(config.tello.host, Ipv4Addr::new(192, 168, 0, 20));
        assert_eq!(config.web.port.get(), 5050);
        // 値を変えた所の前のコメントも、そのまま残る
        for line in config::DEFAULT.lines().filter(|l| l.starts_with('#')) {
            assert!(text.contains(line), "{line}");
        }
        assert!(text.lines().any(|l| l == "backend = \"claude\""), "{text}");
        // 同じ答えなら、2 回目は何も変わらない
        assert_eq!(apply(&text, &answers()).unwrap(), text);
        // メモ帳で保存した（改行が CRLF の）config.toml にも書ける
        let crlf = apply(&config::DEFAULT.replace("\r\n", "\n").replace('\n', "\r\n"), &answers()).unwrap();
        assert_eq!(toml::from_str::<Config>(&crlf).unwrap().llm.model, "haiku");
    }

    #[test]
    fn adds_new_values_to_an_old_config() {
        // 前の版（[gpu] と [web] lan が無い）。Windows の checkout では改行が CRLF なので、行の途中で切らない
        let old = config::DEFAULT.split("[gpu]").next().unwrap();
        let old: Vec<&str> = old.lines().filter(|l| !l.starts_with("lan =")).collect();
        let text = apply(&old.join("\n"), &answers()).unwrap();
        let config: Config = toml::from_str(&text).unwrap();
        assert_eq!(config.gpu.name, "AMD Radeon RX 9070 XT");
        // 前の版（[web] に lan が無い）にも足す
        assert!(config.web.lan);
    }

    #[test]
    fn writes_a_dotenv_that_config_reads_back() {
        let tmp = tempfile::tempdir().unwrap();
        let api = Api { base_url: "https://api.example.com/v1".to_owned(), api_key: "sk-test_123-a$bc".to_owned() };
        let mut a = answers();
        a.backend = Backend::Api;
        a.model = "gpt-6-luna".to_owned();
        write(tmp.path(), config::FILE, &apply(config::DEFAULT, &a).unwrap()).unwrap();
        write(tmp.path(), config::DOTENV, &dotenv_text(&api)).unwrap();
        let values = read_dotenv(&tmp.path().join(config::DOTENV));
        assert_eq!(values.get(BASE_URL).map(String::as_str), Some("https://api.example.com/v1"));
        assert_eq!(values.get(API_KEY).map(String::as_str), Some("sk-test_123-a$bc"), "$ を広げない");
        let text = std::fs::read_to_string(tmp.path().join(config::DOTENV)).unwrap();
        assert!(text.lines().filter(|l| !l.starts_with('#') && !l.is_empty()).all(|l| l.starts_with("LLM_")));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(tmp.path().join(config::DOTENV)).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "ほかのユーザーが読めない");
            let mode = std::fs::metadata(tmp.path().join(config::FILE)).unwrap().permissions().mode();
            assert_eq!(mode & 0o600, 0o600, "config.toml は本人が読み書きできる");
        }
    }

    #[test]
    fn model_choices_start_at_the_current_setting() {
        let models = [
            llm::Model { id: "gemini-4-hydrogen-low".into(), label: "Gemini 4 Hydrogen (Low)".into() },
            llm::Model { id: "claude-opus-5-5-low".into(), label: "Claude Opus 5.5 (Low)".into() },
        ];
        let (items, default) = model_items(&models, "");
        assert_eq!(items.len(), 4);
        assert_eq!(default, 0, "空なら CLI の既定");
        assert!(items[1].starts_with("gemini-4-hydrogen-low  Gemini"), "{}", items[1]);
        assert_eq!(model_items(&models, "claude-opus-5-5-low").1, 2);
        assert_eq!(model_items(&models, "my-model").1, 3, "一覧に無い名前は「ほかの名前を入れる」");
    }

    #[test]
    fn checks_values_like_the_config_file() {
        assert!(check_model(Backend::Api, " ").is_err());
        assert!(check_model(Backend::Claude, "").is_ok());
        assert!(check_model(Backend::Claude, "gpt-6-luna").unwrap_err().contains("OpenAI"));
        assert!(check_model(Backend::Codex, "gpt-6-luna").is_ok());
        assert!(safe_value("sk-proj-AbC_123"));
        for bad in ["a b", "a#b", "a'b", "a\"b", "a\\b"] {
            assert!(!safe_value(bad), "{bad}");
        }
        let text = summary(&Answers {
            api: Some(Api { base_url: "https://x/v1".to_owned(), api_key: "secret-key".to_owned() }),
            ..answers()
        });
        assert!(!text.contains("secret-key"), "{text}");
    }
}
