//! 送る→応答待ち（コマンドのロックの中）と、ロックを通らない生の送信。
//!
//! 応答の列は 1 本なので、並べて送ると入れ違う。だから送る→応答待ちは 1 本ずつにし、送る前に列を空にする
//! （前のコマンドへの遅れた応答を捨てる）。制御コマンドには `ok`・`error…` だけ、問い合わせには
//! それ以外だけを応答として受け取る（前の `battery?` の `87` を `takeoff` の応答と取り違えない）。

use std::time::Duration;

use tokio::sync::mpsc;
use tokio::time::Instant;

use super::protocol::{self, Rc};
use super::{
    DroneError, HANDSHAKE_ATTEMPTS, HANDSHAKE_IDLE, HANDSHAKE_TIMEOUT, HEIGHT_POLL, LAND_ATTEMPTS, LAND_TIMEOUT,
    NO_REPLY_LIMIT, QUERY_TIMEOUT, Shared, TAKEOFF_RESEND_AFTER, TAKEOFF_SECOND_REPLY, TAKEOFF_SETTLE, TAKEOFF_TIMEOUT,
    secs,
};

/// コマンドのロックの中身（応答の列）。持っている間だけ送って応答を待てる。
pub(super) struct Commands {
    replies: mpsc::UnboundedReceiver<String>,
}

impl Commands {
    pub(super) fn new(replies: mpsc::UnboundedReceiver<String>) -> Self {
        Self { replies }
    }
}

impl Shared {
    /// 送る（clear なら、先に応答の列を空にする）。
    fn transmit(&self, c: &mut Commands, text: &str, clear: bool) -> Result<(), DroneError> {
        let link = self.current_link().ok_or_else(|| DroneError("Tello に接続されていません".into()))?;
        if clear {
            while c.replies.try_recv().is_ok() {}
        }
        tracing::debug!("tx {text:?}");
        self.lock().last_tx = Some(Instant::now());
        link.send(text).map_err(|e| DroneError(format!("'{text}' を送れません: {e}")))
    }

    /// deadline まで応答を待つ。control なら制御コマンドの応答、そうでなければ問い合わせの応答だけを受け取る。
    async fn await_reply(&self, c: &mut Commands, command: &str, deadline: Instant, control: bool) -> Option<String> {
        loop {
            // 期限を過ぎていても、届いている応答は先に見る（timeout_at は中を先に poll する）
            let text = tokio::time::timeout_at(deadline, c.replies.recv()).await.ok()??;
            if protocol::is_control_reply(&text) == control {
                self.note_reply();
                tracing::debug!("   {command:?} → {text:?}");
                return Some(text);
            }
            tracing::debug!("   {command:?}: 別のコマンドへの遅れた応答 {text:?} を捨てました");
        }
    }

    fn note_reply(&self) {
        let recovered = {
            let mut s = self.lock();
            s.last_reply_at = Some(Instant::now());
            let recovered = s.no_reply >= NO_REPLY_LIMIT;
            s.no_reply = 0;
            recovered
        };
        if recovered {
            self.emit("system", "Tello のコマンド応答が戻りました");
        }
    }

    pub(super) fn note_no_reply(&self, command: &str) {
        let count = {
            let mut s = self.lock();
            s.no_reply += 1;
            s.no_reply
        };
        // 電源を切ったまま接続していると、Keep-Alive のたびに出続ける。「応答なし」までは毎回、その後は 30 回に 1 回
        if count <= NO_REPLY_LIMIT || count.is_multiple_of(30) {
            tracing::warn!("'{command}' に応答がありません（{count} 回続けて）");
        }
    }

    /// 制御コマンドを送り `ok` を待つ。応答が無い時だけ送り直す（`ok` 以外の応答は届いた証拠なので、送り直さずに失敗）。
    pub(super) async fn send(
        &self,
        c: &mut Commands,
        command: &str,
        timeout: Duration,
        attempts: u32,
    ) -> Result<String, DroneError> {
        let attempts = attempts.max(1);
        for attempt in 0..attempts {
            let started = Instant::now();
            self.transmit(c, command, true)?;
            match self.await_reply(c, command, started + self.wait(timeout), true).await {
                None => self.note_no_reply(command),
                Some(reply) if reply.eq_ignore_ascii_case("ok") => {
                    if attempt > 0 {
                        tracing::info!("'{command}' は {} 回目の送信で応答がありました", attempt + 1);
                    }
                    return Ok(reply);
                }
                Some(reply) => {
                    let hint = refusal_hint(&reply).map(|h| format!("。{h}")).unwrap_or_default();
                    return Err(DroneError(format!("Tello が '{command}' を拒否しました（{reply}）{hint}")));
                }
            }
        }
        let times = if attempts > 1 { format!("（{attempts} 回送信）") } else { String::new() };
        Err(DroneError(format!("'{command}' に {} 秒以内に応答がありません{times}", secs(timeout))))
    }

    /// 問い合わせ（`battery?`）。送り直さない。
    pub(super) async fn query(&self, c: &mut Commands, command: &str) -> Result<String, DroneError> {
        let started = Instant::now();
        self.transmit(c, command, true)?;
        match self.await_reply(c, command, started + self.wait(QUERY_TIMEOUT), false).await {
            Some(reply) => Ok(reply),
            None => {
                self.note_no_reply(command);
                Err(DroneError(format!("'{command}' に応答がありません")))
            }
        }
    }

    pub(super) async fn query_int(&self, c: &mut Commands, command: &str) -> Result<i32, DroneError> {
        let reply = self.query(c, command).await?;
        protocol::parse_int(&reply).ok_or_else(|| DroneError(format!("'{command}' の応答を解釈できません: {reply:?}")))
    }

    /// しばらく応答が無ければ、動かす前に `command` で通信を確かめる（何度送っても無害）。
    pub(super) async fn handshake(&self, c: &mut Commands) -> Result<(), DroneError> {
        let idle = self.lock().last_reply_at.is_none_or(|t| t.elapsed() > self.wait(HANDSHAKE_IDLE));
        if !idle {
            return Ok(());
        }
        self.send(c, "command", HANDSHAKE_TIMEOUT, HANDSHAKE_ATTEMPTS).await.map(drop).map_err(|_| {
            DroneError(
                "Tello がコマンドに応答しないため送信を中止しました。Wi-Fi の電波状況と機体の電源を確認してください"
                    .into(),
            )
        })
    }

    /// 応答を待たずに送る。ロックを取らない（止める操作用）。
    pub(super) fn send_raw(&self, text: &str) -> Result<(), DroneError> {
        let link = self.current_link().ok_or_else(|| DroneError("Tello に接続されていません".into()))?;
        tracing::debug!("tx（待たない） {text:?}");
        link.send(text).map_err(|e| DroneError(format!("'{text}' を送れません: {e}")))?;
        self.lock().last_tx = Some(Instant::now());
        Ok(())
    }

    /// rc を送る。ロックを取らず、Keep-Alive の時計も進めない（接近中も `battery?` で応答を確かめ続けるため）。
    pub(super) fn transmit_rc(&self, rc: Rc) -> Result<(), DroneError> {
        let link = self.current_link().ok_or_else(|| DroneError("Tello に接続されていません".into()))?;
        let command = rc.command();
        link.send(&command).map_err(|e| DroneError(format!("'{command}' を送れません: {e}")))
    }

    /// 離陸を断られた時の文。Tello は訳を言わない（"error" だけ）ので、その時の温度と電池を添え、考えられる訳を並べる。
    /// どれが訳かは決めない（何度で断るかは公式の値が無い。75 °C で「熱いから」と言い切ってしまった: 2026-12-05 の実機）。
    fn takeoff_refused(&self, reply: &str) -> String {
        let state = self.fresh_state().unwrap_or_default();
        let mut seen = Vec::new();
        if let Some(t) = state.temperature() {
            seen.push(format!("機体の温度 {t:.0} °C"));
        }
        // 状態パケットが古い・来ていない時は、Keep-Alive の battery? の値
        if let Some(b) = state.bat.or(self.lock().battery_query) {
            seen.push(format!("バッテリー {b}%"));
        }
        let seen = if seen.is_empty() { String::new() } else { format!("{}。", seen.join("・")) };
        tracing::warn!("takeoff が {reply:?} で断られました: {state:?}");
        format!(
            "Tello が離陸を拒否しました（{reply}）。{seen}Tello は訳を言わないので、どれが訳かは分かりません。\
             考えられる訳: 平らな所に置いていない・プロペラが当たっている／外れかけている・電池が少ない／冷えている・\
             機体が熱い（地上で映像を出したまま長く置いた時）。電源を入れ直すと直る事もあります"
        )
    }

    /// 離陸。`ok` だけでなく状態パケットの高さでも決める。返すのは結果の注記。
    ///
    /// - 応答も上昇も無いまま 4.0 秒過ぎたら、届かなかったとみなして 1 回だけ送り直す（状態パケットが新しい時だけ。
    ///   来ていなければ「上がっていない」と言えない）
    /// - 浮いたのに `ok` が来ない（応答だけ欠けた）時は、高さを根拠に成功とする
    pub(super) async fn do_takeoff(&self, c: &mut Commands) -> Result<String, DroneError> {
        let started = Instant::now();
        let mut deadline = started + self.wait(TAKEOFF_TIMEOUT);
        let mut airborne_at: Option<Instant> = None;
        let mut resent = false;
        self.transmit(c, "takeoff", true)?;
        loop {
            let until = deadline.min(Instant::now() + self.wait(HEIGHT_POLL));
            let reply = self.await_reply(c, "takeoff", until, true).await;
            let now = Instant::now();
            if airborne_at.is_none() && self.is_airborne() {
                airborne_at = Some(now);
                deadline = deadline.min(now + self.wait(TAKEOFF_SETTLE));
            }
            if let Some(reply) = reply {
                if reply.eq_ignore_ascii_case("ok") {
                    if !resent {
                        return Ok(String::new());
                    }
                    // 2 回分の応答が来ることがある。次のコマンドの応答と取り違えないよう、少し待って捨てる
                    let until = Instant::now() + self.wait(TAKEOFF_SECOND_REPLY);
                    self.await_reply(c, "takeoff（2 回目）", until, true).await;
                    return Ok("1 回目の送信が届かなかったため再送しました".into());
                }
                if airborne_at.is_none() {
                    return Err(DroneError(self.takeoff_refused(&reply)));
                }
                tracing::info!("takeoff: {reply:?} を受けましたが、機体は浮いています（送り直した分への応答）");
                continue;
            }
            if now >= deadline {
                if airborne_at.is_some() {
                    tracing::warn!("takeoff: 'ok' は届きませんでしたが、高さから離陸を確かめました");
                    return Ok("応答は届きませんでしたが、高度から離陸を確認しました".into());
                }
                self.note_no_reply("takeoff");
                let resent = if resent { "（再送済み）" } else { "" };
                return Err(DroneError(format!(
                    "'takeoff' に {} 秒以内に応答がありません{resent}",
                    secs(TAKEOFF_TIMEOUT)
                )));
            }
            if !resent
                && airborne_at.is_none()
                && now - started >= self.wait(TAKEOFF_RESEND_AFTER)
                && self.state_fresh()
            {
                resent = true;
                tracing::warn!(
                    "takeoff: {:.0} 秒たっても応答も上昇も無いので、送り直します",
                    (now - started).as_secs_f64()
                );
                self.emit("warn", "離陸コマンドが届いていない可能性があるため、もう一度送ります");
                self.transmit(c, "takeoff", false)?;
            }
        }
    }

    /// 着陸。応答が無ければ送り直し（繰り返しても安全）、最後は状態パケットで着地を確かめる。
    pub(super) async fn do_land(&self, c: &mut Commands) -> Result<String, DroneError> {
        match self.send(c, "land", LAND_TIMEOUT / LAND_ATTEMPTS, LAND_ATTEMPTS).await {
            Ok(_) => Ok(String::new()),
            Err(_) if self.is_grounded() => Ok("応答は届きませんでしたが、着地を確認しました".into()),
            Err(e) => Err(e),
        }
    }
}

/// Tello の断りの文のうち、訳が読める物に添える説明（何をすればよいか）。
fn refusal_hint(reply: &str) -> Option<&'static str> {
    // 2026-12-05 の実機: 離陸の後、何も送っていないのに前へ流れ続け、back 30 に "error No valid imu" が返った
    reply.to_ascii_lowercase().contains("no valid imu").then_some(
        "機体が自分の姿勢・位置をつかめていません（離陸の後に勝手に流れる時も、これが多い）。\
         考えられる訳: 姿勢のセンサー（IMU）の調整が要る（公式の Tello アプリの「IMU のキャリブレーション」）・\
         床が暗い／模様が無い／光って、下のカメラが床を見られない",
    )
}
