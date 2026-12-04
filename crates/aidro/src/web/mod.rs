//! Web サーバー（Tokio + Axum）。画面・API・映像（MJPEG）・WebSocket。
//!
//! 段 1 では形だけ: 画面は Python 版と同じ物を出し、/api/status は「未接続」の形を返し、映像は待機画面を流す。
//! 機体を動かす API は、段 2〜3 で作るまで「まだ作っていません」を返す。

mod assets;
mod events;
mod standby;

use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use axum::body::{Body, Bytes};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::{StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::config::Config;
use crate::inference::Inference;
use crate::limits;
use events::EventLog;

/// Ctrl+C の後、閉じない接続を待つ長さ。
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);
/// 待機画面を送り直す間隔（ブラウザが「つながっている」と分かるように）。
const STANDBY_EVERY: Duration = Duration::from_secs(1);

/// 画面を出すアドレス。この PC からだけ開ける（声の入力 (Web Speech API) は localhost でだけ使え、
/// 機体を動かす画面を LAN に出さないため）。
const HOST: Ipv4Addr = Ipv4Addr::LOCALHOST;
/// WebSocket の ping の間隔。2 回分応えない画面（スリープ・回線断）は切る。
const WS_PING_EVERY: Duration = Duration::from_secs(5);
/// 待機中に、映像に重ねる値を送る間隔。
const TELEMETRY_IDLE_EVERY: Duration = Duration::from_millis(500);
/// 画面の記録（イベント）を覚えておく数。
const EVENT_LOG_SIZE: usize = 400;

/// 画面（app.js）に渡す間隔・件数（index.html の #ui-config）。
fn ui_config() -> Value {
    json!({
        "poll_ms": 700,
        "max_events": EVENT_LOG_SIZE,
        "log_page": 40,
        "last_result_shown_s": 180,
        "caption_s": 7,
        "reconnect_s": 1.5,
        "video_retry_s": 2,
        "battery_low_pct": limits::MIN_BATTERY_APPROACH,
    })
}

const NOT_YET: &str = "Rust 版ではまだ作っていません（機体の操作は段 2・AI の指示は段 3 で作ります）";

struct App {
    config: Arc<Config>,
    events: EventLog,
    templates: minijinja::Environment<'static>,
    standby: Bytes,
    tracking_reason: Option<String>,
    /// Ctrl+C で true になる（映像と WebSocket を閉じる）
    shutdown: watch::Receiver<bool>,
    #[allow(dead_code)] // 段 4 で使う
    inference: Option<Inference>,
}

type Shared = Arc<App>;

pub async fn serve(config: Arc<Config>, inference: Option<Inference>) -> Result<()> {
    let (stop_tx, stop_rx) = watch::channel(false);
    let tracking_reason = inference.is_none().then(|| "推論なしで起動しています（開発用）".to_owned());
    let app = Arc::new(App {
        events: EventLog::new(EVENT_LOG_SIZE),
        templates: assets::templates(),
        standby: Bytes::from(standby::render()),
        tracking_reason,
        shutdown: stop_rx.clone(),
        inference,
        config: Arc::clone(&config),
    });
    if config.llm.configured() {
        app.events.add("system", "サーバーを起動しました", Value::Null);
    } else {
        app.events.add(
            "error",
            "LLM が未設定です。.env に LLM_BASE_URL と LLM_API_KEY を定義してください。",
            Value::Null,
        );
    }

    let router = Router::new()
        .route("/", get(index))
        .route("/static/{*path}", get(assets::static_file))
        .route("/video_feed", get(video_feed))
        .route("/api/status", get(status))
        .route("/api/connect", post(not_yet))
        .route("/api/land", post(not_yet))
        .route("/api/stop", post(not_yet))
        .route("/api/emergency_stop", post(emergency_stop))
        .route("/api/instruct", post(instruct))
        .route("/ws/telemetry", get(telemetry))
        .with_state(Arc::clone(&app));

    let port = config.web.port.get();
    let listener = tokio::net::TcpListener::bind((HOST, port))
        .await
        .with_context(|| format!("{HOST}:{port} で待ち受けられません"))?;
    tracing::info!("画面: http://localhost:{port}（Ctrl+C で終了）");
    tracing::info!("Tello: {}・LLM のモデル: {}", config.tello.host, config.llm.model);

    let server = axum::serve(listener, router.into_make_service()).with_graceful_shutdown(async move {
        wait_for_signal().await;
        tracing::info!("終了します");
        let _ = stop_tx.send(true);
    });
    tokio::select! {
        result = server => result.context("Web サーバーが止まりました"),
        _ = async {
            stopped(stop_rx).await;
            tokio::time::sleep(SHUTDOWN_GRACE).await;
        } => {
            tracing::warn!("閉じない接続があるので、待たずに終了します");
            Ok(())
        }
    }
}

/// Ctrl+C で true になるまで待つ（送り手が無くなった時も戻る）。
async fn stopped(mut rx: watch::Receiver<bool>) {
    while !*rx.borrow_and_update() {
        if rx.changed().await.is_err() {
            return;
        }
    }
}

async fn wait_for_signal() {
    #[cfg(unix)]
    {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = async { match term.as_mut() { Some(t) => { t.recv().await; } None => std::future::pending().await } } => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

async fn index(State(app): State<Shared>) -> Response {
    let c = &app.config;
    let limits = json!({
        "move": format!("{}〜{} cm", limits::MOVE_CM.start(), limits::MOVE_CM.end()),
        "rotate": format!("{}〜{}°", limits::ROTATE_DEG.start(), limits::ROTATE_DEG.end()),
        "steps": limits::MAX_STEPS,
        "height": limits::MAX_HEIGHT_CM,
        "stop_width": format!("画面の {:.0}%", limits::STOP_WIDTH_RATIO * 100.0),
        "stop_growth": format!("始めの {} 倍", limits::STOP_GROWTH_RATIO),
        // 字の欄の maxlength（/api/instruct も同じ長さで切る）
        "instruction_chars": limits::INSTRUCTION_MAX_CHARS,
    });
    let context = minijinja::context! {
        model => &c.llm.model,
        llm_available => c.llm.configured(),
        limits => minijinja::Value::from(minijinja::value::Serde(&limits)),
        ui_config => minijinja::Value::from(minijinja::value::Serde(ui_config())),
    };
    match app.templates.get_template("index.html").and_then(|t| t.render(context)) {
        Ok(html) => Html(html).into_response(),
        Err(e) => {
            tracing::error!("画面を作れません: {e:#}");
            (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response()
        }
    }
}

/// 機体の様子（段 2 で機体とつなぐまでは、いつも「未接続」）。形は Python 版の DroneController.status() と同じ。
fn drone_status(app: &App) -> Value {
    json!({
        "connection": "disconnected",
        "session": 0,
        "error": null,
        "link": "offline",
        "responding": null,
        "flying": false,
        "executing": false,
        "battery": null,
        "height_cm": null,
        "tof_cm": null,
        "temperature_c": null,
        "flight_time_s": null,
        "video": "off",
        "host": app.config.tello.host.to_string(),
        "control": "idle",
        "tracking": {"active": false, "mode": null, "label": null, "progress": null, "last": null},
        "tracking_available": app.tracking_reason.is_none(),
        "tracking_unavailable_reason": app.tracking_reason,
    })
}

#[derive(Deserialize)]
struct After {
    #[serde(default)]
    after: u64,
}

async fn status(State(app): State<Shared>, Query(q): Query<After>) -> Json<Value> {
    let (last_id, events) = app.events.since(q.after);
    Json(json!({
        "drone": drone_status(&app),
        "agent": {"model": app.config.llm.model, "available": app.config.llm.configured(), "busy": false},
        "events": events,
        "last_id": last_id,
    }))
}

async fn not_yet() -> Response {
    (StatusCode::NOT_IMPLEMENTED, Json(json!({"ok": false, "error": NOT_YET, "message": NOT_YET}))).into_response()
}

/// モーター即時停止。誤操作を防ぐため confirm: true が要る（Python 版と同じ）。
async fn emergency_stop(body: Option<Json<Value>>) -> Response {
    let confirmed = body.is_some_and(|Json(b)| b.get("confirm") == Some(&Value::Bool(true)));
    if !confirmed {
        return (StatusCode::BAD_REQUEST, Json(json!({"ok": false, "message": "confirm: true が必要です"})))
            .into_response();
    }
    not_yet().await
}

async fn instruct(State(app): State<Shared>, body: Option<Json<Value>>) -> Response {
    let text =
        body.as_ref().and_then(|Json(b)| b.get("text")).and_then(Value::as_str).map(str::trim).unwrap_or_default();
    if text.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(json!({"ok": false, "error": "指示が空です"}))).into_response();
    }
    if !app.config.llm.configured() {
        let error = "LLM が設定されていません（.env を確認してください）";
        return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({"ok": false, "error": error}))).into_response();
    }
    not_yet().await
}

/// MJPEG。段 2 で映像を受けるまでは、待機画面を 1 秒ごとに送る。
async fn video_feed(State(app): State<Shared>) -> Response {
    let mut part =
        format!("--frame\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\n\r\n", app.standby.len()).into_bytes();
    part.extend_from_slice(&app.standby);
    part.extend_from_slice(b"\r\n");
    let part = Bytes::from(part);
    let stop = app.shutdown.clone();
    let stream = futures_util::stream::unfold((stop, true), move |(stop, first)| {
        let part = part.clone();
        async move {
            if !first {
                tokio::select! {
                    _ = tokio::time::sleep(STANDBY_EVERY) => {}
                    _ = stopped(stop.clone()) => return None,
                }
            }
            if *stop.borrow() {
                return None;
            }
            Some((Ok::<_, std::io::Error>(part), (stop, false)))
        }
    });
    Response::builder()
        .header(header::CONTENT_TYPE, "multipart/x-mixed-replace; boundary=frame")
        .header(header::CACHE_CONTROL, "no-store, no-cache, must-revalidate")
        .header(header::PRAGMA, "no-cache")
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// 映像に重ねる値（WebSocket）。段 4 で追尾を作るまでは、待機の値を送る。
/// ping に応えない画面（スリープ・回線断）は切る。
async fn telemetry(State(app): State<Shared>, ws: WebSocketUpgrade) -> Response {
    ws.on_upgrade(move |socket| watch_telemetry(app, socket))
}

async fn watch_telemetry(app: Shared, mut socket: WebSocket) {
    let mut send_tick = tokio::time::interval(TELEMETRY_IDLE_EVERY);
    let mut ping_tick = tokio::time::interval(WS_PING_EVERY);
    ping_tick.tick().await; // 最初の 1 回はすぐ鳴るので捨てる
    let stop = stopped(app.shutdown.clone());
    tokio::pin!(stop);
    let mut last_pong = Instant::now();
    loop {
        tokio::select! {
            _ = send_tick.tick() => {
                let ts = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
                let data = json!({"control": "idle", "flying": false, "servo": {"active": false, "last": null}, "ts": ts});
                if socket.send(Message::Text(data.to_string().into())).await.is_err() {
                    break;
                }
            }
            _ = ping_tick.tick() => {
                if last_pong.elapsed() > WS_PING_EVERY * 2 {
                    tracing::info!("Web 画面が応えないので、WebSocket を切ります");
                    break;
                }
                if socket.send(Message::Ping(Bytes::new())).await.is_err() {
                    break;
                }
            }
            message = socket.recv() => match message {
                Some(Ok(Message::Pong(_))) => last_pong = Instant::now(),
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                Some(Ok(_)) => last_pong = Instant::now(),
            },
            () = &mut stop => break,
        }
    }
    let _ = socket.send(Message::Close(None)).await;
}
