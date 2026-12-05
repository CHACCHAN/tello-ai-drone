//! 接近・追従 1 回分の状態（始めの大きさ・見失いの数・確かめた値・近づく速さ）と、1 フレームごとの判断。

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use serde::Serialize;

use super::depth::{self, Gauge, Which};
use super::law::{self, Command, Input};
use super::{Mode, Rc, Rect};
use crate::limits::{STOP_AREA_RATIO, STOP_GROWTH_RATIO, STOP_WIDTH_RATIO};

/// 追尾の確かさがこれ未満のフレームでは動かない。Python 版（MixFormerV2）で決めた値。SAM 2.1 で測り直す
pub const SCORE_MIN: f32 = 0.35;
/// 確かでないフレームがこれだけ続いたら見失い（30 fps で約 0.5 秒）。測り直す
const LOST_FRAMES: u32 = 15;
/// 確かなフレームのこの数の枠の中央値を「始めの大きさ」にする（LLM の枠は粗いので混ぜない）。決まるまで動かない
const BASELINE_FRAMES: usize = 5;
/// 着いたと測れた値が、続けてこのフレーム数で止まる（2026-12-04、小さな椅子で枠が 1 フレーム跳ね、動く前に止まった）
const CONFIRM_FRAMES: usize = 2;
/// 接近 1 回・追従 1 回の長さの上限
pub const APPROACH_MAX: Duration = Duration::from_secs(60);
pub const FOLLOW_MAX: Duration = Duration::from_secs(180);
/// 新しいフレームがこれだけ来なければ止まる。受けてからこれより古いフレームは使わない
pub const FRAME_TIMEOUT: Duration = Duration::from_millis(500);
/// rc の間隔の下限。上限 30 Hz の 0.8 倍の間隔（0.8 はフレームの間隔の揺らぎの余裕）
const RC_MIN_GAP: Duration = Duration::from_micros(26_667);
/// 途中で止まる電池の残り（%）。始められる下限は limits::MIN_BATTERY_APPROACH
const ABORT_BATTERY: u32 = 10;
/// 近づく速さを測る幅（短いと速く気づくが揺れる）
const RATE_WINDOW: Duration = Duration::from_millis(600);
/// 目標の枠の短い辺の下限（px）。これより小さい枠では始めない。測り直す
pub const MIN_BOX_PX: f32 = 16.0;

/// 機体の様子（1 フレームごとに見る）。
#[derive(Debug, Clone, Copy, Default)]
pub struct Flight {
    /// 接続していて、状態パケットが届いている
    pub linked: bool,
    pub flying: bool,
    pub battery: Option<u32>,
    pub height_cm: Option<i32>,
}

/// 追尾の 1 フレーム分の結果。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tracked {
    pub rect: Rect,
    /// 確かさ（0〜1）
    pub score: f32,
}

/// 止まった理由（app.js の WORDS.stop）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum StopKind {
    Video,
    Link,
    Landed,
    Battery,
    Timeout,
    Lost,
    Arrived,
    Depth,
    Error,
    Cancelled,
    Emergency,
}

/// 記録の欄の種類（app.js の WORDS.event）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    System,
    Warn,
    Error,
}

impl Level {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Warn => "warn",
            Self::Error => "error",
        }
    }
}

/// 止まる時の理由と、記録に出す文。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stop {
    pub kind: StopKind,
    pub level: Level,
    pub message: String,
}

impl Stop {
    pub fn new(kind: StopKind, level: Level, message: impl Into<String>) -> Self {
        Self { kind, level, message: message.into() }
    }
}

/// 1 フレームの判断。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// この rc を送る
    Send(Rc),
    /// 前の rc から間が短いので、このフレームは送らない
    Skip,
    /// 止まる（rc 0 を続けて送り、待機に戻る）
    Stop(Stop),
}

/// 枠が小さすぎて追えない時の理由。
pub fn too_small(rect: Rect) -> Option<String> {
    (rect.w.min(rect.h) < MIN_BOX_PX)
        .then(|| format!("目標が小さすぎます（{:.0}×{:.0} px。短い辺が {MIN_BOX_PX:.0} px 以上要る）", rect.w, rect.h))
}

/// 接近・追従 1 回分。
#[derive(Debug)]
pub struct Servo {
    mode: Mode,
    label: String,
    frame: (u32, u32),
    started_at: Instant,
    last_frame_at: Instant,
    last_cmd_at: Instant,
    last_rc_at: Option<Instant>,
    rect: Rect,
    score: f32,
    lost: u32,
    rc: Rc,
    cmd: Option<Command>,
    base_samples: Vec<(f64, f64)>,
    base: Option<(f64, f64)>,
    /// 接近: 直近 CONFIRM_FRAMES の（近さ, 大きさの到達率, 拡大率の到達率, 到達率）。その最小が「確かめた値」
    recent: VecDeque<[f64; 4]>,
    /// 接近: 確かめた値のそれまでの最大。速さはこの近さより遠いと見なさず、大きさか拡大率が 1 に達したら着いた
    peak: [f64; 4],
    /// ln(近さ) の直近の値（近づく速さを測る。確かなフレームだけ）
    near_history: VecDeque<(Instant, f64)>,
    /// 直近 1 秒に受けたフレーム（画面の fps）
    updates: VecDeque<Instant>,
    pub depth: Gauge,
}

impl Servo {
    /// rect は始めのフレームの目標の枠（LLM か検出の枠）。始めの大きさには使わない。
    pub fn new(mode: Mode, label: impl Into<String>, frame: (u32, u32), rect: Rect, now: Instant) -> Self {
        Self {
            mode,
            label: label.into(),
            frame,
            started_at: now,
            last_frame_at: now,
            last_cmd_at: now,
            last_rc_at: None,
            rect,
            score: 1.0,
            lost: 0,
            rc: Rc::ZERO,
            cmd: None,
            base_samples: Vec::with_capacity(BASELINE_FRAMES),
            base: None,
            recent: VecDeque::with_capacity(CONFIRM_FRAMES + 1),
            peak: [0.0; 4],
            near_history: VecDeque::new(),
            updates: VecDeque::new(),
            depth: Gauge::default(),
        }
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    pub fn label(&self) -> &str {
        &self.label
    }

    /// 画面の大きさ（幅, 高さ）。
    pub fn frame_size(&self) -> (u32, u32) {
        self.frame
    }

    /// いまの目標の枠（画素）。
    pub fn rect(&self) -> Rect {
        self.rect
    }

    /// 新しいフレームが来ない時に呼ぶ。最後のフレームから FRAME_TIMEOUT を超えたら止まる。
    pub fn no_frame(&self, now: Instant) -> Option<Stop> {
        (now.saturating_duration_since(self.last_frame_at) > FRAME_TIMEOUT)
            .then(|| Stop::new(StopKind::Video, Level::Warn, "映像が途切れたため接近をやめ、ホバリングします"))
    }

    /// 新しいフレーム 1 つ分の判断。止まる判定は、確かさに関係なく毎フレーム見る（止まる側はいつも安全）。
    pub fn frame(&mut self, now: Instant, tracked: Tracked, flight: Flight) -> Step {
        let follow = self.mode == Mode::Follow;
        self.last_frame_at = now;
        self.updates.push_back(now);
        while self.updates.front().is_some_and(|t| now.duration_since(*t) > Duration::from_secs(1)) {
            self.updates.pop_front();
        }

        if let Some(stop) = self.check_flight(now, flight) {
            return Step::Stop(stop);
        }

        let depth = self.depth.progress(now, follow);
        // NaN・無限の枠（推論の桁あふれ）は、見えていないとみなす（前の枠のまま・確かさ 0。動かず、続けば見失う）
        let r = tracked.rect;
        let tracked = if [r.x, r.y, r.w, r.h].iter().all(|v| v.is_finite()) {
            tracked
        } else {
            Tracked { rect: self.rect, score: 0.0 }
        };
        // 確かさが NaN でも、確かとはしない（NaN との比べは false）
        let confident = tracked.score >= SCORE_MIN;
        self.lost = if confident { 0 } else { self.lost + 1 };
        if self.base.is_none() && confident {
            self.base_samples.push((f64::from(tracked.rect.w), f64::from(tracked.rect.h)));
            if self.base_samples.len() >= BASELINE_FRAMES {
                let base =
                    (median(self.base_samples.iter().map(|s| s.0)), median(self.base_samples.iter().map(|s| s.1)));
                tracing::debug!(
                    "始めの枠の大きさ: {:.0}×{:.0}（追尾の {} フレームの中央値）",
                    base.0,
                    base.1,
                    BASELINE_FRAMES
                );
                self.base = Some(base);
                // 近さの測り方が変わる（拡大率が加わる）ので、近づく速さを測り直す
                self.near_history.clear();
            }
        }

        let raw_near = law::measure(tracked.rect, self.frame, if follow { None } else { self.base }).near;
        if confident {
            let near = if follow { raw_near } else { raw_near.max(self.peak[0]) };
            self.near_history.push_back((now, near.ln()));
        }
        while self.near_history.front().is_some_and(|(t, _)| now.duration_since(*t) > RATE_WINDOW) {
            self.near_history.pop_front();
        }
        let cmd = law::command(
            tracked.rect,
            self.frame,
            self.mode,
            self.base,
            Input {
                depth: depth.map(|(p, _)| p),
                height_cm: flight.height_cm,
                prev_fb: f64::from(self.rc.fb),
                dt: now.duration_since(self.last_cmd_at).as_secs_f64(),
                rate: law::closing_rate(&self.near_history),
                floor_near: if follow { 0.0 } else { self.peak[0] },
            },
        );
        if confident && self.base.is_some() && !follow {
            self.recent.push_back([raw_near, cmd.measure.size, cmd.measure.growth, cmd.progress]);
            while self.recent.len() > CONFIRM_FRAMES {
                self.recent.pop_front();
            }
            if self.recent.len() == CONFIRM_FRAMES {
                for i in 0..4 {
                    let confirmed = self.recent.iter().map(|r| r[i]).fold(f64::INFINITY, f64::min);
                    self.peak[i] = self.peak[i].max(confirmed);
                }
            }
        }
        // 確かでないフレーム・始めの大きさが決まる前は動かない（前の速さも 0 にし、次はまた 0 から加速する）
        let rc = if confident && self.base.is_some() { cmd.rc } else { Rc::ZERO };
        self.rect = tracked.rect;
        self.score = tracked.score;
        self.rc = rc;
        self.cmd = Some(cmd);
        self.last_cmd_at = now;

        if let Some(stop) = self.check_arrival(depth) {
            return Step::Stop(stop);
        }
        if self.last_rc_at.is_none_or(|t| now.duration_since(t) >= RC_MIN_GAP) {
            self.last_rc_at = Some(now);
            Step::Send(rc)
        } else {
            Step::Skip
        }
    }

    fn check_flight(&self, now: Instant, flight: Flight) -> Option<Stop> {
        let warn = |kind, message: String| Some(Stop::new(kind, Level::Warn, message));
        if !flight.linked {
            return warn(StopKind::Link, "機体との通信が途絶えたため接近をやめました".into());
        }
        if !flight.flying {
            return warn(StopKind::Landed, "機体が飛行中ではなくなったため接近をやめました".into());
        }
        if let Some(battery) = flight.battery.filter(|b| *b < ABORT_BATTERY) {
            return warn(
                StopKind::Battery,
                format!("バッテリーが {battery}% に下がったため接近をやめ、ホバリングします"),
            );
        }
        let follow = self.mode == Mode::Follow;
        let limit = if follow { FOLLOW_MAX } else { APPROACH_MAX };
        if now.duration_since(self.started_at) > limit {
            let s = limit.as_secs();
            return warn(
                StopKind::Timeout,
                if follow {
                    format!("{s} 秒ついていったので止まりました")
                } else {
                    format!("{s} 秒以内に到達できなかったため停止しました")
                },
            );
        }
        None
    }

    fn check_arrival(&self, depth: Option<(f64, Which)>) -> Option<Stop> {
        if self.lost >= LOST_FRAMES {
            return Some(Stop::new(StopKind::Lost, Level::Warn, "ターゲット見失いにより停止しました"));
        }
        // 追従は着いても止まらない（近すぎれば下がる。前の物に近すぎる間は進まないだけ）
        if self.mode == Mode::Follow {
            return None;
        }
        let label = &self.label;
        let [_, size, growth, _] = self.peak;
        if size >= 1.0 {
            return Some(Stop::new(StopKind::Arrived, Level::System, format!("「{label}」の手前に着きました")));
        }
        if growth >= 1.0 {
            return Some(Stop::new(
                StopKind::Arrived,
                Level::System,
                format!("「{label}」に十分近づいたため止まりました（始めの距離の約 1/{STOP_GROWTH_RATIO}）"),
            ));
        }
        match depth {
            Some((p, Which::Target)) if p >= 1.0 => Some(Stop::new(
                StopKind::Depth,
                Level::Warn,
                format!("「{label}」に十分近づいたため止まりました（奥行きの推定）"),
            )),
            Some((p, Which::Center)) if p >= 1.0 => {
                Some(Stop::new(StopKind::Depth, Level::Warn, "前の物に近づきすぎたため止まりました"))
            }
            _ => None,
        }
    }

    /// 画面の枠と様子（枠は 0〜1 の座標）。止まった後の「最後の結果」は、外の側が足す。
    pub fn telemetry(&self, now: Instant) -> Telemetry {
        let (fw, fh) = (f64::from(self.frame.0), f64::from(self.frame.1));
        let [x, y, w, h] = [self.rect.x, self.rect.y, self.rect.w, self.rect.h].map(f64::from);
        let cmd = self.cmd;
        let r3 = |v: f64| (v * 1000.0).round() / 1000.0;
        Telemetry {
            active: true,
            mode: self.mode,
            label: self.label.clone(),
            rect: [x / fw, y / fh, w / fw, h / fh],
            score: r3(f64::from(self.score)),
            confident: self.score >= SCORE_MIN,
            progress: r3(cmd.map_or(0.0, |c| c.progress)),
            size_progress: r3(cmd.map_or(0.0, |c| c.measure.size)),
            growth_progress: r3(cmd.map_or(0.0, |c| c.measure.growth)),
            closeness: r3(cmd.map_or(0.0, |c| c.near)),
            ttc_s: cmd.and_then(|c| c.ttc_s).map(|t| (t * 100.0).round() / 100.0),
            rc: self.rc.as_array(),
            fps: self.updates.len(),
            elapsed_s: (now.saturating_duration_since(self.started_at).as_secs_f64() * 10.0).round() / 10.0,
            depth: self.depth.telemetry(now),
            stop_line: StopLine { width: STOP_WIDTH_RATIO, area: STOP_AREA_RATIO, growth: STOP_GROWTH_RATIO },
        }
    }
}

/// /ws/telemetry の servo（Python 版と同じ形）。
#[derive(Debug, Clone, Serialize)]
pub struct Telemetry {
    pub active: bool,
    pub mode: Mode,
    pub label: String,
    #[serde(rename = "box")]
    pub rect: [f64; 4],
    pub score: f64,
    pub confident: bool,
    pub progress: f64,
    pub size_progress: f64,
    pub growth_progress: f64,
    pub closeness: f64,
    pub ttc_s: Option<f64>,
    pub rc: [i32; 4],
    pub fps: usize,
    pub elapsed_s: f64,
    pub depth: depth::Telemetry,
    pub stop_line: StopLine,
}

#[derive(Debug, Clone, Serialize)]
pub struct StopLine {
    pub width: f64,
    pub area: f64,
    pub growth: f64,
}

fn median(values: impl Iterator<Item = f64>) -> f64 {
    let mut v: Vec<f64> = values.collect();
    v.sort_by(f64::total_cmp);
    let n = v.len();
    if n == 0 {
        0.0
    } else if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vision::Readings;

    const FRAME: (u32, u32) = (960, 720);
    const DT: Duration = Duration::from_millis(33);
    const FLYING: Flight = Flight { linked: true, flying: true, battery: Some(80), height_cm: Some(100) };

    /// 正面の箱（幅 0.5 m・高さ 0.4 m）。距離 d（m）の時、画面の幅 960 px・水平の画角 70° で見える枠
    fn box_at(d: f64) -> Rect {
        let px_per_m = 480.0 / (d * (35.0_f64).to_radians().tan());
        let (w, h) = (0.5 * px_per_m, 0.4 * px_per_m);
        Rect { x: (480.0 - w / 2.0) as f32, y: (360.0 - h / 2.0) as f32, w: w as f32, h: h as f32 }
    }

    /// 簡単な機体: rc の fb 1 あたり 1 cm/s で進む（Tello の rc 100 ≒ 1 m/s 前後）
    struct Sim {
        now: Instant,
        distance_m: f64,
        /// 深度の読みを距離の逆数にする（false: いつも同じ。深度では止まらない）
        depth_follows: bool,
    }

    impl Sim {
        fn new(distance_m: f64) -> Self {
            Self { now: Instant::now(), distance_m, depth_follows: false }
        }

        fn run(&mut self, servo: &mut Servo, frames: usize, score: f32) -> Option<Stop> {
            for _ in 0..frames {
                self.now += DT;
                // 深度は毎フレーム新しい
                let inv = if self.depth_follows { (1.0 / self.distance_m) as f32 } else { 0.5 };
                servo.depth.update(self.now, Readings { target: Some(inv), center: Some(inv), p99: 2.0 }, DT);
                let tracked = Tracked { rect: box_at(self.distance_m), score };
                match servo.frame(self.now, tracked, FLYING) {
                    Step::Send(rc) => self.distance_m -= f64::from(rc.fb) / 100.0 * DT.as_secs_f64(),
                    Step::Skip => {}
                    Step::Stop(stop) => return Some(stop),
                }
            }
            None
        }
    }

    #[test]
    fn approaches_and_stops_before_the_target() {
        let mut sim = Sim::new(3.0);
        let mut servo = Servo::new(Mode::Approach, "箱", FRAME, box_at(3.0), sim.now);
        // 始めの大きさが決まるまでは動かない
        assert!(sim.run(&mut servo, BASELINE_FRAMES - 1, 0.9).is_none());
        assert_eq!(sim.distance_m, 3.0);
        let stop = sim.run(&mut servo, 30 * 60, 0.9).expect("止まる");
        assert_eq!(stop.kind, StopKind::Arrived, "{stop:?}");
        // 幅が画面の 60% になる距離（約 0.6 m）の手前で、ぶつかる前に止まる
        assert!(sim.distance_m > 0.3 && sim.distance_m < 0.7, "{}", sim.distance_m);
        assert!(servo.telemetry(sim.now).elapsed_s < 60.0);
    }

    #[test]
    fn depth_stops_at_a_third_of_the_start_distance() {
        let mut sim = Sim::new(3.0);
        sim.depth_follows = true;
        let mut servo = Servo::new(Mode::Approach, "箱", FRAME, box_at(3.0), sim.now);
        let stop = sim.run(&mut servo, 30 * 60, 0.9).expect("止まる");
        assert_eq!(stop.kind, StopKind::Depth, "{stop:?}");
        assert!((sim.distance_m - 1.0).abs() < 0.15, "{}", sim.distance_m);
    }

    #[test]
    fn stops_when_lost() {
        let mut sim = Sim::new(3.0);
        let mut servo = Servo::new(Mode::Approach, "箱", FRAME, box_at(3.0), sim.now);
        assert!(sim.run(&mut servo, LOST_FRAMES as usize - 1, 0.1).is_none());
        assert_eq!(sim.distance_m, 3.0, "確かでない間は動かない");
        assert_eq!(sim.run(&mut servo, 1, 0.1).unwrap().kind, StopKind::Lost);
    }

    #[test]
    fn one_jumpy_frame_does_not_stop() {
        let t0 = Instant::now();
        let mut servo = Servo::new(Mode::Approach, "椅子", FRAME, box_at(3.0), t0);
        let mut now = t0;
        let mut step = |rect| {
            now += DT;
            servo.frame(now, Tracked { rect, score: 0.9 }, FLYING)
        };
        for _ in 0..BASELINE_FRAMES {
            step(box_at(3.0));
        }
        // 1 フレームだけ枠が画面いっぱいに跳ねても、続けて測れていないので止まらない
        assert!(!matches!(step(box_at(0.3)), Step::Stop(_)));
        assert!(!matches!(step(box_at(3.0)), Step::Stop(_)));
    }

    #[test]
    fn flight_problems_stop_in_order() {
        let t0 = Instant::now();
        let servo = Servo::new(Mode::Approach, "箱", FRAME, box_at(3.0), t0);
        let at = t0 + DT;
        let kind = |f: Flight| servo.check_flight(at, f).map(|s| s.kind);
        assert_eq!(kind(Flight { linked: false, ..FLYING }), Some(StopKind::Link));
        assert_eq!(kind(Flight { flying: false, ..FLYING }), Some(StopKind::Landed));
        assert_eq!(kind(Flight { battery: Some(9), ..FLYING }), Some(StopKind::Battery));
        assert_eq!(kind(FLYING), None);
        assert_eq!(servo.check_flight(t0 + APPROACH_MAX + DT, FLYING).map(|s| s.kind), Some(StopKind::Timeout));
    }

    #[test]
    fn video_timeout_and_rc_rate() {
        let t0 = Instant::now();
        let mut servo = Servo::new(Mode::Follow, "人", FRAME, box_at(2.0), t0);
        assert!(servo.no_frame(t0 + FRAME_TIMEOUT).is_none());
        assert_eq!(servo.no_frame(t0 + FRAME_TIMEOUT + DT).unwrap().kind, StopKind::Video);
        let tracked = Tracked { rect: box_at(2.0), score: 0.9 };
        assert!(matches!(servo.frame(t0 + DT, tracked, FLYING), Step::Send(_)));
        // 10 ms 後のフレーム（速すぎる）は送らない
        assert_eq!(servo.frame(t0 + DT + Duration::from_millis(10), tracked, FLYING), Step::Skip);
    }

    #[test]
    fn follow_does_not_stop_on_arrival() {
        let mut sim = Sim::new(0.3);
        let mut servo = Servo::new(Mode::Follow, "人", FRAME, box_at(0.3), sim.now);
        // 近すぎる: 止まらずに下がる
        assert!(sim.run(&mut servo, 60, 0.9).is_none());
        assert!(sim.distance_m > 0.3);
    }

    #[test]
    fn rejects_tiny_boxes() {
        assert!(too_small(Rect { x: 0.0, y: 0.0, w: 15.0, h: 100.0 }).is_some());
        assert!(too_small(Rect { x: 0.0, y: 0.0, w: 16.0, h: 16.0 }).is_none());
    }

    #[test]
    fn median_of_odd_and_even() {
        assert_eq!(median([3.0, 1.0, 2.0].into_iter()), 2.0);
        assert_eq!(median([4.0, 1.0, 2.0, 3.0].into_iter()), 2.5);
    }
}
