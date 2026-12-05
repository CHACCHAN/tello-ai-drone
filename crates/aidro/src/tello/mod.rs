//! Tello との通信（SDK の UDP）。接続・Keep-Alive・途絶の見張り・離着陸の確かめ・手動の操作・止める操作。
//!
//! 決まり（docs/behavior.md の「安全の決まり」「Tello との通信」。値は Python 版で実機に合わせて決めた物）:
//! - 送る→応答待ちは 1 本ずつ（コマンドのロック）。止める操作（`stop`・`land`・`emergency`）と rc は、ロックを通らずにすぐ送る。
//! - エポック: 停止・緊急着陸・モーター停止・画面の切断で 1 増え、それより前の計画（考え中・実行待ち）を捨てる。
//! - 離陸・着陸は、応答に加えて状態パケットの高さでも確かめる（応答だけが欠けても、様子を取り違えない）。
//! - 機体が未接続でも、どのメソッドも安全に呼べる。

mod commands;
#[cfg(test)]
pub(crate) mod fake;
mod flight;
mod link;
pub mod protocol;
#[cfg(test)]
mod tests;

use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

use serde::Serialize;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::{Instant, MissedTickBehavior};

use crate::limits;
use crate::video::{self, VideoHub};
use crate::web::events::EventLog;
pub use flight::RcRun;
pub use link::Endpoints;
use link::Link;
pub use protocol::{Flip, Manual, Move, Rc, State, Turn};

// ---- 待ち時間と回数（Tello との通信。docs/behavior.md の「Tello との待ち時間・回数・判定」「使うコマンド」）

/// 接続の `command`・`streamon` の 1 回の待ち
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// 接続の `command`・`streamon` を送る回数（応答が無い時だけ送り直す。何度送っても無害）
const CONNECT_ATTEMPTS: u32 = 2;
/// 接続の後、状態パケットを待つ長さ。来なければファイアウォールの注意を出す
const STATE_WAIT: Duration = Duration::from_secs(3);
/// `battery?` の応答の待ち（次の Keep-Alive で送り直すので 1 回だけ）
const QUERY_TIMEOUT: Duration = Duration::from_secs(3);
/// 移動・回転・宙返りの応答の待ち。送り直さない（応答だけ欠けた時に送り直すと 2 回動く）
pub const MOVE_TIMEOUT: Duration = Duration::from_secs(12);
/// 離陸の全体の待ち
const TAKEOFF_TIMEOUT: Duration = Duration::from_secs(20);
/// 着陸の待ち（1 回 5.0 秒 × 3 回）。前のコマンドの終わりを待つ上限（× 2）と、終わる時の待ち（× 3）もここから決める
const LAND_TIMEOUT: Duration = Duration::from_secs(15);
const LAND_ATTEMPTS: u32 = 3;
/// 何も送らない時間がこれを超えたら `battery?` を送る（Tello は 15 秒コマンドが来ないと自分で着陸する）
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(8);
/// 最後の応答からこれを超えていたら、動かす前に `command` で通信を確かめる
const HANDSHAKE_IDLE: Duration = Duration::from_secs(3);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_millis(1500);
const HANDSHAKE_ATTEMPTS: u32 = 3;
/// 離陸で、応答も上昇も無いままこれが過ぎたら 1 回だけ送り直す（離陸中の送り直しは無視されるだけ）
const TAKEOFF_RESEND_AFTER: Duration = Duration::from_secs(4);
/// 上昇を確かめてから `ok` を待つ上限（15 秒の自動着陸より前に次へ進む）
const TAKEOFF_SETTLE: Duration = Duration::from_secs(6);
/// 送り直した時、2 つ目の `ok` を待って捨てる（次のコマンドの応答と取り違えない）
const TAKEOFF_SECOND_REPLY: Duration = Duration::from_secs(1);
/// 緊急着陸の後に着地を待つ。離着陸の途中で止めた後、高さで合わせるまでの待ちも同じ
const LAND_CONFIRM: Duration = Duration::from_secs(6);
/// 着地の確かめで `land` を送り直す間
const LAND_RETRY_WAIT: Duration = Duration::from_millis(500);
/// 離着陸の直後、状態パケットが追いつくまで「すでに着陸しています」で省かない
const STATE_CATCHUP: Duration = Duration::from_secs(2);
/// 状態パケットがこれだけ来なければ途絶。状態パケットの「新しさ」もこれで見る
const LINK_LOST_AFTER: Duration = Duration::from_secs(3);
/// 途絶えた・つながらない時に、自動で接続し直す間（前の試しが終わってから数える。1 回の試しは、
/// 応答が無いと `command` の 5.0 秒 × 2 かかる）。Wi-Fi が切れて戻った時に、口を開き直して受け直す
const RECONNECT_EVERY: Duration = Duration::from_secs(3);
/// 接近を解いてから手動の操作を送るまで（rc 0 が効くのを待つ）
const MANUAL_AFTER_CANCEL: Duration = Duration::from_millis(200);
/// 途絶と Keep-Alive を見る間隔
const WATCH_EVERY: Duration = Duration::from_millis(250);
/// 離陸と着地の高さを見る間隔
const HEIGHT_POLL: Duration = Duration::from_millis(200);
/// 状態パケットが来たかを見る間隔（接続の時）
const STATE_POLL: Duration = Duration::from_millis(50);
/// 前のコマンドの終わりを待つ上限（いちばん長く待つ着陸の 2 回分）
const BUSY_WAIT: Duration = Duration::from_secs(LAND_TIMEOUT.as_secs() * 2);
/// 終わる時に着地の確かめを待つ上限（着陸の送り直しを待ち切れる長さ）
const SHUTDOWN_LAND_WAIT: Duration = Duration::from_secs(LAND_TIMEOUT.as_secs() * 3);

/// エポックを進めた理由（記録の「…によりキャンセルされました」）のうち、緊急の物
pub(crate) const EMERGENCY_LAND_REASON: &str = "緊急着陸";
pub(crate) const EMERGENCY_STOP_REASON: &str = "モーターの緊急停止";

// ---- 判定

/// 高さ `h` がこれを超えたら浮いている（cm）
const AIRBORNE_HEIGHT_CM: i32 = 15;
/// `h` がこれ以下で、`tof` が無いか GROUNDED_TOF_CM 以下なら着地（cm）
const GROUNDED_HEIGHT_CM: i32 = 5;
const GROUNDED_TOF_CM: i32 = 30;
/// 応答がこの回数続けて欠けたら「応答なし」
const NO_REPLY_LIMIT: u32 = 2;

// ---- 安全（docs/behavior.md の「動きの上限と、止める時の送り方」）

/// これ未満の電池では離陸しない（%）
const MIN_BATTERY_TAKEOFF: i32 = 15;
/// これ未満の電池では宙返りしない（%。LLM の安全ルールにも同じ値を書く）
const MIN_BATTERY_FLIP: i32 = limits::MIN_BATTERY_FLIP as i32;
/// `emergency` を続けて送る回数と間隔（UDP の取りこぼし）
const EMERGENCY_REPEATS: u32 = 3;
const EMERGENCY_INTERVAL: Duration = Duration::from_millis(30);
/// 緊急着陸の `stop` から `land` まで
const EMERGENCY_LAND_GAP: Duration = Duration::from_millis(100);
/// 止まる時の rc 0 を続けて送る回数と間隔（UDP の取りこぼし）
const RC_ZERO_REPEATS: u32 = 3;
const RC_ZERO_INTERVAL: Duration = Duration::from_millis(40);

/// 接続の様子。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Connection {
    Disconnected,
    Connecting,
    Connected,
    Error,
}

/// 状態パケットの届き方（応答・映像とは別に見る）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LinkState {
    /// 未接続
    Offline,
    /// 状態パケットを一度も受けていない
    Unknown,
    /// 3.0 秒来ない
    Lost,
    Ok,
}

/// 制御の様子。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Control {
    Idle,
    /// 手動のコマンドの応答を待っている
    Manual,
    /// rc で動かしている（接近・追従）
    Tracking,
}

/// 機体の様子（`/api/status` の `drone` のうち、機体の分）。
#[derive(Debug, Clone, Serialize)]
pub struct Status {
    pub connection: Connection,
    /// 接続の番号（接続した時と、途絶えた時に増える。LLM の会話の記憶はこの番号の間だけ保つ）
    pub session: u64,
    pub error: Option<String>,
    pub link: LinkState,
    /// 応答が 2 回続けて欠けたら false（未接続なら null）
    pub responding: Option<bool>,
    pub flying: bool,
    pub executing: bool,
    pub battery: Option<i32>,
    pub height_cm: Option<i32>,
    pub tof_cm: Option<i32>,
    pub temperature_c: Option<f64>,
    pub flight_time_s: Option<i32>,
    pub video: video::VideoState,
    pub host: String,
    pub control: Control,
}

/// 止める操作の結果（`/api/stop`・`/api/land`・`/api/emergency_stop` の応答）。
#[derive(Debug, Clone, Serialize)]
pub struct Reply {
    pub ok: bool,
    pub message: String,
}

impl Reply {
    fn ok(message: impl Into<String>) -> Self {
        Self { ok: true, message: message.into() }
    }

    fn fail(message: impl Into<String>) -> Self {
        Self { ok: false, message: message.into() }
    }
}

/// 1 つのステップの結果（`results` の `status`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum StepStatus {
    /// 実行した
    Ok,
    /// 条件が合わず送らなかった（未接続・飛行中でない・数の上限を超えた など）
    Skipped,
    /// 形や値が使えなかった
    Rejected,
    /// 停止・緊急操作で取り消した
    Aborted,
    /// 送ったが失敗した、または安全の条件で断った
    Error,
}

impl StepStatus {
    /// LLM に渡す前回の結果の言葉（Python 版と同じ）。
    pub fn ja(self) -> &'static str {
        match self {
            Self::Ok => "成功",
            Self::Skipped => "スキップ",
            Self::Rejected => "却下",
            Self::Aborted => "キャンセル",
            Self::Error => "失敗",
        }
    }
}

/// 手動の操作の結果。`step` は実際に送った（収めた後の）操作。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub step: Manual,
    pub status: StepStatus,
    pub note: String,
}

impl Outcome {
    fn new(step: Manual, status: StepStatus, notes: &[String], extra: &str) -> Self {
        let note =
            notes.iter().map(String::as_str).chain([extra]).filter(|n| !n.is_empty()).collect::<Vec<_>>().join("／");
        Self { step, status, note }
    }
}

/// 機体との通信の誤り（文は画面と記録にそのまま出す）。
#[derive(Debug, Clone)]
pub struct DroneError(pub String);

impl std::fmt::Display for DroneError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// 機体。clone しても同じ物を指す。
#[derive(Clone)]
pub struct Drone(Arc<Shared>);

struct Shared {
    ends: Endpoints,
    /// 待ち時間の倍率（1.0。試験だけ縮める）
    scale: f64,
    events: Arc<EventLog>,
    video: Arc<VideoHub>,
    inner: Mutex<Inner>,
    /// エポック（止める操作で 1 増える）
    epoch: watch::Sender<u64>,
    link: Mutex<Option<Arc<Link>>>,
    /// 口を開き直すのは 1 本ずつ
    opening: tokio::sync::Mutex<()>,
    /// コマンドのロック（送る→応答待ちを 1 本ずつにする。応答の列もこの中）
    commands: tokio::sync::Mutex<commands::Commands>,
    replies: mpsc::UnboundedSender<String>,
    rc: Mutex<flight::RcGate>,
    receiver: Mutex<Option<video::Receiver>>,
    /// 着地の確かめ（同時に 1 本だけ）
    guard: Mutex<Option<JoinHandle<()>>>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
    closing: watch::Sender<bool>,
}

struct Inner {
    connection: Connection,
    error: Option<String>,
    /// 一度でもつながった（つなぎ直しの途中・失敗の後も、Keep-Alive と指示は機体へ送る）
    linked: bool,
    flying: bool,
    /// 飛行フラグを最後に変えた時刻
    flight_changed_at: Option<Instant>,
    session: u64,
    /// 最後にエポックを進めた理由（「停止の指示」など。記録の「…によりキャンセルされました」）
    cancel_reason: &'static str,
    executing: bool,
    manual: bool,
    battery_query: Option<i32>,
    last_tx: Option<Instant>,
    last_reply_at: Option<Instant>,
    no_reply: u32,
    state: Option<State>,
    state_at: Option<Instant>,
    link_warned: bool,
    /// 使う人が「接続する」を押した（押した後だけ、途絶えた・つながらない時に自動で接続し直す）
    wanted: bool,
    /// 次に自動で接続し直してよい時刻（前の試しが終わった時 + RECONNECT_EVERY）
    retry_at: Option<Instant>,
    /// 自動で接続し直している（知らせは、始めとつながった時だけ）
    retrying: bool,
}

impl Drone {
    /// config.toml の Tello の IP で作る（まだつながない）。見張りのタスクを始めるので、Tokio の中で呼ぶ。
    pub fn new(host: Ipv4Addr, events: Arc<EventLog>, video: Arc<VideoHub>) -> Self {
        Self::with(Endpoints::tello(host), 1.0, events, video)
    }

    fn with(ends: Endpoints, scale: f64, events: Arc<EventLog>, video: Arc<VideoHub>) -> Self {
        let (replies_tx, replies_rx) = mpsc::unbounded_channel();
        let shared = Arc::new(Shared {
            ends,
            scale,
            events,
            video,
            inner: Mutex::new(Inner {
                connection: Connection::Disconnected,
                error: None,
                linked: false,
                flying: false,
                flight_changed_at: None,
                session: 0,
                cancel_reason: "緊急操作",
                executing: false,
                manual: false,
                battery_query: None,
                last_tx: None,
                last_reply_at: None,
                no_reply: 0,
                state: None,
                state_at: None,
                link_warned: false,
                wanted: false,
                retry_at: None,
                retrying: false,
            }),
            epoch: watch::Sender::new(0),
            link: Mutex::new(None),
            opening: tokio::sync::Mutex::new(()),
            commands: tokio::sync::Mutex::new(commands::Commands::new(replies_rx)),
            replies: replies_tx,
            rc: Mutex::new(flight::RcGate::default()),
            receiver: Mutex::new(None),
            guard: Mutex::new(None),
            tasks: Mutex::new(Vec::new()),
            closing: watch::Sender::new(false),
        });
        Shared::spawn_watchers(&shared);
        Self(shared)
    }

    /// 接続を始める（裏で進む）。接続の途中なら何もせず false。この後は、つながらない・途絶えた時に
    /// RECONNECT_EVERY ごとに自動で接続し直す。
    pub fn connect(&self) -> bool {
        self.0.lock().wanted = true;
        self.0.start_connect(false)
    }

    /// いまの様子。
    pub fn status(&self) -> Status {
        let sh = &self.0;
        let tracking = sh.rc_active();
        let video = sh.video.state();
        let s = sh.lock();
        let state = s.state.clone().unwrap_or_default();
        let connected = s.connection == Connection::Connected;
        let link = match s.state_at {
            _ if !connected => LinkState::Offline,
            None => LinkState::Unknown,
            Some(t) if t.elapsed() > sh.wait(LINK_LOST_AFTER) => LinkState::Lost,
            Some(_) => LinkState::Ok,
        };
        Status {
            connection: s.connection,
            session: s.session,
            error: s.error.clone(),
            link,
            responding: connected.then_some(s.no_reply < NO_REPLY_LIMIT),
            flying: s.flying,
            executing: s.executing,
            battery: state.bat.or(s.battery_query),
            height_cm: state.h,
            tof_cm: state.tof,
            temperature_c: state.temperature(),
            flight_time_s: state.time,
            video,
            host: sh.ends.tello.ip().to_string(),
            control: if tracking {
                Control::Tracking
            } else if s.manual {
                Control::Manual
            } else {
                Control::Idle
            },
        }
    }

    /// いまのエポック。計画を立て始める時に読み、実行の前に変わっていないか見る。
    pub fn epoch(&self) -> u64 {
        self.0.epoch()
    }

    /// エポックが epoch から変わるまで待つ（考え中・実行待ちの計画を、止める操作ですぐ捨てるため）。
    pub async fn epoch_changed(&self, epoch: u64) {
        self.0.epoch_changed(epoch).await;
    }

    /// 取り消したステップの注記（「停止の指示によりキャンセルされました」など）。
    pub fn cancel_note(&self, what: &str) -> String {
        self.0.cancelled(what)
    }

    /// 最後に止めたのが緊急の操作（緊急着陸・モーター停止）か。
    pub fn cancelled_by_emergency(&self) -> bool {
        matches!(self.0.lock().cancel_reason, EMERGENCY_LAND_REASON | EMERGENCY_STOP_REASON)
    }

    /// 計画を実行している間 true（`/api/status` の `executing`。画面は「実行中」）。
    pub fn set_executing(&self, on: bool) {
        self.0.lock().executing = on;
    }

    /// 終わる時: 飛んでいれば緊急着陸を送り、着地の確かめを最大 45 秒待つ。状態パケットを見る部分は最後に止める。
    pub async fn shutdown(&self) {
        let sh = &self.0;
        // 飛行フラグは離陸を確かめてから立つので、離陸の途中（手動の操作の途中）と、高さで浮いている時も着陸させる
        let flying = {
            let s = sh.lock();
            s.flying || s.manual
        } || sh.is_airborne();
        if !flying {
            sh.cancel_rc().await;
        }
        // 着陸させる時は、rc 0 を待たずに緊急着陸（rc を止めてから stop → land。docs/behavior.md の緊急着陸と同じ順）
        if flying && sh.current_link().is_some() {
            tracing::info!("飛んでいるので、着陸させてから終わります（最大 {} 秒）", SHUTDOWN_LAND_WAIT.as_secs());
            self.emergency_land().await;
            let guard = sh.guard.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(guard) = guard
                && tokio::time::timeout(sh.wait(SHUTDOWN_LAND_WAIT), guard).await.is_err()
            {
                tracing::warn!("着地を確かめられないまま終わります。機体の様子を確かめてください");
            }
        }
        sh.closing.send_replace(true);
        for task in sh.tasks.lock().unwrap_or_else(|e| e.into_inner()).drain(..) {
            task.abort();
        }
        sh.stop_video().await;
        let link = sh.link.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(link) = link {
            link.close().await;
        }
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 待ち時間（試験では縮める）。
    fn wait(&self, d: Duration) -> Duration {
        if self.scale == 1.0 { d } else { d.mul_f64(self.scale) }
    }

    /// 画面の記録に出し、ログにも残す。
    fn emit(&self, kind: &str, message: impl Into<String>) {
        let message = message.into();
        if matches!(kind, "warn" | "error" | "emergency") {
            tracing::warn!("[{kind}] {message}");
        } else {
            tracing::info!("[{kind}] {message}");
        }
        self.events.add(kind, message, serde_json::Value::Null);
    }

    fn current_link(&self) -> Option<Arc<Link>> {
        self.link.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn epoch(&self) -> u64 {
        *self.epoch.borrow()
    }

    /// それより前の計画を全部捨てる。reason は記録に出す止めた理由（「停止の指示」など）。
    /// 返すのは、増やした時に手動の操作中だったか（同じロックの中で読む。増やした直後に、止められた操作の方が
    /// manual を false に戻すので、後から読むと stop を送り損ねる）。
    fn bump_epoch(&self, reason: &'static str) -> bool {
        // 飛行フラグを変える所と同じロックの中で増やす（止められた後の ok で、フラグを変えない）
        let mut s = self.lock();
        s.cancel_reason = reason;
        self.epoch.send_modify(|e| *e += 1);
        s.manual
    }

    fn cancelled(&self, what: &str) -> String {
        format!("{}により{what}", self.lock().cancel_reason)
    }

    async fn epoch_changed(&self, epoch: u64) {
        let mut rx = self.epoch.subscribe();
        let _ = rx.wait_for(|e| *e != epoch).await;
    }

    fn on_state(&self, state: State) {
        let mut s = self.lock();
        s.state = Some(state);
        s.state_at = Some(Instant::now());
    }

    /// 状態パケットが新しい（3.0 秒以内）。
    fn state_fresh(&self) -> bool {
        self.lock().state_at.is_some_and(|t| t.elapsed() <= self.wait(LINK_LOST_AFTER))
    }

    fn fresh_state(&self) -> Option<State> {
        if !self.state_fresh() {
            return None;
        }
        self.lock().state.clone()
    }

    /// 着地している: 状態パケットが新しく、`h` ≦ 5 cm で、`tof` が無いか ≦ 30 cm。
    fn is_grounded(&self) -> bool {
        self.fresh_state()
            .is_some_and(|s| s.h.is_some_and(|h| h <= GROUNDED_HEIGHT_CM) && s.tof.is_none_or(|t| t <= GROUNDED_TOF_CM))
    }

    /// since より後に届いた状態パケットで着地している（`land` を送る前の古い高さで「着地」としない）。
    fn is_grounded_since(&self, since: Instant) -> bool {
        self.lock().state_at.is_some_and(|t| t >= since) && self.is_grounded()
    }

    /// 浮いている: 状態パケットが新しく、`h` > 15 cm。
    fn is_airborne(&self) -> bool {
        self.fresh_state().is_some_and(|s| s.h.is_some_and(|h| h > AIRBORNE_HEIGHT_CM))
    }

    fn is_closing(&self) -> bool {
        *self.closing.borrow()
    }

    /// 途絶の見張りと Keep-Alive を始める（Drone が無くなったら止まる）。
    fn spawn_watchers(shared: &Arc<Self>) {
        let every = shared.wait(WATCH_EVERY);
        let weak = Arc::downgrade(shared);
        let ticker = move || {
            let mut tick = tokio::time::interval(every);
            tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
            tick
        };
        let link_watch = {
            let weak: Weak<Self> = weak.clone();
            let mut tick = ticker();
            tokio::spawn(async move {
                loop {
                    tick.tick().await;
                    match weak.upgrade() {
                        Some(sh) if !sh.is_closing() => {
                            sh.track_link();
                            sh.retry_connect();
                        }
                        _ => return,
                    }
                }
            })
        };
        let keepalive = {
            let mut tick = ticker();
            tokio::spawn(async move {
                loop {
                    tick.tick().await;
                    match weak.upgrade() {
                        Some(sh) if !sh.is_closing() => sh.keepalive_tick().await,
                        _ => return,
                    }
                }
            })
        };
        shared.tasks.lock().unwrap_or_else(|e| e.into_inner()).extend([link_watch, keepalive]);
    }

    /// 状態パケットが 3.0 秒来なければ、1 度だけ注意を出し、接続の番号を進める（LLM の会話の記憶を区切る）。
    fn track_link(&self) {
        let (recovered, lost) = {
            let mut s = self.lock();
            let fresh = s.state_at.is_some_and(|t| t.elapsed() <= self.wait(LINK_LOST_AFTER));
            if s.link_warned && fresh {
                s.link_warned = false;
                (true, false)
            } else if s.connection == Connection::Connected && s.state_at.is_some() && !fresh && !s.link_warned {
                s.link_warned = true;
                s.session += 1;
                (false, true)
            } else {
                (false, false)
            }
        };
        if recovered {
            self.emit("system", "機体との通信が回復しました");
        }
        if lost {
            self.emit("warn", "機体からの状態パケットが途絶えました（Wi-Fi 切断の可能性）");
        }
    }

    /// 一度つながっていて、最後に送ってから 8.0 秒以上なら `battery?` を送る（地上でも送る。
    /// 飛行中は自動着陸を防ぎ、地上では「映像は見えるのに命令が届かない」を、指示の前に見つける）。
    async fn keepalive_tick(&self) {
        let (linked, flying, due) = {
            let s = self.lock();
            (s.linked, s.flying, s.last_tx.is_none_or(|t| t.elapsed() >= self.wait(KEEPALIVE_INTERVAL)))
        };
        if !linked || !due {
            return;
        }
        // 別のコマンドを実行中なら、通信は続いている
        let Ok(mut c) = self.commands.try_lock() else {
            return;
        };
        match self.query_int(&mut c, "battery?").await {
            Ok(battery) => {
                self.lock().battery_query = Some(battery);
                // 地上で置いたままだと熱くなり、離陸を断られる・通信が切れる事がある。ログで後から追えるように
                if let Some(t) = self.fresh_state().and_then(|s| s.temperature()) {
                    tracing::debug!("機体: バッテリー {battery}%・温度 {t:.0} °C");
                }
            }
            Err(_) => {
                let count = self.lock().no_reply;
                // 飛行中は自動着陸が近いので 1 回目で、地上では「応答なし」と同じ回数で知らせる
                if count == if flying { 1 } else { NO_REPLY_LIMIT } {
                    let hint = if flying {
                        "飛行中の場合、Tello は 15 秒間コマンドが届かないと自動で着陸します。"
                    } else {
                        "Wi-Fi の電波状況と、機体の電源（地上で放置すると自動で切れます）を確認してください。"
                    };
                    self.emit("warn", format!("Tello がコマンドに応答していません。{hint}"));
                }
            }
        }
    }

    /// 接続を始める。auto は自動の接続し直し（途中と失敗を記録に出さない）。接続の途中なら何もせず false。
    fn start_connect(self: &Arc<Self>, auto: bool) -> bool {
        let was_connected = {
            let mut s = self.lock();
            if s.connection == Connection::Connecting {
                return false;
            }
            let was = s.connection == Connection::Connected;
            s.connection = Connection::Connecting;
            s.error = None;
            was
        };
        tokio::spawn(Arc::clone(self).connect_worker(was_connected, auto));
        true
    }

    /// 「接続する」を押した後で、つながらない・状態パケットが途絶えたままなら、RECONNECT_EVERY ごとに接続し直す。
    fn retry_connect(self: &Arc<Self>) {
        let announce = {
            let mut s = self.lock();
            let lost = s.state_at.is_some_and(|t| t.elapsed() > self.wait(LINK_LOST_AFTER));
            let broken = match s.connection {
                Connection::Error => true,
                Connection::Connected => lost,
                Connection::Disconnected | Connection::Connecting => return,
            };
            if !broken {
                // 知らせを出し直すのは、つながって状態パケットが戻ってから（command に答えても、戻らなければ続ける）
                s.retrying = false;
                return;
            }
            if !s.wanted || s.retry_at.is_some_and(|t| Instant::now() < t) {
                return;
            }
            !std::mem::replace(&mut s.retrying, true)
        };
        if announce {
            let every = RECONNECT_EVERY.as_secs();
            self.emit("system", format!("つながるまで、{every} 秒ごとに自動で接続し直します"));
        }
        self.start_connect(true);
    }

    async fn connect_worker(self: Arc<Self>, was_connected: bool, auto: bool) {
        // 思わぬ失敗（panic）でも「接続中」のまま固まらせない
        let steps = tokio::spawn(Arc::clone(&self).connect_steps(auto));
        let result = match steps.await {
            Ok(r) => r,
            Err(e) => {
                tracing::error!("接続の途中で止まりました: {e}");
                Err(DroneError("内部エラー".into()))
            }
        };
        self.lock().retry_at = Some(Instant::now() + self.wait(RECONNECT_EVERY));
        let Err(e) = result else {
            return;
        };
        {
            let mut s = self.lock();
            // つなぎ直しに失敗しても「接続済み」に戻す。「失敗」にすると Keep-Alive と指示が止まり、
            // 飛んでいる機体に着陸の指示も送れなくなる（通信の様子は link・responding で画面に出る）
            s.connection = if was_connected { Connection::Connected } else { Connection::Error };
            s.error = Some(e.0.clone());
        }
        if auto {
            tracing::debug!("自動の接続し直しは、つながりませんでした: {e}");
            return;
        }
        if was_connected {
            self.emit("error", format!("接続し直せませんでした: {e}  機体との通信は引き続き確かめます。"));
        } else {
            self.emit(
                "error",
                format!("接続に失敗しました: {e}  PC が Tello の Wi-Fi に接続されているか確認してください。"),
            );
        }
    }

    /// 接続: `command` → 状態パケットを待つ → `streamon` → `battery?` → 映像を受け始める。
    async fn connect_steps(self: Arc<Self>, auto: bool) -> Result<(), DroneError> {
        tracing::info!("Tello（{}）に接続します", self.ends.tello);
        if !auto {
            self.emit("system", "Tello に接続しています…");
        }
        let link = self.ensure_link().await?;
        {
            let mut c = self.commands.lock().await;
            self.send(&mut c, "command", CONNECT_TIMEOUT, CONNECT_ATTEMPTS).await?;
        }
        if !self.wait_for_state(self.wait(STATE_WAIT)).await {
            self.emit(
                "warn",
                "機体の状態パケット (UDP 8890) が届きません。PC のファイアウォールで AI.dro の受信が許可されているか確認してください。",
            );
        }
        let battery = {
            let mut c = self.commands.lock().await;
            if let Err(e) = self.send(&mut c, "streamon", CONNECT_TIMEOUT, CONNECT_ATTEMPTS).await {
                self.emit("warn", format!("映像ストリームを開始できませんでした: {e}"));
            }
            self.query_int(&mut c, "battery?").await.ok()
        };
        self.start_video(link.ip).await;
        // 途絶えた後の自動の接続し直しは、記録に出さない（戻ったら track_link が「回復しました」と言う。
        // 接続の番号も、途絶えた時に進めてある）
        let quiet = {
            let mut s = self.lock();
            let quiet = auto && s.linked;
            s.connection = Connection::Connected;
            s.linked = true;
            if !quiet {
                s.session += 1;
            }
            if battery.is_some() {
                s.battery_query = battery;
            }
            quiet
        };
        if !quiet {
            let suffix = battery.map(|b| format!("（バッテリー {b}%）")).unwrap_or_default();
            self.emit("system", format!("Tello に接続しました{suffix}"));
        }
        Ok(())
    }

    /// Tello への口を開く。手元の IP が前と同じなら、開いた物を使う（変わっていれば開き直す）。
    async fn ensure_link(self: &Arc<Self>) -> Result<Arc<Link>, DroneError> {
        let _one = self.opening.lock().await;
        let ip = link::local_ip_for(self.ends.tello);
        let old = {
            let mut slot = self.link.lock().unwrap_or_else(|e| e.into_inner());
            match slot.as_ref() {
                Some(current) if current.ip == ip => return Ok(Arc::clone(current)),
                _ => slot.take(),
            }
        };
        if let Some(old) = old {
            tracing::info!("Tello につながる口が変わったので、開き直します（{} → {ip}）", old.ip);
            old.close().await;
        }
        let weak = Arc::downgrade(self);
        let on_state = Arc::new(move |state: State| {
            if let Some(sh) = weak.upgrade() {
                sh.on_state(state);
            }
        });
        let link = Arc::new(Link::open(ip, &self.ends, self.replies.clone(), on_state).map_err(DroneError)?);
        tracing::info!(
            "Tello との口: この PC の {ip}（応答 {}・状態 {}）→ Tello {}",
            link.cmd_addr.port(),
            link.state_addr.port(),
            self.ends.tello
        );
        *self.link.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::clone(&link));
        Ok(link)
    }

    async fn wait_for_state(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if self.state_fresh() {
                return true;
            }
            tokio::time::sleep(self.wait(STATE_POLL)).await;
        }
        self.state_fresh()
    }

    /// 映像を受け始める（同じ口で受けていれば、そのまま）。
    async fn start_video(&self, ip: Ipv4Addr) {
        {
            let slot = self.receiver.lock().unwrap_or_else(|e| e.into_inner());
            if slot.as_ref().is_some_and(|r| r.ip == ip && r.is_running()) {
                return;
            }
        }
        self.stop_video().await;
        let bind = SocketAddrV4::new(ip, self.ends.video_port);
        match video::Receiver::start(bind, *self.ends.tello.ip(), Arc::clone(&self.video)) {
            Ok(r) => *self.receiver.lock().unwrap_or_else(|e| e.into_inner()) = Some(r),
            Err(e) => self.emit("warn", format!("映像を受けられません（UDP {bind}）: {e}")),
        }
    }

    async fn stop_video(&self) {
        let old = self.receiver.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(thread) = old.and_then(video::Receiver::stop) {
            let _ = tokio::task::spawn_blocking(move || thread.join()).await;
        }
    }
}

/// 秒の書き方（5.0 → "5"、1.5 → "1.5"）。
fn secs(d: Duration) -> String {
    let s = d.as_secs_f64();
    if s.fract() == 0.0 { format!("{s:.0}") } else { format!("{s}") }
}
