//! 前処理（純 Rust）。fast_image_resize で縮め、モデルの入力（1×3×高さ×幅 の f32。色ごとの平面）に並べ替える。
//! 縮めた画像と入力の配列は、呼ぶ側が持ち続けて毎フレーム使い回す。

use anyhow::{Context, Result};
use fast_image_resize::images::{Image as Buffer, ImageRef};
use fast_image_resize::{FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer};

use super::Image;

/// ImageNet の平均と分散（Depth Anything V2 の学習の正規化。モデルの決まり）
pub const IMAGENET_MEAN: [f32; 3] = [0.485, 0.456, 0.406];
pub const IMAGENET_STD: [f32; 3] = [0.229, 0.224, 0.225];

/// 決まった大きさへの縮小（縦横比は呼ぶ側が決める）。
pub struct Resize {
    resizer: Resizer,
    out: Buffer<'static>,
    options: ResizeOptions,
}

impl Resize {
    /// filter は、OpenCV の resize と同じ「決まった大きさの窓」で補間する（ResizeAlg::Interpolation）。
    pub fn new(width: u32, height: u32, filter: FilterType) -> Self {
        Self {
            resizer: Resizer::new(),
            out: Buffer::new(width, height, PixelType::U8x3),
            options: ResizeOptions::new().resize_alg(ResizeAlg::Interpolation(filter)),
        }
    }

    #[cfg(test)]
    pub fn width(&self) -> u32 {
        self.out.width()
    }

    #[cfg(test)]
    pub fn height(&self) -> u32 {
        self.out.height()
    }

    /// 出す大きさを変える（同じなら何もしない）。
    pub fn set_size(&mut self, width: u32, height: u32) {
        if self.out.width() != width || self.out.height() != height {
            self.out = Buffer::new(width, height, PixelType::U8x3);
        }
    }

    /// image を縮めた RGB（幅×高さ×3）。
    pub fn run(&mut self, image: &Image) -> Result<&[u8]> {
        image.check()?;
        let src = ImageRef::new(image.width, image.height, image.rgb, PixelType::U8x3).context("画像を読めません")?;
        self.resizer.resize(&src, &mut self.out, &self.options).context("画像を縮められません")?;
        Ok(self.out.buffer())
    }
}

/// RGB（幅 width×高さ height）を、色ごとの平面（3×out_h×out_w）の (x, y) = (left, top) の所に書く。
/// 値は (v / 255 − mean) / std。平面のほかの所は触らない。
#[allow(clippy::too_many_arguments)]
pub fn to_planes(
    rgb: &[u8],
    width: usize,
    out: &mut [f32],
    out_w: usize,
    out_h: usize,
    (left, top): (usize, usize),
    mean: [f32; 3],
    std: [f32; 3],
) {
    let height = rgb.len() / 3 / width.max(1);
    debug_assert!(left + width <= out_w && top + height <= out_h && out.len() == 3 * out_w * out_h);
    let plane = out_w * out_h;
    let scale = std.map(|s| 1.0 / (255.0 * s));
    let bias: [f32; 3] = std::array::from_fn(|c| -mean[c] / std[c]);
    for (y, row) in rgb.chunks_exact(width * 3).enumerate() {
        let at = (top + y) * out_w + left;
        for c in 0..3 {
            let dst = &mut out[c * plane + at..c * plane + at + width];
            for (d, px) in dst.iter_mut().zip(row.as_chunks::<3>().0) {
                *d = f32::from(px[c]) * scale[c] + bias[c];
            }
        }
    }
}

/// 長い辺を size に縮め、短い辺の両側を埋める（Ultralytics の LetterBox と同じ: 縮め方の四捨五入と、
/// 埋める幅の割り方 round(d − 0.1)）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Letterbox {
    /// 入力の一辺（正方形）
    pub size: u32,
    /// 元の画像の 1 px が、入力の何 px か
    pub scale: f32,
    /// 縮めた画像の大きさ
    pub width: u32,
    pub height: u32,
    /// 縮めた画像を置く左上
    pub left: u32,
    pub top: u32,
}

impl Letterbox {
    pub fn new(src_w: u32, src_h: u32, size: u32) -> Self {
        let s = size as f32;
        let scale = (s / src_w as f32).min(s / src_h as f32);
        let width = ((src_w as f32 * scale).round() as u32).clamp(1, size);
        let height = ((src_h as f32 * scale).round() as u32).clamp(1, size);
        let left = ((size - width) as f32 / 2.0 - 0.1).round().max(0.0) as u32;
        let top = ((size - height) as f32 / 2.0 - 0.1).round().max(0.0) as u32;
        Self { size, scale, width, height, left, top }
    }

    /// 元の画像の点を、入力の点にする。
    #[cfg(test)]
    pub fn to_input(self, x: f32, y: f32) -> (f32, f32) {
        (x * self.scale + self.left as f32, y * self.scale + self.top as f32)
    }

    /// 入力の点を、元の画像の点にする。
    pub fn to_image(self, x: f32, y: f32) -> (f32, f32) {
        ((x - self.left as f32) / self.scale, (y - self.top as f32) / self.scale)
    }
}

/// [channels, count]（チャンネルごと）の並びを、[count, channels]（点ごと）にする（SAM 2.1 の思い出すグラフの入力の形）。
pub fn transpose(src: &[f32], channels: usize, out: &mut Vec<f32>) {
    let count = src.len() / channels;
    out.clear();
    out.resize(src.len(), 0.0);
    for (c, plane) in src.chunks_exact(count).enumerate() {
        for (n, v) in plane.iter().enumerate() {
            out[n * channels + c] = *v;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letterbox_of_tello_frame() {
        // Tello の 960×720 は 640×480 になり、上下に 80 ずつ埋める
        let lb = Letterbox::new(960, 720, 640);
        assert_eq!((lb.width, lb.height, lb.left, lb.top), (640, 480, 0, 80));
        assert!((lb.scale - 2.0 / 3.0).abs() < 1e-6);
        assert_eq!(lb.to_input(480.0, 360.0), (320.0, 320.0));
        assert_eq!(lb.to_image(320.0, 320.0), (480.0, 360.0));
        let (x, y) = lb.to_image(0.0, 80.0);
        assert!(x.abs() < 1e-4 && y.abs() < 1e-4);
        let (x, y) = lb.to_image(640.0, 560.0);
        assert!((x - 960.0).abs() < 1e-3 && (y - 720.0).abs() < 1e-3);
    }

    #[test]
    fn letterbox_round_trip_odd_padding() {
        // 3:2 の画像は 640×427 になり、埋める 213 px を上 106・下 107 に割る（Ultralytics と同じ）
        let lb = Letterbox::new(1536, 1024, 640);
        assert_eq!((lb.width, lb.height, lb.left, lb.top), (640, 427, 0, 106));
        for (x, y) in [(0.0, 0.0), (100.5, 900.25), (1536.0, 1024.0)] {
            let (ix, iy) = lb.to_input(x, y);
            let (bx, by) = lb.to_image(ix, iy);
            assert!((bx - x).abs() < 1e-3 && (by - y).abs() < 1e-3, "{x},{y} → {bx},{by}");
        }
        // 縦長の画像は左右を埋める
        let lb = Letterbox::new(720, 960, 640);
        assert_eq!((lb.width, lb.height, lb.left, lb.top), (480, 640, 80, 0));
    }

    #[test]
    fn planes_are_normalized_per_color() {
        // 2×1 の画像（赤・白）を、3×2×3 の平面の (1, 1) に置く
        let rgb = [255u8, 0, 0, 255, 255, 255];
        let mut out = vec![-9.0f32; 3 * 3 * 2];
        to_planes(&rgb, 2, &mut out, 3, 2, (1, 1), [0.5, 0.0, 0.0], [0.5, 1.0, 1.0]);
        let plane = |c: usize| &out[c * 6..c * 6 + 6];
        // R: (1 − 0.5) / 0.5 = 1。G・B は /255 だけ
        assert_eq!(plane(0), &[-9.0, -9.0, -9.0, -9.0, 1.0, 1.0]);
        assert_eq!(plane(1), &[-9.0, -9.0, -9.0, -9.0, 0.0, 1.0]);
        assert_eq!(plane(2), &[-9.0, -9.0, -9.0, -9.0, 0.0, 1.0]);
    }

    #[test]
    fn resize_keeps_flat_color() {
        let rgb: Vec<u8> = [10u8, 20, 30].repeat(8 * 6);
        let mut resize = Resize::new(4, 3, FilterType::Bilinear);
        let out = resize.run(&Image { width: 8, height: 6, rgb: &rgb }).unwrap();
        assert_eq!(out, [10u8, 20, 30].repeat(12).as_slice());
        resize.set_size(5, 5);
        assert_eq!((resize.width(), resize.height()), (5, 5));
        assert_eq!(resize.run(&Image { width: 8, height: 6, rgb: &rgb }).unwrap().len(), 75);
    }

    #[test]
    fn transpose_channels_to_tokens() {
        // 2 チャンネル × 3 点
        let src = [1.0, 2.0, 3.0, 10.0, 20.0, 30.0];
        let mut out = Vec::new();
        transpose(&src, 2, &mut out);
        assert_eq!(out, [1.0, 10.0, 2.0, 20.0, 3.0, 30.0]);
    }
}
