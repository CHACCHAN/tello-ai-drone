//! 近さ: Depth Anything V2 Small（fabio-sim の ONNX）。入力 1×3×518×518（画面全体を縦横別々に縮め、ImageNet の平均と
//! 分散で正規化）、出力 1×518×518 の相対の逆深度（大きいほど近い。メートルではない）。
//!
//! 読み方は docs/behavior.md の「深度」（Python 版の vision.py の depth_readings() と、tracking.py の深度の基準）:
//! - 目標の読み = 目標の所の中央値。マスクがあればマスクの上の画素、無い（小さすぎる）時は箱の中央 50%。
//!   Python 版は箱の中央 50% だけで測っていた（箱の縁の背景を外すため）。マスクなら背景を外せるので、マスクの上で測る。
//! - 画面中央の読み = CENTER_REGION の 90 パーセンタイル（近い側。進む先の障害物を見る）。
//! - 最初の結果で基準を決め（Gauge）、倍率 = 読み ÷ 基準 の直近 2 回の平均から、止まる所までの到達率を出す。

use std::time::Instant;

use anyhow::{Context, Result, ensure};
use fast_image_resize::FilterType;
use ort::session::Session;
use ort::value::TensorRef;

use super::prep::{self, IMAGENET_MEAN, IMAGENET_STD, Resize};
use super::{Image, Mask, Rect};

/// 入力と出力の一辺（Depth Anything V2 の学習の大きさ。この ONNX は 518×518 に決まっている）
pub const SIZE: usize = 518;
/// 前の物を見る、画面中央の範囲（0〜1。x 0.35〜0.65・y 0.30〜0.70。behavior.md の DEPTH_CENTER_REGION）
pub const CENTER_REGION: Rect = Rect { x: 0.35, y: 0.30, w: 0.30, h: 0.40 };
/// 逆深度が始めのこの倍（距離が始めの約 3 割）で止まる（behavior.md の DEPTH_DANGER_RATIO。シミュレーターで決めた値）
pub const DANGER_RATIO: f32 = 3.0;
/// マスクの上で測るのに要る画素の数。これより少なければ（細い物・遠い物）箱の中央 50% で測る（測り方の中身）
const MASK_SAMPLES_MIN: usize = 16;
/// 遠くの物の逆深度は 0 に近く、わずかな揺れで倍率が跳ねるので、最初の深度のマップの 99 パーセンタイルのこの割合を
/// 下限にする（深度の正規化の中身。Python 版と同じ）
const FLOOR_RATIO: f32 = 0.05;
const FLOOR_PERCENTILE: f32 = 99.0;
/// 画面中央の読みのパーセンタイル（近い側）
const CENTER_PERCENTILE: f32 = 90.0;

/// 1 回の深度の読み（相対の逆深度。大きいほど近い）。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Readings {
    /// 目標の所の中央値（目標の箱が画面の外なら None）
    pub target: Option<f32>,
    /// 画面中央の 90 パーセンタイル
    pub center: Option<f32>,
    /// 深度のマップ全体の 99 パーセンタイル（最初の結果で下限を決める）
    pub p99: f32,
}

pub struct Depth {
    session: Session,
    input_name: String,
    output_name: String,
    resize: Resize,
    /// 入力 1×3×518×518（使い回す）
    input: Vec<f32>,
    /// 最後の深度のマップ（518×518）
    map: Vec<f32>,
    /// パーセンタイルを求める作業の場所（使い回す）
    scratch: Vec<f32>,
}

impl Depth {
    pub fn new(session: Session) -> Result<Self> {
        // この ONNX の入出力の名前は書き出しの時の自動の名前（l_x_・select_36）なので、1 つずつあることだけを見る
        ensure!(
            session.inputs().len() == 1 && session.outputs().len() == 1,
            "近さ（Depth Anything V2）のモデルの入出力が 1 つずつではありません"
        );
        let input_name = session.inputs()[0].name().to_owned();
        let output_name = session.outputs()[0].name().to_owned();
        Ok(Self {
            session,
            input_name,
            output_name,
            // Python 版は OpenCV の INTER_CUBIC で縮めていた
            resize: Resize::new(SIZE as u32, SIZE as u32, FilterType::CatmullRom),
            input: vec![0.0; 3 * SIZE * SIZE],
            map: vec![0.0; SIZE * SIZE],
            scratch: Vec::with_capacity(SIZE * SIZE),
        })
    }

    /// image の深度のマップ（SIZE×SIZE。画面全体を縦横別々に縮めた物。左上から行ごと）。
    pub fn infer(&mut self, image: &Image) -> Result<&[f32]> {
        let start = Instant::now();
        let rgb = self.resize.run(image)?;
        prep::to_planes(rgb, SIZE, &mut self.input, SIZE, SIZE, (0, 0), IMAGENET_MEAN, IMAGENET_STD);
        let input = TensorRef::from_array_view(([1usize, 3, SIZE, SIZE], self.input.as_slice()))?;
        let outputs = self.session.run(ort::inputs![self.input_name.as_str() => input])?;
        let (_, depth) =
            outputs[self.output_name.as_str()].try_extract_tensor::<f32>().context("深度の出力を読めません")?;
        ensure!(depth.len() == SIZE * SIZE, "深度の出力の大きさが違います（{}）", depth.len());
        self.map.copy_from_slice(depth);
        tracing::debug!("近さ: {} ms", start.elapsed().as_millis());
        Ok(&self.map)
    }

    /// image の深度を求め、目標（target: 0〜1 の箱。mask があればその上）と画面中央を読む。
    pub fn measure(&mut self, image: &Image, target: Rect, mask: Option<&Mask>) -> Result<Readings> {
        self.infer(image)?;
        Ok(readings(&self.map, SIZE, target, mask, &mut self.scratch))
    }
}

/// 深度のマップ（size×size）を読む。target は 0〜1 の箱。
pub fn readings(map: &[f32], size: usize, target: Rect, mask: Option<&Mask>, scratch: &mut Vec<f32>) -> Readings {
    let target_value = mask
        .and_then(|mask| {
            // 箱の中の画素のうち、マスクの上の物（画素の中心で見る）
            let (c1, c2, r1, r2) = region(size, &target);
            scratch.clear();
            for r in r1..r2 {
                let y = (r as f32 + 0.5) / size as f32;
                for c in c1..c2 {
                    if mask.at((c as f32 + 0.5) / size as f32, y) {
                        scratch.push(map[r * size + c]);
                    }
                }
            }
            if scratch.len() < MASK_SAMPLES_MIN { None } else { percentile(scratch, 50.0) }
        })
        .or_else(|| {
            let inner = Rect { x: target.x + 0.25 * target.w, y: target.y + 0.25 * target.h, ..target };
            let inner = Rect { w: 0.5 * target.w, h: 0.5 * target.h, ..inner };
            collect(map, size, &inner, scratch);
            percentile(scratch, 50.0)
        });
    collect(map, size, &CENTER_REGION, scratch);
    let center = percentile(scratch, CENTER_PERCENTILE);
    scratch.clear();
    scratch.extend_from_slice(map);
    let p99 = percentile(scratch, FLOOR_PERCENTILE).unwrap_or(0.0);
    Readings { target: target_value, center, p99 }
}

/// 0〜1 の箱が覆う画素の列と行の範囲（c1..c2・r1..r2）。最低 1 画素（Python 版の _region と同じ）。
fn region(size: usize, rect: &Rect) -> (usize, usize, usize, usize) {
    let span = |a: f32, b: f32| {
        let s = size as f32;
        let lo = (a * s).floor().max(0.0) as usize;
        let hi = ((b * s).ceil().max(0.0) as usize).max(lo + 1).min(size);
        (lo.min(size), hi)
    };
    let (c1, c2) = span(rect.x, rect.right());
    let (r1, r2) = span(rect.y, rect.bottom());
    (c1, c2, r1, r2)
}

fn collect(map: &[f32], size: usize, rect: &Rect, out: &mut Vec<f32>) {
    let (c1, c2, r1, r2) = region(size, rect);
    out.clear();
    for r in r1..r2 {
        out.extend_from_slice(&map[r * size + c1..r * size + c2]);
    }
}

/// q パーセンタイル（0〜100。NumPy の percentile の既定と同じ、間を線で結ぶ求め方）。values は並べ替えてしまう。
/// 空なら None。
pub fn percentile(values: &mut [f32], q: f32) -> Option<f32> {
    if values.is_empty() {
        return None;
    }
    let at = q.clamp(0.0, 100.0) / 100.0 * (values.len() - 1) as f32;
    let lo = at.floor() as usize;
    let frac = at - lo as f32;
    let (_, low, upper) = values.select_nth_unstable_by(lo, f32::total_cmp);
    let low = *low;
    if frac == 0.0 || upper.is_empty() {
        return Some(low);
    }
    let high = upper.iter().copied().fold(f32::INFINITY, f32::min);
    Some(low + (high - low) * frac)
}

/// 目標と画面中央の、どちらで近づいたと見たか。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Near {
    Target,
    Center,
}

/// 深度の基準と倍率（behavior.md の「深度」）。接近・追従を始めて最初の読みで作り、読みのたびに push する。
/// 古さ（最後の結果が届いてから 3.5 秒）は、呼ぶ側が見る。
#[derive(Clone, Debug)]
pub struct Gauge {
    /// 下限（最初の深度のマップの 99 パーセンタイル × 0.05）
    pub floor: f32,
    pub base_target: f32,
    pub base_center: f32,
    target: Recent,
    center: Recent,
}

impl Gauge {
    /// 最初の読みで基準を決める（その読みも倍率に入れる）。
    pub fn new(first: &Readings) -> Self {
        let floor = FLOOR_RATIO * first.p99;
        let target = first.target.unwrap_or(0.0);
        let mut gauge = Self {
            floor,
            base_target: target.max(floor),
            // 始めに目標がまだ中央に無くても、後から中央に入っただけで「急に近づいた」としないよう、目標の値も含める
            base_center: first.center.unwrap_or(0.0).max(target).max(floor),
            target: Recent::default(),
            center: Recent::default(),
        };
        gauge.push(first);
        gauge
    }

    pub fn push(&mut self, r: &Readings) {
        if let Some(t) = r.target
            && self.base_target > 0.0
        {
            self.target.push(t.max(self.floor) / self.base_target);
        }
        if let Some(c) = r.center
            && self.base_center > 0.0
        {
            self.center.push(c.max(self.floor) / self.base_center);
        }
    }

    /// 倍率（読み ÷ 基準 の直近 2 回の平均）。目標・画面中央。
    pub fn ratios(&self) -> (Option<f32>, Option<f32>) {
        (self.target.mean(), self.center.mean())
    }

    /// 止まる所までの到達率（1 で止まる）と、それを決めたのが目標か中央か。追従（follow）では目標が動くので、
    /// 目標の倍率は使わず、前の物（画面中央）だけを見る。
    pub fn progress(&self, follow: bool) -> (f32, Near) {
        let (t, c) = self.ratios();
        let t = if follow { None } else { t };
        let of = |ratio: Option<f32>| ((ratio.unwrap_or(1.0) - 1.0) / (DANGER_RATIO - 1.0)).max(0.0);
        let (tp, cp) = (of(t), of(c));
        if tp >= cp { (tp, Near::Target) } else { (cp, Near::Center) }
    }
}

/// 直近 2 回（止まる判定を遅らせないための最小のならし。Python 版と同じ）。
#[derive(Clone, Debug, Default)]
struct Recent {
    values: [f32; 2],
    len: usize,
    next: usize,
}

impl Recent {
    fn push(&mut self, v: f32) {
        self.values[self.next] = v;
        self.next = (self.next + 1) % self.values.len();
        self.len = (self.len + 1).min(self.values.len());
    }

    fn mean(&self) -> Option<f32> {
        (self.len > 0).then(|| self.values[..self.len].iter().sum::<f32>() / self.len as f32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vision::track::MASK_SIZE;

    #[test]
    fn percentile_matches_numpy() {
        // np.percentile([1, 2, 3, 4], 50) = 2.5・np.percentile(range(1, 11), 90) = 9.1
        assert_eq!(percentile(&mut [4.0, 1.0, 3.0, 2.0], 50.0), Some(2.5));
        let mut v: Vec<f32> = (1..=10).rev().map(|i| i as f32).collect();
        assert!((percentile(&mut v, 90.0).unwrap() - 9.1).abs() < 1e-5);
        assert_eq!(percentile(&mut [7.0], 99.0), Some(7.0));
        assert_eq!(percentile(&mut [3.0, 1.0, 2.0], 100.0), Some(3.0));
        assert_eq!(percentile(&mut [], 50.0), None);
    }

    #[test]
    fn region_is_at_least_one_pixel() {
        assert_eq!(region(10, &Rect { x: 0.2, y: 0.5, w: 0.3, h: 0.0 }), (2, 5, 5, 6));
        assert_eq!(region(10, &Rect { x: 0.95, y: -0.5, w: 0.5, h: 0.75 }), (9, 10, 0, 3));
        // 画面の外の箱は空
        assert_eq!(region(10, &Rect { x: 1.0, y: 0.0, w: 0.5, h: 0.5 }), (10, 10, 0, 5));
        assert_eq!(region(518, &CENTER_REGION), (181, 337, 155, 363));
    }

    /// 左半分が 1、右半分が 5、中央の 2×2 が 9 の 8×8 のマップ。
    fn map8() -> Vec<f32> {
        let mut map = vec![0.0; 64];
        for r in 0..8 {
            for c in 0..8 {
                map[r * 8 + c] = if (3..5).contains(&r) && (3..5).contains(&c) {
                    9.0
                } else if c < 4 {
                    1.0
                } else {
                    5.0
                };
            }
        }
        map
    }

    #[test]
    fn readings_of_box_center() {
        let map = map8();
        let mut scratch = Vec::new();
        // 左半分の箱の中央 50%（列 1〜2・行 2〜5）は全部 1
        let r = readings(&map, 8, Rect { x: 0.0, y: 0.0, w: 0.5, h: 1.0 }, None, &mut scratch);
        assert_eq!(r.target, Some(1.0));
        // 画面中央（列 2〜5・行 2〜5）の 90 パーセンタイルは 9
        assert_eq!(r.center, Some(9.0));
        assert_eq!(r.p99, 9.0);
    }

    #[test]
    fn readings_inside_mask() {
        // 深度のマップを、マスクの格子と同じ大きさにして、右半分だけを物にする
        let size = MASK_SIZE;
        let map: Vec<f32> = (0..size * size).map(|i| if i % size >= size / 2 { 5.0 } else { 1.0 }).collect();
        let logits: Vec<f32> = (0..size * size).map(|i| if i % size >= size / 2 { 1.0 } else { -1.0 }).collect();
        let mask = Mask::from_logits(&logits);
        let mut scratch = Vec::new();
        // 箱は画面全体（中央 50% なら 1 と 5 が半分ずつ）でも、マスクの上だけを測る
        let whole = Rect { x: 0.0, y: 0.0, w: 1.0, h: 1.0 };
        assert_eq!(readings(&map, size, whole, Some(&mask), &mut scratch).target, Some(5.0));
        assert_eq!(readings(&map, size, whole, None, &mut scratch).target, Some(3.0));
        // マスクが箱の中に無ければ、箱の中央 50% で測る
        let left = Rect { x: 0.0, y: 0.0, w: 0.4, h: 1.0 };
        assert_eq!(readings(&map, size, left, Some(&mask), &mut scratch).target, Some(1.0));
    }

    #[test]
    fn gauge_ratios_and_progress() {
        let first = Readings { target: Some(0.5), center: Some(0.2), p99: 4.0 };
        let mut g = Gauge::new(&first);
        // 下限 0.2。中央の基準は目標の値も含めて 0.5
        assert!((g.floor - 0.2).abs() < 1e-6 && g.base_target == 0.5 && g.base_center == 0.5);
        let (t, c) = g.ratios();
        assert!((t.unwrap() - 1.0).abs() < 1e-6 && (c.unwrap() - 0.4).abs() < 1e-6);
        g.push(&Readings { target: Some(1.5), center: Some(1.5), ..first });
        // 直近 2 回の平均: 目標 (1 + 3) / 2 = 2・中央 (0.4 + 3) / 2 = 1.7
        let (t, c) = g.ratios();
        assert!((t.unwrap() - 2.0).abs() < 1e-6 && (c.unwrap() - 1.7).abs() < 1e-6);
        let (p, near) = g.progress(false);
        assert!((p - 0.5).abs() < 1e-6 && near == Near::Target);
        // 追従では中央だけ
        let (p, near) = g.progress(true);
        assert!((p - 0.35).abs() < 1e-6 && near == Near::Center);
        g.push(&Readings { target: Some(2.5), center: Some(0.0), ..first });
        // 目標 (3 + 5) / 2 = 4 → 到達率 1.5。中央は下限 0.2 で数える
        let (p, _) = g.progress(false);
        assert!((p - 1.5).abs() < 1e-6);
        assert!((g.ratios().1.unwrap() - (3.0 + 0.4) / 2.0).abs() < 1e-6);
    }

    #[test]
    fn gauge_without_target() {
        // 目標が測れず、深度も全部 0 なら、基準が 0 なので倍率は出さない
        let g = Gauge::new(&Readings { target: None, center: Some(0.0), p99: 0.0 });
        assert_eq!(g.ratios(), (None, None));
        assert_eq!(g.progress(false), (0.0, Near::Target));
    }
}
