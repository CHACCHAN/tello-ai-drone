//! OpenAI 互換の chat.completions（[llm] backend = "api"）。接続先と API キーは .env（LLM_BASE_URL・LLM_API_KEY）。
//!
//! 引数・やり直し・失敗の文は Python 版と同じ（docs/behavior.md の「返事の形とツール」、`c9191e6:docs/llm.md` の「失敗の文」）。

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use base64::Engine;
use serde_json::{Value, json};

use super::{Error, Request, extract_json};
use crate::config;

/// 1 回の問い合わせを待つ上限。やり直しを含めると、最悪でこの約 2 倍待つ
const TIMEOUT: Duration = Duration::from_secs(45);
/// タイムアウト・接続の失敗・混んでいる（408・409・429・5xx）時に、やり直す回数
const MAX_RETRIES: u32 = 1;
/// やり直す前の待ち（OpenAI の SDK の始めの待ちと同じ）
const RETRY_WAIT: Duration = Duration::from_millis(500);
/// 返事のばらつき（0 なら毎回ほぼ同じ）
const TEMPERATURE: f64 = 0.3;
/// 出力のトークンの上限
const MAX_TOKENS: u32 = 1500;
/// 推論の深さを渡す時の上限。推論のトークンも含む（high で 800 を超えるのを確かめた）
const MAX_TOKENS_REASONING: u32 = 6000;
/// 推論の深さ。空でないので API に渡り、上限は MAX_TOKENS_REASONING になる（Python 版の既定と同じ）
const REASONING_EFFORT: &str = "none";
/// 失敗の文に出す、API の返した文の長さの上限（字）
const MESSAGE_MAX_CHARS: usize = 300;

pub(super) struct Api {
    client: reqwest::Client,
    base_url: Option<String>,
    api_key: Option<String>,
    model: String,
    /// JSON モード（response_format）を使うか。API が断ったら、プロセスが終わるまで使わない
    json_mode: AtomicBool,
    timeout: Duration,
}

/// 1 回の送信の失敗。
enum Fail {
    Timeout,
    Connect,
    Status(u16, String),
    Other(String),
}

impl Fail {
    fn retryable(&self) -> bool {
        match self {
            Self::Timeout | Self::Connect => true,
            Self::Status(code, _) => matches!(code, 408 | 409 | 429) || *code >= 500,
            Self::Other(_) => false,
        }
    }

    fn into_error(self) -> Error {
        match self {
            Self::Timeout => Error::timeout("LLM の応答がタイムアウトしました"),
            Self::Connect => Error::failed("LLM API に接続できません（インターネット側の接続を確認してください）"),
            Self::Status(code, message) => Error::failed(format!("LLM API エラー (HTTP {code}): {message}")),
            Self::Other(message) => Error::failed(format!("LLM API エラー: {message}")),
        }
    }
}

impl Api {
    pub fn new(config: &config::Llm) -> Self {
        Self {
            client: reqwest::Client::new(),
            base_url: config.base_url.clone(),
            api_key: config.api_key.clone(),
            model: config.model.clone(),
            json_mode: AtomicBool::new(true),
            timeout: TIMEOUT,
        }
    }

    #[cfg(test)]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    pub async fn complete(&self, request: &Request<'_>) -> Result<Value, Error> {
        let (Some(base_url), Some(api_key)) = (&self.base_url, &self.api_key) else {
            return Err(Error::unavailable("LLM が設定されていません（.env を確認してください）"));
        };
        let url = format!("{}/chat/completions", base_url.trim_end_matches('/'));
        let messages = messages(request);
        let mut retries = 0;
        loop {
            let json_mode = self.json_mode.load(Ordering::Relaxed);
            let body = self.body(&messages, json_mode);
            match self.post(&url, api_key, &body).await {
                Ok(bytes) => return read(&bytes),
                Err(Fail::Status(400, message)) if json_mode && message.contains("response_format") => {
                    // JSON モードを受け付けない API: 外してすぐやり直す（やり直しの回数に数えない）
                    tracing::warn!(
                        "{} は JSON モード（response_format）を受け付けないので、外して聞き直します（以後は使いません）",
                        self.model
                    );
                    self.json_mode.store(false, Ordering::Relaxed);
                }
                Err(fail) if fail.retryable() && retries < MAX_RETRIES => {
                    retries += 1;
                    tokio::time::sleep(RETRY_WAIT).await;
                }
                Err(fail) => return Err(fail.into_error()),
            }
        }
    }

    fn body(&self, messages: &Value, json_mode: bool) -> Value {
        let mut body = json!({
            "model": self.model,
            "messages": messages,
            "temperature": TEMPERATURE,
            "max_tokens": MAX_TOKENS,
        });
        if !REASONING_EFFORT.is_empty() {
            body["reasoning_effort"] = json!(REASONING_EFFORT);
            // 推論のトークンも上限に含まれるので、推論の深さを渡す時は別の上限にする
            body["max_tokens"] = json!(MAX_TOKENS_REASONING);
        }
        if json_mode {
            body["response_format"] = json!({"type": "json_object"});
        }
        body
    }

    async fn post(&self, url: &str, api_key: &str, body: &Value) -> Result<Vec<u8>, Fail> {
        let response = self
            .client
            .post(url)
            .bearer_auth(api_key)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body.to_string())
            .timeout(self.timeout)
            .send()
            .await
            .map_err(fail_of)?;
        let status = response.status();
        let bytes = response.bytes().await.map_err(fail_of)?;
        if !status.is_success() {
            let reason = status.canonical_reason().unwrap_or("");
            return Err(Fail::Status(status.as_u16(), api_message(&bytes, reason)));
        }
        Ok(bytes.to_vec())
    }
}

fn fail_of(e: reqwest::Error) -> Fail {
    if e.is_timeout() {
        Fail::Timeout
    } else if e.is_connect() {
        Fail::Connect
    } else {
        Fail::Other(e.to_string())
    }
}

/// 送る messages。system・記憶（user と assistant の往復）・最後の user（文と、あれば画像の data URL）。
fn messages(request: &Request<'_>) -> Value {
    let mut messages = vec![json!({"role": "system", "content": request.system})];
    for turn in request.history {
        messages.push(json!({"role": "user", "content": turn.user}));
        messages.push(json!({"role": "assistant", "content": turn.assistant}));
    }
    let mut content = vec![json!({"type": "text", "text": request.user})];
    if let Some(image) = request.image {
        let b64 = base64::engine::general_purpose::STANDARD.encode(image.jpeg);
        content.push(json!({"type": "image_url", "image_url": {"url": format!("data:image/jpeg;base64,{b64}")}}));
    }
    messages.push(json!({"role": "user", "content": content}));
    Value::from(messages)
}

/// API の失敗の文（{"error": {"message": …}} の形。読めなければ本文の始め）。
fn api_message(bytes: &[u8], reason: &str) -> String {
    let parsed: Option<Value> = serde_json::from_slice(bytes).ok();
    let message = parsed.as_ref().and_then(|v| {
        v.pointer("/error/message").or_else(|| v.get("message")).or_else(|| v.get("error")).and_then(Value::as_str)
    });
    let text = match message {
        Some(m) => m.trim().to_owned(),
        None => String::from_utf8_lossy(bytes).trim().to_owned(),
    };
    let text = if text.is_empty() { reason.to_owned() } else { text };
    text.chars().take(MESSAGE_MAX_CHARS).collect()
}

/// 返事の本文から JSON を取り出す。
fn read(bytes: &[u8]) -> Result<Value, Error> {
    let response: Value = serde_json::from_slice(bytes)
        .map_err(|_| Error::failed("LLM API の応答を読めませんでした（JSON ではありません）"))?;
    let Some(choice) = response.get("choices").and_then(Value::as_array).and_then(|c| c.first()) else {
        return Err(Error::reply("LLM から応答がありませんでした"));
    };
    // 文字列のほか、部品の配列（[{"type": "text", "text": …}]）で返す API もある
    let text = match choice.pointer("/message/content") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(parts)) => parts.iter().filter_map(|p| p.get("text").and_then(Value::as_str)).collect(),
        _ => String::new(),
    };
    if text.trim().is_empty() {
        let length = choice.get("finish_reason").and_then(Value::as_str) == Some("length");
        return Err(Error::reply(format!(
            "LLM から空の応答が返りました{}",
            if length { "（出力トークン上限）" } else { "" }
        )));
    }
    extract_json(&text)
}
