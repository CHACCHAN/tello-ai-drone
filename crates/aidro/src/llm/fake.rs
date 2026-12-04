//! 試験用の偽の OpenAI 互換サーバー（axum）。返す物を順に並べておき、受けた物を後から見る。
//! llm の試験と、指示の流れ（pilot）の試験で使う。

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Json;
use axum::extract::State as AxState;
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::post;
use serde_json::{Value, json};

use super::{Agent, Choice};
use crate::config;

/// 偽のサーバーが受けた物（Authorization の値・本文）
pub(crate) type Seen = (Option<String>, Value);

/// 偽のサーバーの返し方。
pub(crate) enum Reply {
    Status(u16, Value),
    /// 返す前に待つ（タイムアウトの試験）
    Slow(Duration),
}

#[derive(Clone, Default)]
pub(crate) struct Server {
    pub(crate) seen: Arc<Mutex<Vec<Seen>>>,
    pub(crate) replies: Arc<Mutex<VecDeque<Reply>>>,
}

impl Server {
    pub(crate) async fn start(replies: Vec<Reply>) -> (Self, String) {
        let server = Self { seen: Arc::default(), replies: Arc::new(Mutex::new(replies.into())) };
        let app = axum::Router::new().route("/v1/chat/completions", post(handle)).with_state(server.clone());
        let listener = tokio::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0))).await.unwrap();
        let url = format!("http://{}/v1/", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (server, url)
    }

    pub(crate) fn requests(&self) -> Vec<Value> {
        self.seen.lock().unwrap().iter().map(|(_, body)| body.clone()).collect()
    }

    pub(crate) fn last(&self) -> Value {
        self.requests().pop().expect("呼ばれていない")
    }
}

async fn handle(AxState(server): AxState<Server>, headers: HeaderMap, Json(body): Json<Value>) -> impl IntoResponse {
    let auth = headers.get("authorization").and_then(|v| v.to_str().ok()).map(str::to_owned);
    server.seen.lock().unwrap().push((auth, body));
    let reply = server.replies.lock().unwrap().pop_front();
    match reply {
        Some(Reply::Status(code, body)) => (StatusCode::from_u16(code).unwrap(), Json(body)).into_response(),
        Some(Reply::Slow(wait)) => {
            tokio::time::sleep(wait).await;
            (StatusCode::OK, Json(completion("{}"))).into_response()
        }
        None => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": {"message": "返事を用意していない"}})))
            .into_response(),
    }
}

pub(crate) fn completion(text: &str) -> Value {
    json!({"choices": [{"message": {"role": "assistant", "content": text}, "finish_reason": "stop"}]})
}

pub(crate) fn ok(reply: Value) -> Reply {
    Reply::Status(200, completion(&reply.to_string()))
}

pub(crate) fn llm(url: Option<&str>) -> config::Llm {
    config::Llm {
        backend: Choice::Api,
        model: "test-model".into(),
        base_url: url.map(str::to_owned),
        api_key: url.map(|_| "sk-test".to_owned()),
    }
}

pub(crate) fn agent(url: &str) -> Agent {
    Agent::new(&llm(Some(url)))
}
