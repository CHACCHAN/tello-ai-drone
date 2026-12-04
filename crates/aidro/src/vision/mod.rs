//! 見つける・追う・近さ（段 4）。映像の 1 フレーム（RGB）から、言葉で指した物を見つけ、形（マスク）を追い、近さを測る。
//!
//! 流れ（docs/rust-port.md の「推論のモデル」）:
//! 1. text: LLM が返した英語の名前（label）を、CLIP の文の側で特徴にする（長さを 1 にそろえ、名前ごとに覚える）。
//! 2. detect: YOLO-World で箱を見つける。LLM の箱（box）があれば一番重なる物、無ければ点数の一番高い物を選ぶ（pick）。
//! 3. track: SAM 2.1 に箱で指し（start）、次のフレームから追う（step）。見えなくなったら 2 に戻って探し直す。
//! 4. depth: Depth Anything V2 で、マスクの所と画面中央の近さを測る。
//!
//! セッション（inference::gpu::Models）は役目ごとに分けて持つ（追うのと近さを、別のスレッドで回せるように）。
//! 前処理は純 Rust（縮めるのは fast_image_resize）。縮めた画像と入力の配列は持ち続け、毎フレーム使い回す。

pub mod depth;
pub mod detect;
mod memory;
mod prep;
pub mod text;
pub mod track;

#[cfg(test)]
mod tests;

use std::path::Path;

use anyhow::{Result, ensure};
use ort::session::Session;

// 段 4 の制御（接近・追従）が使う物
#[allow(unused_imports)]
pub use depth::{Depth, Gauge, Near, Readings};
#[allow(unused_imports)]
pub use detect::{Detection, Detector, pick};
#[allow(unused_imports)]
pub use text::{TextEncoder, TextFeatures};
#[allow(unused_imports)]
pub use track::{Mask, Took, Track, Tracker};

use crate::inference::gpu;
use crate::models;

/// 映像の 1 フレーム（RGB8。左上から行ごと）。
#[derive(Clone, Copy, Debug)]
pub struct Image<'a> {
    pub width: u32,
    pub height: u32,
    pub rgb: &'a [u8],
}

impl Image<'_> {
    /// 大きさと RGB の長さが合っているか。
    pub fn check(&self) -> Result<()> {
        ensure!(self.width > 0 && self.height > 0, "画像の大きさが 0 です");
        ensure!(
            self.rgb.len() == self.width as usize * self.height as usize * 3,
            "画像の大きさ（{}×{}）と RGB の長さ（{}）が合いません",
            self.width,
            self.height,
            self.rgb.len()
        );
        Ok(())
    }
}

/// 箱（左上の x・y と、幅・高さ）。ふつうは画像の px。normalized の後は 0〜1。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn from_corners(x1: f32, y1: f32, x2: f32, y2: f32) -> Self {
        Self { x: x1, y: y1, w: x2 - x1, h: y2 - y1 }
    }

    pub fn right(&self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }

    pub fn area(&self) -> f32 {
        self.w.max(0.0) * self.h.max(0.0)
    }

    pub fn center(&self) -> (f32, f32) {
        (self.x + self.w / 2.0, self.y + self.h / 2.0)
    }

    /// 重なりの割合（IoU。重なった面積 ÷ 合わせた面積）。0〜1。
    pub fn iou(&self, other: &Rect) -> f32 {
        let w = (self.right().min(other.right()) - self.x.max(other.x)).max(0.0);
        let h = (self.bottom().min(other.bottom()) - self.y.max(other.y)).max(0.0);
        let inter = w * h;
        let union = self.area() + other.area() - inter;
        if union > 0.0 { inter / union } else { 0.0 }
    }

    /// 幅 width・高さ height の画像の中に収めた箱。
    pub fn clamp(&self, width: u32, height: u32) -> Rect {
        let (w, h) = (width as f32, height as f32);
        Rect::from_corners(
            self.x.clamp(0.0, w),
            self.y.clamp(0.0, h),
            self.right().clamp(0.0, w),
            self.bottom().clamp(0.0, h),
        )
    }

    /// 画像の px の箱を、0〜1 の座標にする（深度のマップ・マスクは、画面全体を縦横別々に縮めた物なので）。
    pub fn normalized(&self, width: u32, height: u32) -> Rect {
        let (w, h) = (width as f32, height as f32);
        Rect { x: self.x / w, y: self.y / h, w: self.w / w, h: self.h / h }
    }
}

/// 段 4 で使う物の一式。GPU に載せたモデル（inference::gpu::Models）から作る。
pub struct Vision {
    pub text: TextEncoder,
    pub detector: Detector,
    pub tracker: Tracker,
    pub depth: Depth,
}

impl Vision {
    /// base は置き場（models/ の親）。tokenizer.json と SAM 2.1 の constants.json もここから読む。
    pub fn new(models: gpu::Models, base: &Path) -> Result<Self> {
        let gpu::Models { detector, text_encoder, tracker, depth } = models;
        Ok(Self {
            text: TextEncoder::new(text_encoder, &models::TOKENIZER.at(base))?,
            detector: Detector::new(detector)?,
            tracker: Tracker::new(tracker, &models::TRACKER.constants.at(base))?,
            depth: Depth::new(depth)?,
        })
    }
}

/// セッションの入出力の名前が、このコードの使う物と合っているか（モデルを替えた時に、載せた所で分かるように）。
fn check_io(session: &Session, what: &str, inputs: &[&str], outputs: &[&str]) -> Result<()> {
    for name in inputs {
        ensure!(session.inputs().iter().any(|o| o.name() == *name), "{what} のモデルに入力 {name} がありません");
    }
    for name in outputs {
        ensure!(session.outputs().iter().any(|o| o.name() == *name), "{what} のモデルに出力 {name} がありません");
    }
    Ok(())
}

#[cfg(test)]
mod rect_tests {
    use super::*;

    #[test]
    fn iou_of_boxes() {
        let a = Rect { x: 0.0, y: 0.0, w: 10.0, h: 10.0 };
        assert_eq!(a.iou(&a), 1.0);
        assert_eq!(a.iou(&Rect { x: 20.0, y: 0.0, w: 10.0, h: 10.0 }), 0.0);
        // 半分ずらすと、重なり 50・合わせて 150
        let half = Rect { x: 5.0, y: 0.0, w: 10.0, h: 10.0 };
        assert!((a.iou(&half) - 1.0 / 3.0).abs() < 1e-6);
        // 大きさ 0 の箱どうし
        let empty = Rect::default();
        assert_eq!(empty.iou(&empty), 0.0);
    }

    #[test]
    fn clamp_and_normalize() {
        let r = Rect { x: -10.0, y: 700.0, w: 100.0, h: 50.0 }.clamp(960, 720);
        assert_eq!(r, Rect { x: 0.0, y: 700.0, w: 90.0, h: 20.0 });
        let n = Rect { x: 480.0, y: 180.0, w: 96.0, h: 72.0 }.normalized(960, 720);
        assert_eq!(n, Rect { x: 0.5, y: 0.25, w: 0.1, h: 0.1 });
        let (cx, cy) = n.center();
        assert!((cx - 0.55).abs() < 1e-6 && (cy - 0.3).abs() < 1e-6);
    }

    #[test]
    fn parts_can_move_to_threads() {
        // 追うのと近さを、別のスレッドで回せる
        fn send<T: Send>() {}
        send::<TextEncoder>();
        send::<Detector>();
        send::<Tracker>();
        send::<Depth>();
        send::<Track>();
    }

    #[test]
    fn image_size_is_checked() {
        let rgb = [0u8; 2 * 3 * 3];
        assert!(Image { width: 2, height: 3, rgb: &rgb }.check().is_ok());
        assert!(Image { width: 3, height: 3, rgb: &rgb }.check().is_err());
        assert!(Image { width: 0, height: 0, rgb: &[] }.check().is_err());
    }
}
