//! Claude Code（`claude -p`）。使う人の Claude のログイン（サブスクリプション）で動く。
//!
//! ```text
//! claude -p --output-format json --json-schema <スキーマ> [--model <m>] --system-prompt-file <dir>/system.txt
//!        --no-session-persistence --max-turns 3 --permission-mode dontAsk --tools "" --safe-mode --strict-mcp-config
//! ```
//!
//! - 文は stdin。画像がある時は --input-format stream-json で 1 行（文と画像の部品）を書いて閉じる。
//!   stream-json の入力は stream-json の出力でしか使えない（--verbose も要る）。最後の type: result の行を読む。
//! - --tools "" で道具を全部外す。構造化出力（structured_output）はそれでも返る（2026-12-05 に確かめた）。
//! - --safe-mode で CLAUDE.md・フック・MCP・プラグインを読まない（ログインはそのまま使える）。
//! - 返事は structured_output（無ければ result の文）。失敗は is_error と result の文。

use std::path::Path;

use base64::Engine;
use serde_json::{Value, json};

use super::process::{Invocation, Output};
use super::{Tool, conversation, error_line, looks_logged_out, unreadable};
use crate::llm::{Error, Request, extract_json};

/// 構造化出力は道具の呼び出しで返るので 2 往復かかる。余裕を 1 つ
const MAX_TURNS: &str = "3";
const TOOL: Tool = Tool::Claude;

pub fn invocation(request: &Request<'_>, dir: &Path, model: Option<&str>) -> std::io::Result<Invocation> {
    let system = dir.join("system.txt");
    std::fs::write(&system, request.system)?;
    let mut inv = Invocation::default();
    inv.arg("-p");
    let text = conversation(request);
    match request.image {
        None => {
            inv.args(["--output-format", "json"]);
            inv.stdin = Some(text.into_bytes());
        }
        Some(image) => {
            inv.args(["--input-format", "stream-json", "--output-format", "stream-json", "--verbose"]);
            let data = base64::engine::general_purpose::STANDARD.encode(image.jpeg);
            let line = json!({
                "type": "user",
                "message": {"role": "user", "content": [
                    {"type": "text", "text": text},
                    {"type": "image", "source": {"type": "base64", "media_type": "image/jpeg", "data": data}},
                ]},
                "parent_tool_use_id": null,
            });
            inv.stdin = Some(format!("{line}\n").into_bytes());
        }
    }
    inv.arg("--json-schema").arg(request.schema().to_string());
    if let Some(model) = model {
        inv.arg("--model").arg(model);
    }
    inv.arg("--system-prompt-file").arg(system.as_os_str());
    inv.args(["--no-session-persistence", "--max-turns", MAX_TURNS, "--permission-mode", "dontAsk"]);
    inv.args(["--tools", "", "--safe-mode", "--strict-mcp-config"]);
    // Claude Code の中から AI.dro を起こした時（開発）でも、入れ子と見なされないように
    inv.env_remove.push("CLAUDECODE");
    Ok(inv)
}

/// 返事を読む。--output-format json は 1 つのオブジェクト、stream-json は最後の type: result の行。
pub fn read(output: &Output) -> Result<Value, Error> {
    let Some(result) = result_of(&output.stdout) else {
        return Err(unreadable(TOOL, output));
    };
    if result.get("is_error").and_then(Value::as_bool) == Some(true) {
        let text = result
            .get("result")
            .and_then(Value::as_str)
            .filter(|t| !t.trim().is_empty())
            .or_else(|| result.get("subtype").and_then(Value::as_str))
            .unwrap_or("（理由が出ませんでした）");
        if looks_logged_out(text) {
            return Err(TOOL.not_logged_in());
        }
        return Err(TOOL.failed(text.lines().next().unwrap_or(text)));
    }
    if let Some(structured) = result.get("structured_output").filter(|v| !v.is_null()) {
        return Ok(structured.clone());
    }
    match result.get("result").and_then(Value::as_str) {
        Some(text) if !text.trim().is_empty() => extract_json(text),
        _ if output.code != Some(0) => Err(TOOL.failed(&error_line(&output.stderr, &output.stdout))),
        _ => Err(Error::reply(format!("{} から空の応答が返りました", TOOL.name()))),
    }
}

fn result_of(stdout: &[u8]) -> Option<Value> {
    let is_result = |v: &Value| v.get("type").and_then(Value::as_str) == Some("result");
    if let Ok(v) = serde_json::from_slice::<Value>(stdout)
        && is_result(&v)
    {
        return Some(v);
    }
    String::from_utf8_lossy(stdout)
        .lines()
        .rev()
        .filter_map(|line| serde_json::from_str::<Value>(line.trim()).ok())
        .find(is_result)
}
