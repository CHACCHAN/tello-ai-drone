//! 操縦: 機体（tello）・映像（video）・見る部品（vision）・制御則（approach）・LLM（llm）をつなぐ。
//!
//! - `approach`: 接近・追従の 1 回を回すループ（見つけて指す・追う・深度・rc）
//! - `Tracking`: いまの接近・追従と最後の結果（画面の様子・LLM の状態の文）。始める・様子を出す
//! - `instruct`: AI の指示（/api/instruct）。考える → 実行する → 動いた後に確かめる

pub mod approach;
pub mod instruct;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use tokio::sync::watch;

use self::approach::{DroneBody, Locked, Missed, Parts, Target};
use crate::approach::{Level, Mode, Stop, StopKind, Telemetry};
use crate::limits;
use crate::llm;
use crate::tello::{Drone, StepStatus};
use crate::video::VideoHub;
use crate::web::events::EventLog;
/// 新しい接近・追従を始める前に、前のループが終わるのを待つ上限。ループは rc の持ち主でなくなると、次のフレーム
/// （追う 1 回は数十 ms）で終わる。これを超えるのは、推論が固まった時だけ
const PREVIOUS_STOP_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// 接近・追従（始める・止まった理由・画面の様子）。
pub struct Tracking {
    /// 見る部品（推論が無い時は None）
    parts: Option<Arc<Parts>>,
    /// 使えない理由（推論が無いなど）
    unavailable: Option<String>,
    drone: Drone,
    video: Arc<VideoHub>,
    events: Arc<EventLog>,
    /// 開いている画面（/ws/telemetry）の数。0 なら始めない（画面が閉じると止まる仕組みが、見ていない所で効かない）
    watchers: Arc<AtomicUsize>,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    next_id: u64,
    run: Option<Running>,
    last: Option<Last>,
}

struct Running {
    id: u64,
    mode: Mode,
    label: String,
    view: watch::Receiver<Option<Telemetry>>,
    /// ループが終わると true（次の接近は、これを待ってから追う部品を使う）
    ended: watch::Receiver<bool>,
}

/// 最後に止まった接近・追従。
#[derive(Debug, Clone)]
struct Last {
    label: String,
    kind: StopKind,
    message: String,
    progress: f64,
    elapsed_s: f64,
    /// 止まった時刻（UNIX 秒。画面の「何秒前」）
    at: f64,
    /// 止まった時刻（操作の後の確かめが、その指示の後に止まったかを見る）
    ended: Instant,
}

/// 接近・追従を始めた結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Start {
    /// 始めた（注記）
    Started(String),
    /// 始めなかった（状態と注記）。すでに目標の手前の時は `Ok`
    NotStarted(StepStatus, String),
    /// いまの映像で見つからなかった（LLM に探し直してもらえる）
    NotFound(String),
}

fn unix_now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

fn round(v: f64, digits: i32) -> f64 {
    let k = 10f64.powi(digits);
    (v * k).round() / k
}

fn what(mode: Mode) -> &'static str {
    if mode == Mode::Follow { "追従" } else { "接近" }
}

impl Tracking {
    pub fn new(
        parts: Option<Arc<Parts>>,
        unavailable: Option<String>,
        drone: Drone,
        video: Arc<VideoHub>,
        events: Arc<EventLog>,
        watchers: Arc<AtomicUsize>,
    ) -> Self {
        Self { parts, unavailable, drone, video, events, watchers, state: Mutex::new(State::default()) }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 使えない理由（使えれば None）。
    pub fn unavailable(&self) -> Option<&str> {
        self.parts.is_none().then(|| self.unavailable.as_deref().unwrap_or("推論の準備ができていません"))
    }

    pub fn active(&self) -> bool {
        self.lock().run.is_some()
    }

    fn watched(&self) -> bool {
        self.watchers.load(Ordering::SeqCst) > 0
    }

    /// 接近・追従を始める（見つけて指すまで待ち、ループは裏で回す）。epoch は計画を立て始めた時の値。
    pub async fn start(self: &Arc<Self>, target: Target, epoch: u64) -> Start {
        let what = what(target.mode);
        let refuse = |status, note: String| Start::NotStarted(status, note);
        if let Some((status, note)) = self.drone.refuse_tracking() {
            return refuse(status, note);
        }
        if !self.watched() {
            return refuse(
                StepStatus::Error,
                format!("操作画面との接続が無いため{what}を始めません（画面を開いたまま指示してください）"),
            );
        }
        let Some(parts) = self.parts.clone() else {
            let reason = self.unavailable().unwrap_or_default();
            return refuse(StepStatus::Error, format!("目標への接近は使えません: {reason}"));
        };
        if let Some(b) = self.drone.status().battery.filter(|b| *b < limits::MIN_BATTERY_APPROACH as i32) {
            let min = limits::MIN_BATTERY_APPROACH;
            return refuse(StepStatus::Error, format!("バッテリー {b}% では{what}を始めません（{min}% 以上が必要）"));
        }
        // 機体を動かす前の確かめ（手動の操作と同じ: 前のコマンドの終わりを待ち、通信を確かめる）
        if let Err((status, note)) = self.drone.ready_to_move(epoch).await {
            return refuse(status, note);
        }

        // rc の持ち主になる（前の接近・追従は取り消され、ホバリングする）。前のループが終わるまで待ってから、
        // 追う部品を使う（部品は 1 つ。前のループが使っている間に新しい目標で作り直すと、前のループが別の物の記憶で
        // 飛ぶ。新しい目標が見つからない時も、前の接近は続けない）
        let body = Arc::new(DroneBody::take(&self.drone));
        let previous = self.lock().run.as_ref().map(|r| r.ended.clone());
        if let Some(mut ended) = previous
            && tokio::time::timeout(PREVIOUS_STOP_WAIT, ended.wait_for(|e| *e)).await.is_err()
        {
            approach::Body::finish(&*body).await;
            return refuse(StepStatus::Error, format!("前の接近・追従が止まらないため、{what}を始めません"));
        }

        let latest = self.video.latest();
        let locked = {
            let (parts, target) = (Arc::clone(&parts), target.clone());
            tokio::task::spawn_blocking(move || approach::lock_on(&parts, &target, latest)).await
        };
        let missed = match locked {
            Ok(Ok(locked)) => Ok(locked),
            Ok(Err(Missed::NotFound(note))) => Err(Start::NotFound(note)),
            Ok(Err(Missed::Failed(note))) => Err(refuse(StepStatus::Error, note)),
            Err(e) => Err(refuse(StepStatus::Error, format!("目標を探せません: {e}"))),
        };
        let Locked { servo, seq, eyes, how } = match missed {
            Ok(locked) => locked,
            Err(start) => {
                approach::Body::finish(&*body).await;
                return start;
            }
        };
        // 大きな物（本棚・壁・ドアの全体）は、遠くても枠が停止ラインを超える。枠からは距離が分からないことを返す
        // （LLM が確かめで続きを決められるように）。追従は、近すぎれば下がるので始める
        let size = crate::approach::law::measure(servo.rect(), servo.frame_size(), None).size;
        if target.mode == Mode::Approach && size >= 1.0 {
            approach::Body::finish(&*body).await;
            return refuse(
                StepStatus::Ok,
                "目標の枠が停止ラインより大きいため、接近しませんでした（すでに手前にいるか、画面に収まらないほど大きな物で、\
                 枠の大きさからは距離が分かりません）"
                    .to_owned(),
            );
        }

        // rc の持ち主になってから、止められていないか・画面が閉じていないかを見る（逆だと、その間の停止を見落とす。
        // 画面が全部閉じた時の取り消しは、数を減らしてから来る）
        let cancelled = self.drone.epoch() != epoch;
        if cancelled || !self.watched() {
            approach::Body::finish(&*body).await;
            return if cancelled {
                refuse(StepStatus::Aborted, self.drone.cancel_note("キャンセルされました"))
            } else {
                refuse(StepStatus::Error, format!("操作画面との接続が切れたため{what}を始めませんでした"))
            };
        }
        let (view_tx, view) = watch::channel(Some(servo.telemetry(Instant::now())));
        let (ended_tx, ended) = watch::channel(false);
        let id = {
            let mut s = self.lock();
            s.next_id += 1;
            s.run = Some(Running { id: s.next_id, mode: target.mode, label: target.label.clone(), view, ended });
            s.next_id
        };
        tracing::info!("{what}を始めます: 「{}」（{}）", target.label, target.query);
        let started = Instant::now();
        let this = Arc::clone(self);
        let video = Arc::clone(&self.video);
        let (mode, label) = (target.mode, target.label.clone());
        tokio::spawn(async move {
            // ループを別のタスクで回し、panic しても終わりの片付け（様子・記録）をする。rc 0 は DroneBody の Drop が送る
            let run = tokio::spawn(approach::run(servo, seq, Arc::new(eyes), body, video, view_tx.clone()));
            let stop = run.await.unwrap_or_else(|e| {
                tracing::error!("{what}のループが止まりました: {e}");
                Stop::new(StopKind::Error, Level::Error, format!("{what}の途中で内部の誤りが起きたので、止めました"))
            });
            let progress = view_tx.borrow().as_ref().map_or(0.0, |t| t.progress);
            this.finished(id, mode, &label, stop, progress, started.elapsed().as_secs_f64());
            let _ = ended_tx.send(true);
        });
        Start::Started(format!("{how}目標を指し、{what}を始めました"))
    }

    /// LLM の状態の文に書く物: 接近・追従中なら、その様子。止まっていれば、最後に止まった訳。
    pub fn for_llm(&self) -> (Option<llm::Control>, Option<String>) {
        let s = self.lock();
        match &s.run {
            Some(r) => {
                let progress = r.view.borrow().as_ref().map(|t| round(t.progress, 2));
                (Some(llm::Control::Tracking { mode: r.mode, label: r.label.clone(), progress }), None)
            }
            None => (None, s.last.as_ref().map(|l| l.message.clone())),
        }
    }

    /// since より後に止まった接近・追従の訳（操作の後の確かめに書く）。
    pub fn stopped_since(&self, since: Instant) -> Option<String> {
        self.lock().last.as_ref().filter(|l| l.ended >= since).map(|l| l.message.clone())
    }

    /// ループが終わった: 最後の結果を残し、記録に出す（取り消しは、取り消した側が記録に出している）。
    fn finished(&self, id: u64, mode: Mode, label: &str, stop: Stop, progress: f64, elapsed_s: f64) {
        let what = what(mode);
        let stop = if stop.kind == StopKind::Cancelled {
            let kind = if self.drone.cancelled_by_emergency() { StopKind::Emergency } else { StopKind::Cancelled };
            Stop::new(kind, Level::System, self.drone.cancel_note(&format!("{what}をやめました")))
        } else {
            stop
        };
        tracing::info!("{what}を終えました（{:?}）: {}・到達率 {:.0}%", stop.kind, stop.message, progress * 100.0);
        {
            let mut s = self.lock();
            // 新しい接近に切り替わった後に終わった前の回は、様子を上書きしない
            if s.run.as_ref().is_some_and(|r| r.id != id) {
                return;
            }
            s.run = None;
            s.last = Some(Last {
                label: label.to_owned(),
                kind: stop.kind,
                message: stop.message.clone(),
                progress: round(progress, 3),
                elapsed_s: round(elapsed_s, 1),
                at: unix_now(),
                ended: Instant::now(),
            });
        }
        if !matches!(stop.kind, StopKind::Cancelled | StopKind::Emergency) {
            self.events.add(
                stop.level.as_str(),
                stop.message,
                json!({"reason": stop.kind, "label": label, "progress": round(progress, 3)}),
            );
        }
    }

    fn last_json(last: &Last, with_age: bool) -> Value {
        let mut v = json!({
            "label": last.label,
            "kind": last.kind,
            "message": last.message,
            "progress": last.progress,
            "elapsed_s": last.elapsed_s,
        });
        if with_age {
            v["ago_s"] = json!(round(unix_now() - last.at, 1));
        }
        v
    }

    /// 画面の様子（/ws/telemetry の servo）。枠は 0〜1 の座標。
    pub fn telemetry(&self) -> Value {
        let s = self.lock();
        let last = s.last.as_ref().map(|l| Self::last_json(l, true));
        match s.run.as_ref().and_then(|r| r.view.borrow().clone()) {
            Some(t) => {
                let mut v = serde_json::to_value(t).unwrap_or(Value::Null);
                v["last"] = last.unwrap_or(Value::Null);
                v
            }
            None => json!({"active": false, "last": last}),
        }
    }

    /// 短いまとめ（/api/status の tracking と、LLM の状態の文）。
    pub fn summary(&self) -> Value {
        let s = self.lock();
        let last = s.last.as_ref().map(|l| {
            let mut v = Self::last_json(l, false);
            if let Some(o) = v.as_object_mut() {
                o.remove("elapsed_s");
            }
            v
        });
        match &s.run {
            Some(r) => {
                let progress = r.view.borrow().as_ref().map(|t| round(t.progress, 2));
                json!({"active": true, "mode": r.mode, "label": r.label, "progress": progress, "last": last})
            }
            None => json!({"active": false, "mode": null, "label": null, "progress": null, "last": last}),
        }
    }
}
