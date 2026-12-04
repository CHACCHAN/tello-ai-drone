//! 偽の Tello（ループバックの UDP）で、接続・送り直し・Keep-Alive・状態・途絶・離着陸・止める操作を確かめる。
//! 待ち時間は 1/10 に縮める（値の比は実機と同じ）。

use std::collections::VecDeque;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::net::UdpSocket;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use super::*;
use crate::video::VideoHub;
use crate::web::events::EventLog;

/// 待ち時間の倍率（試験だけ）
const SCALE: f64 = 0.1;
/// 試験の 1 つの待ちの上限
const PATIENCE: Duration = Duration::from_secs(10);

/// 偽の Tello の答え方。
#[derive(Debug, Clone, Copy)]
enum Answer {
    Ok,
    /// 届かなかった（動かない・答えない）
    Lost,
    /// 動いたが、応答だけ欠けた
    Mute,
    /// この文を返す（動かない）
    Text(&'static str),
    /// 関係の無い遅れた応答を先に返してから ok
    StrayThenOk(&'static str),
}

struct FakeState {
    h: i32,
    tof: i32,
    bat: i32,
    state_to: Option<SocketAddr>,
    sending_state: bool,
    /// 頭の文字列ごとの、1 回ずつの答えと、その後の答え
    rules: Vec<(&'static str, VecDeque<Answer>, Answer)>,
}

struct Fake {
    addr: SocketAddrV4,
    seen: Arc<Mutex<Vec<(String, Instant)>>>,
    state: Arc<Mutex<FakeState>>,
    tasks: Vec<JoinHandle<()>>,
}

impl Fake {
    async fn start() -> Self {
        let socket = Arc::new(UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap());
        let SocketAddr::V4(addr) = socket.local_addr().unwrap() else { unreachable!() };
        let seen = Arc::new(Mutex::new(Vec::new()));
        let state = Arc::new(Mutex::new(FakeState {
            h: 0,
            tof: 10,
            bat: 87,
            state_to: None,
            sending_state: true,
            rules: Vec::new(),
        }));
        let commands = {
            let (socket, seen, state) = (Arc::clone(&socket), Arc::clone(&seen), Arc::clone(&state));
            tokio::spawn(async move {
                let mut buf = [0u8; 256];
                loop {
                    let Ok((n, from)) = socket.recv_from(&mut buf).await else { continue };
                    let text = String::from_utf8_lossy(&buf[..n]).into_owned();
                    seen.lock().unwrap().push((text.clone(), Instant::now()));
                    let replies = answer(&mut state.lock().unwrap(), &text);
                    for reply in replies {
                        let _ = socket.send_to(reply.as_bytes(), from).await;
                    }
                }
            })
        };
        let packets = {
            let (socket, state) = (Arc::clone(&socket), Arc::clone(&state));
            tokio::spawn(async move {
                let mut time = 0;
                loop {
                    // Tello はおよそ 10 Hz で送る（時間を 1/10 に縮めた分、速く送る）
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    let (to, packet) = {
                        let s = state.lock().unwrap();
                        time += 1;
                        let p = format!(
                            "pitch:0;roll:0;yaw:0;templ:60;temph:62;tof:{};h:{};bat:{};time:{};\r\n",
                            s.tof,
                            s.h,
                            s.bat,
                            time / 100
                        );
                        (s.state_to.filter(|_| s.sending_state), p)
                    };
                    if let Some(to) = to {
                        let _ = socket.send_to(packet.as_bytes(), to).await;
                    }
                }
            })
        };
        Self { addr, seen, state, tasks: vec![commands, packets] }
    }

    fn answer(&self, prefix: &'static str, once: &[Answer], then: Answer) {
        let mut s = self.state.lock().unwrap();
        s.rules.retain(|(p, ..)| *p != prefix);
        s.rules.push((prefix, once.iter().copied().collect(), then));
    }

    fn set(&self, f: impl FnOnce(&mut FakeState)) {
        f(&mut self.state.lock().unwrap());
    }

    fn seen(&self) -> Vec<String> {
        self.seen.lock().unwrap().iter().map(|(t, _)| t.clone()).collect()
    }

    fn count(&self, command: &str) -> usize {
        self.seen().iter().filter(|t| *t == command).count()
    }

    fn at(&self, command: &str) -> Vec<Instant> {
        self.seen.lock().unwrap().iter().filter(|(t, _)| t == command).map(|(_, at)| *at).collect()
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
    }
}

/// 偽の Tello の答え（と動き）。
fn answer(s: &mut FakeState, text: &str) -> Vec<String> {
    if text.starts_with("rc ") {
        return Vec::new(); // rc には答えない
    }
    let rule = s.rules.iter_mut().find(|(p, ..)| text.starts_with(*p));
    let answer = match rule {
        Some((_, once, then)) => once.pop_front().unwrap_or(*then),
        None => Answer::Ok,
    };
    let moves = matches!(answer, Answer::Ok | Answer::Mute | Answer::StrayThenOk(_));
    if moves {
        match text {
            "takeoff" => s.h = 80,
            "land" | "emergency" => s.h = 0,
            _ => {}
        }
    }
    let ok = || if text == "battery?" { s.bat.to_string() } else { "ok".into() };
    match answer {
        Answer::Ok => vec![ok()],
        Answer::Lost | Answer::Mute => Vec::new(),
        Answer::Text(t) => vec![t.into()],
        Answer::StrayThenOk(stray) => vec![stray.into(), ok()],
    }
}

struct Rig {
    drone: Drone,
    fake: Fake,
    events: Arc<EventLog>,
}

impl Rig {
    async fn new() -> Self {
        let fake = Fake::start().await;
        let events = Arc::new(EventLog::new(400));
        let ends = Endpoints { tello: fake.addr, cmd_port: 0, state_port: 0, video_port: 0 };
        let drone = Drone::with(ends, SCALE, Arc::clone(&events), VideoHub::new());
        // 状態パケットの送り先（OS が選んだポート）を偽の Tello に教える
        let link = drone.0.ensure_link().await.unwrap();
        fake.set(|s| s.state_to = Some(link.state_addr));
        Self { drone, fake, events }
    }

    async fn connected() -> Self {
        let rig = Self::new().await;
        assert!(rig.drone.connect());
        rig.until("接続", |d| d.status().connection == Connection::Connected).await;
        rig
    }

    async fn flying() -> Self {
        let rig = Self::connected().await;
        let out = rig.drone.run(Manual::Takeoff, rig.drone.epoch()).await;
        assert_eq!(out.status, StepStatus::Ok, "{out:?}");
        // ok が状態パケットより先に届くことがある（重い時）。高さが追いつくまで待つ
        rig.until("離陸後の高さ", |d| d.status().height_cm == Some(80)).await;
        rig
    }

    /// 偽の Tello に command が n 回届くまで待つ（UDP は届くまで少しかかる）。多く届いたら誤り。
    async fn sent(&self, command: &str, n: usize) {
        self.until(command, |_| self.fake.count(command) >= n).await;
        assert_eq!(self.fake.count(command), n, "{command}");
    }

    async fn until(&self, what: &str, f: impl Fn(&Drone) -> bool) {
        let deadline = Instant::now() + PATIENCE;
        while !f(&self.drone) {
            assert!(
                Instant::now() < deadline,
                "待ちきれません: {what}（{:?}）\n{:#?}",
                self.drone.status(),
                self.messages()
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    fn messages(&self) -> Vec<(String, String)> {
        self.events.since(0).1.into_iter().map(|e| (e.kind, e.message)).collect()
    }

    fn logged(&self, kind: &str, part: &str) -> usize {
        self.messages().iter().filter(|(k, m)| k == kind && m.contains(part)).count()
    }

    async fn done(self) {
        self.drone.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connects_and_follows_the_state() {
    let rig = Rig::new().await;
    assert_eq!(rig.drone.status().link, LinkState::Offline);
    assert!(rig.drone.connect());
    assert!(!rig.drone.connect(), "接続の途中は何もしない");
    rig.until("接続", |d| d.status().connection == Connection::Connected).await;
    let s = rig.drone.status();
    assert_eq!(
        (s.session, s.link, s.responding, s.battery, s.height_cm),
        (1, LinkState::Ok, Some(true), Some(87), Some(0))
    );
    assert_eq!(s.temperature_c, Some(61.0));
    assert_eq!(s.control, Control::Idle);
    assert_eq!(rig.fake.seen()[..3], ["command", "streamon", "battery?"]);
    assert_eq!(rig.logged("system", "Tello に接続しました（バッテリー 87%）"), 1);

    rig.fake.set(|s| (s.bat, s.h) = (55, 33));
    rig.until("状態パケット", |d| d.status().battery == Some(55) && d.status().height_cm == Some(33)).await;
    rig.done().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resends_command_when_the_reply_is_lost() {
    let rig = Rig::new().await;
    rig.fake.answer("command", &[Answer::Lost], Answer::Ok);
    rig.drone.connect();
    rig.until("接続", |d| d.status().connection == Connection::Connected).await;
    assert_eq!(rig.fake.count("command"), 2);
    rig.done().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connect_fails_without_replies_and_reconnect_keeps_connected() {
    let rig = Rig::new().await;
    rig.fake.answer("command", &[], Answer::Lost);
    rig.drone.connect();
    rig.until("失敗", |d| d.status().connection == Connection::Error).await;
    let error = rig.drone.status().error.unwrap();
    assert_eq!(error, "'command' に 5 秒以内に応答がありません（2 回送信）");
    assert_eq!(rig.logged("error", "接続に失敗しました"), 1);

    // 一度つながった後のつなぎ直しの失敗は「接続済み」のまま（Keep-Alive と指示を止めない）
    rig.fake.answer("command", &[], Answer::Ok);
    rig.drone.connect();
    rig.until("接続", |d| d.status().connection == Connection::Connected).await;
    rig.fake.answer("command", &[], Answer::Lost);
    rig.drone.connect();
    rig.until("つなぎ直し", |d| d.status().connection != Connection::Connecting).await;
    assert_eq!(rig.drone.status().connection, Connection::Connected);
    assert_eq!(rig.logged("error", "接続し直せませんでした"), 1);
    rig.done().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn keepalive_asks_the_battery_and_notices_silence() {
    let rig = Rig::connected().await;
    let before = rig.fake.count("battery?");
    rig.until("Keep-Alive", |_| rig.fake.count("battery?") >= before + 2).await;
    let at = rig.fake.at("battery?");
    let gap = at[at.len() - 1] - at[at.len() - 2];
    assert!(gap >= KEEPALIVE_INTERVAL.mul_f64(SCALE * 0.9), "{gap:?}");

    rig.fake.answer("battery?", &[], Answer::Lost);
    rig.until("応答なし", |d| d.status().responding == Some(false)).await;
    // 注意は数えた後に出す（数と注意の間に少し間がある）
    rig.until("応答なしの注意", |_| {
        rig.logged("warn", "Tello がコマンドに応答していません。Wi-Fi の電波状況") == 1
    })
    .await;
    rig.fake.answer("battery?", &[], Answer::Ok);
    rig.until("応答が戻る", |d| d.status().responding == Some(true)).await;
    rig.until("戻った記録", |_| rig.logged("system", "Tello のコマンド応答が戻りました") == 1).await;
    assert_eq!(rig.logged("warn", "Tello がコマンドに応答していません"), 1, "注意は 1 度だけ");
    rig.done().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn link_loss_is_noticed_once_and_only_land_is_sent() {
    let rig = Rig::flying().await;
    rig.fake.set(|s| s.sending_state = false);
    rig.until("途絶", |d| d.status().link == LinkState::Lost).await;
    // 接続の番号は、見張り（0.25 秒ごと）が途絶に気付いた時に進む
    rig.until("接続の番号", |d| d.status().session == 2).await;
    tokio::time::sleep(LINK_LOST_AFTER.mul_f64(SCALE * 2.0)).await;
    assert_eq!(rig.logged("warn", "状態パケットが途絶えました"), 1);

    let out = rig.drone.run(Manual::Move(Move::Forward, 50), rig.drone.epoch()).await;
    assert_eq!((out.status, out.note.as_str()), (StepStatus::Error, "機体との通信が途絶しているため中止しました"));
    assert_eq!(rig.fake.count("forward 50"), 0);
    let out = rig.drone.run(Manual::Land, rig.drone.epoch()).await;
    assert_eq!(out.status, StepStatus::Ok, "{out:?}");
    assert!(out.note.contains("応答を待たずに着陸命令を送りました"));
    rig.sent("land", 1).await;

    rig.fake.set(|s| s.sending_state = true);
    rig.until("回復", |d| d.status().link == LinkState::Ok).await;
    rig.until("回復の記録", |_| rig.logged("system", "機体との通信が回復しました") == 1).await;
    rig.until("着地", |d| !d.is_flying()).await;
    rig.done().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn takeoff_moves_and_land_with_limits() {
    let rig = Rig::flying().await;
    assert!(rig.drone.is_flying());
    let epoch = rig.drone.epoch();
    let out = rig.drone.run(Manual::Move(Move::Up, 500), epoch).await;
    assert_eq!((out.status, out.note.as_str()), (StepStatus::Ok, "安全制限: 500cm → 80cm"));
    assert_eq!(rig.fake.count("up 80"), 1);

    rig.fake.set(|s| s.h = 190);
    rig.until("高さ", |d| d.status().height_cm == Some(190)).await;
    let out = rig.drone.run(Manual::Move(Move::Up, 50), epoch).await;
    assert_eq!((out.status, out.note.as_str()), (StepStatus::Skipped, "高度上限 200cm に達しています"));

    rig.fake.set(|s| s.h = 150);
    rig.until("高さ", |d| d.status().height_cm == Some(150)).await;
    let out = rig.drone.run(Manual::Move(Move::Up, 80), epoch).await;
    assert_eq!((out.status, out.step), (StepStatus::Ok, Manual::Move(Move::Up, 50)));
    assert_eq!(out.note, "高度上限により 80cm → 50cm");

    rig.fake.answer("flip", &[Answer::Text("error Not enough battery")], Answer::Ok);
    let out = rig.drone.run(Manual::Flip(Flip::Left), epoch).await;
    assert_eq!(
        (out.status, out.note.as_str()),
        (StepStatus::Error, "Tello が 'flip l' を拒否しました（error Not enough battery）")
    );

    let out = rig.drone.run(Manual::Land, epoch).await;
    assert_eq!(out.status, StepStatus::Ok);
    assert!(!rig.drone.is_flying());
    rig.until("地上", |d| d.status().height_cm == Some(0)).await;
    tokio::time::sleep(STATE_CATCHUP.mul_f64(SCALE * 1.5)).await;
    let out = rig.drone.run(Manual::Land, epoch).await;
    assert_eq!((out.status, out.note.as_str()), (StepStatus::Skipped, "すでに着陸しています"));
    rig.done().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refuses_by_the_drone_state() {
    let rig = Rig::new().await;
    let out = rig.drone.run(Manual::Takeoff, 0).await;
    assert_eq!((out.status, out.note.as_str()), (StepStatus::Skipped, "未接続のため実行しません（シミュレーション）"));
    rig.fake.set(|s| s.bat = 12);
    rig.drone.connect();
    rig.until("接続", |d| d.status().connection == Connection::Connected).await;
    let out = rig.drone.run(Manual::Move(Move::Forward, 30), 0).await;
    assert_eq!((out.status, out.note.as_str()), (StepStatus::Skipped, "飛行中ではありません（先に離陸が必要です）"));
    let out = rig.drone.run(Manual::Takeoff, 0).await;
    assert_eq!(
        (out.status, out.note.as_str()),
        (StepStatus::Error, "バッテリー 12% では離陸できません（15% 以上が必要）")
    );
    assert_eq!(rig.fake.count("takeoff"), 0);

    rig.fake.set(|s| s.bat = 40);
    rig.until("電池", |d| d.status().battery == Some(40)).await;
    assert_eq!(rig.drone.run(Manual::Takeoff, 0).await.status, StepStatus::Ok);
    let out = rig.drone.run(Manual::Flip(Flip::Back), 0).await;
    assert_eq!(
        (out.status, out.note.as_str()),
        (StepStatus::Skipped, "宙返りにはバッテリー 50% 以上が必要です（現在 40%）")
    );
    let out = rig.drone.run(Manual::Takeoff, 0).await;
    assert_eq!((out.status, out.note.as_str()), (StepStatus::Skipped, "すでに飛行中です"));
    rig.done().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn takeoff_is_confirmed_by_height_and_resent_once() {
    // 応答だけ欠けた: 高さで成功にする
    let rig = Rig::connected().await;
    rig.fake.answer("takeoff", &[Answer::Mute], Answer::Ok);
    let out = rig.drone.run(Manual::Takeoff, 0).await;
    assert_eq!(
        (out.status, out.note.as_str()),
        (StepStatus::Ok, "応答は届きませんでしたが、高度から離陸を確認しました")
    );
    assert!(rig.drone.is_flying());
    rig.done().await;

    // 届かなかった: 4 秒たっても応答も上昇も無ければ 1 回だけ送り直す
    let rig = Rig::connected().await;
    rig.fake.answer("takeoff", &[Answer::Lost], Answer::Ok);
    let out = rig.drone.run(Manual::Takeoff, 0).await;
    assert_eq!((out.status, out.note.as_str()), (StepStatus::Ok, "1 回目の送信が届かなかったため再送しました"));
    assert_eq!(rig.fake.count("takeoff"), 2);
    let at = rig.fake.at("takeoff");
    assert!(at[1] - at[0] >= TAKEOFF_RESEND_AFTER.mul_f64(SCALE * 0.9));
    assert_eq!(rig.logged("warn", "離陸コマンドが届いていない可能性があるため"), 1);
    rig.done().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_late_query_reply_is_not_taken_for_takeoff() {
    let rig = Rig::connected().await;
    // takeoff の ok より先に、前の battery? への遅れた "87" が届く
    rig.fake.answer("takeoff", &[Answer::StrayThenOk("87")], Answer::Ok);
    let out = rig.drone.run(Manual::Takeoff, 0).await;
    assert_eq!((out.status, out.note.as_str()), (StepStatus::Ok, ""));
    rig.done().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_does_not_wait_for_a_running_command() {
    let rig = Rig::flying().await;
    rig.fake.answer("forward", &[], Answer::Mute);
    let epoch = rig.drone.epoch();
    let moving = tokio::spawn({
        let d = rig.drone.clone();
        async move { d.run(Manual::Move(Move::Forward, 50), epoch).await }
    });
    rig.until("手動の操作", |d| d.control() == Control::Manual).await;
    // 2 つ目の操作は、コマンドのロックを待っている
    let waiting = tokio::spawn({
        let d = rig.drone.clone();
        async move { d.run(Manual::Rotate(Turn::Cw, 90), epoch).await }
    });
    tokio::time::sleep(Duration::from_millis(20)).await;

    let started = Instant::now();
    let reply = rig.drone.stop_motion("停止ボタンにより接近をやめ、ホバリングします").await;
    assert!(started.elapsed() < Duration::from_millis(100), "{:?}", started.elapsed());
    assert!(reply.ok);
    assert_eq!(reply.message, "移動を止めてホバリングします");
    rig.sent("stop", 1).await;
    assert_ne!(rig.drone.epoch(), epoch);

    let waiting = waiting.await.unwrap();
    assert_eq!((waiting.status, waiting.note.as_str()), (StepStatus::Aborted, "停止の指示によりキャンセルされました"));
    // stop への ok を受けても、止められた後なので「中断」
    let moving = moving.await.unwrap();
    assert_eq!((moving.status, moving.note.as_str()), (StepStatus::Aborted, "停止の指示により中断されました"));
    assert_eq!(rig.fake.count("cw 90"), 0);
    assert!(rig.drone.is_flying());
    rig.done().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_a_link_stop_operations_only_cancel() {
    let events = Arc::new(EventLog::new(400));
    let ends = Endpoints::tello(Ipv4Addr::LOCALHOST);
    let drone = Drone::with(ends, SCALE, Arc::clone(&events), VideoHub::new());
    let reply = drone.stop_motion("停止ボタン").await;
    assert_eq!((reply.ok, reply.message.as_str()), (false, "未接続です。実行予定のコマンドはキャンセルしました。"));
    assert_eq!(drone.cancel_note("キャンセルされました"), "停止の指示によりキャンセルされました");
    let reply = drone.emergency_land().await;
    assert_eq!((reply.ok, reply.message.as_str()), (false, "未接続です。実行予定のコマンドはキャンセルしました。"));
    assert_eq!(drone.emergency_stop().await.message, "未接続です");
    assert_eq!(drone.epoch(), 3);
    assert_eq!(drone.status().connection, Connection::Disconnected);
    let kinds: Vec<_> = events.since(0).1.into_iter().map(|e| e.kind).collect();
    assert_eq!(kinds, ["system", "emergency"]);
    drone.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn emergency_stop_bypasses_a_running_command() {
    let rig = Rig::flying().await;
    rig.fake.answer("forward", &[], Answer::Mute);
    let epoch = rig.drone.epoch();
    let moving = tokio::spawn({
        let d = rig.drone.clone();
        async move { d.run(Manual::Move(Move::Forward, 50), epoch).await }
    });
    rig.until("手動の操作", |d| d.control() == Control::Manual).await;
    let started = Instant::now();
    let reply = rig.drone.emergency_stop().await;
    assert!(started.elapsed() < Duration::from_millis(100), "{:?}", started.elapsed());
    assert_eq!((reply.ok, reply.message.as_str()), (true, "モーター停止命令を送信しました"));
    rig.sent("emergency", EMERGENCY_REPEATS as usize).await;
    assert!(!rig.drone.is_flying());
    assert_eq!(rig.logged("emergency", "モーター緊急停止を送信しました"), 1);
    let moving = moving.await.unwrap();
    assert_eq!((moving.status, moving.note.as_str()), (StepStatus::Aborted, "モーターの緊急停止により中断されました"));
    rig.done().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn emergency_land_sends_stop_then_land_and_confirms() {
    let rig = Rig::flying().await;
    let reply = rig.drone.emergency_land().await;
    assert_eq!((reply.ok, reply.message.as_str()), (true, "着陸命令を送信しました"));
    rig.sent("stop", 1).await;
    rig.sent("land", 1).await;
    let (stop, land) = (rig.fake.at("stop"), rig.fake.at("land"));
    assert!(land[0] - stop[0] >= EMERGENCY_LAND_GAP.mul_f64(SCALE * 0.9));
    rig.until("着地の確かめ", |d| !d.is_flying()).await;
    assert_eq!(rig.logged("system", "着陸を確認しました"), 1);
    rig.done().await;

    // land が届かない: ロックを取って送り直し、それでもだめなら知らせる
    let rig = Rig::flying().await;
    rig.fake.answer("land", &[], Answer::Lost);
    rig.drone.emergency_land().await;
    rig.until("確かめの失敗", |_| rig.logged("error", "着陸を確認できませんでした") == 1).await;
    assert_eq!(rig.fake.count("land"), 1 + LAND_ATTEMPTS as usize);
    rig.done().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rc_is_gated_by_its_owner() {
    let rig = Rig::flying().await;
    let run = rig.drone.start_rc();
    assert!(rig.drone.send_rc(&run, Rc { lr: 0, fb: 20, ud: 0, yaw: -5 }));
    assert_eq!(rig.drone.control(), Control::Tracking);
    rig.until("rc", |_| rig.fake.count("rc 0 20 0 -5") == 1).await;

    let reply = rig.drone.stop_motion("停止ボタンにより接近をやめ、ホバリングします").await;
    assert_eq!(reply.message, "接近をやめてホバリングします");
    assert!(!rig.drone.send_rc(&run, Rc { lr: 0, fb: 30, ud: 0, yaw: 0 }), "取り消した後は送らない");
    rig.until("rc 0", |_| rig.fake.count("rc 0 0 0 0") == RC_ZERO_REPEATS as usize).await;
    assert_eq!(rig.fake.count("rc 0 30 0 0"), 0);
    assert_eq!(rig.drone.control(), Control::Idle);
    assert_eq!(rig.logged("system", "停止ボタンにより接近をやめ"), 1);

    // 画面が全部切れた: 計画を捨てて rc 0、着陸はしない
    let run = rig.drone.start_rc();
    let epoch = rig.drone.epoch();
    assert!(rig.drone.stop_tracking("Web 画面との接続が切れたため、接近をやめてホバリングします").await);
    assert!(!rig.drone.rc_owner(&run));
    assert_ne!(rig.drone.epoch(), epoch);
    assert_eq!(rig.drone.cancel_note("キャンセルされました"), "操作画面との接続切れによりキャンセルされました");
    assert_eq!(rig.logged("warn", "Web 画面との接続が切れた"), 1);
    assert_eq!(rig.fake.count("land"), 0);

    // 緊急着陸は rc 0 を送らずに止める
    let zeros = 2 * RC_ZERO_REPEATS as usize;
    rig.until("rc 0", |_| rig.fake.count("rc 0 0 0 0") == zeros).await;
    let run = rig.drone.start_rc();
    rig.drone.emergency_land().await;
    assert!(!rig.drone.rc_owner(&run));
    assert_eq!(rig.fake.count("rc 0 0 0 0"), zeros);
    rig.done().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_lands_when_flying() {
    let rig = Rig::flying().await;
    rig.drone.shutdown().await;
    assert_eq!(rig.fake.count("land"), 1);
    assert!(!rig.drone.is_flying());
    assert_eq!(rig.logged("system", "着陸を確認しました"), 1);
}
