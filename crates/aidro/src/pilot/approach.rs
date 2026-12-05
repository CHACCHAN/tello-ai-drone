//! 接近・追従の 1 回を回す: 目標を見つけて（YOLO-World）形を指し（SAM 2.1）、新しいフレームごとに追い、
//! 制御則（`approach::Servo`）が決めた rc を機体に送る。深度は別のタスクで最大 DEPTH_MAX_HZ で測り、ループに渡す。
//!
//! 重い計算（推論）は async の外（spawn_blocking）で回す。モデルは役目ごとに Mutex で持ち、追うのと深度を並べて動かせる。
//! ループは `Eyes`（追う・測る）と `Body`（機体）を通して動くので、試験では作り物で、近づいて止まるまでを確かめる。

use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use tokio::sync::{mpsc, watch};

use crate::approach::{self, Flight, Level, Mode, Rc, Rect, Servo, Step, Stop, StopKind, Telemetry, Tracked};
use crate::tello::{Drone, LinkState, RcRun};
use crate::video::{Frame, VideoHub};
use crate::vision::{self, Depth, Detector, Image, Mask, Readings, TextEncoder, TextFeatures, Tracker};

/// 深度の頻度の上限。CPU では 1 回 約 0.26 秒（Rust・ort）。GPU で測り直す
const DEPTH_MAX_HZ: f64 = 5.0;
/// 新しいフレームを待つ 1 回の長さ（取り消し・映像の途切れを見る間隔）
const FRAME_WAIT: Duration = Duration::from_millis(100);
/// LLM が見た画像がこれより古ければ、その画像と箱は使わず、いまの映像で探す
pub const SNAPSHOT_MAX_AGE: Duration = Duration::from_secs(10);
/// 追従の見直し: この間隔で、いまの映像から目標の言葉で探し、追っている枠と重なる物があるかを見る。
/// Python 版は LLM に聞いていた（2026-12-04、人の追従が 40 秒ほど別の物を追っていた）。いまは YOLO-World で見る（速く、
/// CLI の LLM でも待たない）。重なりがこの回数続けて無ければ止まる
const FOLLOW_RECHECK: Duration = Duration::from_secs(6);
const FOLLOW_RECHECK_IOU: f32 = 0.3;
const FOLLOW_RECHECK_MISSES: u32 = 2;

/// 1 フレームで見た目標。
#[derive(Debug, Clone)]
pub struct Seen {
    /// 目標の枠（画素。見えなければ None）
    pub rect: Option<Rect>,
    /// 確かさ（0〜1。見えなければ 0）
    pub score: f32,
    /// 形（深度を目標の所で測る）
    pub mask: Option<Mask>,
}

/// 追う・測る側（本物は GPU のモデル。試験では作り物）。重いので、async の外（spawn_blocking）から呼ぶ。
pub trait Eyes: Send + Sync + 'static {
    /// 次のフレームで目標を追う
    fn track(&self, frame: &Frame) -> Result<Seen>;
    /// 深度を測る（target は 0〜1 の座標）
    fn depth(&self, frame: &Frame, target: Rect, mask: Option<&Mask>) -> Result<Readings>;
    /// 目標の言葉で、このフレームから探す（追従の見直し）
    fn find(&self, frame: &Frame) -> Result<Vec<Rect>>;
}

/// 機体の側。
pub trait Body: Send + Sync + 'static {
    fn flight(&self) -> Flight;
    /// rc を送る。取り消されていれば送らずに false
    fn send(&self, rc: Rc) -> bool;
    /// まだ rc の持ち主か（フレームが来ない間も、取り消しに気づく）
    fn active(&self) -> bool;
    /// 自分で終わる時: rc 0 を続けて送る（ホバリング）
    fn finish(&self) -> impl Future<Output = ()> + Send;
}

/// GPU に載せた見る部品（起動の間ずっと持つ）。役目ごとにロックし、追うのと深度を別のスレッドで回せる。
pub struct Parts {
    text: Mutex<TextEncoder>,
    detector: Mutex<Detector>,
    tracker: Mutex<Tracker>,
    depth: Mutex<Depth>,
}

impl Parts {
    #[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code, reason = "Linux は推論なしで起動する"))]
    pub fn new(vision: vision::Vision) -> Self {
        let vision::Vision { text, detector, tracker, depth } = vision;
        Self {
            text: Mutex::new(text),
            detector: Mutex::new(detector),
            tracker: Mutex::new(tracker),
            depth: Mutex::new(depth),
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn image(frame: &Frame) -> Image<'_> {
    Image { width: frame.width, height: frame.height, rgb: &frame.rgb }
}

/// 接近・追従の目標。
#[derive(Debug, Clone)]
pub struct Target {
    pub mode: Mode,
    /// 画面と記録に出す名前（日本語）
    pub label: String,
    /// 見つける言葉（英語の短い名詞句。YOLO-World と CLIP に渡す）
    pub query: String,
    /// LLM が見た画像と、そこで指した箱（画素）。古い・機体が動いた後は None
    pub hint: Option<Hint>,
}

#[derive(Debug, Clone)]
pub struct Hint {
    pub frame: Arc<Frame>,
    pub rect: Option<Rect>,
    /// この画像を使ってよい古さ（計画の画像は SNAPSHOT_MAX_AGE。LLM が探し直した画像は、答えを待った分だけ古くても使う）
    pub max_age: Duration,
}

/// 目標を指せなかった訳。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Missed {
    /// いまの映像で見つからなかった（LLM に探し直してもらえる）
    NotFound(String),
    /// そのほか（映像が無い・小さすぎる・推論の誤り）
    Failed(String),
}

/// 見つけて形を指した結果。
pub struct Locked {
    pub servo: Servo,
    /// 指したフレームの番号（ループはこれより新しいフレームから追う）
    pub seq: u64,
    pub eyes: GpuEyes,
    /// 見つけ方（記録に出す）
    pub how: String,
}

/// 目標を見つけて、SAM 2.1 で形を指す（重い。spawn_blocking から呼ぶ）。latest はいまのフレーム。
///
/// 選び方: LLM の画像が新しければ、その画像で探し、LLM の箱と一番重なる物を選ぶ（重なる物が無ければ LLM の箱そのもの）。
/// 古ければ、いまのフレームで探す。LLM の箱は、重なる物を選ぶ手がかりにだけ使う（考えている間、機体はその場で
/// 止まっているので、だいたい同じ所に映る。CLI の LLM は、見て答えるまで 10 秒を超えることがある）。
/// 見つからない時は、新しい LLM の箱があればそれで指す。無ければ `Missed::NotFound`。
pub fn lock_on(parts: &Arc<Parts>, target: &Target, latest: Option<Arc<Frame>>) -> Result<Locked, Missed> {
    let fresh = target.hint.as_ref().filter(|h| h.frame.age() <= h.max_age);
    let frame = match (fresh, latest) {
        (Some(h), _) => Arc::clone(&h.frame),
        (None, Some(f)) if f.is_fresh() => f,
        _ => return Err(Missed::Failed("映像が届いていないので、目標を探せません".to_owned())),
    };
    let prior = target.hint.as_ref().and_then(|h| h.rect);
    let llm_box = fresh.and_then(|h| h.rect);
    let img = image(&frame);
    let failed = |what: &str, e: anyhow::Error| Missed::Failed(format!("{what}: {e:#}"));
    let features = lock(&parts.text).encode(&target.query).map_err(|e| failed("目標の言葉を読めません", e))?;
    let found = lock(&parts.detector).detect(&img, &features).map_err(|e| failed("目標を探せません", e))?;
    let chosen = vision::pick(&found, prior);
    let (rect, how) = match (chosen, llm_box) {
        // LLM の箱があるのに、どの見つけた物とも重ならない: 別の物を選ばず、LLM の箱で指す
        (Some(d), Some(h)) if d.rect.iou(&h) == 0.0 => (h, "AI が指した枠で".to_owned()),
        (Some(d), _) => (d.rect, format!("映像から見つけて（確かさ {:.2}）", d.score)),
        (None, Some(h)) => (h, "AI が指した枠で".to_owned()),
        (None, None) => {
            return Err(Missed::NotFound(format!("いまの映像で「{}」を見つけられませんでした", target.label)));
        }
    };
    let rect = rect.clamp(frame.width, frame.height);
    if let Some(reason) = approach::too_small(rect) {
        return Err(Missed::Failed(reason));
    }
    let started = {
        let mut tracker = lock(&parts.tracker);
        tracker.reset();
        tracker.start(&img, rect).map_err(|e| failed("目標の形をつかめません", e))?
    };
    if !started.found {
        return Err(Missed::Failed(format!("「{}」の形をつかめませんでした", target.label)));
    }
    tracing::info!(
        "「{}」（{}）を{how}指しました: {:.0},{:.0} {:.0}×{:.0}・iou {:.2}・{} ms",
        target.label,
        target.query,
        rect.x,
        rect.y,
        rect.w,
        rect.h,
        started.iou,
        started.took.total().as_millis()
    );
    let rect = started.rect.unwrap_or(rect);
    Ok(Locked {
        servo: Servo::new(target.mode, &target.label, (frame.width, frame.height), rect, Instant::now()),
        seq: frame.seq,
        eyes: GpuEyes { parts: Arc::clone(parts), features },
        how,
    })
}

/// 本物の目（GPU のモデル）。features は目標の言葉の特徴（追従の見直しに使う）。
pub struct GpuEyes {
    parts: Arc<Parts>,
    features: TextFeatures,
}

impl Eyes for GpuEyes {
    fn track(&self, frame: &Frame) -> Result<Seen> {
        let track = lock(&self.parts.tracker).step(&image(frame))?;
        // 実機で GPU の速さと追い方を確かめる時に見る（ふだんは出さない）
        tracing::debug!(
            "追尾 {} フレーム目: 見えている {}・面積 {:.3}・iou {:.2}・物 {:.1}・覚えた {}・{:?}",
            track.frame,
            track.found,
            track.area_ratio,
            track.iou,
            track.object_score,
            track.remembered,
            track.took
        );
        // 確かさは、見えていれば SAM 2.1 の IoU の見込み（0〜1）、見えなければ 0
        Ok(Seen {
            rect: track.rect.filter(|_| track.found),
            score: if track.found { track.iou } else { 0.0 },
            mask: track.found.then_some(track.mask),
        })
    }

    fn depth(&self, frame: &Frame, target: Rect, mask: Option<&Mask>) -> Result<Readings> {
        lock(&self.parts.depth).measure(&image(frame), target, mask)
    }

    fn find(&self, frame: &Frame) -> Result<Vec<Rect>> {
        let found = lock(&self.parts.detector).detect(&image(frame), &self.features)?;
        Ok(found.into_iter().map(|d| d.rect).collect())
    }
}

/// 本物の機体（rc の持ち主の 1 回）。
pub struct DroneBody {
    drone: Drone,
    run: Mutex<Option<RcRun>>,
}

impl DroneBody {
    /// rc の持ち主になる（前の接近・追従は取り消される）。
    pub fn take(drone: &Drone) -> Self {
        Self { run: Mutex::new(Some(drone.start_rc())), drone: drone.clone() }
    }
}

impl Drop for DroneBody {
    /// finish を呼ばずに消えた（ループの panic など）時も、最後の rc のまま飛ばない。
    fn drop(&mut self) {
        if let Some(run) = lock(&self.run).take() {
            self.drone.abandon_rc(&run);
        }
    }
}

impl Body for DroneBody {
    fn flight(&self) -> Flight {
        let s = self.drone.status();
        Flight {
            linked: !matches!(s.link, LinkState::Offline | LinkState::Lost),
            flying: s.flying,
            battery: s.battery.map(|b| b.max(0) as u32),
            height_cm: s.height_cm,
        }
    }

    fn send(&self, rc: Rc) -> bool {
        lock(&self.run).as_ref().is_some_and(|run| self.drone.send_rc(run, rc))
    }

    fn active(&self) -> bool {
        lock(&self.run).as_ref().is_some_and(|run| self.drone.rc_owner(run))
    }

    async fn finish(&self) {
        let run = lock(&self.run).take();
        if let Some(run) = run {
            self.drone.finish_rc(run).await;
        }
    }
}

/// 深度を測る 1 回分の入力。
#[derive(Clone)]
struct DepthJob {
    frame: Arc<Frame>,
    /// 目標の枠（0〜1）
    target: Rect,
    mask: Option<Mask>,
}

/// 深度の結果（届いた時刻・かかった時間）か、失敗。
type DepthResult = Result<(Readings, Instant, Duration), String>;

/// 接近・追従の 1 回を、止まるまで回す。止まった理由を返す（rc 0 はもう送ってある。取り消された時は送らない）。
/// view には、フレームごとに画面の様子を置く。
pub async fn run<E: Eyes, B: Body>(
    servo: Servo,
    seq: u64,
    eyes: Arc<E>,
    body: Arc<B>,
    video: Arc<VideoHub>,
    view: watch::Sender<Option<Telemetry>>,
) -> Stop {
    let (jobs, jobs_rx) = watch::channel(None);
    let (results_tx, results) = mpsc::unbounded_channel();
    let depth = tokio::spawn(depth_loop(Arc::clone(&eyes), jobs_rx, results_tx));
    let stop = track_loop(servo, seq, eyes, Arc::clone(&body), video, view, jobs, results).await;
    depth.abort();
    if stop.kind != StopKind::Cancelled {
        body.finish().await;
    }
    stop
}

#[allow(clippy::too_many_arguments)]
async fn track_loop<E: Eyes, B: Body>(
    mut servo: Servo,
    mut seq: u64,
    eyes: Arc<E>,
    body: Arc<B>,
    video: Arc<VideoHub>,
    view: watch::Sender<Option<Telemetry>>,
    jobs: watch::Sender<Option<DepthJob>>,
    mut results: mpsc::UnboundedReceiver<DepthResult>,
) -> Stop {
    let label = servo.label().to_owned();
    let mut last_check = Instant::now();
    let mut misses = 0;
    loop {
        let frame = video.next_after(seq, FRAME_WAIT).await;
        while let Ok(result) = results.try_recv() {
            match result {
                Ok((readings, at, took)) => servo.depth.update(at, readings, took),
                Err(e) => return error_stop(&format!("奥行きの推定に失敗したため接近をやめ、ホバリングします（{e}）")),
            }
        }
        // 受けてから古くなったフレームは使わない（映像が止まった判定は servo が持つ）
        let Some(frame) = frame.filter(|f| f.age() <= approach::FRAME_TIMEOUT) else {
            if !body.active() {
                return cancelled();
            }
            if let Some(stop) = servo.no_frame(Instant::now()) {
                return stop;
            }
            continue;
        };
        seq = frame.seq;
        // 取り消された後に、もう 1 枚追わない（追う部品は 1 つ。次の接近が、この終わりを待っている）
        if !body.active() {
            return cancelled();
        }
        let seen = match blocking({
            let (eyes, frame) = (Arc::clone(&eyes), Arc::clone(&frame));
            move || eyes.track(&frame)
        })
        .await
        {
            Ok(seen) => seen,
            Err(e) => return error_stop(&format!("追尾に失敗したため接近をやめ、ホバリングします（{e:#}）")),
        };
        let now = Instant::now();
        let rect = seen.rect.unwrap_or_else(|| servo.rect());

        if servo.mode() == Mode::Follow && now.duration_since(last_check) >= FOLLOW_RECHECK {
            last_check = now;
            let found = blocking({
                let (eyes, frame) = (Arc::clone(&eyes), Arc::clone(&frame));
                move || eyes.find(&frame)
            })
            .await;
            match found {
                Ok(found) if found.iter().any(|r| r.iou(&rect) >= FOLLOW_RECHECK_IOU) => misses = 0,
                Ok(_) => {
                    misses += 1;
                    tracing::info!("追従の見直し: 「{label}」が見つかりません（{misses} 回目）");
                    if misses >= FOLLOW_RECHECK_MISSES {
                        return Stop::new(
                            StopKind::Lost,
                            Level::Warn,
                            format!("いまの映像で「{label}」を確かめられなかったため、追従をやめてホバリングします"),
                        );
                    }
                }
                // 見直しの失敗は数えない（追うのは続けられる）
                Err(e) => tracing::warn!("追従の見直しに失敗しました: {e:#}"),
            }
        }

        let step = servo.frame(now, Tracked { rect, score: seen.score }, body.flight());
        view.send_replace(Some(servo.telemetry(now)));
        match step {
            Step::Send(rc) => {
                if !body.send(rc) {
                    return cancelled();
                }
            }
            Step::Skip => {}
            Step::Stop(stop) => return stop,
        }
        if let Some(target) = seen.rect {
            let target = target.normalized(frame.width, frame.height);
            jobs.send_replace(Some(DepthJob { frame, target, mask: seen.mask }));
        }
    }
}

/// 深度を、新しい入力ごとに最大 DEPTH_MAX_HZ で測る。ループが終わる（jobs が閉じる）と終わる。
async fn depth_loop<E: Eyes>(
    eyes: Arc<E>,
    mut jobs: watch::Receiver<Option<DepthJob>>,
    results: mpsc::UnboundedSender<DepthResult>,
) {
    let gap = Duration::from_secs_f64(1.0 / DEPTH_MAX_HZ);
    while jobs.changed().await.is_ok() {
        let Some(job) = jobs.borrow_and_update().clone() else { continue };
        let started = Instant::now();
        let eyes = Arc::clone(&eyes);
        let result = blocking(move || eyes.depth(&job.frame, job.target, job.mask.as_ref())).await;
        let took = started.elapsed();
        let failed = result.is_err();
        if results.send(result.map(|r| (r, Instant::now(), took)).map_err(|e| format!("{e:#}"))).is_err() || failed {
            return;
        }
        tokio::time::sleep(gap.saturating_sub(took)).await;
    }
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f).await.context("推論のスレッドが止まりました")?
}

fn cancelled() -> Stop {
    Stop::new(StopKind::Cancelled, Level::System, "接近を取り消しました")
}

fn error_stop(message: &str) -> Stop {
    tracing::error!("{message}");
    Stop::new(StopKind::Error, Level::Error, message)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    use super::*;

    const FRAME: (u32, u32) = (960, 720);

    /// 模擬の世界: 正面の箱（幅 0.5 m・高さ 0.4 m）までの距離。機体は rc の fb 1 あたり 1 cm/s で進む
    struct World {
        distance_m: Mutex<f64>,
        last_send: Mutex<Option<Instant>>,
        cancelled: AtomicBool,
        depth_fails: AtomicBool,
        finished: AtomicU32,
    }

    impl World {
        fn new(distance_m: f64) -> Arc<Self> {
            Arc::new(Self {
                distance_m: Mutex::new(distance_m),
                last_send: Mutex::new(None),
                cancelled: AtomicBool::new(false),
                depth_fails: AtomicBool::new(false),
                finished: AtomicU32::new(0),
            })
        }

        fn distance(&self) -> f64 {
            *lock(&self.distance_m)
        }

        /// 水平の画角 70° で見える枠
        fn rect(&self) -> Rect {
            let d = self.distance();
            let px_per_m = 480.0 / (d * 35f64.to_radians().tan());
            let (w, h) = (0.5 * px_per_m, 0.4 * px_per_m);
            Rect { x: (480.0 - w / 2.0) as f32, y: (360.0 - h / 2.0) as f32, w: w as f32, h: h as f32 }
        }
    }

    impl Eyes for World {
        fn track(&self, _frame: &Frame) -> Result<Seen> {
            Ok(Seen { rect: Some(self.rect()), score: 0.9, mask: None })
        }

        fn depth(&self, _frame: &Frame, _target: Rect, _mask: Option<&Mask>) -> Result<Readings> {
            anyhow::ensure!(!self.depth_fails.load(Ordering::SeqCst), "深度の作り物の失敗");
            // 深度では止まらない（いつも同じ読み）
            Ok(Readings { target: Some(0.5), center: Some(0.5), p99: 2.0 })
        }

        fn find(&self, _frame: &Frame) -> Result<Vec<Rect>> {
            Ok(vec![self.rect()])
        }
    }

    impl Body for World {
        fn flight(&self) -> Flight {
            Flight { linked: true, flying: true, battery: Some(80), height_cm: Some(100) }
        }

        fn send(&self, rc: Rc) -> bool {
            if self.cancelled.load(Ordering::SeqCst) {
                return false;
            }
            let now = Instant::now();
            if let Some(before) = lock(&self.last_send).replace(now) {
                *lock(&self.distance_m) -= f64::from(rc.fb) / 100.0 * now.duration_since(before).as_secs_f64();
            }
            true
        }

        fn active(&self) -> bool {
            !self.cancelled.load(Ordering::SeqCst)
        }

        async fn finish(&self) {
            self.finished.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// 30 fps の映像を流す（小さな絵で足りる。作り物の目は中身を見ない）。止めるには返り値を drop する
    fn stream(video: &Arc<VideoHub>) -> tokio::task::JoinHandle<()> {
        let video = Arc::clone(video);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_millis(33));
            loop {
                tick.tick().await;
                video.publish(4, 3, vec![0; 36]);
            }
        })
    }

    async fn go(world: &Arc<World>, mode: Mode, video: &Arc<VideoHub>) -> Stop {
        let servo = Servo::new(mode, "箱", FRAME, world.rect(), Instant::now());
        let (view, _rx) = watch::channel(None);
        let run = run(servo, 0, Arc::clone(world), Arc::clone(world), Arc::clone(video), view);
        tokio::time::timeout(Duration::from_secs(30), run).await.expect("30 秒で止まる")
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn approaches_and_arrives() {
        let world = World::new(0.9);
        let video = VideoHub::new();
        let _stream = stream(&video);
        let stop = go(&world, Mode::Approach, &video).await;
        assert_eq!(stop.kind, StopKind::Arrived, "{stop:?}");
        let d = world.distance();
        assert!(d > 0.4 && d < 0.75, "{d}");
        assert_eq!(world.finished.load(Ordering::SeqCst), 1, "止まる時に rc 0 を送る");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stops_when_video_stops() {
        let world = World::new(3.0);
        let video = VideoHub::new();
        let stream = stream(&video);
        let stopper = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(500)).await;
            stream.abort();
        });
        let started = Instant::now();
        let stop = go(&world, Mode::Approach, &video).await;
        stopper.await.unwrap();
        assert_eq!(stop.kind, StopKind::Video, "{stop:?}");
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!(world.finished.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancelled_from_outside() {
        let world = World::new(3.0);
        let video = VideoHub::new();
        let _stream = stream(&video);
        let w = Arc::clone(&world);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(400)).await;
            w.cancelled.store(true, Ordering::SeqCst);
        });
        let stop = go(&world, Mode::Follow, &video).await;
        assert_eq!(stop.kind, StopKind::Cancelled, "{stop:?}");
        assert_eq!(world.finished.load(Ordering::SeqCst), 0, "取り消した側が rc 0 を送る");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn depth_failure_stops() {
        let world = World::new(3.0);
        world.depth_fails.store(true, Ordering::SeqCst);
        let video = VideoHub::new();
        let _stream = stream(&video);
        let stop = go(&world, Mode::Approach, &video).await;
        assert_eq!(stop.kind, StopKind::Error, "{stop:?}");
        assert_eq!(world.distance(), 3.0, "深度が無い間は前に進まない");
    }
}
