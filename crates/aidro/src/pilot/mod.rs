//! 操縦: 機体（tello）・映像（video）・見る部品（vision）・制御則（approach）をつなぐ。
//!
//! - `approach`: 接近・追従の 1 回を回すループ（見つけて指す・追う・深度・rc）
//! - `Tracking`: いまの接近・追従と最後の結果（画面の様子・LLM の状態の文）。始める・様子を出す

pub mod approach;

use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use tokio::sync::watch;

use self::approach::{DroneBody, Locked, Parts, Target};
use crate::approach::{Level, Mode, Stop, StopKind, Telemetry};
use crate::limits;
use crate::tello::{Drone, StepStatus};
use crate::video::VideoHub;
use crate::web::events::EventLog;

/// 接近・追従（始める・止まった理由・画面の様子）。
pub struct Tracking {
    /// 見る部品（推論が無い時は None）
    parts: Option<Arc<Parts>>,
    /// 使えない理由（推論が無いなど）
    unavailable: Option<String>,
    drone: Drone,
    video: Arc<VideoHub>,
    events: Arc<EventLog>,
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
}

/// 最後に止まった接近・追従。
#[derive(Debug, Clone)]
struct Last {
    label: String,
    kind: StopKind,
    message: String,
    progress: f64,
    elapsed_s: f64,
    /// 止まった時刻（UNIX 秒）
    at: f64,
}

fn unix_now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

fn round(v: f64, digits: i32) -> f64 {
    let k = 10f64.powi(digits);
    (v * k).round() / k
}

impl Tracking {
    pub fn new(
        parts: Option<Arc<Parts>>,
        unavailable: Option<String>,
        drone: Drone,
        video: Arc<VideoHub>,
        events: Arc<EventLog>,
    ) -> Self {
        Self { parts, unavailable, drone, video, events, state: Mutex::new(State::default()) }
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

    /// 接近・追従を始める（見つけて指すまで待ち、ループは裏で回す）。epoch は計画を立て始めた時の値。
    /// 返すのはステップの結果（状態と注記）。
    pub async fn start(self: &Arc<Self>, target: Target, epoch: u64) -> (StepStatus, String) {
        let what = if target.mode == Mode::Follow { "追従" } else { "接近" };
        let Some(parts) = self.parts.clone() else {
            return (
                StepStatus::Error,
                format!("目標への接近は使えません: {}", self.unavailable().unwrap_or_default()),
            );
        };
        let battery = self.drone.status().battery;
        if let Some(b) = battery.filter(|b| *b < limits::MIN_BATTERY_APPROACH as i32) {
            let min = limits::MIN_BATTERY_APPROACH;
            return (StepStatus::Error, format!("バッテリー {b}% では{what}を始めません（{min}% 以上が必要）"));
        }
        // 機体を動かす前の確かめ（手動の操作と同じ: 接続・飛行中・通信）
        if let Err((status, note)) = self.drone.ready_to_move(epoch).await {
            return (status, note);
        }

        let latest = self.video.latest();
        let locked = {
            let (parts, target) = (Arc::clone(&parts), target.clone());
            tokio::task::spawn_blocking(move || approach::lock_on(&parts, &target, latest)).await
        };
        let Locked { servo, seq, eyes, how } = match locked {
            Ok(Ok(locked)) => locked,
            Ok(Err(reason)) => return (StepStatus::Error, reason),
            Err(e) => return (StepStatus::Error, format!("目標を探せません: {e}")),
        };
        // 大きな物（本棚・壁・ドアの全体）は、遠くても枠が停止ラインを超える。枠からは距離が分からないことを返す
        // （LLM が確かめで続きを決められるように）。追従は、近すぎれば下がるので始める
        let size = crate::approach::law::measure(servo.rect(), servo.frame_size(), None).size;
        if target.mode == Mode::Approach && size >= 1.0 {
            return (
                StepStatus::Ok,
                "目標の枠が停止ラインより大きいため、接近しませんでした（すでに手前にいるか、画面に収まらないほど大きな物で、\
                 枠の大きさからは距離が分かりません）"
                    .to_owned(),
            );
        }

        // rc の持ち主になってから、止められていないかを見る（逆だと、その間の停止を見落とす）
        let body = Arc::new(DroneBody::take(&self.drone));
        if self.drone.epoch() != epoch {
            approach::Body::finish(&*body).await;
            return (StepStatus::Aborted, self.drone.cancel_note("キャンセルされました"));
        }
        let (view_tx, view) = watch::channel(Some(servo.telemetry(Instant::now())));
        let id = {
            let mut s = self.lock();
            s.next_id += 1;
            s.run = Some(Running { id: s.next_id, mode: target.mode, label: target.label.clone(), view });
            s.next_id
        };
        tracing::info!("{what}を始めます: 「{}」（{}）", target.label, target.query);
        let started = Instant::now();
        let this = Arc::clone(self);
        let video = Arc::clone(&self.video);
        let (mode, label) = (target.mode, target.label.clone());
        tokio::spawn(async move {
            let stop = approach::run(servo, seq, Arc::new(eyes), body, video, view_tx.clone()).await;
            let progress = view_tx.borrow().as_ref().map_or(0.0, |t| t.progress);
            this.finished(id, mode, &label, stop, progress, started.elapsed().as_secs_f64());
        });
        (StepStatus::Ok, format!("{how}目標を指し、{what}を始めました"))
    }

    /// ループが終わった: 最後の結果を残し、記録に出す（取り消しは、取り消した側が記録に出している）。
    fn finished(&self, id: u64, mode: Mode, label: &str, stop: Stop, progress: f64, elapsed_s: f64) {
        let what = if mode == Mode::Follow { "追従" } else { "接近" };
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
