//! AI の指示（/api/instruct）: LLM が計画を立て（映像を見るかも LLM が決める）、1 つずつ実行し、動いた後に裏で確かめる。
//!
//! 決まりは docs/behavior.md の「LLM とのやり取り」「LLM の出力を確かめる」「機体の様子で断る」。
//! - 指示は 1 件ずつ。処理中に来た発話は、止めてほしい発話かだけを LLM に聞く（違えば 409）。
//! - 実行は、計画を立て始めた時のエポックで取り消す（停止・緊急操作・画面の切断で、残りは動かない）。
//! - 1 つの指示は別のタスクで回す（画面が閉じて HTTP の待ちが捨てられても、送りかけの操作を途中で放らない）。
//! - 目標は、まず物体検出（YOLO-World）で探す。見つからなければ、LLM に、いまの映像で探し直してもらう。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::{Mutex as AsyncMutex, watch};

use super::approach::{Hint, SNAPSHOT_MAX_AGE, Target};
use super::{Start, Tracking};
use crate::approach::{APPROACH_MAX, FOLLOW_MAX, Rect};
use crate::config;
use crate::limits;
use crate::llm::{self, Agent, Box1000, Camera, Command, ErrorKind, Image, Plan, RejectKind};
use crate::tello::{self, Connection, Drone, Manual, StepStatus};
use crate::video::{Frame, Snapshot, VideoHub};
use crate::web::events::EventLog;

/// 動いた後、映像を見る前に待つ（揺れが収まってから見る。Python 版の RELOCATE_SETTLE_S）
const SETTLE: Duration = Duration::from_secs(1);
/// 操作の後の確かめで、機体が止まったかを見に行く間隔（内部の作り）
const STILL_POLL: Duration = Duration::from_millis(200);
/// CLI の LLM が使えない間、使えるようになったかを見直す間隔（ログインし直せば、起動し直さずに使える）
const LLM_RECHECK: Duration = Duration::from_secs(15);
/// 処理中の発話で止めた時の考え（画面の「AI の考え」）
const STOPPED_THOUGHT: &str = "前の指示の処理中に、止めてほしいという発話だと判断したので、止めました。";

/// 操作の後の確かめで、機体が止まるのを待つ上限: 接近・追従の長い方 + 操作 1 回分（max(60, 180) + 12 = 192 秒）
fn still_max() -> Duration {
    APPROACH_MAX.max(FOLLOW_MAX) + tello::MOVE_TIMEOUT
}

/// 1 つのステップの結果（`results` の 1 件。記録の `command` の data も同じ形）。
#[derive(Debug, Clone, Serialize)]
pub struct StepResult {
    /// SDK の名前（`forward`・`approach_target` など。断った物は LLM が返したまま）
    pub action: String,
    /// 収めた後の量・宙返りの向き・目標の名前
    pub value: Value,
    /// LLM が返した量（接近・追従は `[ymin, xmin, ymax, xmax]` か null）
    pub requested: Value,
    pub status: StepStatus,
    pub note: String,
    /// 画面に出す名前（「前進 50cm」など）
    pub label: String,
    /// 接近・追従を始めた（後ろのステップは動かさない）
    #[serde(skip)]
    started: bool,
    /// 機体が動く操作（離着陸・移動・回転・宙返り）。成功したら、LLM が見た画像と視点が変わる
    #[serde(skip)]
    moves: bool,
    /// 動いた後に、指示どおりになったかを確かめる操作（移動・回転・接近・追従）
    #[serde(skip)]
    checked: bool,
}

impl StepResult {
    fn new(step: &llm::Step, status: StepStatus, note: &str) -> Self {
        let c = &step.command;
        Self {
            action: c.action().to_owned(),
            value: c.value(),
            requested: step.requested.clone(),
            status,
            note: join(&step.note, note),
            label: c.label(),
            started: false,
            moves: false,
            checked: matches!(c, Command::Move { .. } | Command::Rotate { .. } | Command::Target(_)),
        }
    }

    /// 断った 1 件（LLM が返したままの形から）。
    fn refused(item: &llm::Rejected, status: StepStatus, note: String) -> Self {
        let action = item.command.get("action").and_then(Value::as_str).unwrap_or_default().trim().to_lowercase();
        let requested = ["amount", "value"].iter().find_map(|k| item.command.get(*k)).cloned().unwrap_or(Value::Null);
        Self {
            label: action_label(&action),
            action,
            value: Value::Null,
            requested,
            status,
            note,
            started: false,
            moves: false,
            checked: false,
        }
    }

    fn outcome(&self) -> llm::Outcome<'_> {
        let target = matches!(self.action.as_str(), "approach_target" | "follow_target");
        llm::Outcome {
            label: &self.label,
            status: self.status,
            note: &self.note,
            target_not_started: target && !self.started,
        }
    }
}

/// 断った件の名前（Python 版の ACTION_LABELS）。
fn action_label(action: &str) -> String {
    let name = match action {
        "takeoff" => "離陸",
        "land" => "着陸",
        "manual_move" => "移動",
        "approach_target" => "目標へ接近",
        "follow_target" => "目標についていく",
        "stop_action" => "停止",
        "flip" => "宙返り",
        "none" => "観察のみ",
        "up" => "上昇",
        "down" => "下降",
        "left" => "左へ移動",
        "right" => "右へ移動",
        "forward" => "前進",
        "back" => "後退",
        "cw" => "右回転",
        "ccw" => "左回転",
        "" => "?",
        other => other,
    };
    name.to_owned()
}

fn join(a: &str, b: &str) -> String {
    [a, b].iter().filter(|n| !n.is_empty()).copied().collect::<Vec<_>>().join("／")
}

/// 結果の 1 行（次の指示の状態の文と、操作の後の確かめに書く）。
fn summarize(results: &[StepResult]) -> String {
    llm::summarize(results.iter().map(StepResult::outcome))
}

/// 何が起きたかを LLM に話してもらうか: 失敗した・断られた操作がある時と、何も動かずに見送っただけの時
/// （未接続など）。動いた後の残りを見送っただけ（接近を始めた後・数の上限）・止めるボタンで取り消した時は話さない。
fn needs_explaining(results: &[StepResult]) -> bool {
    let any = |s: StepStatus| results.iter().any(|r| r.status == s);
    any(StepStatus::Error) || any(StepStatus::Rejected) || (!any(StepStatus::Ok) && any(StepStatus::Skipped))
}

/// 動いた後に確かめるか（確かめる操作のどれかが成功した）。
fn needs_check(results: &[StepResult]) -> bool {
    llm::VERIFY_ROUNDS > 0 && results.iter().any(|r| r.status == StepStatus::Ok && r.checked)
}

/// 指示の答え（`/api/instruct` の 200）。
#[derive(Debug, Serialize)]
pub struct Done {
    pub ok: bool,
    pub thought: String,
    pub reply: String,
    /// LLM が映像を見て決めたか（画面は、見ていなければ「映像を見ずに判断」を添える）
    pub used_image: bool,
    pub results: Vec<StepResult>,
    /// 断った物（`{command, reason}`）。同じ物は results にも `rejected`・`skipped` で入る
    pub rejected: Vec<Value>,
    /// 処理中の発話で止めた時の、停止の結果
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stopped: Option<tello::Reply>,
}

/// 指示を受けなかった・LLM が答えなかった。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused {
    pub code: Code,
    /// 画面に出す文
    pub error: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Code {
    /// 指示が空（400）
    Empty,
    /// 前の指示を処理中で、止めてほしい発話でもない（409）
    Busy,
    /// LLM が答えなかった・読めない答え（502）
    Failed,
    /// LLM が使えない（未設定・CLI が無い・ログインしていない。503）
    Unavailable,
    /// 思わぬ誤り（500）
    Internal,
}

impl Code {
    pub fn http(self) -> u16 {
        match self {
            Self::Empty => 400,
            Self::Busy => 409,
            Self::Failed => 502,
            Self::Unavailable => 503,
            Self::Internal => 500,
        }
    }
}

impl Refused {
    fn new(code: Code, error: impl Into<String>) -> Self {
        Self { code, error: error.into() }
    }
}

/// LLM に聞く事。
enum Ask<'a> {
    /// 使う人の指示
    Instruction(&'a str),
    /// 動いた後の確かめ（記憶に残さない）
    Verify { round: u32, instruction: &'a str, outcome: &'a str },
}

/// 計画を実行している間、機体の様子を「実行中」にする（途中で落ちても戻す）。
struct Executing<'a>(&'a Drone);

impl<'a> Executing<'a> {
    fn new(drone: &'a Drone) -> Self {
        drone.set_executing(true);
        Self(drone)
    }
}

impl Drop for Executing<'_> {
    fn drop(&mut self) {
        self.0.set_executing(false);
    }
}

/// 指示の番（gate）を持っている間、busy を立てる。
struct Held<'a> {
    _gate: tokio::sync::MutexGuard<'a, ()>,
    busy: &'a AtomicBool,
}

impl<'a> Held<'a> {
    fn new(gate: tokio::sync::MutexGuard<'a, ()>, busy: &'a AtomicBool) -> Self {
        busy.store(true, Ordering::SeqCst);
        Self { _gate: gate, busy }
    }
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        self.busy.store(false, Ordering::SeqCst);
    }
}

/// AI の指示を受ける所。
pub struct Pilot {
    agent: Agent,
    llm_config: config::Llm,
    /// LLM を使えるか（起動の時に確かめ、使えない間は見直す）
    status: Mutex<llm::Status>,
    drone: Drone,
    video: Arc<VideoHub>,
    tracking: Arc<Tracking>,
    events: Arc<EventLog>,
    /// 指示は 1 件ずつ（考える・実行する・確かめるの間持つ）
    gate: AsyncMutex<()>,
    /// gate を持っている間 true（画面の `busy`。gate を試しに取って見ると、同時に来た指示が取れなくなる）
    busy: AtomicBool,
    /// 指示の番号。新しい指示が来たら増え、前の指示の確かめをやめさせる
    turn: watch::Sender<u64>,
    /// 確かめで考えている間 true（その間に来た指示は、確かめをやめさせて、ふつうに処理する）
    verifying: AtomicBool,
    /// 揺れが収まるまで待つ長さ（SETTLE。試験だけ縮める）
    settle: Duration,
}

impl Pilot {
    pub fn new(
        config: &config::Llm,
        status: llm::Status,
        drone: Drone,
        video: Arc<VideoHub>,
        tracking: Arc<Tracking>,
        events: Arc<EventLog>,
    ) -> Arc<Self> {
        Self::with(Agent::new(config), config.clone(), status, drone, video, tracking, events, SETTLE)
    }

    #[allow(clippy::too_many_arguments)]
    fn with(
        agent: Agent,
        llm_config: config::Llm,
        status: llm::Status,
        drone: Drone,
        video: Arc<VideoHub>,
        tracking: Arc<Tracking>,
        events: Arc<EventLog>,
        settle: Duration,
    ) -> Arc<Self> {
        let pilot = Arc::new(Self {
            agent,
            llm_config,
            status: Mutex::new(status),
            drone,
            video,
            tracking,
            events,
            gate: AsyncMutex::new(()),
            busy: AtomicBool::new(false),
            turn: watch::Sender::new(0),
            verifying: AtomicBool::new(false),
            settle,
        });
        pilot.watch_llm();
        pilot
    }

    fn status(&self) -> std::sync::MutexGuard<'_, llm::Status> {
        self.status.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// LLM を使えない理由（使えれば None）。
    pub fn unavailable(&self) -> Option<String> {
        let s = self.status();
        (!s.available).then(|| s.reason.clone().unwrap_or_else(|| "AI（LLM）を使えません".to_owned()))
    }

    /// `/api/status` の `agent`。
    pub fn agent_json(&self) -> Value {
        let s = self.status();
        json!({
            "model": s.label,
            "available": s.available,
            "reason": s.reason,
            "busy": self.busy.load(Ordering::SeqCst),
        })
    }

    /// CLI の LLM が使えない間、使えるようになったかを見直す（API は .env を直して起動し直す）。
    fn watch_llm(self: &Arc<Self>) {
        if self.llm_config.backend == config::Backend::Api {
            return;
        }
        let pilot = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(LLM_RECHECK).await;
                let Some(this) = pilot.upgrade() else { return };
                if this.unavailable().is_none() {
                    continue;
                }
                let status = llm::check(&this.llm_config).await;
                if status.available {
                    tracing::info!("{} を使えるようになりました", status.label);
                    this.events.add("system", format!("{} を使えるようになりました", status.label), Value::Null);
                }
                *this.status() = status;
            }
        });
    }

    /// LLM の誤り: 記録に出し、使えない誤りなら使えない様子にする。
    fn llm_failed(&self, prefix: &str, e: &llm::Error) -> Refused {
        let error = format!("{prefix}{e}");
        tracing::warn!("{error}");
        self.events.add("error", &error, Value::Null);
        if e.kind == ErrorKind::Unavailable {
            let mut s = self.status();
            s.available = false;
            s.reason = Some(e.to_string());
            return Refused::new(Code::Unavailable, error);
        }
        Refused::new(Code::Failed, error)
    }

    /// 指示を 1 つ処理する（考えて、実行し終わるまで待つ。接近・追従は始めたら返す）。
    pub async fn instruct(self: &Arc<Self>, text: &str, voice: bool) -> Result<Done, Refused> {
        let text: String = text.trim().chars().take(limits::INSTRUCTION_MAX_CHARS).collect();
        if text.is_empty() {
            return Err(Refused::new(Code::Empty, "指示が空です"));
        }
        if let Some(reason) = self.unavailable() {
            return Err(Refused::new(Code::Unavailable, reason));
        }
        let this = Arc::clone(self);
        match tokio::spawn(async move { this.handle(&text, voice).await }).await {
            Ok(answer) => answer,
            Err(e) => {
                tracing::error!("指示の処理が途中で止まりました: {e}");
                Err(Refused::new(Code::Internal, "サーバー内部エラーが発生しました"))
            }
        }
    }

    async fn handle(self: &Arc<Self>, text: &str, voice: bool) -> Result<Done, Refused> {
        let source = if voice { "voice" } else { "text" };
        // 前の指示の確かめをやめさせる
        self.turn.send_modify(|n| *n += 1);
        let my_turn = *self.turn.borrow();
        let gate = match self.gate.try_lock() {
            Ok(gate) => Held::new(gate, &self.busy),
            // 確かめで考えている最中（機体は止まっている）: 番号を進めたので、確かめはすぐやめる。空くのを待って、ふつうに処理する
            Err(_) if self.verifying.load(Ordering::SeqCst) => {
                match tokio::time::timeout(self.agent.timeout(), self.gate.lock()).await {
                    Ok(gate) => Held::new(gate, &self.busy),
                    Err(_) => return self.interrupt(text, source).await,
                }
            }
            Err(_) => return self.interrupt(text, source).await,
        };

        let epoch = self.drone.epoch(); // 考えている間に止められたら、この計画は実行しない
        self.events.add("user", text, json!({"source": source}));
        let s = self.drone.status();
        tracing::info!(
            "指示（{source}）: {text}  [接続 {:?}・飛行 {}・link {:?}・制御 {:?}]",
            s.connection,
            s.flying,
            s.link,
            s.control
        );
        let (plan, seen) = self.think(&Ask::Instruction(text)).await.map_err(|e| self.llm_failed("", &e))?;
        let used_image = seen.is_some();
        if !plan.thought.is_empty() {
            self.events.add("thought", &plan.thought, json!({"image": used_image}));
        }
        if !plan.reply.is_empty() {
            self.events.add("reply", &plan.reply, Value::Null);
        }
        let started = Instant::now();
        let results = self.execute(&plan, epoch, seen.as_ref()).await;
        let summary = summarize(&results);
        tracing::info!("実行結果: {summary}");
        self.agent.record_outcome(summary.clone());
        // 失敗した・断られた: 先に言った返事（「離陸するよ」など）のままにせず、何が起きたかを LLM に話してもらう
        let reply = match self.explain(text, &results, &summary, epoch, my_turn).await {
            Some(explained) => explained,
            None => plan.reply,
        };
        drop(gate);
        if needs_check(&results) {
            // 動きが終わってから、結果を確かめる（この答えは先に返す。接近・追従は裏で続いている）
            let this = Arc::clone(self);
            let instruction = text.to_owned();
            tokio::spawn(async move { this.verify_loop(instruction, epoch, my_turn, summary, started).await });
        }
        Ok(Done {
            ok: true,
            thought: plan.thought,
            reply,
            used_image,
            rejected: plan.rejected.iter().map(|r| json!({"command": r.command, "reason": r.reason})).collect(),
            results,
            stopped: None,
        })
    }

    /// 前の指示の処理中に届いた発話: 止めてほしい発話かを LLM に聞き（決まった言葉では決めない）、そうならその場で止める。
    async fn interrupt(&self, text: &str, source: &str) -> Result<Done, Refused> {
        self.events.add("user", text, json!({"source": source}));
        let started = Instant::now();
        let judged = self
            .agent
            .judge_stop(text)
            .await
            .map_err(|e| self.llm_failed("止めるかどうかを判断できませんでした: ", &e))?;
        let seconds = started.elapsed().as_secs_f64();
        let verdict = if judged.stop { "止める" } else { "止めない" };
        tracing::info!("処理中の発話（{source}・{seconds:.1} 秒）: {text} → {verdict}");
        if !judged.stop {
            self.events.add("system", "前の指示を処理中のため、この指示は受け付けませんでした", Value::Null);
            return Err(Refused::new(Code::Busy, "前の指示を処理中です。少し待ってからもう一度どうぞ"));
        }
        let stopped = self.drone.stop_motion(&format!("「{text}」により接近をやめ、ホバリングします")).await;
        let reply = match (stopped.ok, judged.reply.is_empty()) {
            (false, _) => stopped.message.clone(),
            (true, true) => "止まります。".to_owned(),
            (true, false) => judged.reply,
        };
        self.events.add("reply", &reply, Value::Null);
        Ok(Done {
            ok: true,
            thought: STOPPED_THOUGHT.to_owned(),
            reply,
            used_image: false,
            results: Vec::new(),
            rejected: Vec::new(),
            stopped: Some(stopped),
        })
    }

    /// LLM の状態の文に書く、機体の様子。
    fn llm_state(&self) -> llm::State {
        let s = self.drone.status();
        let (tracking, last_tracking) = self.tracking.for_llm();
        let control = match tracking {
            Some(c) => c,
            None if s.control == tello::Control::Manual || s.executing => llm::Control::Manual,
            None => llm::Control::Idle,
        };
        llm::State {
            session: s.session,
            connected: s.connection == Connection::Connected,
            flying: s.flying,
            battery: s.battery.and_then(|b| u32::try_from(b).ok()),
            height_cm: s.height_cm,
            control,
            last_tracking,
            tracking_unavailable: self.tracking.unavailable().map(str::to_owned),
        }
    }

    async fn ask(&self, ask: &Ask<'_>, camera: Camera<'_>) -> Result<Plan, llm::Error> {
        let state = self.llm_state();
        match *ask {
            Ask::Instruction(text) => self.agent.think(text, &state, camera, true).await,
            Ask::Verify { round, instruction, outcome } => {
                self.agent.verify(round, instruction, outcome, &state, camera).await
            }
        }
    }

    /// 失敗した・断られた操作があれば（何も動かずに見送っただけの時も）、何が起きたかを LLM に話してもらい、
    /// 画面の返事にする（記録にも足す）。止めるボタンで取り消した時・全部うまくいった時・動いた後の残りを見送っただけ
    /// （接近を始めた後など）の時は None。LLM が答えない時と、待つ間に止められた・次の指示が来た時も None。
    /// 待つ間は「確かめ中」と同じ扱いにし、次の指示は、これをやめさせてから受ける。
    async fn explain(
        &self,
        instruction: &str,
        results: &[StepResult],
        summary: &str,
        epoch: u64,
        my_turn: u64,
    ) -> Option<String> {
        if !needs_explaining(results) || !self.current(epoch, my_turn) {
            return None;
        }
        let state = self.llm_state();
        self.verifying.store(true, Ordering::SeqCst);
        let answer = tokio::select! {
            answer = self.agent.explain(instruction, summary, &state, self.video.fresh().is_some()) => Some(answer),
            () = self.superseded(epoch, my_turn) => None,
        };
        self.verifying.store(false, Ordering::SeqCst);
        match answer? {
            Ok(reply) if !reply.trim().is_empty() && self.current(epoch, my_turn) => {
                self.events.add("reply", &reply, json!({"trouble": true}));
                Some(reply)
            }
            Ok(_) => None,
            Err(e) => {
                tracing::warn!("失敗の説明を LLM に作ってもらえませんでした: {e}");
                None
            }
        }
    }

    /// まず映像なしで聞き、LLM が見たいと言った時（look）だけ、いちばん新しい映像を付けて聞き直す。
    /// 返す Snapshot は LLM が見た 1 枚（見ていなければ None。見ていない画像の枠で接近を始めない）。
    async fn think(&self, ask: &Ask<'_>) -> Result<(Plan, Option<Snapshot>), llm::Error> {
        let camera = if self.video.fresh().is_some() { Camera::Available } else { Camera::Missing };
        let plan = self.ask(ask, camera).await?;
        if !plan.look {
            return Ok((plan, None));
        }
        let snap = self.video.llm_snapshot(); // 見ると決めた時の、いちばん新しい映像
        let camera = snap.as_ref().map_or(Camera::Missing, |s| Camera::Attached(Image { jpeg: &s.jpeg }));
        let plan = self.ask(ask, camera).await?;
        Ok((plan, snap))
    }

    /// 計画を順に実行する。seen は LLM が見た 1 枚（接近の枠はこの画像の座標）。機体が動いた後は使わない。
    async fn execute(&self, plan: &Plan, epoch: u64, seen: Option<&Snapshot>) -> Vec<StepResult> {
        let _executing = Executing::new(&self.drone);
        let mut results = Vec::with_capacity(plan.commands.len() + plan.rejected.len());
        let (mut halted, mut moved, mut approaching) = (false, false, false);
        for step in &plan.commands {
            let result = if self.drone.epoch() != epoch {
                StepResult::new(step, StepStatus::Aborted, &self.drone.cancel_note("キャンセルされました"))
            } else if halted {
                StepResult::new(step, StepStatus::Skipped, "前のステップが失敗したため実行しません")
            } else if approaching {
                StepResult::new(step, StepStatus::Skipped, "目標への接近を始めたため実行しません（次の指示を待ちます）")
            } else {
                self.run_step(step, epoch, seen, moved).await
            };
            if result.status == StepStatus::Ok {
                moved |= result.moves;
                approaching |= result.started;
            }
            halted |= matches!(result.status, StepStatus::Error | StepStatus::Rejected | StepStatus::Aborted);
            self.emit(&result);
            results.push(result);
        }
        for item in &plan.rejected {
            let (status, note) = match item.kind {
                RejectKind::Invalid => (StepStatus::Rejected, item.reason.clone()),
                RejectKind::AfterInvalid => (StepStatus::Skipped, "前のステップが失敗したため実行しません".to_owned()),
                RejectKind::TooMany => (StepStatus::Skipped, item.reason.clone()),
            };
            let result = StepResult::refused(item, status, note);
            self.emit(&result);
            results.push(result);
        }
        results
    }

    fn emit(&self, result: &StepResult) {
        self.events.add("command", &result.label, serde_json::to_value(result).unwrap_or(Value::Null));
    }

    /// moved: この計画で、前に機体が動いた（LLM が見た画像と視点が変わったので、その画像は使わない）。
    async fn run_step(&self, step: &llm::Step, epoch: u64, seen: Option<&Snapshot>, moved: bool) -> StepResult {
        let manual = match &step.command {
            Command::Stay => return StepResult::new(step, StepStatus::Ok, "移動なし"),
            Command::Stop => {
                let note = self.drone.hover("停止の指示により接近をやめ、ホバリングします").await;
                return StepResult::new(step, StepStatus::Ok, &note);
            }
            Command::Target(target) => {
                return self.start_target(step, target, epoch, if moved { None } else { seen }, moved).await;
            }
            Command::Takeoff => Manual::Takeoff,
            Command::Land => Manual::Land,
            Command::Move { dir, cm } => Manual::Move(to_move(*dir), *cm),
            Command::Rotate { dir, deg } => Manual::Rotate(to_turn(*dir), *deg),
            Command::Flip(f) => Manual::Flip(to_flip(*f)),
        };
        let out = self.drone.run(manual, epoch).await;
        let mut result = StepResult::new(step, out.status, &out.note);
        // 高さの上限で削った時は、実際に送った量と名前にする
        match out.step {
            Manual::Move(_, cm) => result.value = json!(cm),
            Manual::Rotate(_, deg) => result.value = json!(deg),
            _ => {}
        }
        result.label = out.step.label();
        result.moves = true;
        result
    }

    /// 接近・追従を始める。LLM が見た画像があれば、その画像と枠で指す。無ければ（動いた後など）いまの映像で探し、
    /// 物体検出で見つからなければ、LLM に、いまの映像で探し直してもらう。
    async fn start_target(
        &self,
        step: &llm::Step,
        t: &llm::Target,
        epoch: u64,
        seen: Option<&Snapshot>,
        moved: bool,
    ) -> StepResult {
        let hint = seen.map(|s| Hint {
            frame: Arc::clone(&s.frame),
            rect: t.bbox.map(|b| to_pixels(b, &s.frame)),
            max_age: SNAPSHOT_MAX_AGE,
        });
        let mut note = "";
        if moved {
            // 動いた後: 揺れが収まってから、いまの映像で探す
            tokio::time::sleep(self.settle).await;
            note = "視点が変わったため、いまの映像で目標を探し直しました";
        }
        let mut target = Target { mode: t.mode, label: t.label.clone(), query: t.query.clone(), hint };
        let mut start = self.tracking.start(target.clone(), epoch).await;
        if matches!(start, Start::NotFound(_))
            && let Some(hint) = self.relocate(t).await
        {
            target.hint = Some(hint);
            note = "物体検出で見つからないため、AI がいまの映像で目標を探し直しました";
            start = if self.drone.epoch() == epoch {
                self.tracking.start(target, epoch).await
            } else {
                Start::NotStarted(StepStatus::Aborted, self.drone.cancel_note("キャンセルされました"))
            };
        }
        let mut result = match start {
            Start::Started(started) => {
                let mut r = StepResult::new(step, StepStatus::Ok, &join(note, &started));
                r.started = true;
                r
            }
            Start::NotStarted(status, why) => StepResult::new(step, status, &why),
            Start::NotFound(why) => StepResult::new(step, StepStatus::Error, &why),
        };
        result.checked = true;
        result
    }

    /// LLM に、いまの映像で目標を探してもらう（考えている間、機体は止まっているので、答えを待った分だけ古い画像でも使う）。
    async fn relocate(&self, t: &llm::Target) -> Option<Hint> {
        if self.unavailable().is_some() {
            return None;
        }
        let snap = self.video.llm_snapshot()?;
        self.events.add("system", format!("いまの映像で「{}」を探し直しています…", t.label), Value::Null);
        match self.agent.locate(&t.label, &t.query, Image { jpeg: &snap.jpeg }).await {
            Ok(found) => {
                found.map(|b| Hint { rect: Some(to_pixels(b, &snap.frame)), frame: snap.frame, max_age: Duration::MAX })
            }
            Err(e) => {
                tracing::warn!("目標の探し直しに失敗しました: {e}");
                None
            }
        }
    }

    /// まだ同じ指示の続きか（停止・緊急操作・新しい指示が無い）。
    fn current(&self, epoch: u64, my_turn: u64) -> bool {
        self.drone.epoch() == epoch && *self.turn.borrow() == my_turn
    }

    /// 停止・緊急操作・新しい指示が来るまで待つ。
    async fn superseded(&self, epoch: u64, my_turn: u64) {
        let mut turn = self.turn.subscribe();
        tokio::select! {
            _ = turn.wait_for(|n| *n != my_turn) => {}
            () = self.drone.epoch_changed(epoch) => {}
        }
    }

    /// 機体の動き（接近・追従を含む）が終わるまで待ち、揺れが収まるのを待つ。停止・緊急操作・新しい指示があれば false。
    async fn wait_until_still(&self, epoch: u64, my_turn: u64) -> bool {
        let deadline = Instant::now() + still_max();
        while Instant::now() < deadline {
            if !self.current(epoch, my_turn) {
                return false;
            }
            let s = self.drone.status();
            if s.control == tello::Control::Idle && !s.executing && !self.tracking.active() {
                tokio::time::sleep(self.settle).await;
                return self.current(epoch, my_turn);
            }
            tokio::time::sleep(STILL_POLL).await;
        }
        false
    }

    /// 動いた後、LLM に「指示どおりになったか」を確かめさせ、足りなければ続きを実行する（最大 VERIFY_ROUNDS 回）。
    async fn verify_loop(&self, instruction: String, epoch: u64, my_turn: u64, mut outcome: String, since: Instant) {
        let mut since = since;
        for round in 1..=llm::VERIFY_ROUNDS {
            if !self.wait_until_still(epoch, my_turn).await {
                return;
            }
            let Some(_gate) = self.gate.try_lock().ok().map(|g| Held::new(g, &self.busy)) else {
                return; // 別の指示を処理している
            };
            if !self.current(epoch, my_turn) {
                return;
            }
            if let Some(stopped) = self.tracking.stopped_since(since) {
                outcome = format!("{outcome}。接近の結果: {stopped}");
            }
            let rounds = llm::VERIFY_ROUNDS;
            self.events.add("system", format!("結果を確かめています（{round}/{rounds}）"), Value::Null);
            self.verifying.store(true, Ordering::SeqCst);
            let ask = Ask::Verify { round, instruction: &instruction, outcome: &outcome };
            let thought = tokio::select! {
                thought = self.think(&ask) => Some(thought),
                () = self.superseded(epoch, my_turn) => None,
            };
            self.verifying.store(false, Ordering::SeqCst);
            let (plan, seen) = match thought {
                None => {
                    tracing::info!("新しい指示か停止が来たので、結果の確かめをやめました");
                    return;
                }
                Some(Err(e)) => {
                    self.llm_failed("結果を確かめられませんでした: ", &e);
                    return;
                }
                Some(Ok(answer)) => answer,
            };
            if !self.current(epoch, my_turn) {
                return;
            }
            let commands: Vec<llm::Step> =
                plan.commands.iter().filter(|s| s.command != Command::Stay).cloned().collect();
            if !plan.thought.is_empty() {
                self.events.add("thought", &plan.thought, json!({"image": seen.is_some(), "check": true}));
            }
            // 断った操作だけの時も、実行の結果（断った訳）にして説明させる（「できました」にしない）
            let nothing = commands.is_empty() && plan.rejected.is_empty();
            let reply = match (plan.reply.is_empty(), nothing) {
                (false, _) => plan.reply.clone(),
                (true, true) => "できました。".to_owned(),
                (true, false) => "続けます。".to_owned(),
            };
            self.events.add("reply", &reply, json!({"check": true}));
            if nothing {
                // 指示どおりになった（か、判断できない）。確かめは記憶に残さないので、結果に書いておく
                self.agent.record_outcome(format!("{outcome}。確かめた結果: {reply}"));
                return;
            }
            since = Instant::now();
            let plan = Plan { commands, ..plan };
            let results = self.execute(&plan, epoch, seen.as_ref()).await;
            outcome = summarize(&results);
            tracing::info!("確かめの後の実行結果: {outcome}");
            if let Some(explained) = self.explain(&instruction, &results, &outcome, epoch, my_turn).await {
                self.agent.record_outcome(format!("確かめた後に足した操作: {outcome}（{explained}）"));
                return;
            }
            self.agent.record_outcome(format!("確かめた後に足した操作: {outcome}（{reply}）"));
            if !needs_check(&results) {
                return;
            }
        }
    }
}

/// LLM の 0〜1000 の枠を、フレームの画素の枠にする。
fn to_pixels(b: Box1000, frame: &Frame) -> Rect {
    let [x, y, w, h] = b.to_unit_rect();
    let (fw, fh) = (f64::from(frame.width), f64::from(frame.height));
    Rect { x: (x * fw) as f32, y: (y * fh) as f32, w: (w * fw) as f32, h: (h * fh) as f32 }
}

fn to_move(m: llm::Move) -> tello::Move {
    match m {
        llm::Move::Up => tello::Move::Up,
        llm::Move::Down => tello::Move::Down,
        llm::Move::Left => tello::Move::Left,
        llm::Move::Right => tello::Move::Right,
        llm::Move::Forward => tello::Move::Forward,
        llm::Move::Back => tello::Move::Back,
    }
}

fn to_turn(r: llm::Rotate) -> tello::Turn {
    match r {
        llm::Rotate::Cw => tello::Turn::Cw,
        llm::Rotate::Ccw => tello::Turn::Ccw,
    }
}

fn to_flip(f: llm::Flip) -> tello::Flip {
    match f {
        llm::Flip::Left => tello::Flip::Left,
        llm::Flip::Right => tello::Flip::Right,
        llm::Flip::Forward => tello::Flip::Forward,
        llm::Flip::Back => tello::Flip::Back,
    }
}

#[cfg(test)]
mod tests;
