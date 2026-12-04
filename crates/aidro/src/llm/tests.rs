//! Agent（映像を見るか・記憶・確かめ・探し直し・止める判断）と、API（chat.completions）の試験。
//! API は、この中で立てた偽の OpenAI 互換サーバー（axum）に向けて呼ぶ。

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Json;
use axum::extract::State as AxState;
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::post;
use base64::Engine;
use serde_json::{Value, json};

use super::*;
use crate::approach::Mode;

/// 偽のサーバーが受けた物（Authorization の値・本文）
type Seen = (Option<String>, Value);

/// 偽のサーバーの返し方。
enum Reply {
    Status(u16, Value),
    /// 返す前に待つ（タイムアウトの試験）
    Slow(Duration),
}

#[derive(Clone, Default)]
struct Server {
    seen: Arc<Mutex<Vec<Seen>>>,
    replies: Arc<Mutex<VecDeque<Reply>>>,
}

impl Server {
    async fn start(replies: Vec<Reply>) -> (Self, String) {
        let server = Self { seen: Arc::default(), replies: Arc::new(Mutex::new(replies.into())) };
        let app = axum::Router::new().route("/v1/chat/completions", post(handle)).with_state(server.clone());
        let listener = tokio::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0))).await.unwrap();
        let url = format!("http://{}/v1/", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (server, url)
    }

    fn requests(&self) -> Vec<Value> {
        self.seen.lock().unwrap().iter().map(|(_, body)| body.clone()).collect()
    }

    fn last(&self) -> Value {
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

fn completion(text: &str) -> Value {
    json!({"choices": [{"message": {"role": "assistant", "content": text}, "finish_reason": "stop"}]})
}

fn ok(reply: Value) -> Reply {
    Reply::Status(200, completion(&reply.to_string()))
}

fn llm(url: Option<&str>) -> config::Llm {
    config::Llm {
        backend: Choice::Api,
        model: "test-model".into(),
        base_url: url.map(str::to_owned),
        api_key: url.map(|_| "sk-test".to_owned()),
    }
}

fn agent(url: &str) -> Agent {
    Agent::new(&llm(Some(url)))
}

fn agent_with_timeout(url: &str, timeout: Duration) -> Agent {
    let backend = Backend::Api(api::Api::new(&llm(Some(url))).with_timeout(timeout));
    Agent { backend, label: "試験".into(), memory: Mutex::default() }
}

fn state(session: u64) -> State {
    State { session, connected: true, flying: true, battery: Some(80), height_cm: Some(100), ..State::default() }
}

/// 最後の利用者の文（content の最初の部品）。
fn user_text(request: &Value) -> String {
    let messages = request["messages"].as_array().unwrap();
    messages.last().unwrap()["content"][0]["text"].as_str().unwrap().to_owned()
}

const JPEG: &[u8] = b"\xff\xd8\xff\xe0 fake jpeg \xff\xd9";

fn image() -> Image<'static> {
    Image { jpeg: JPEG, width: 640, height: 480 }
}

#[tokio::test]
async fn sends_the_openai_compatible_request() {
    let (server, url) = Server::start(vec![ok(
        json!({"thought": "地上なので離陸", "reply": "離陸します", "commands": [{"action": "takeoff"}]}),
    )])
    .await;
    let plan = agent(&url).think("離陸して", &state(1), Camera::Missing, true).await.unwrap();
    assert_eq!(plan.commands[0].command, Command::Takeoff);
    assert_eq!((plan.thought.as_str(), plan.reply.as_str()), ("地上なので離陸", "離陸します"));

    let (auth, body) = server.seen.lock().unwrap()[0].clone();
    assert_eq!(auth.as_deref(), Some("Bearer sk-test"));
    assert_eq!(body["model"], "test-model");
    assert_eq!(body["temperature"], 0.3);
    assert_eq!(body["reasoning_effort"], "none");
    assert_eq!(body["max_tokens"], 6000, "推論の深さを渡すので 6000");
    assert_eq!(body["response_format"], json!({"type": "json_object"}));
    let messages = body["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0], json!({"role": "system", "content": *prompt::SYSTEM}));
    assert_eq!(messages[1]["content"].as_array().unwrap().len(), 1, "画像は付けていない");
    let text = user_text(&body);
    assert!(text.starts_with("[機体の状態]\n- 接続: 接続済み"), "{text}");
    assert!(text.contains("- カメラ画像: なし（映像が届いていない）"), "{text}");
    assert!(text.ends_with("\n\n[ユーザーの指示]\n離陸して"), "{text}");
}

#[tokio::test]
async fn image_goes_as_a_data_url() {
    let found = json!({"found": true, "ymin": 500, "xmin": 800, "ymax": 700, "xmax": 970});
    let (server, url) = Server::start(vec![ok(found)]).await;
    let b = agent(&url).locate("段ボール箱", "cardboard box", image()).await.unwrap();
    assert_eq!(b, Some(Box1000 { ymin: 500, xmin: 800, ymax: 700, xmax: 970 }));
    let body = server.last();
    let messages = body["messages"].as_array().unwrap();
    assert!(messages[0]["content"].as_str().unwrap().contains("「段ボール箱」（英語で \"cardboard box\"）"));
    let content = messages[1]["content"].as_array().unwrap();
    assert_eq!(content[0], json!({"type": "text", "text": "「段ボール箱」を探してください。"}));
    assert_eq!(content[1]["type"], "image_url");
    let url = content[1]["image_url"]["url"].as_str().unwrap();
    let b64 = url.strip_prefix("data:image/jpeg;base64,").expect(url);
    assert_eq!(base64::engine::general_purpose::STANDARD.decode(b64).unwrap(), JPEG);
}

#[tokio::test]
async fn drops_json_mode_when_the_api_refuses_it() {
    let refused =
        json!({"error": {"message": "Unsupported parameter: 'response_format' is not supported with this model."}});
    let (server, url) = Server::start(vec![
        Reply::Status(400, refused),
        ok(json!({"stop": true, "reply": "止まります。"})),
        ok(json!({"stop": false, "reply": ""})),
    ])
    .await;
    let agent = agent(&url);
    let judged = agent.judge_stop("ちょっと待った").await.unwrap();
    assert_eq!(judged, StopJudgement { stop: true, reply: "止まります。".into() });
    assert!(!agent.judge_stop("始まった").await.unwrap().stop);
    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    assert!(requests[0].get("response_format").is_some());
    assert!(requests[1].get("response_format").is_none(), "外してすぐやり直す");
    assert!(requests[2].get("response_format").is_none(), "以後も使わない");
    assert_eq!(
        requests[1]["messages"],
        json!([
            {"role": "system", "content": prompt::STOP_JUDGE},
            {"role": "user", "content": [{"type": "text", "text": "ちょっと待った"}]},
        ])
    );
}

#[tokio::test]
async fn retries_once_on_server_errors() {
    let (server, url) = Server::start(vec![
        Reply::Status(503, json!({"error": {"message": "busy"}})),
        ok(json!({"stop": false, "reply": ""})),
    ])
    .await;
    assert!(!agent(&url).judge_stop("こんにちは").await.unwrap().stop);
    assert_eq!(server.requests().len(), 2);

    let (server, url) = Server::start(vec![
        Reply::Status(500, json!({"error": {"message": "boom"}})),
        Reply::Status(500, json!({"error": {"message": "boom"}})),
    ])
    .await;
    let e = agent(&url).judge_stop("こんにちは").await.unwrap_err();
    assert_eq!((e.kind, e.to_string()), (ErrorKind::Failed, "LLM API エラー (HTTP 500): boom".into()));
    assert_eq!(server.requests().len(), 2, "やり直しは 1 回だけ");
}

#[tokio::test]
async fn reports_api_errors_without_retrying_client_errors() {
    let (server, url) =
        Server::start(vec![Reply::Status(401, json!({"error": {"message": "Incorrect API key provided"}}))]).await;
    let e = agent(&url).judge_stop("x").await.unwrap_err();
    assert_eq!(e.to_string(), "LLM API エラー (HTTP 401): Incorrect API key provided");
    assert_eq!(server.requests().len(), 1);
}

#[tokio::test]
async fn timeouts_and_unreachable_servers() {
    let (server, url) =
        Server::start(vec![Reply::Slow(Duration::from_secs(3)), Reply::Slow(Duration::from_secs(3))]).await;
    let e = agent_with_timeout(&url, Duration::from_millis(200)).judge_stop("x").await.unwrap_err();
    assert_eq!((e.kind, e.to_string()), (ErrorKind::Timeout, "LLM の応答がタイムアウトしました".into()));
    assert_eq!(server.requests().len(), 2, "タイムアウトも 1 回やり直す");

    // 誰も待ち受けていないポート
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    let e = agent(&format!("http://{closed}/v1")).judge_stop("x").await.unwrap_err();
    assert_eq!(e.to_string(), "LLM API に接続できません（インターネット側の接続を確認してください）");
}

#[tokio::test]
async fn empty_and_unreadable_replies() {
    let (_, url) = Server::start(vec![
        Reply::Status(200, json!({"choices": [{"message": {"content": ""}, "finish_reason": "length"}]})),
        Reply::Status(200, json!({"choices": []})),
        Reply::Status(200, completion("了解です。")),
        Reply::Status(200, completion("[1, 2]")),
        Reply::Status(
            200,
            json!({"choices": [{"message": {"content": [{"type": "text", "text": "{\"stop\": true}"}]}}]}),
        ),
    ])
    .await;
    let agent = agent(&url);
    let errors = [
        "LLM から空の応答が返りました（出力トークン上限）",
        "LLM から応答がありませんでした",
        "LLM の応答を JSON として解釈できませんでした",
        "LLM の応答形式が不正です: オブジェクトではありません",
    ];
    for want in errors {
        assert_eq!(agent.judge_stop("x").await.unwrap_err().to_string(), want);
    }
    assert!(agent.judge_stop("x").await.unwrap().stop, "部品の配列の content も読む");
}

#[tokio::test]
async fn not_configured() {
    let e = Agent::new(&llm(None)).judge_stop("x").await.unwrap_err();
    assert_eq!(
        (e.kind, e.to_string()),
        (ErrorKind::Unavailable, "LLM が設定されていません（.env を確認してください）".into())
    );
}

#[tokio::test]
async fn looks_when_the_model_asks_or_returns_a_target_unseen() {
    let target = json!({"thought": "箱が見える", "reply": "近づきます", "commands": [
        {"action": "approach_target", "label": "箱", "query": "box", "ymin": 1, "xmin": 1, "ymax": 300, "xmax": 300}]});
    let (server, url) = Server::start(vec![
        ok(json!({"look": true, "thought": "箱の位置を見たい", "reply": "", "commands": []})),
        ok(target.clone()),
        ok(target.clone()),
    ])
    .await;
    let agent = agent(&url);
    let plan = agent.think("箱に近づいて", &state(1), Camera::Available, true).await.unwrap();
    assert!(plan.look);
    assert_eq!(plan.thought, "箱の位置を見たい");

    // 見ずに接近を返した: 捨てて見させる
    let plan = agent.think("箱に近づいて", &state(1), Camera::Available, true).await.unwrap();
    assert!(plan.look && plan.commands.is_empty() && plan.rejected.is_empty(), "{plan:?}");
    assert!(user_text(&server.last()).contains("- カメラ画像: 見られる（添付していない。映像が要るなら look: true）"));

    // 映像を付けた: そのまま使う
    let plan = agent.think("箱に近づいて", &state(1), Camera::Attached(image()), true).await.unwrap();
    assert!(!plan.look);
    let Command::Target(t) = &plan.commands[0].command else { panic!("{plan:?}") };
    assert_eq!((t.mode, t.label.as_str(), t.query.as_str()), (Mode::Approach, "箱", "box"));
    let last = server.last();
    assert!(user_text(&last).contains("- カメラ画像: 添付あり（前方カメラの最新フレーム）"));
    assert_eq!(last["messages"].as_array().unwrap().len(), 2, "look の答えは記憶に入れない");
}

#[tokio::test]
async fn look_is_ignored_with_an_image_or_without_video() {
    let (_, url) = Server::start(vec![
        ok(json!({"look": true, "thought": "t", "reply": "左に回ります", "commands": [{"action": "manual_move", "direction": "rotate_ccw", "amount": 30}]})),
        ok(json!({"look": "true", "thought": "見たい", "reply": "", "commands": []})),
        ok(json!({"look": true, "thought": "見たい", "reply": "", "commands": []})),
    ])
    .await;
    let agent = agent(&url);
    let plan = agent.think("左を見て", &state(1), Camera::Attached(image()), true).await.unwrap();
    assert!(!plan.look);
    assert_eq!(plan.commands[0].command, Command::Rotate { dir: Rotate::Ccw, deg: 30 });
    let plan = agent.think("何が見える？", &state(1), Camera::Missing, true).await.unwrap();
    assert!(!plan.look);
    assert_eq!(plan.reply, NO_VIDEO_REPLY);
    // 映像を付けた後の look も無視する（返事は空のまま。操作も無い）
    let plan = agent.think("何が見える？", &state(1), Camera::Attached(image()), true).await.unwrap();
    assert!(!plan.look && plan.reply.is_empty());
}

#[tokio::test]
async fn remembers_four_turns_per_connection() {
    let reply = |n: u32| {
        ok(
            json!({"thought": format!("考え {n}"), "reply": format!("返事 {n}"), "commands": [{"action": "forward", "value": 500}]}),
        )
    };
    let (server, url) = Server::start((0..8).map(reply).collect()).await;
    let agent = agent(&url);
    for n in 0..5 {
        agent.think(&format!("指示 {n}"), &state(1), Camera::Missing, true).await.unwrap();
    }
    // 確かめは記憶に入れない
    agent.verify(1, "指示 4", "前進 80cm=成功", &state(1), Camera::Missing).await.unwrap();
    let body = server.last();
    let messages = body["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 1 + 2 * HISTORY_TURNS + 1);
    assert_eq!(messages[1], json!({"role": "user", "content": "指示 1"}));
    let remembered: Value = serde_json::from_str(messages[2]["content"].as_str().unwrap()).unwrap();
    assert_eq!(
        remembered,
        json!({"thought": "考え 1", "reply": "返事 1", "commands": [{"action": "manual_move", "direction": "forward", "amount": 80}]})
    );
    let text = user_text(&body);
    assert!(
        text.contains(
            "[ユーザーの指示]\n［確認 1/2］直前の指示「指示 4」の操作が終わりました。\n実行の結果: 前進 80cm=成功\n"
        ),
        "{text}"
    );

    agent.think("指示 6", &state(1), Camera::Missing, true).await.unwrap();
    assert_eq!(server.last()["messages"][7]["content"], "指示 4", "確かめは入っていない");

    // 接続が変わったら空から
    agent.think("指示 7", &state(2), Camera::Missing, true).await.unwrap();
    assert_eq!(server.last()["messages"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn last_outcome_goes_into_the_state_text_until_the_connection_changes() {
    let reply = || ok(json!({"thought": "", "reply": "はい", "commands": []}));
    let (server, url) = Server::start(vec![reply(), reply(), reply()]).await;
    let agent = agent(&url);
    agent.think("離陸して", &state(1), Camera::Missing, true).await.unwrap();
    agent.record_outcome(summarize([Outcome {
        label: "離陸",
        status: StepStatus::Ok,
        note: "",
        target_not_started: false,
    }]));
    agent.think("もう一回", &state(1), Camera::Missing, true).await.unwrap();
    assert!(user_text(&server.last()).contains("\n- 前回の指示の実行結果: 離陸=成功\n"));
    agent.think("もう一回", &state(2), Camera::Missing, true).await.unwrap();
    assert!(!user_text(&server.last()).contains("前回の指示の実行結果"));
}

#[tokio::test]
async fn rejected_items_come_back_with_reasons() {
    let (_, url) = Server::start(vec![ok(json!({"thought": "", "reply": "", "commands": [
        {"action": "takeoff"}, {"action": "manual_move", "direction": "forward", "amount": -50}, {"action": "land"}]}))])
    .await;
    let plan = agent(&url).think("x", &state(1), Camera::Missing, true).await.unwrap();
    assert_eq!(plan.commands.len(), 1);
    let reasons: Vec<_> = plan.rejected.iter().map(|r| (r.kind, r.reason.as_str())).collect();
    assert_eq!(
        reasons,
        [
            (RejectKind::Invalid, "量は正の数で指定してください（向きは direction で指定）: -50"),
            (RejectKind::AfterInvalid, "前のコマンドが不正だったため破棄"),
        ]
    );
    assert_eq!(serde_json::to_value(&plan.rejected[0]).unwrap()["kind"], "invalid");
}

#[tokio::test]
async fn check_reports_the_api_setting() {
    let status = check(&llm(Some("http://127.0.0.1:9/v1"))).await;
    assert_eq!(status, Status { available: true, reason: None, label: "OpenAI 互換 API（test-model）".into() });
    let status = check(&llm(None)).await;
    assert!(!status.available);
    assert_eq!(
        status.reason.as_deref(),
        Some("LLM が未設定です。.env に LLM_BASE_URL と LLM_API_KEY を書いてください")
    );
    let mut cli = llm(None);
    cli.backend = Choice::Claude;
    cli.model = String::new();
    assert_eq!(label(&cli), "Claude Code（既定のモデル）");
}
