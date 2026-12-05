//! OpenAI Codex CLI（`codex exec`）。使う人の ChatGPT のログインで動く。v0.174 で確かめた。
//!
//! ```text
//! codex exec --ephemeral --skip-git-repo-check --ignore-user-config -C <dir>/work -s read-only
//!   -c approval_policy=never -c web_search=disabled -c features.shell_tool=false -c features.view_image=false
//!   -c features.multi_agent=false -c features.apps=false -c project_doc_max_bytes=0
//!   -c model_instructions_file='<dir>/system.txt' [-i frame.jpg] --color never [-m <m>]
//!   -c model_reasoning_effort=low --output-schema schema.json -o last.json -
//! ```
//!
//! - 文は stdin（最後の `-`）。書いて閉じる。
//! - system の文は model_instructions_file で、Codex の決まりの指示（コードを書く役の長い文）と入れ替える
//!   （約 5 千トークン減る。ChatGPT のログインでも使えるのを確かめた）。
//! - 画像は -i。-i は後ろの値を欲しがる（v0.174 の不具合）ので、必ず後ろに別の旗を置く。
//!   パスに「,」があると割れるので、作業フォルダーからの相対の名前で渡す。
//! - スキーマは strict で送られる（schema.rs）。
//! - 返事は -o のファイル（stdout と同じ、最後のメッセージだけ）。失敗は 1 で終わり、stderr に ERROR の行。
//! - --yolo や、確かめを飛ばす旗は使わない。

use std::path::Path;

use serde_json::Value;

use super::process::{Invocation, Output};
use super::{Tool, conversation, unreadable};
use crate::llm::{Error, Request, extract_json};

/// 推論の深さ。いちばん浅い物（Codex のモデルは none が無い）。機体を待たせないため
const REASONING_EFFORT: &str = "low";
const TOOL: Tool = Tool::Codex;
const LAST: &str = "last.json";

pub fn invocation(request: &Request<'_>, dir: &Path, model: Option<&str>) -> std::io::Result<Invocation> {
    let system = dir.join("system.txt");
    std::fs::write(&system, request.system)?;
    std::fs::write(dir.join("schema.json"), request.schema().to_string())?;
    let work = dir.join("work");
    std::fs::create_dir(&work)?;
    let mut inv = Invocation::default();
    inv.args(["exec", "--ephemeral", "--skip-git-repo-check", "--ignore-user-config", "-C"]);
    inv.arg(work.as_os_str());
    inv.args(["-s", "read-only"]);
    for config in [
        "approval_policy=never",
        "web_search=disabled",
        "features.shell_tool=false",
        "features.view_image=false",
        "features.multi_agent=false",
        "features.apps=false",
        "project_doc_max_bytes=0",
    ] {
        inv.arg("-c").arg(config);
    }
    inv.arg("-c").arg(format!("model_instructions_file={}", toml_string(&system.to_string_lossy())));
    if let Some(image) = request.image {
        std::fs::write(dir.join("frame.jpg"), image.jpeg)?;
        // 後ろに必ず別の旗が来る（次の --color）
        inv.args(["-i", "frame.jpg"]);
    }
    inv.args(["--color", "never"]);
    if let Some(model) = model {
        inv.arg("-m").arg(model);
    }
    inv.arg("-c").arg(format!("model_reasoning_effort={REASONING_EFFORT}"));
    inv.args(["--output-schema", "schema.json", "-o", LAST, "-"]);
    inv.stdin = Some(conversation(request).into_bytes());
    Ok(inv)
}

/// 返事を読む。0 で終われば -o のファイル（無ければ stdout）。
pub fn read(output: &Output, dir: &Path) -> Result<Value, Error> {
    if output.code != Some(0) {
        return Err(unreadable(TOOL, output));
    }
    let last = std::fs::read_to_string(dir.join(LAST)).unwrap_or_default();
    let text = if last.trim().is_empty() { String::from_utf8_lossy(&output.stdout).into_owned() } else { last };
    if text.trim().is_empty() {
        return Err(Error::reply(format!("{} から空の応答が返りました", TOOL.name())));
    }
    extract_json(&text)
}

/// TOML の文字列（-c の値は TOML として読まれる）。' を含まなければリテラル（\ をそのまま書ける）。
fn toml_string(text: &str) -> String {
    if !text.contains('\'') && !text.contains('\n') {
        return format!("'{text}'");
    }
    let escaped = text.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n");
    format!("\"{escaped}\"")
}

/// `codex debug models` の JSON（`{"models":[{"slug", "display_name", "visibility", "input_modalities"}]}`）から、
/// 一覧に出す（visibility が "list"）・画像を入力できるモデル。v0.174 で確かめた形。
pub fn models(stdout: &[u8]) -> Vec<super::Model> {
    let Ok(json) = serde_json::from_slice::<Value>(stdout) else { return Vec::new() };
    let listed = |m: &&Value| m["visibility"].as_str().is_none_or(|v| v == "list");
    let sees_images = |m: &&Value| {
        m["input_modalities"].as_array().is_none_or(|kinds| kinds.iter().any(|k| k.as_str() == Some("image")))
    };
    json["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(listed)
        .filter(sees_images)
        .filter_map(|m| {
            let id = m["slug"].as_str()?.to_owned();
            let label = m["display_name"].as_str().unwrap_or(&id).to_owned();
            Some(super::Model { id, label })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toml_strings() {
        assert_eq!(
            toml_string(r"C:\Users\me\AppData\Local\Temp\aidro-llm-1\system.txt"),
            r"'C:\Users\me\AppData\Local\Temp\aidro-llm-1\system.txt'"
        );
        assert_eq!(toml_string(r"C:\Users\O'Neil\system.txt"), r#""C:\\Users\\O'Neil\\system.txt""#);
        let parsed: toml::Table = toml::from_str(&format!("v = {}", toml_string("a'b\\c\"d"))).unwrap();
        assert_eq!(parsed["v"].as_str(), Some("a'b\\c\"d"));
    }
}
