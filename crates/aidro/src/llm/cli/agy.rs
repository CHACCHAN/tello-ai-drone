//! Google Antigravity CLI（`agy -p`）。使う人の Google のログインで動く。v1.5.24 で確かめた。
//!
//! ```text
//! agy -p <文> --output-format json --json-schema schema.json [--model <m>] --effort low --sandbox
//!     --disable-slash-commands --print-timeout <秒>s
//! ```
//!
//! - system の文を渡す旗が無いので、文の頭に付ける。stdin は空（null）。
//! - 画像の旗が無い。作業フォルダーに frame.jpg を置き、開いて見るよう文で頼む（道具で読む 1 往復が増える。
//!   2026-12-05 に、置いた画像の箱の枠を正しく返すのを確かめた）。
//! - ログインしていないと、ターミナルで OAuth の番号を待って止まる。-p が返らない事もあった。
//!   --print-timeout に頼らず、こちらの時間切れで子ごと止める（process.rs）。
//! - 返事は structured_output（無ければ response の文）。status が ERROR なら error。
//!   終わりの番号: 1 は入力の誤り、3 はモデル・API の誤り（stderr に AGY_ERROR: {…} の行）。

use std::path::Path;
use std::time::Duration;

use serde_json::Value;

use super::process::{Invocation, Output};
use super::{Tool, error_line, fit, looks_logged_out, shorten, unreadable};
use crate::llm::{Error, Request, extract_json};

/// 推論の深さ。機体を待たせないため、いちばん浅く
const EFFORT: &str = "low";
/// agy に任せる時間切れを、こちらの時間切れより短くする（先に agy が止まり、訳を JSON で返す）
const PRINT_TIMEOUT_MARGIN: Duration = Duration::from_secs(10);
const TOOL: Tool = Tool::Antigravity;
/// 画像を置いた時に、文の終わりに足す頼み
const IMAGE_NOTE: &str = "\n\n（カメラ画像は、作業フォルダーの ./frame.jpg に置いた。必ず開いて見てから答える）";

pub fn invocation(
    request: &Request<'_>,
    dir: &Path,
    model: Option<&str>,
    timeout: Duration,
) -> std::io::Result<Invocation> {
    std::fs::write(dir.join("schema.json"), request.schema().to_string())?;
    let note = if let Some(image) = request.image {
        std::fs::write(dir.join("frame.jpg"), image.jpeg)?;
        IMAGE_NOTE
    } else {
        ""
    };
    let head = format!("{}\n\n", request.system);
    let extra = head.encode_utf16().count() + note.encode_utf16().count();
    let prompt = format!("{head}{}{note}", fit(request, extra));
    let print_timeout = timeout.saturating_sub(PRINT_TIMEOUT_MARGIN).as_secs().max(1);
    let mut inv = Invocation::default();
    inv.arg("-p").arg(prompt);
    inv.args(["--output-format", "json", "--json-schema", "schema.json"]);
    if let Some(model) = model {
        inv.arg("--model").arg(model);
    }
    inv.args(["--effort", EFFORT, "--sandbox", "--disable-slash-commands"]);
    inv.arg("--print-timeout").arg(format!("{print_timeout}s"));
    Ok(inv)
}

pub fn read(output: &Output) -> Result<Value, Error> {
    let Ok(reply) = serde_json::from_slice::<Value>(&output.stdout) else {
        return Err(match output.code {
            Some(1) => Error::failed(format!(
                "{} に渡した入力が不正です: {}",
                TOOL.name(),
                shorten(&error_line(&output.stderr, &output.stdout))
            )),
            Some(3) => agy_error(&output.stderr).map_or_else(|| unreadable(TOOL, output), |e| TOOL.failed(&e)),
            _ => unreadable(TOOL, output),
        });
    };
    match reply.get("status").and_then(Value::as_str) {
        Some("SUCCESS") => {
            if let Some(structured) = reply.get("structured_output").filter(|v| !v.is_null()) {
                return Ok(structured.clone());
            }
            match reply.get("response").and_then(Value::as_str) {
                Some(text) if !text.trim().is_empty() => extract_json(text),
                _ => Err(Error::reply(format!("{} から空の応答が返りました", TOOL.name()))),
            }
        }
        _ => {
            let error = reply.get("error").and_then(Value::as_str).unwrap_or("（理由が出ませんでした）");
            if looks_logged_out(error) {
                Err(TOOL.not_logged_in())
            } else if error.to_lowercase().contains("timed out") || error.to_lowercase().contains("timeout") {
                Err(Error::timeout(format!("{} の応答が時間内に返りませんでした: {}", TOOL.name(), shorten(error))))
            } else {
                Err(TOOL.failed(error))
            }
        }
    }
}

/// stderr の AGY_ERROR: {…} の行から、訳の文を取り出す。
fn agy_error(stderr: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(stderr);
    let json = text.lines().find_map(|l| l.trim().strip_prefix("AGY_ERROR:"))?.trim();
    let value: Value = serde_json::from_str(json).ok()?;
    let message = ["message", "error", "detail"]
        .iter()
        .find_map(|k| value.get(k).and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_else(|| json.to_owned());
    Some(message)
}

/// `agy models` の出力（1 行に「名前<TAB>見せる名前」。頭に「Fetching available models...」）。v1.5.24 で確かめた形。
pub fn models(stdout: &[u8]) -> Vec<super::Model> {
    crate::system::decode(stdout)
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .map(|(id, label)| super::Model { id: id.trim().to_owned(), label: label.trim().to_owned() })
        .filter(|m| !m.id.is_empty())
        .collect()
}
