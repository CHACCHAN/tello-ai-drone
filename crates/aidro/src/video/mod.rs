//! Tello の映像（UDP 11111 の H.264）。受けてデコードし、最新の 1 枚だけを配る（フレームの列は持たない）。
//!
//! - `Receiver`: 受けてデコードする専用のスレッド（非同期の実行環境を止めない）。
//! - `VideoHub`: 最新の 1 枚（`Arc<Frame>`）を配る所。画面の MJPEG・LLM に送る画像・追尾（pilot::approach）が読む。

pub mod h264;
mod receiver;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use bytes::Bytes;
use fast_image_resize::images::{Image, ImageRef};
use fast_image_resize::{FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer};
use serde::Serialize;
use tokio::sync::watch;

pub use receiver::Receiver;

/// これより古いフレームは「映像なし」。LLM に渡さず、画面は待機画面にする（古い映像で判断させない）
pub const STALE_AFTER: Duration = Duration::from_secs(2);
/// 画面の MJPEG の JPEG の品質
pub const STREAM_JPEG_QUALITY: u8 = 80;
/// LLM に送る画像の幅（広い時だけ縮める。縦横比は保つ）
pub const LLM_IMAGE_WIDTH: u32 = 640;
/// LLM に送る画像の JPEG の品質
pub const LLM_IMAGE_JPEG_QUALITY: u8 = 75;

/// デコードした 1 枚（RGB8。左上から 1 行ずつ）。
#[derive(Debug)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<u8>,
    /// 通し番号（1 から。起動の間だけ）
    pub seq: u64,
    /// 受けた時刻
    pub at: Instant,
}

impl Frame {
    pub fn age(&self) -> Duration {
        self.at.elapsed()
    }

    /// 2.0 秒以内のフレームか。
    pub fn is_fresh(&self) -> bool {
        self.age() <= STALE_AFTER
    }

    /// JPEG にする（重いので、非同期の所からは spawn_blocking で呼ぶ）。
    pub fn jpeg(&self, quality: u8) -> Result<Vec<u8>> {
        encode_jpeg(&self.rgb, self.width, self.height, quality)
    }

    /// 幅が max_width より広ければ縮めて（縦横比は保つ）、JPEG にする。
    pub fn jpeg_within(&self, max_width: u32, quality: u8) -> Result<Vec<u8>> {
        if self.width <= max_width {
            return self.jpeg(quality);
        }
        let (w, h, rgb) = self.resized(max_width)?;
        encode_jpeg(&rgb, w, h, quality)
    }

    /// 幅 width に縮めた RGB8（高さは縦横比から。面積の平均で縮める）。
    pub fn resized(&self, width: u32) -> Result<(u32, u32, Vec<u8>)> {
        ensure!(width > 0 && self.width > 0, "縮める幅が 0 です");
        let height = ((u64::from(self.height) * u64::from(width) + u64::from(self.width) / 2) / u64::from(self.width))
            .max(1) as u32;
        let src =
            ImageRef::new(self.width, self.height, &self.rgb, PixelType::U8x3).context("フレームの形が違います")?;
        let mut dst = Image::new(width, height, PixelType::U8x3);
        let options = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::Box));
        Resizer::new().resize(&src, &mut dst, &options).context("フレームを縮められません")?;
        Ok((width, height, dst.into_vec()))
    }
}

fn encode_jpeg(rgb: &[u8], width: u32, height: u32, quality: u8) -> Result<Vec<u8>> {
    let (w, h) = (u16::try_from(width)?, u16::try_from(height)?);
    let mut out = Vec::with_capacity(rgb.len() / 8);
    jpeg_encoder::Encoder::new(&mut out, quality)
        .encode(rgb, w, h, jpeg_encoder::ColorType::Rgb)
        .context("JPEG にできません")?;
    Ok(out)
}

/// 映像の様子（`/api/status` の `video`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum VideoState {
    /// フレームが一度も来ていない
    Off,
    /// 2.0 秒より古い
    Stale,
    Live,
}

/// LLM に見せる 1 枚: 縮めた JPEG と、元の大きさのフレーム（LLM の枠で追尾を始める時に使う。0〜1000 の座標は縦横比に関係しない）。
pub struct Snapshot {
    pub jpeg: Vec<u8>,
    pub frame: Arc<Frame>,
}

/// 最新の 1 枚を配る所。
pub struct VideoHub {
    latest: watch::Sender<Option<Arc<Frame>>>,
    seq: AtomicU64,
    /// 画面の MJPEG の JPEG（同じフレームは、見る人が何人でも 1 回だけ JPEG にする）
    stream: Mutex<Option<(u64, Bytes)>>,
}

impl VideoHub {
    pub fn new() -> Arc<Self> {
        Arc::new(Self { latest: watch::Sender::new(None), seq: AtomicU64::new(0), stream: Mutex::new(None) })
    }

    /// デコードした 1 枚を、最新として置く（受ける所が呼ぶ）。
    pub fn publish(&self, width: u32, height: u32, rgb: Vec<u8>) -> Arc<Frame> {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        let frame = Arc::new(Frame { width, height, rgb, seq, at: Instant::now() });
        self.latest.send_replace(Some(Arc::clone(&frame)));
        frame
    }

    /// 最新のフレーム（古くても）。
    pub fn latest(&self) -> Option<Arc<Frame>> {
        self.latest.borrow().clone()
    }

    /// 2.0 秒以内の最新のフレーム。
    pub fn fresh(&self) -> Option<Arc<Frame>> {
        self.latest().filter(|f| f.is_fresh())
    }

    pub fn state(&self) -> VideoState {
        match self.latest() {
            None => VideoState::Off,
            Some(f) if f.is_fresh() => VideoState::Live,
            Some(_) => VideoState::Stale,
        }
    }

    /// 新しいフレームが来るたびに知らせを受ける（MJPEG・追尾）。
    pub fn subscribe(&self) -> watch::Receiver<Option<Arc<Frame>>> {
        self.latest.subscribe()
    }

    /// seq より新しいフレームを、最大 timeout 待つ（追尾のループ用）。
    pub async fn next_after(&self, seq: u64, timeout: Duration) -> Option<Arc<Frame>> {
        let mut rx = self.subscribe();
        let newer = rx.wait_for(|f| f.as_ref().is_some_and(|f| f.seq > seq));
        match tokio::time::timeout(timeout, newer).await {
            Ok(Ok(f)) => f.clone(),
            _ => None,
        }
    }

    /// 画面の MJPEG の 1 枚（品質 80）。同じフレームは 1 回だけ JPEG にする。重いので spawn_blocking で呼ぶ。
    pub fn stream_jpeg(&self, frame: &Frame) -> Result<Bytes> {
        // JPEG にしている間も持つ（2 人目は、1 人目が作り終えるのを待って同じ物を使う）
        let mut cache = self.stream.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((seq, jpeg)) = cache.as_ref()
            && *seq == frame.seq
        {
            return Ok(jpeg.clone());
        }
        let jpeg = Bytes::from(frame.jpeg(STREAM_JPEG_QUALITY)?);
        *cache = Some((frame.seq, jpeg.clone()));
        Ok(jpeg)
    }

    /// LLM に見せる 1 枚（2.0 秒以内のフレームを幅 640 に縮め、品質 75 の JPEG）。映像が無ければ None。
    /// 重いので spawn_blocking で呼ぶ。
    pub fn llm_snapshot(&self) -> Option<Snapshot> {
        let frame = self.fresh()?;
        match frame.jpeg_within(LLM_IMAGE_WIDTH, LLM_IMAGE_JPEG_QUALITY) {
            Ok(jpeg) => Some(Snapshot { jpeg, frame }),
            Err(e) => {
                tracing::warn!("LLM に送る画像を作れません: {e:#}");
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(hub: &VideoHub, w: u32, h: u32) -> Arc<Frame> {
        hub.publish(w, h, [10u8, 200, 30].repeat((w * h) as usize))
    }

    #[test]
    fn keeps_the_latest_frame() {
        let hub = VideoHub::new();
        assert_eq!(hub.state(), VideoState::Off);
        assert!(hub.llm_snapshot().is_none());
        let a = frame(&hub, 16, 8);
        let b = frame(&hub, 16, 8);
        assert_eq!((a.seq, b.seq), (1, 2));
        assert_eq!(hub.latest().unwrap().seq, 2);
        assert_eq!(hub.state(), VideoState::Live);
    }

    #[test]
    fn snapshot_is_shrunk_and_jpeg() {
        let hub = VideoHub::new();
        frame(&hub, 960, 720);
        let snap = hub.llm_snapshot().unwrap();
        assert_eq!(&snap.jpeg[..2], &[0xFF, 0xD8]);
        assert_eq!(snap.frame.width, 960);
        let (w, h, rgb) = snap.frame.resized(LLM_IMAGE_WIDTH).unwrap();
        assert_eq!((w, h, rgb.len()), (640, 480, 640 * 480 * 3));
        assert_eq!(&rgb[..3], &[10, 200, 30]);
    }

    #[test]
    fn stream_jpeg_is_made_once_per_frame() {
        let hub = VideoHub::new();
        let f = frame(&hub, 32, 32);
        let a = hub.stream_jpeg(&f).unwrap();
        let b = hub.stream_jpeg(&f).unwrap();
        assert_eq!(a.as_ptr(), b.as_ptr());
    }

    #[tokio::test]
    async fn waits_for_a_newer_frame() {
        let hub = VideoHub::new();
        frame(&hub, 8, 8);
        assert!(hub.next_after(1, Duration::from_millis(20)).await.is_none());
        let waiter = {
            let hub = Arc::clone(&hub);
            tokio::spawn(async move { hub.next_after(1, Duration::from_secs(5)).await })
        };
        tokio::time::sleep(Duration::from_millis(20)).await;
        frame(&hub, 8, 8);
        assert_eq!(waiter.await.unwrap().unwrap().seq, 2);
    }
}
