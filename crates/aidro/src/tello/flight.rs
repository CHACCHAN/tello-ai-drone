//! 機体を動かす・止める: 手動の操作（離着陸・移動・回転・宙返り）・rc・その場で停止・緊急着陸・モーター停止・着地の確かめ。
//!
//! 止める操作（停止・緊急着陸・モーター停止）は、LLM の返事・指示の列・コマンドのロックを待たない。
//! エポックを先に進め（始まりかけの接近も、これで始まらない）、生の UDP ですぐ送る。

use std::sync::Arc;

use tokio::time::Instant;

use super::protocol::{Manual, Move, Rc};
use super::{
    BUSY_WAIT, EMERGENCY_INTERVAL, EMERGENCY_LAND_GAP, EMERGENCY_REPEATS, LAND_ATTEMPTS, LAND_CONFIRM, LAND_RETRY_WAIT,
    LAND_TIMEOUT, LinkState, MANUAL_AFTER_CANCEL, MIN_BATTERY_FLIP, MIN_BATTERY_TAKEOFF, MOVE_TIMEOUT, Outcome,
    RC_ZERO_INTERVAL, RC_ZERO_REPEATS, Reply, STATE_CATCHUP, Shared, StepStatus, TAKEOFF_TIMEOUT,
};
use super::{Drone, HEIGHT_POLL};
use crate::limits;

/// rc を送る持ち主（接近・追従の 1 回）。止める操作で取り消され、取り消された後は 1 つも送らない。
#[derive(Debug)]
pub struct RcRun(u64);

/// rc の送信と取り消しを同じロックで守る（取り消した後に、古い rc が 1 つも出ない）。
#[derive(Default)]
pub(super) struct RcGate {
    owner: Option<u64>,
    next: u64,
    last: Option<Rc>,
}

impl Drone {
    /// 手動の操作を 1 つ実行する（応答を待つ）。epoch は計画を立て始めた時の値。途中で止められたら `aborted`。
    ///
    /// 量は limits.rs の範囲に収め、機体の様子（未接続・途絶・地上・電池・高さ）で断る（docs/behavior.md の「機体の様子で断る」）。
    pub async fn run(&self, step: Manual, epoch: u64) -> Outcome {
        let sh = &self.0;
        let (mut step, clamped) = step.clamped();
        let mut notes = Vec::new();
        if let Some((from, to, unit)) = clamped {
            notes.push(format!("安全制限: {from}{unit} → {to}{unit}"));
        }
        let (linked, flying, changed_at) = {
            let s = sh.lock();
            (s.linked, s.flying, s.flight_changed_at)
        };
        if !linked {
            return Outcome::new(step, StepStatus::Skipped, &notes, "未接続のため実行しません（シミュレーション）");
        }
        let status = self.status();
        // つなぎ直しの途中は、様子が Offline になるが、途絶と同じに扱う（古い高さで上がらない）
        let reconnecting = status.connection == super::Connection::Connecting;
        if status.link == LinkState::Lost || reconnecting {
            if step != Manual::Land {
                let note = if reconnecting {
                    "機体に接続し直している途中のため中止しました"
                } else {
                    "機体との通信が途絶しているため中止しました"
                };
                return Outcome::new(step, StepStatus::Error, &notes, note);
            }
            // 着陸だけは、届くかもしれないので送る（応答は待たず、着地は状態パケットで確かめる）
            let (sent, note) = sh.land_blind().await;
            return Outcome::new(step, if sent { StepStatus::Ok } else { StepStatus::Error }, &notes, &note);
        }
        let battery = status.battery;
        match step {
            Manual::Takeoff => {
                // 状態パケットは応答より遅れる（着陸の直後はまだ高さが残る）ので、飛行フラグだけで決める
                if flying {
                    return Outcome::new(step, StepStatus::Skipped, &notes, "すでに飛行中です");
                }
                if let Some(b) = battery.filter(|&b| b < MIN_BATTERY_TAKEOFF) {
                    let note = format!("バッテリー {b}% では離陸できません（{MIN_BATTERY_TAKEOFF}% 以上が必要）");
                    return Outcome::new(step, StepStatus::Error, &notes, &note);
                }
            }
            Manual::Land => {
                // 飛行フラグだけで決めない（離陸の応答が欠けても浮いているかもしれない）。
                // 離着陸の直後は状態パケットが追いついていないので、その間は省かない
                let settled = changed_at.is_none_or(|t| t.elapsed() > sh.wait(STATE_CATCHUP));
                if !flying && settled && sh.is_grounded() {
                    return Outcome::new(step, StepStatus::Skipped, &notes, "すでに着陸しています");
                }
            }
            _ => {
                if !flying {
                    return Outcome::new(
                        step,
                        StepStatus::Skipped,
                        &notes,
                        "飛行中ではありません（先に離陸が必要です）",
                    );
                }
                if let (Manual::Flip(_), Some(b)) = (step, battery.filter(|&b| b < MIN_BATTERY_FLIP)) {
                    let note = format!("宙返りにはバッテリー {MIN_BATTERY_FLIP}% 以上が必要です（現在 {b}%）");
                    return Outcome::new(step, StepStatus::Skipped, &notes, &note);
                }
                if let Manual::Move(Move::Up, cm) = step {
                    // 高さが分からないと、高さの上限を守れない
                    let Some(h) = status.height_cm else {
                        let note = "高さが分からないため上昇しません（機体の状態パケットが届いていません）";
                        return Outcome::new(step, StepStatus::Skipped, &notes, note);
                    };
                    let room = i64::from(limits::MAX_HEIGHT_CM) - i64::from(h);
                    if room < i64::from(*limits::MOVE_CM.start()) {
                        let note = format!("高度上限 {}cm に達しています", limits::MAX_HEIGHT_CM);
                        return Outcome::new(step, StepStatus::Skipped, &notes, &note);
                    }
                    if i64::from(cm) > room {
                        notes.push(format!("高度上限により {cm}cm → {room}cm"));
                        step = Manual::Move(Move::Up, u32::try_from(room).unwrap_or(cm));
                    }
                }
            }
        }

        // 接近・追従中なら、先に解いて rc 0 でホバリングさせてから送る
        if sh.cancel_rc().await {
            sh.emit("system", "手動の操作のため接近をやめました");
            tokio::time::sleep(sh.wait(MANUAL_AFTER_CANCEL)).await;
        }
        let timeout = match step {
            Manual::Takeoff => TAKEOFF_TIMEOUT,
            Manual::Land => LAND_TIMEOUT,
            _ => MOVE_TIMEOUT,
        };
        // 前のコマンドの終わりを待つ。止められたら待たずにやめる
        let mut c = tokio::select! {
            biased;
            () = sh.epoch_changed(epoch) => {
                return Outcome::new(step, StepStatus::Aborted, &notes, &sh.cancelled("キャンセルされました"));
            }
            got = tokio::time::timeout(sh.wait(BUSY_WAIT), sh.commands.lock()) => match got {
                Ok(c) => c,
                Err(_) => return Outcome::new(step, StepStatus::Error, &notes, &sh.busy_message()),
            },
        };
        if sh.epoch() != epoch {
            return Outcome::new(step, StepStatus::Aborted, &notes, &sh.cancelled("キャンセルされました"));
        }
        let mut sent = false; // 送り始めた（この後に止められたら、離着陸の結果は高さで確かめる）
        let result = match sh.handshake(&mut c).await {
            Err(e) => Err(e),
            Ok(()) if sh.epoch() != epoch => {
                return Outcome::new(step, StepStatus::Aborted, &notes, &sh.cancelled("キャンセルされました"));
            }
            Ok(()) => {
                sh.lock().manual = true;
                sent = true;
                let run = async {
                    match step {
                        Manual::Takeoff => sh.do_takeoff(&mut c).await,
                        Manual::Land => sh.do_land(&mut c).await,
                        _ => sh.send(&mut c, &step.sdk(), timeout, 1).await.map(|_| String::new()),
                    }
                };
                // 止められたら、応答を待つのをすぐやめる（離陸の送り直しを、止めた後に送らない。コマンドのロックも
                // すぐ離し、着地の確かめを待たせない）。遅れて届く応答は、次に送る時に捨てる（transmit）
                let r = tokio::select! {
                    biased;
                    () = sh.epoch_changed(epoch) => Err(super::DroneError(sh.cancelled("キャンセルされました"))),
                    r = run => r,
                };
                sh.lock().manual = false;
                r
            }
        };
        drop(c);
        // 送っている途中で止められたら、受けた ok は stop・land への応答かもしれないので、飛行フラグは変えない
        let interrupted = {
            let mut s = sh.lock();
            let interrupted = sh.epoch() != epoch;
            if !interrupted && result.is_ok() && matches!(step, Manual::Takeoff | Manual::Land) {
                s.flying = step == Manual::Takeoff;
                s.flight_changed_at = Some(Instant::now());
            }
            interrupted
        };
        match result {
            _ if interrupted => {
                if sent && matches!(step, Manual::Takeoff | Manual::Land) {
                    sh.start_flight_check();
                }
                Outcome::new(step, StepStatus::Aborted, &notes, &sh.cancelled("中断されました"))
            }
            Ok(extra) => Outcome::new(step, StepStatus::Ok, &notes, &extra),
            Err(e) => Outcome::new(step, StepStatus::Error, &notes, &e.0),
        }
    }

    /// 接近・追従を始める前の確かめ: 前のコマンドの終わりを待ち、しばらく応答が無ければ `command` で通信を確かめる。
    /// 止められたら `Aborted`、だめなら `Error` と注記。
    pub async fn ready_to_move(&self, epoch: u64) -> Result<(), (StepStatus, String)> {
        let sh = &self.0;
        let mut c = tokio::select! {
            biased;
            () = sh.epoch_changed(epoch) => return Err((StepStatus::Aborted, sh.cancelled("キャンセルされました"))),
            got = tokio::time::timeout(sh.wait(BUSY_WAIT), sh.commands.lock()) => {
                got.map_err(|_| (StepStatus::Error, sh.busy_message()))?
            }
        };
        if sh.epoch() != epoch {
            return Err((StepStatus::Aborted, sh.cancelled("キャンセルされました")));
        }
        sh.handshake(&mut c).await.map_err(|e| (StepStatus::Error, e.0))
    }

    /// その場で停止（画面のボタン・`/api/stop`・止めてほしい発話）。計画を捨て（エポック +1）、手動の操作中なら `stop`、
    /// 接近中なら解いて rc 0 を 3 回、どちらでもなく飛行中なら rc 0 を 1 回。着陸はしない。
    pub async fn stop_motion(&self, reason: &str) -> Reply {
        let sh = &self.0;
        // 追尾を止めるより先に（始まりかけの接近も、これで始まらない）
        let manual = sh.bump_epoch("停止の指示");
        if sh.current_link().is_none() {
            sh.emit("system", "停止: 機体は未接続です（実行予定のコマンドはキャンセルしました）");
            return Reply::fail("未接続です。実行予定のコマンドはキャンセルしました。");
        }
        let message = if manual {
            // SDK 2.0: 移動中でもその場でホバリング（対応しない機体は無視する）
            if let Err(e) = sh.send_raw("stop") {
                sh.emit("error", format!("停止コマンドを送信できませんでした: {e}"));
                return Reply::fail(e.0);
            }
            sh.cancel_rc().await;
            "移動を止めてホバリングします".to_owned()
        } else {
            sh.hover(reason).await
        };
        if message != HOVER_AFTER_TRACKING {
            sh.emit("system", format!("停止: {message}"));
        }
        Reply::ok(message)
    }

    /// 接近・追従を始めてよい様子か（手動の操作と同じ決まり: 未接続・途絶・地上で断る）。だめなら状態と訳。
    pub fn refuse_tracking(&self) -> Option<(StepStatus, String)> {
        let (linked, flying) = {
            let s = self.0.lock();
            (s.linked, s.flying)
        };
        if !linked {
            return Some((StepStatus::Skipped, "未接続のため実行しません（シミュレーション）".to_owned()));
        }
        let status = self.status();
        if status.connection == super::Connection::Connecting {
            return Some((StepStatus::Error, "機体に接続し直している途中のため中止しました".to_owned()));
        }
        if status.link == LinkState::Lost {
            return Some((StepStatus::Error, "機体との通信が途絶しているため中止しました".to_owned()));
        }
        if !flying {
            return Some((StepStatus::Skipped, "飛行中ではありません（先に離陸が必要です）".to_owned()));
        }
        None
    }

    /// 接近・追従を解いてホバリングする（LLM の `stop_action`）。計画は捨てない。返すのは結果の説明。
    pub async fn hover(&self, reason: &str) -> String {
        self.0.hover(reason).await
    }

    /// 画面（WebSocket）が全部切れた時: 計画を捨て（エポック +1）、接近・追従を解いて rc 0 を 3 回（見ていない所で動かさない）。
    /// 着陸はしない。接近・追従していたら true。
    pub async fn stop_tracking(&self, reason: &str) -> bool {
        let sh = &self.0;
        sh.bump_epoch("操作画面との接続切れ");
        let was = sh.cancel_rc().await;
        if was {
            sh.emit("warn", reason);
        }
        was
    }

    /// 緊急着陸（画面のボタン・Esc・`/api/land`・終わる時）。LLM・指示の列・コマンドのロックを通らずに、
    /// `stop` → 0.1 秒 → `land` を送り、着地を確かめる。
    pub async fn emergency_land(&self) -> Reply {
        let sh = &self.0;
        sh.bump_epoch(super::EMERGENCY_LAND_REASON);
        sh.halt_rc(); // rc を先に止める（rc 0 は送らない・待たない。この後の stop・land を rc で上書きしない）
        if sh.current_link().is_none() {
            sh.emit("emergency", "緊急着陸: 機体は未接続です（実行予定のコマンドはキャンセルしました）");
            return Reply::fail("未接続です。実行予定のコマンドはキャンセルしました。");
        }
        // 1 つ送れなくても、残りは送る（UDP の一時の失敗で、land を送らずにやめない）
        if let Err(e) = sh.send_raw("stop") {
            tracing::warn!("緊急着陸の stop を送れませんでした（land は送ります）: {e}");
        }
        tokio::time::sleep(sh.wait(EMERGENCY_LAND_GAP)).await;
        let sent = Instant::now();
        let land = sh.send_raw("land");
        // 着地の確かめは、land を送れなかった時も始める（着地しなければ、ロックを取って land を送り直す）
        sh.start_landing_guard(sent);
        if let Err(e) = land {
            sh.emit("error", format!("緊急着陸コマンドを送信できませんでした（送り直します）: {e}"));
            return Reply::fail(e.0);
        }
        sh.emit("emergency", "緊急着陸: 実行待ちのコマンドを破棄し、着陸命令を送信しました");
        Reply::ok("着陸命令を送信しました")
    }

    /// モーターの緊急停止（機体は落ちる。最後の手段）。`emergency` を 0.03 秒おきに 3 回送り、飛行フラグを下ろす。
    pub async fn emergency_stop(&self) -> Reply {
        let sh = &self.0;
        sh.bump_epoch(super::EMERGENCY_STOP_REASON);
        sh.halt_rc();
        if sh.current_link().is_none() {
            return Reply::fail("未接続です");
        }
        // 着地の確かめ（緊急着陸の後）を止める（モーターを止めた後に land を送り続けない）
        if let Some(guard) = sh.guard.lock().unwrap_or_else(|e| e.into_inner()).take() {
            guard.abort();
        }
        // 1 回送れなくても、残りは送る。1 回でも送れたら、止めたとする
        let mut error = None;
        let mut sent = false;
        for i in 0..EMERGENCY_REPEATS {
            if i > 0 {
                tokio::time::sleep(sh.wait(EMERGENCY_INTERVAL)).await;
            }
            match sh.send_raw("emergency") {
                Ok(()) => sent = true,
                Err(e) => error = Some(e),
            }
        }
        if !sent {
            let e = error.map(|e| e.0).unwrap_or_default();
            sh.emit("error", format!("緊急停止コマンドを送信できませんでした: {e}"));
            return Reply::fail(e);
        }
        sh.lock().flying = false;
        sh.emit("emergency", "モーター緊急停止を送信しました");
        Reply::ok("モーター停止命令を送信しました")
    }

    /// rc を送り始める（接近・追従の 1 回。前の持ち主は取り消す）。
    pub fn start_rc(&self) -> RcRun {
        let sh = &self.0;
        let (run, replaced) = {
            let mut gate = sh.rc_gate();
            let replaced = gate.owner.is_some();
            gate.next += 1;
            gate.owner = Some(gate.next);
            (RcRun(gate.next), replaced)
        };
        // 前の接近・追従から取り上げた: 取り消された方は rc 0 を送らずに終わるので、ここで止める（新しい目標を
        // 探す間、前の速さのまま飛ばない）。新しい持ち主が rc を送り始めるのは、目標を見つけた後
        if replaced {
            if let Err(e) = sh.transmit_rc(Rc::ZERO) {
                tracing::warn!("rc 0 を送れませんでした: {e}");
            }
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                let sh = Arc::clone(sh);
                runtime.spawn(async move { sh.zero_burst().await });
            }
        }
        run
    }

    /// run がまだ持ち主なら rc を送る（各値は −100〜100 に収める）。取り消されていれば送らずに false。
    pub fn send_rc(&self, run: &RcRun, rc: Rc) -> bool {
        let sh = &self.0;
        let mut gate = sh.rc_gate();
        if gate.owner != Some(run.0) {
            return false;
        }
        if let Err(e) = sh.transmit_rc(rc) {
            tracing::warn!("{e}");
        } else if gate.last != Some(rc) {
            // 30 Hz で同じ値を送り続けるので、変わった時だけ出す
            tracing::debug!("tx {:?}", rc.command());
            gate.last = Some(rc);
        }
        true
    }

    /// run がまだ持ち主か。
    pub fn rc_owner(&self, run: &RcRun) -> bool {
        self.0.rc_gate().owner == Some(run.0)
    }

    /// 持ち主が自分で終わる（着いた・見失ったなど）: 取り消して rc 0 を 3 回送る。まだ持ち主だったら true。
    pub async fn finish_rc(&self, run: RcRun) -> bool {
        let sh = &self.0;
        {
            let mut gate = sh.rc_gate();
            if gate.owner != Some(run.0) {
                return false;
            }
            gate.owner = None;
        }
        sh.zero_burst().await;
        true
    }

    /// 持ち主が終わりを言わずに消えた（接近のループの panic など）: まだ持ち主なら取り消し、rc 0 をすぐ 1 回送り、
    /// 残りの rc 0 は裏で送る。最後の rc のまま飛び続けない（Keep-Alive が Tello の 15 秒の自動着陸も止めているため）。
    pub fn abandon_rc(&self, run: &RcRun) {
        let sh = &self.0;
        {
            let mut gate = sh.rc_gate();
            if gate.owner != Some(run.0) {
                return;
            }
            gate.owner = None;
        }
        tracing::warn!("rc の持ち主が終わらずに消えたので、rc 0 を送ってホバリングします");
        if let Err(e) = sh.transmit_rc(Rc::ZERO) {
            tracing::warn!("rc 0 を送れませんでした: {e}");
        }
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let sh = Arc::clone(sh);
            runtime.spawn(async move { sh.zero_burst().await });
        }
    }
}

/// 接近を解いた時の停止の説明（記録は、接近を止めた側が出す）
const HOVER_AFTER_TRACKING: &str = "接近をやめてホバリングします";

impl Shared {
    fn rc_gate(&self) -> std::sync::MutexGuard<'_, RcGate> {
        self.rc.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn rc_active(&self) -> bool {
        self.rc_gate().owner.is_some()
    }

    /// rc の持ち主を取り消すだけ（rc 0 は送らない・待たない。緊急の stop・land をすぐ送るため）。持ち主がいたら true。
    pub(super) fn halt_rc(&self) -> bool {
        self.rc_gate().owner.take().is_some()
    }

    /// rc の持ち主を取り消し、rc 0 を 3 回送る（ホバリング）。持ち主がいたら true。
    pub(super) async fn cancel_rc(&self) -> bool {
        if !self.halt_rc() {
            return false;
        }
        self.zero_burst().await;
        true
    }

    /// rc 0 を 0.04 秒おきに 3 回（UDP の取りこぼし）。
    async fn zero_burst(&self) {
        for i in 0..RC_ZERO_REPEATS {
            if i > 0 {
                tokio::time::sleep(self.wait(RC_ZERO_INTERVAL)).await;
            }
            if let Err(e) = self.transmit_rc(Rc::ZERO) {
                tracing::warn!("rc 0 を送れませんでした: {e}");
            }
        }
    }

    async fn hover(&self, reason: &str) -> String {
        if self.cancel_rc().await {
            self.emit("system", reason);
            return HOVER_AFTER_TRACKING.to_owned();
        }
        let flying = self.lock().flying;
        if flying && self.current_link().is_some() {
            if let Err(e) = self.transmit_rc(Rc::ZERO) {
                tracing::warn!("rc 0 を送れませんでした: {e}");
            }
            return "ホバリングしています".to_owned();
        }
        "動いている操作はありません".to_owned()
    }

    pub(super) fn busy_message(&self) -> String {
        if self.guard_running() {
            "着陸を確かめている間は実行できません。着地してから、もう一度指示してください".into()
        } else {
            "機体がビジー状態のため実行できませんでした".into()
        }
    }

    /// 通信が途絶えている時の着陸: 応答を待たずに `land` を送り、着地は高さで確かめる。(送れたか, 説明)
    async fn land_blind(self: &Arc<Self>) -> (bool, String) {
        if self.cancel_rc().await {
            self.emit("system", "着陸のため接近をやめました");
        }
        let sent = Instant::now();
        if let Err(e) = self.send_raw("land") {
            return (false, format!("着陸命令を送れませんでした: {e}"));
        }
        self.start_landing_guard(sent);
        (true, "通信が途絶えているため、応答を待たずに着陸命令を送りました（着地は機体の高さで確かめます）".into())
    }

    fn guard_running(&self) -> bool {
        self.guard.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|g| !g.is_finished())
    }

    /// 着地の確かめを始める（同時に 1 本だけ）。
    /// sent は `land` を送った時刻（それより後の状態パケットだけで着地を決める）。
    pub(super) fn start_landing_guard(self: &Arc<Self>, sent: Instant) {
        let mut guard = self.guard.lock().unwrap_or_else(|e| e.into_inner());
        if guard.as_ref().is_some_and(|g| !g.is_finished()) {
            return;
        }
        let sh = Arc::clone(self);
        *guard = Some(tokio::spawn(async move { sh.confirm_landed(sent).await }));
    }

    /// 生の `land` が効いたかを 6.0 秒見て、だめならロックを取って `land` を送り直す（5.0 秒 × 3 回。地上なら 1 回）。
    async fn confirm_landed(&self, sent: Instant) {
        let deadline = Instant::now() + self.wait(LAND_CONFIRM);
        while Instant::now() < deadline {
            if self.is_grounded_since(sent) {
                self.mark_landed();
                return;
            }
            tokio::time::sleep(self.wait(HEIGHT_POLL)).await;
        }
        let Ok(mut c) = tokio::time::timeout(self.wait(BUSY_WAIT), self.commands.lock()).await else {
            self.emit("error", "着陸を確認できません（機体がビジー）。必要ならモーター緊急停止を使ってください。");
            return;
        };
        let attempts = if self.lock().flying { LAND_ATTEMPTS } else { 1 };
        let mut done = false;
        for _ in 0..attempts {
            if self.is_grounded_since(sent) {
                done = true;
                break;
            }
            match self.send(&mut c, "land", LAND_TIMEOUT / LAND_ATTEMPTS, 1).await {
                Ok(_) => {
                    done = true;
                    break;
                }
                Err(e) => {
                    tracing::warn!("着地の確かめ: {e}");
                    tokio::time::sleep(self.wait(LAND_RETRY_WAIT)).await;
                }
            }
        }
        drop(c);
        if !done && !self.is_grounded_since(sent) {
            self.emit(
                "error",
                "着陸を確認できませんでした。機体の様子を確認し、必要ならモーター緊急停止を使ってください。",
            );
            return;
        }
        self.mark_landed();
    }

    fn mark_landed(&self) {
        let was_flying = {
            let mut s = self.lock();
            let was = s.flying;
            s.flying = false;
            s.flight_changed_at = Some(Instant::now());
            was
        };
        self.emit("system", if was_flying { "着陸を確認しました" } else { "機体は地上にいます" });
    }

    /// 離着陸の途中で止めた後: 6.0 秒待ってから、高さで飛行フラグを合わせる（受けた ok は stop への物かもしれない）。
    fn start_flight_check(self: &Arc<Self>) {
        let sh = Arc::clone(self);
        tokio::spawn(async move { sh.check_flight().await });
    }

    async fn check_flight(&self) {
        let changed_at = self.lock().flight_changed_at;
        let mut closing = self.closing.subscribe();
        tokio::select! {
            () = tokio::time::sleep(self.wait(LAND_CONFIRM)) => {}
            _ = closing.wait_for(|c| *c) => return,
        }
        let (airborne, grounded) = (self.is_airborne(), self.is_grounded());
        // 緊急着陸の確かめが動いていれば、飛行フラグはそちらが決める
        if self.guard_running() {
            return;
        }
        let was = {
            let mut s = self.lock();
            if s.flight_changed_at != changed_at {
                return; // その後の離着陸の結果で、もう合わせてある
            }
            if !(airborne || grounded) {
                None
            } else {
                let was = s.flying;
                s.flying = airborne;
                s.flight_changed_at = Some(Instant::now());
                Some(was)
            }
        };
        match was {
            None => self.emit("warn", "離着陸の途中で止めた後の高さが分かりません。機体の様子を確かめてください。"),
            Some(was) if was != airborne => self.emit(
                "system",
                if airborne {
                    "機体は浮いています（止めた後の高さから判断）"
                } else {
                    "機体は地上にいます（止めた後の高さから判断）"
                },
            ),
            Some(_) => {}
        }
    }
}
