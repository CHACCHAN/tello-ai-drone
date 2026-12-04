//! 試験用の偽の Tello（ループバックの UDP）と、それにつないだ機体（`Rig`）。tello の試験と、指示の流れ（pilot）の試験で使う。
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
pub(crate) const SCALE: f64 = 0.1;
/// 試験の 1 つの待ちの上限
pub(crate) const PATIENCE: Duration = Duration::from_secs(10);

/// 偽の Tello の答え方。
#[derive(Debug, Clone, Copy)]
pub(crate) enum Answer {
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

pub(crate) struct FakeState {
    pub(crate) h: i32,
    pub(crate) tof: i32,
    pub(crate) bat: i32,
    pub(crate) state_to: Option<SocketAddr>,
    pub(crate) sending_state: bool,
    /// 頭の文字列ごとの、1 回ずつの答えと、その後の答え
    pub(crate) rules: Vec<(&'static str, VecDeque<Answer>, Answer)>,
}

pub(crate) struct Fake {
    pub(crate) addr: SocketAddrV4,
    pub(crate) seen: Arc<Mutex<Vec<(String, Instant)>>>,
    pub(crate) state: Arc<Mutex<FakeState>>,
    pub(crate) tasks: Vec<JoinHandle<()>>,
}

impl Fake {
    pub(crate) async fn start() -> Self {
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

    pub(crate) fn answer(&self, prefix: &'static str, once: &[Answer], then: Answer) {
        let mut s = self.state.lock().unwrap();
        s.rules.retain(|(p, ..)| *p != prefix);
        s.rules.push((prefix, once.iter().copied().collect(), then));
    }

    pub(crate) fn set(&self, f: impl FnOnce(&mut FakeState)) {
        f(&mut self.state.lock().unwrap());
    }

    pub(crate) fn seen(&self) -> Vec<String> {
        self.seen.lock().unwrap().iter().map(|(t, _)| t.clone()).collect()
    }

    pub(crate) fn count(&self, command: &str) -> usize {
        self.seen().iter().filter(|t| *t == command).count()
    }

    pub(crate) fn at(&self, command: &str) -> Vec<Instant> {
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

pub(crate) struct Rig {
    pub(crate) drone: Drone,
    pub(crate) fake: Fake,
    pub(crate) events: Arc<EventLog>,
    pub(crate) video: Arc<VideoHub>,
}

impl Rig {
    pub(crate) async fn new() -> Self {
        let fake = Fake::start().await;
        let events = Arc::new(EventLog::new(400));
        let ends = Endpoints { tello: fake.addr, cmd_port: 0, state_port: 0, video_port: 0 };
        let video = VideoHub::new();
        let drone = Drone::with(ends, SCALE, Arc::clone(&events), Arc::clone(&video));
        // 状態パケットの送り先（OS が選んだポート）を偽の Tello に教える
        let link = drone.0.ensure_link().await.unwrap();
        fake.set(|s| s.state_to = Some(link.state_addr));
        Self { drone, fake, events, video }
    }

    pub(crate) async fn connected() -> Self {
        let rig = Self::new().await;
        assert!(rig.drone.connect());
        rig.until("接続", |d| d.status().connection == Connection::Connected).await;
        rig
    }

    pub(crate) async fn flying() -> Self {
        let rig = Self::connected().await;
        let out = rig.drone.run(Manual::Takeoff, rig.drone.epoch()).await;
        assert_eq!(out.status, StepStatus::Ok, "{out:?}");
        // ok が状態パケットより先に届くことがある（重い時）。高さが追いつくまで待つ
        rig.until("離陸後の高さ", |d| d.status().height_cm == Some(80)).await;
        rig
    }

    /// 偽の Tello に command が n 回届くまで待つ（UDP は届くまで少しかかる）。多く届いたら誤り。
    pub(crate) async fn sent(&self, command: &str, n: usize) {
        self.until(command, |_| self.fake.count(command) >= n).await;
        assert_eq!(self.fake.count(command), n, "{command}");
    }

    pub(crate) async fn until(&self, what: &str, f: impl Fn(&Drone) -> bool) {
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

    pub(crate) fn messages(&self) -> Vec<(String, String)> {
        self.events.since(0).1.into_iter().map(|e| (e.kind, e.message)).collect()
    }

    pub(crate) fn logged(&self, kind: &str, part: &str) -> usize {
        self.messages().iter().filter(|(k, m)| k == kind && m.contains(part)).count()
    }

    pub(crate) async fn done(self) {
        self.drone.shutdown().await;
    }
}
