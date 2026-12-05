//! Web サーバー（Tokio + Axum）。画面・API・映像（MJPEG）・WebSocket。
//!
//! 機体（接続・様子・止める操作）・映像・AI の指示（/api/instruct。pilot::instruct）・接近と追従の様子（pilot::Tracking）。
//! 形は Python 版と同じ（docs/behavior.md の「Web API の形」）。

mod assets;
pub mod events;
mod guard;
mod lan;
mod standby;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use axum::body::{Body, Bytes};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::{StatusCode, header};
use axum::middleware::from_fn_with_state;
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::config::Config;
use crate::limits;
use crate::llm;
use crate::pilot::Tracking;
use crate::pilot::approach::Parts;
use crate::pilot::instruct::Pilot;
use crate::tello::{Control, Drone, Reply};
use crate::video::{Frame, VideoHub};
use events::EventLog;
use standby::Screen;

/// Ctrl+C の後、閉じない接続を待つ長さ。
/// ログインの POST の大きさの上限（パスワードの欄 1 つ。比べるのは 64 字まで: lan::MAX_TYPED）
const LOGIN_BODY_LIMIT: usize = 1024;
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);
/// 待機画面を送り直す間隔（ブラウザが「つながっている」と分かるように）。
const STANDBY_EVERY: Duration = Duration::from_secs(1);
/// 映像の古さと、接続の様子（待機画面の見出し）を見に行く間隔。
const FEED_CHECK_EVERY: Duration = Duration::from_millis(500);

/// この PC の画面（http）のアドレス。声の入力（Web Speech API）は localhost か HTTPS でだけ使えるので、http はこの PC だけ。
/// ほかの PC からは、[web] lan = true の時だけ、HTTPS とパスワードで開ける（lan.rs）。
const HOST: Ipv4Addr = Ipv4Addr::LOCALHOST;
/// WebSocket の ping の間隔。2 回分応えない画面（スリープ・回線断）は切る。
const WS_PING_EVERY: Duration = Duration::from_secs(5);
/// 待機中に、映像に重ねる値を送る間隔（2 Hz）。
const TELEMETRY_IDLE_EVERY: Duration = Duration::from_millis(500);
/// 動いている間（接近・追従・手動の操作）に、映像に重ねる値を送る間隔（15 Hz。枠が映像に付いていく）。
const TELEMETRY_ACTIVE_EVERY: Duration = Duration::from_micros(1_000_000 / 15);
/// 画面の記録（イベント）を覚えておく数。
const EVENT_LOG_SIZE: usize = 400;
/// 停止ボタン（と WebSocket の {"type": "stop"}）で接近を止めた時の記録。
const STOP_REASON: &str = "停止ボタンにより接近をやめ、ホバリングします";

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

struct App {
    events: Arc<EventLog>,
    templates: minijinja::Environment<'static>,
    /// 待機画面（見出しごとに、起動の時に 1 回だけ作る）
    standby: Vec<(Screen, Bytes)>,
    drone: Drone,
    video: Arc<VideoHub>,
    /// 開いている画面（/ws/telemetry）の数。0 になったら接近・追従を止める（0 の間は始めない）
    watchers: Arc<AtomicUsize>,
    tracking: Arc<Tracking>,
    pilot: Arc<Pilot>,
    /// Ctrl+C で true になる（映像と WebSocket を閉じる）
    shutdown: watch::Receiver<bool>,
    /// ほかの PC から開く時のパスワード（[web] lan = true の時だけ）
    gate: Option<lan::Gate>,
}

type Shared = Arc<App>;

/// parts は GPU に載せた見る部品（推論が無ければ None。接近・追従が使えない）。llm は起動の時に確かめた LLM の様子。
pub async fn serve(base: &Path, config: Arc<Config>, parts: Option<Arc<Parts>>, llm: llm::Status) -> Result<()> {
    let (stop_tx, stop_rx) = watch::channel(false);
    let events = Arc::new(EventLog::new(EVENT_LOG_SIZE));
    let video = VideoHub::new();
    let drone = Drone::new(config.tello.host, Arc::clone(&events), Arc::clone(&video));
    let standby = tokio::task::spawn_blocking(|| Screen::ALL.map(|s| (s, Bytes::from(standby::render(s)))).to_vec())
        .await
        .context("待機画面を作れません")?;
    let watchers = Arc::new(AtomicUsize::new(0));
    let unavailable = parts.is_none().then(|| "推論なしで起動しています（開発用）".to_owned());
    let tracking = Arc::new(Tracking::new(
        parts,
        unavailable,
        drone.clone(),
        Arc::clone(&video),
        Arc::clone(&events),
        Arc::clone(&watchers),
    ));
    let pilot = Pilot::new(
        &config.llm,
        llm.clone(),
        drone.clone(),
        Arc::clone(&video),
        Arc::clone(&tracking),
        Arc::clone(&events),
    );
    let app = Arc::new(App {
        events,
        templates: assets::templates(),
        standby,
        drone: drone.clone(),
        video,
        watchers,
        tracking,
        pilot,
        shutdown: stop_rx.clone(),
        gate: config.web.lan.then(lan::Gate::new),
    });
    match &llm.reason {
        None => app.events.add("system", format!("サーバーを起動しました（AI: {}）", llm.label), Value::Null),
        Some(reason) => app.events.add("error", format!("{} を使えません: {reason}", llm.label), Value::Null),
    };

    let router =
        routes().with_state(Arc::clone(&app)).layer(from_fn_with_state(guard::Entry::Local, guard::same_origin));

    let port = config.web.port.get();
    let listener = tokio::net::TcpListener::bind((HOST, port))
        .await
        .with_context(|| format!("{HOST}:{port} で待ち受けられません"))?;
    tracing::info!("画面: http://localhost:{port}（Ctrl+C で終了。飛行中なら着陸してから終了します）");
    tracing::info!("Tello: {}・AI: {}", config.tello.host, llm.label);
    if let Some(lan_port) = config.web.lan_port().filter(|_| config.web.lan) {
        serve_lan(base, lan_port, &app, stop_rx.clone())?;
    }

    let landing = drone.clone();
    let server = axum::serve(listener, router.into_make_service()).with_graceful_shutdown(async move {
        wait_for_signal().await;
        tracing::info!("終了します");
        // 飛んでいれば着陸させてから（その間も画面は動く）。もう一度 Ctrl+C を押すと待たない
        tokio::select! {
            () = landing.shutdown() => {}
            () = wait_for_signal() => tracing::warn!("着陸を待たずに終了します"),
        }
        let _ = stop_tx.send(true);
    });
    let result = tokio::select! {
        result = server => result.context("Web サーバーが止まりました"),
        _ = async {
            stopped(stop_rx.clone()).await;
            tokio::time::sleep(SHUTDOWN_GRACE).await;
        } => {
            tracing::warn!("閉じない接続があるので、待たずに終了します");
            Ok(())
        }
    };
    if !*stop_rx.borrow() {
        // Ctrl+C ではなく、サーバーの誤りで止まった: 飛んでいれば着陸させる
        drone.shutdown().await;
    }
    result
}

/// 画面と API（この PC の画面と、ほかの PC からの画面で同じ）。
fn routes() -> Router<Shared> {
    Router::new()
        .route("/", get(index))
        .route("/static/{*path}", get(assets::static_file))
        .route("/video_feed", get(video_feed))
        .route("/api/status", get(status))
        .route("/api/connect", post(connect))
        .route("/api/land", post(land))
        .route("/api/stop", post(stop))
        .route("/api/emergency_stop", post(emergency_stop))
        .route("/api/instruct", post(instruct))
        .route("/ws/telemetry", get(telemetry))
}

/// ほかの PC から開く HTTPS（0.0.0.0:lan_port）を始める。パスワードはターミナルにだけ出す（ログのファイルには書かない）。
fn serve_lan(base: &Path, lan_port: u16, app: &Shared, stop: watch::Receiver<bool>) -> Result<()> {
    let Some(gate) = &app.gate else { return Ok(()) };
    let ips = lan::addresses();
    let tls = lan::tls(base, &ips).context("ほかの PC から開くための HTTPS を用意できません")?;
    let addr = SocketAddr::from((Ipv4Addr::UNSPECIFIED, lan_port));
    let listener = std::net::TcpListener::bind(addr)
        .and_then(|l| l.set_nonblocking(true).map(|()| l))
        .with_context(|| format!("{addr} で待ち受けられません（LAN 用の HTTPS。[web] port の次の番号）"))?;
    let router = routes()
        // パスワードの POST は小さい（axum の既定の上限 2 MiB まで受けない）
        .route("/login", get(login_page).post(lan::login).layer(axum::extract::DefaultBodyLimit::max(LOGIN_BODY_LIMIT)))
        .layer(from_fn_with_state(Arc::clone(app), lan::require_login))
        .with_state(Arc::clone(app))
        .layer(from_fn_with_state(guard::Entry::Lan, guard::same_origin));
    let handle = axum_server::Handle::new();
    let server =
        axum_server::from_tcp_rustls(listener, axum_server::tls_rustls::RustlsConfig::from_config(Arc::new(tls)))
            .context("LAN 用の HTTPS サーバーを始められません")?
            .handle(handle.clone());
    tokio::spawn(async move {
        if let Err(e) = server.serve(router.into_make_service_with_connect_info::<SocketAddr>()).await {
            tracing::error!("LAN 用の HTTPS サーバーが止まりました: {e}");
        }
    });
    tokio::spawn(async move {
        stopped(stop).await;
        handle.graceful_shutdown(Some(SHUTDOWN_GRACE));
    });

    tracing::info!("ほかの PC からも開けます（HTTPS・ポート {lan_port}。パスワードはこのターミナルにだけ表示します）");
    println!("{}", lan_banner(&ips, lan_port, gate.password()));
    Ok(())
}

/// ターミナルに出す、ほかの PC からの開き方。
fn lan_banner(ips: &[IpAddr], lan_port: u16, password: &str) -> String {
    let urls: Vec<String> = ips.iter().map(|ip| format!("https://{ip}:{lan_port}")).collect();
    let mut lines = vec![String::new()];
    if urls.is_empty() {
        lines.push(format!("  ほかの PC から: LAN の IP アドレスが見つかりません（Wi-Fi・LAN につないでから起動し直してください。ポート {lan_port}）"));
    } else {
        lines.push(format!("  ほかの PC から: {}", urls.join("  または  ")));
    }
    lines.push(format!("  パスワード: {password}（起動ごとに変わります）"));
    lines.push("  証明書の警告が出たら「詳細設定」から進んでください（自己署名の証明書のため）".to_owned());
    if cfg!(windows) {
        lines.push(
            "  Windows ファイアウォールの確認が出たら、「プライベート ネットワーク」で許可してください".to_owned(),
        );
    }
    lines.push(String::new());
    lines.join("\n")
}

async fn login_page(State(app): State<Shared>) -> Response {
    lan::login_page(&app.templates, None)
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
    let agent = app.pilot.agent_json();
    let context = minijinja::context! {
        model => agent["model"].as_str().unwrap_or_default(),
        llm_available => app.pilot.unavailable().is_none(),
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

/// 機体の様子。形は Python 版の DroneController.status() と同じ（docs/behavior.md の「Web API の形」）。
fn drone_status(app: &App) -> Value {
    let mut drone = serde_json::to_value(app.drone.status()).unwrap_or_else(|_| json!({}));
    if let Some(d) = drone.as_object_mut() {
        let unavailable = app.tracking.unavailable();
        d.insert("tracking".into(), app.tracking.summary());
        d.insert("tracking_available".into(), json!(unavailable.is_none()));
        d.insert("tracking_unavailable_reason".into(), json!(unavailable));
    }
    drone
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
        "agent": app.pilot.agent_json(),
        "events": events,
        "last_id": last_id,
    }))
}

/// 接続を始める（裏で進む。接続の途中なら started: false）。
async fn connect(State(app): State<Shared>) -> Response {
    let started = app.drone.connect();
    (StatusCode::ACCEPTED, Json(json!({"ok": true, "started": started, "drone": drone_status(&app)}))).into_response()
}

/// 緊急着陸（画面のボタンと Esc）。LLM・指示の列を待たずに、すぐ送る。
async fn land(State(app): State<Shared>) -> Json<Reply> {
    Json(app.drone.emergency_land().await)
}

/// その場で停止（ホバリング）。実行待ちの計画も捨てる。着陸はしない。
async fn stop(State(app): State<Shared>) -> Json<Reply> {
    Json(app.drone.stop_motion(STOP_REASON).await)
}

/// モーター即時停止（機体は落ちる）。誤操作を防ぐため confirm: true が要る（Python 版と同じ）。
async fn emergency_stop(State(app): State<Shared>, body: Option<Json<Value>>) -> Response {
    let confirmed = body.is_some_and(|Json(b)| b.get("confirm") == Some(&Value::Bool(true)));
    if !confirmed {
        return (StatusCode::BAD_REQUEST, Json(json!({"ok": false, "message": "confirm: true が必要です"})))
            .into_response();
    }
    Json(app.drone.emergency_stop().await).into_response()
}

/// AI の指示。考えて、実行し終わるまで返らない（接近・追従は始めたら返す）。形は docs/behavior.md の「Web API の形」。
async fn instruct(State(app): State<Shared>, body: Option<Json<Value>>) -> Response {
    let body = body.map(|Json(b)| b).unwrap_or_default();
    let text = body.get("text").and_then(Value::as_str).unwrap_or_default();
    let voice = body.get("source").and_then(Value::as_str) == Some("voice");
    match app.pilot.instruct(text, voice).await {
        Ok(done) => Json(done).into_response(),
        Err(refused) => {
            let code = StatusCode::from_u16(refused.code.http()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            (code, Json(json!({"ok": false, "error": refused.error}))).into_response()
        }
    }
}

/// MJPEG。新しいフレームごとに 1 枚（品質 80）。映像が無い・古い時は待機画面（様子が変わった時と、1 秒ごと）。
/// 見る人が切れても、接近は止まらない。
async fn video_feed(State(app): State<Shared>) -> Response {
    let feed = Feed { frames: app.video.subscribe(), stop: app.shutdown.clone(), app, last_seq: 0, last_standby: None };
    let stream = futures_util::stream::unfold(feed, |mut feed| async move {
        let part = feed.next().await?;
        Some((Ok::<_, std::io::Error>(part), feed))
    });
    Response::builder()
        .header(header::CONTENT_TYPE, "multipart/x-mixed-replace; boundary=frame")
        .header(header::CACHE_CONTROL, "no-store, no-cache, must-revalidate")
        .header(header::PRAGMA, "no-cache")
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// 1 人の見る人への MJPEG。
struct Feed {
    app: Shared,
    frames: watch::Receiver<Option<Arc<Frame>>>,
    stop: watch::Receiver<bool>,
    last_seq: u64,
    /// 最後に送った待機画面と、その時刻（映像を送っている間は None）
    last_standby: Option<(Screen, Instant)>,
}

impl Feed {
    /// 次に送る 1 枚（multipart の 1 部分）。終わる時は None。
    async fn next(&mut self) -> Option<Bytes> {
        loop {
            if *self.stop.borrow() {
                return None;
            }
            match self.app.video.fresh() {
                Some(frame) if frame.seq != self.last_seq => {
                    self.last_seq = frame.seq;
                    self.last_standby = None;
                    // 同じフレームは、見る人が何人でも 1 回だけ JPEG にする（重いので実行環境の外で）
                    let video = Arc::clone(&self.app.video);
                    match tokio::task::spawn_blocking(move || video.stream_jpeg(&frame)).await {
                        Ok(Ok(jpeg)) => return Some(mjpeg_part(&jpeg)),
                        Ok(Err(e)) => tracing::warn!("映像を JPEG にできません: {e:#}"),
                        Err(e) => tracing::warn!("映像を JPEG にできません: {e}"),
                    }
                }
                Some(_) => {}
                None => {
                    let had_video = self.app.video.latest().is_some();
                    let screen = Screen::pick(self.app.drone.status().connection, had_video);
                    let due = self.last_standby.is_none_or(|(s, at)| s != screen || at.elapsed() >= STANDBY_EVERY);
                    if due {
                        self.last_standby = Some((screen, Instant::now()));
                        let jpeg = self.app.standby.iter().find(|(s, _)| *s == screen).map(|(_, j)| mjpeg_part(j));
                        return jpeg;
                    }
                }
            }
            tokio::select! {
                changed = self.frames.changed() => {
                    if changed.is_err() {
                        tokio::time::sleep(FEED_CHECK_EVERY).await;
                    }
                }
                () = tokio::time::sleep(FEED_CHECK_EVERY) => {}
                () = stopped(self.stop.clone()) => return None,
            }
        }
    }
}

fn mjpeg_part(jpeg: &[u8]) -> Bytes {
    let mut part =
        format!("--frame\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\n\r\n", jpeg.len()).into_bytes();
    part.extend_from_slice(jpeg);
    part.extend_from_slice(b"\r\n");
    Bytes::from(part)
}

/// 映像に重ねる値（WebSocket）。動いている間は 15 Hz、待機中は 2 Hz。画面から {"type": "stop"} が届けば止める。
/// ping に応えない画面（スリープ・回線断）は切る。開いている画面が 0 になったら、接近・追従を止める（見ていない所で動かさない）。
async fn telemetry(State(app): State<Shared>, ws: WebSocketUpgrade) -> Response {
    ws.on_upgrade(move |socket| watch_telemetry(app, socket))
}

fn telemetry_json(app: &App) -> (Control, String) {
    let status = app.drone.status();
    let ts = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
    let data = json!({"control": status.control, "flying": status.flying, "servo": app.tracking.telemetry(), "ts": ts});
    (status.control, data.to_string())
}

/// 読めない文・オブジェクトでない文・type が stop でない文は無視する（切らない）。
fn is_stop_message(text: &str) -> bool {
    serde_json::from_str::<Value>(text).is_ok_and(|v| v.get("type").and_then(Value::as_str) == Some("stop"))
}

/// 開いている画面の数を 1 つ持つ。消える時（タスクが止められた時も）に減らし、0 になったら接近をやめる。
struct Watching(Shared);

impl Watching {
    fn new(app: &Shared) -> Self {
        app.watchers.fetch_add(1, Ordering::SeqCst);
        Self(Arc::clone(app))
    }
}

impl Drop for Watching {
    fn drop(&mut self) {
        if self.0.watchers.fetch_sub(1, Ordering::SeqCst) == 1
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            let app = Arc::clone(&self.0);
            runtime.spawn(async move {
                app.drone.stop_tracking("Web 画面との接続が切れたため、接近をやめてホバリングします").await;
            });
        }
    }
}

/// 画面に 1 つ送る。WS_PING_EVERY のうちに送れなければ、応えない画面として false（送るのを待ち続けない）。
async fn send_or_give_up(socket: &mut WebSocket, message: Message) -> bool {
    matches!(tokio::time::timeout(WS_PING_EVERY, socket.send(message)).await, Ok(Ok(())))
}

async fn watch_telemetry(app: Shared, mut socket: WebSocket) {
    let watching = Watching::new(&app);
    let mut ping_tick = tokio::time::interval(WS_PING_EVERY);
    ping_tick.tick().await; // 最初の 1 回はすぐ鳴るので捨てる
    let stop = stopped(app.shutdown.clone());
    tokio::pin!(stop);
    // ping を送って、まだ pong（か、画面からの何か）が来ていない
    let mut awaiting_pong = false;
    'session: loop {
        let (control, data) = telemetry_json(&app);
        if !send_or_give_up(&mut socket, Message::Text(data.into())).await {
            break;
        }
        let every = if control == Control::Idle { TELEMETRY_IDLE_EVERY } else { TELEMETRY_ACTIVE_EVERY };
        let next = tokio::time::sleep(every);
        tokio::pin!(next);
        loop {
            tokio::select! {
                () = &mut next => break,
                _ = ping_tick.tick() => {
                    // 前の ping への pong（か、画面からの何か）が、次の ping までに来ていない（最長約 10 秒で気付く）
                    if awaiting_pong {
                        tracing::info!("Web 画面が応えないので、WebSocket を切ります");
                        break 'session;
                    }
                    if !send_or_give_up(&mut socket, Message::Ping(Bytes::new())).await {
                        break 'session;
                    }
                    awaiting_pong = true;
                }
                message = socket.recv() => match message {
                    Some(Ok(Message::Pong(_))) => awaiting_pong = false,
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break 'session,
                    Some(Ok(message)) => {
                        awaiting_pong = false;
                        if let Message::Text(text) = &message
                            && is_stop_message(text)
                        {
                            app.drone.stop_motion(STOP_REASON).await;
                        }
                        break; // 画面から何か届いたら、待たずに送る
                    }
                },
                () = &mut stop => break 'session,
            }
        }
    }
    // 数を先に減らす（詰まった画面への Close を待つ間に、接近・追従を続けない）
    drop(watching);
    let _ = send_or_give_up(&mut socket, Message::Close(None)).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_stop_messages_stop() {
        assert!(is_stop_message(r#"{"type": "stop"}"#));
        for text in ["stop", "[]", r#"{"type": "go"}"#, r#"{"type": 1}"#, "{", ""] {
            assert!(!is_stop_message(text), "{text}");
        }
    }

    #[test]
    fn mjpeg_part_has_the_headers() {
        let part = mjpeg_part(&[0xFF, 0xD8, 0xFF, 0xD9]);
        assert!(part.starts_with(b"--frame\r\nContent-Type: image/jpeg\r\nContent-Length: 4\r\n\r\n\xFF\xD8"));
        assert!(part.ends_with(b"\xFF\xD9\r\n"));
    }
}
