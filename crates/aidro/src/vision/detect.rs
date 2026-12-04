//! 見つける: YOLO-World v2-L。言葉の特徴（text.rs）で、映像から物の箱を見つける。
//!
//! 入力は、映像を長い辺 640 に縮めて短い辺の両側を灰色（114）で埋めた画像（RGB・0〜1）と、長さ 1 の言葉の特徴。
//! 出力 output0 は [1, 4 + 言葉の数, 8400]: 0〜3 行が箱の中心と幅・高さ（640 の入力の px）、その後が言葉ごとの点数
//! （シグモイドの後。0〜1）。点数で絞り、重なった箱を NMS で外し、元の画像の px に戻す。

use std::time::Instant;

use anyhow::{Context, Result, ensure};
use fast_image_resize::FilterType;
use ort::session::Session;
use ort::value::TensorRef;

use super::prep::{self, Letterbox, Resize};
use super::text::DIM;
use super::{Image, Rect};
use crate::inference::gpu::{DETECT_LABELS, DETECT_SIZE};

/// これより点数の低い箱は捨てる。Ultralytics の予測の既定（conf 0.25）。下げると、名前に似た別の物も拾い、
/// それを追ってしまう
pub const SCORE_MIN: f32 = 0.25;
/// 重なり（IoU）がこれを超える 2 つの箱は、点数の高い方だけ残す（NMS）。Ultralytics の既定（iou 0.7）
pub const NMS_IOU: f32 = 0.7;
/// 返す箱の数の上限（LLM の箱と比べて選ぶのに足りる数）
const MAX_DETECTIONS: usize = 20;
/// 埋める所の色（Ultralytics の LetterBox と同じ灰色 114）
const PAD: f32 = 114.0 / 255.0;

/// 見つけた物 1 つ。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Detection {
    /// 元の画像の px
    pub rect: Rect,
    /// 0〜1
    pub score: f32,
}

pub struct Detector {
    session: Session,
    resize: Resize,
    /// いまの入力の作り（画像の大きさが変わったら作り直す。埋めた所の値はそのまま使い回す）
    letterbox: Option<Letterbox>,
    /// 入力 1×3×640×640
    input: Vec<f32>,
}

impl Detector {
    pub fn new(session: Session) -> Result<Self> {
        super::check_io(&session, "見つける（YOLO-World）", &["images", "txt_feats"], &["output0"])?;
        let size = DETECT_SIZE as usize;
        Ok(Self {
            session,
            resize: Resize::new(size as u32, size as u32, FilterType::Bilinear),
            letterbox: None,
            input: vec![PAD; 3 * size * size],
        })
    }

    /// text（長さ 1 の言葉の特徴）の物を image から探す。点数が SCORE_MIN 以上の物を、点数の高い順に、元の画像の px で。
    pub fn detect(&mut self, image: &Image, text: &[f32]) -> Result<Vec<Detection>> {
        self.detect_above(image, text, SCORE_MIN)
    }

    /// detect の、点数の下限を min_score にした物（下限は、ふつう SCORE_MIN。線画など、学習に無い見た目の絵では
    /// 点数が低く出る）。
    pub fn detect_above(&mut self, image: &Image, text: &[f32], min_score: f32) -> Result<Vec<Detection>> {
        image.check()?;
        ensure!(text.len() == DIM, "言葉の特徴の長さが {DIM} ではありません（{}）", text.len());
        let start = Instant::now();
        let size = DETECT_SIZE as usize;
        let lb = Letterbox::new(image.width, image.height, size as u32);
        if self.letterbox != Some(lb) {
            self.resize.set_size(lb.width, lb.height);
            self.input.fill(PAD);
            self.letterbox = Some(lb);
        }
        let rgb = self.resize.run(image)?;
        let origin = (lb.left as usize, lb.top as usize);
        prep::to_planes(rgb, lb.width as usize, &mut self.input, size, size, origin, [0.0; 3], [1.0; 3]);

        let images = TensorRef::from_array_view(([1usize, 3, size, size], self.input.as_slice()))?;
        let txt_feats = TensorRef::from_array_view(([1usize, DETECT_LABELS as usize, DIM], text))?;
        let outputs = self.session.run(ort::inputs!["images" => images, "txt_feats" => txt_feats])?;
        let (shape, out) = outputs["output0"].try_extract_tensor::<f32>().context("YOLO-World の出力を読めません")?;
        ensure!(
            shape.len() == 3 && shape[1] >= 5 && out.len() == (shape[1] * shape[2]) as usize,
            "YOLO-World の出力の形が違います（{shape:?}）"
        );
        let found = decode(out, shape[1] as usize, shape[2] as usize, &lb, image.width, image.height, min_score);
        let found = nms(found, NMS_IOU, MAX_DETECTIONS);
        tracing::debug!("見つける: {} 個（{} ms）", found.len(), start.elapsed().as_millis());
        Ok(found)
    }
}

/// 出力（[rows, anchors]。rows = 4 + 言葉の数）から、点数が min_score 以上の箱を、元の画像の px にして出す。
fn decode(
    out: &[f32],
    rows: usize,
    anchors: usize,
    lb: &Letterbox,
    width: u32,
    height: u32,
    min_score: f32,
) -> Vec<Detection> {
    let row = |r: usize| &out[r * anchors..(r + 1) * anchors];
    let (cx, cy, w, h) = (row(0), row(1), row(2), row(3));
    let mut found = Vec::new();
    for a in 0..anchors {
        // 言葉が 1 つなら 1 行。いくつかあれば、一番高い点数
        let score = (4..rows).map(|r| out[r * anchors + a]).fold(f32::MIN, f32::max);
        if score.is_nan() || score < min_score {
            continue;
        }
        let (x1, y1) = lb.to_image(cx[a] - w[a] / 2.0, cy[a] - h[a] / 2.0);
        let (x2, y2) = lb.to_image(cx[a] + w[a] / 2.0, cy[a] + h[a] / 2.0);
        let rect = Rect::from_corners(x1, y1, x2, y2).clamp(width, height);
        if rect.area() > 0.0 {
            found.push(Detection { rect, score });
        }
    }
    found
}

/// 点数の高い順に残し、残した箱と重なり（IoU）が iou を超える箱を外す。多くても max 個。
pub fn nms(mut found: Vec<Detection>, iou: f32, max: usize) -> Vec<Detection> {
    found.sort_by(|a, b| b.score.total_cmp(&a.score));
    let mut kept: Vec<Detection> = Vec::new();
    for d in found {
        if kept.len() >= max {
            break;
        }
        if kept.iter().all(|k| k.rect.iou(&d.rect) <= iou) {
            kept.push(d);
        }
    }
    kept
}

/// 追う物を選ぶ。LLM の箱（hint。画像の px）があれば、それと一番重なる物（同じ重なりなら点数の高い物）。
/// LLM の箱が無い・どれとも重ならない時は、点数の一番高い物。
pub fn pick(found: &[Detection], hint: Option<Rect>) -> Option<&Detection> {
    let best_score = || found.iter().max_by(|a, b| a.score.total_cmp(&b.score));
    let Some(hint) = hint else { return best_score() };
    found
        .iter()
        .map(|d| (d.rect.iou(&hint), d))
        .filter(|(iou, _)| *iou > 0.0)
        .max_by(|(ia, a), (ib, b)| ia.total_cmp(ib).then(a.score.total_cmp(&b.score)))
        .map(|(_, d)| d)
        .or_else(best_score)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn det(x: f32, y: f32, w: f32, h: f32, score: f32) -> Detection {
        Detection { rect: Rect { x, y, w, h }, score }
    }

    #[test]
    fn decode_maps_back_to_image() {
        // 960×720 → 640×480（上に 80 埋める）。箱の候補 3 つ、言葉 1 つ
        let lb = Letterbox::new(960, 720, 640);
        #[rustfmt::skip]
        let out = [
            320.0, 100.0, 600.0, // cx
            320.0, 200.0, 300.0, // cy
            64.0, 10.0, 100.0,   // w
            48.0, 10.0, 100.0,   // h
            0.9, 0.1, 0.5,       // 点数
        ];
        let found = decode(&out, 5, 3, &lb, 960, 720, SCORE_MIN);
        assert_eq!(found.len(), 2, "点数 0.1 は捨てる");
        // 入力の (288, 296)〜(352, 344) → 元の画像の (432, 324)〜(528, 396)
        let r = found[0].rect;
        assert!((r.x - 432.0).abs() < 1e-3 && (r.y - 324.0).abs() < 1e-3, "{r:?}");
        assert!((r.w - 96.0).abs() < 1e-3 && (r.h - 72.0).abs() < 1e-3, "{r:?}");
        assert_eq!(found[0].score, 0.9);
        // 右端からはみ出す箱は、画像の中に収める
        let r = found[1].rect;
        assert!((r.right() - 960.0).abs() < 1e-3, "{r:?}");
    }

    #[test]
    fn nms_keeps_best_of_overlaps() {
        let found = vec![
            det(0.0, 0.0, 10.0, 10.0, 0.5),
            det(1.0, 0.0, 10.0, 10.0, 0.9), // 上と大きく重なり、点数が高い
            det(50.0, 50.0, 10.0, 10.0, 0.3),
        ];
        let kept = nms(found.clone(), NMS_IOU, 10);
        assert_eq!(kept, vec![found[1], found[2]]);
        assert_eq!(nms(found.clone(), NMS_IOU, 1), vec![found[1]]);
        // 重なりの境目より小さければ両方残す
        let apart = vec![det(0.0, 0.0, 10.0, 10.0, 0.5), det(5.0, 0.0, 10.0, 10.0, 0.4)];
        assert_eq!(nms(apart.clone(), NMS_IOU, 10).len(), 2);
    }

    #[test]
    fn pick_by_llm_box_then_score() {
        let left = det(0.0, 0.0, 100.0, 100.0, 0.9);
        let right = det(500.0, 0.0, 100.0, 100.0, 0.4);
        let found = [left, right];
        assert_eq!(pick(&found, None), Some(&left));
        // LLM の箱が右にあれば、点数が低くても右
        assert_eq!(pick(&found, Some(Rect { x: 480.0, y: 10.0, w: 150.0, h: 80.0 })), Some(&right));
        // どれとも重ならなければ、点数の一番高い物
        assert_eq!(pick(&found, Some(Rect { x: 300.0, y: 300.0, w: 10.0, h: 10.0 })), Some(&left));
        // 同じ重なりなら点数の高い物
        let twin = det(500.0, 0.0, 100.0, 100.0, 0.6);
        assert_eq!(pick(&[right, twin], Some(right.rect)), Some(&twin));
        assert_eq!(pick(&[], None), None);
    }
}
