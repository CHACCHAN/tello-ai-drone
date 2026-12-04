//! 追う: SAM 2.1 Hiera-Small の動画版（diffusionstudio の ONNX。5 つのグラフと constants.json）。箱で指したフレームから、
//! 物の形（マスク）を毎フレーム追う。
//!
//! 手順は、ONNX の取得元の README（diffusionstudio/sam2.1-small-video-onnx-fp16）と、その書き出し元の参照の実装
//! （Diffusion Studio の packages/sam2/src/tracker.ts。github.com/diffusionstudio/editor のコミット af570c1）に合わせた。
//! 覚え方は memory.rs。
//!
//! - 指す（start）: 画像の特徴 → feats2_no_mem と、箱の 2 つの角（ラベル 2・3。1024 の入力の px）でマスク →
//!   覚える（binarize 1。マスクを 0/1 にする）。これが「指したフレーム」で、追う間ずっと覚えている。
//! - 追う（step）: 画像の特徴 → 覚えた物を並べる → 物の手がかりの時の埋め込み（pointer_tpos）→ 思い出す
//!   （memory_attention）→ 埋めの点 1 つ（ラベル −1）でマスク → 確かなら覚える（binarize 0。シグモイドのまま）。
//! - 物が見えない（object_score_logits ≦ 0）時は、グラフの中でマスクが消え、物の手がかりは「物なし」の物になる。
//!   物がまた見えれば、覚えた物から戻ってくる。
//!
//! 公式の SAM 2 の動画の予測との違い（参照の実装と同じ）: 確かでないフレーム（物が見えない・IoU の見込みが低い）は
//! 覚えない（間違えた物を覚えると、次のフレームからそれを追ってしまう）。覚えた物の「k 個前」は、フレームの番号の差では
//! なく、覚えた順で数える。
//!
//! 入力の画像は、縦横比を保たずに 1024×1024 に縮める（SAM 2 の動画の予測と同じ）。マスク（256×256）も画面全体を
//! 縦横別々に縮めた物になる。

use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use fast_image_resize::FilterType;
use ort::session::SessionOutputs;
use ort::value::TensorRef;
use serde::Deserialize;

use super::memory::{self, MemoryBank};
use super::prep::{self, Resize};
use super::{Image, Rect};
use crate::inference::gpu;
use crate::paths;

/// SAM 2.1 の入力の一辺（このモデルの学習の大きさ。constants.json の image_size と同じか確かめる）
const IMAGE_SIZE: usize = 1024;
/// 画像の特徴の一辺（入力の 1/16）と、その点の数
const FEAT_SIZE: usize = IMAGE_SIZE / 16;
const FEAT_TOKENS: usize = FEAT_SIZE * FEAT_SIZE;
/// マスクの格子の一辺（low_res_mask。入力の 1/4）
pub const MASK_SIZE: usize = 256;
/// 追ったフレームを覚える、マスクの IoU の見込みの下限（参照の実装の RELIABLE_IOU。SAMURAI の選び方。
/// 別の物に移った時は見込みが崩れ、物が向きを変えた時は少し下がるだけなので、その間の値）
const RELIABLE_IOU: f32 = 0.25;
/// マスクの IoU の見込みがこれ未満なら、見えないとする（参照の実装の PLAUSIBLE_IOU。参照の試しの映像では、
/// これより低いのは、場面が変わった直後の別の物のマスクだけだった）
const PLAUSIBLE_IOU: f32 = 0.15;

/// constants.json（書き出しの時の値）。
#[derive(Deserialize)]
struct Constants {
    image_size: usize,
    memory_frames: usize,
    image_mean: [f32; 3],
    image_std: [f32; 3],
    memory_temporal_positional_encoding: Vec<Vec<f32>>,
}

/// 物の形。SAM 2.1 のマスクの格子（256×256）で、画面全体を縦横別々に縮めた物。
#[derive(Clone, Debug, PartialEq)]
pub struct Mask {
    /// 1 が物（左上から行ごと）
    cells: Vec<u8>,
    count: usize,
    /// 物のある格子を囲む範囲（左・上・右・下。右と下も含む）
    bounds: Option<(usize, usize, usize, usize)>,
}

impl Mask {
    /// ロジット（MASK_SIZE × MASK_SIZE）の 0 より大きい所。
    pub fn from_logits(logits: &[f32]) -> Self {
        debug_assert_eq!(logits.len(), MASK_SIZE * MASK_SIZE);
        let cells: Vec<u8> = logits.iter().map(|&v| u8::from(v > 0.0)).collect();
        let mut count = 0;
        let mut bounds: Option<(usize, usize, usize, usize)> = None;
        for (y, row) in cells.as_chunks::<MASK_SIZE>().0.iter().enumerate() {
            let Some(first) = row.iter().position(|&c| c != 0) else { continue };
            let last = row.iter().rposition(|&c| c != 0).unwrap_or(first);
            count += row.iter().filter(|&&c| c != 0).count();
            bounds = Some(match bounds {
                None => (first, y, last, y),
                Some((l, t, r, _)) => (l.min(first), t, r.max(last), y),
            });
        }
        Self { cells, count, bounds }
    }

    /// 何も無いマスク。
    pub fn empty() -> Self {
        Self { cells: vec![0; MASK_SIZE * MASK_SIZE], count: 0, bounds: None }
    }

    /// 格子の一辺（MASK_SIZE）。
    pub fn size(&self) -> usize {
        MASK_SIZE
    }

    /// 格子（1 が物。左上から行ごと）。画面に重ねて描く時に使う。
    pub fn cells(&self) -> &[u8] {
        &self.cells
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// 物の面積の、画面に対する割合（0〜1）。
    pub fn area_ratio(&self) -> f32 {
        self.count as f32 / (MASK_SIZE * MASK_SIZE) as f32
    }

    /// 物を囲む箱（幅 width・高さ height の元の画像の px）。物が無ければ None。
    pub fn rect(&self, width: u32, height: u32) -> Option<Rect> {
        let (l, t, r, b) = self.bounds?;
        let (sx, sy) = (width as f32 / MASK_SIZE as f32, height as f32 / MASK_SIZE as f32);
        Some(Rect::from_corners(l as f32 * sx, t as f32 * sy, (r + 1) as f32 * sx, (b + 1) as f32 * sy))
    }

    /// 0〜1 の座標の点が、物の上か。
    pub fn at(&self, x: f32, y: f32) -> bool {
        if !(0.0..1.0).contains(&x) || !(0.0..1.0).contains(&y) {
            return false;
        }
        let (cx, cy) = ((x * MASK_SIZE as f32) as usize, (y * MASK_SIZE as f32) as usize);
        self.cells[cy.min(MASK_SIZE - 1) * MASK_SIZE + cx.min(MASK_SIZE - 1)] != 0
    }
}

/// 1 フレームを追った結果。
#[derive(Clone, Debug)]
pub struct Track {
    /// 何フレーム目か（指したフレームが 0。step のたびに 1 進む）
    pub frame: u64,
    /// 物が見えているか（object_score_logits > 0・IoU の見込みが PLAUSIBLE_IOU 以上・マスクがある）
    pub found: bool,
    /// マスクを囲む箱（元の画像の px）。見えない時は None
    pub rect: Option<Rect>,
    /// マスクの面積の、画面に対する割合（0〜1）
    pub area_ratio: f32,
    /// 物がいるかのロジット（> 0 で見えている）
    pub object_score: f32,
    /// マスクの出来の見込み（モデルが出す IoU の予測。0〜1）
    pub iou: f32,
    /// 物の形（見えない時は空）
    pub mask: Mask,
    /// このフレームを覚えたか（指したフレームと、確かなフレームだけ覚える）
    pub remembered: bool,
    pub took: Took,
}

/// 1 フレームにかかった時間（グラフごと。ログと試験で見る）。
#[derive(Clone, Copy, Debug, Default)]
pub struct Took {
    /// 前処理と画像の特徴（vision_encoder）
    pub encode: Duration,
    /// 覚えた物を並べて思い出す（pointer_tpos・memory_attention）。指したフレームでは 0
    pub recall: Duration,
    /// マスク（mask_decoder）
    pub decode: Duration,
    /// 覚える（memory_encoder）。覚えなかったフレームでは 0
    pub remember: Duration,
}

impl Took {
    pub fn total(&self) -> Duration {
        self.encode + self.recall + self.decode + self.remember
    }
}

/// マスクのグラフの出力。
struct Decoded {
    mask: Mask,
    iou: f32,
    object_score: f32,
    pointer: Vec<f32>,
}

impl Decoded {
    fn read(outputs: &SessionOutputs) -> Result<Self> {
        let (_, low) = outputs["low_res_mask"].try_extract_tensor::<f32>()?;
        ensure!(low.len() == MASK_SIZE * MASK_SIZE, "SAM 2.1 の low_res_mask の大きさが違います（{}）", low.len());
        let (_, iou) = outputs["iou"].try_extract_tensor::<f32>()?;
        let (_, score) = outputs["object_score_logits"].try_extract_tensor::<f32>()?;
        let (_, pointer) = outputs["object_pointer"].try_extract_tensor::<f32>()?;
        Ok(Self {
            mask: Mask::from_logits(low),
            iou: *iou.first().context("SAM 2.1 の iou がありません")?,
            object_score: *score.first().context("SAM 2.1 の object_score_logits がありません")?,
            pointer: pointer.to_vec(),
        })
    }
}

pub struct Tracker {
    sessions: gpu::Tracker,
    mean: [f32; 3],
    std: [f32; 3],
    resize: Resize,
    /// 入力 1×3×1024×1024（使い回す）
    pixels: Vec<f32>,
    /// いまのフレームの特徴（4096×256。feats2 を点ごとに並べ替えた物）
    feats: Vec<f32>,
    /// 画像の位置の埋め込み（4096×256。どのフレームも同じなので、最初に 1 回並べ替える）
    positions: Vec<f32>,
    bank: MemoryBank,
    frame: u64,
}

impl Tracker {
    /// constants は SAM 2.1 の constants.json。
    pub fn new(sessions: gpu::Tracker, constants: &Path) -> Result<Self> {
        let text =
            std::fs::read_to_string(constants).with_context(|| format!("{} を読めません", paths::show(constants)))?;
        let c: Constants =
            serde_json::from_str(&text).with_context(|| format!("{} の形が違います", paths::show(constants)))?;
        ensure!(
            c.image_size == IMAGE_SIZE && c.memory_frames == memory::FRAMES,
            "SAM 2.1 の constants.json が、このコードの形（入力 {IMAGE_SIZE}・覚えるフレーム {}）と違います",
            memory::FRAMES
        );
        let what = "追う（SAM 2.1）";
        super::check_io(
            &sessions.vision_encoder,
            what,
            &["pixel_values"],
            &["feats0", "feats1", "feats2", "feats2_no_mem", "vision_pos_embed"],
        )?;
        let decoder_inputs = ["feats0", "feats1", "feats2_cond", "input_points", "input_labels"];
        let decoder_outputs = ["low_res_mask", "high_res_mask", "iou", "object_score_logits", "object_pointer"];
        super::check_io(&sessions.prompt_decoder, what, &decoder_inputs, &decoder_outputs)?;
        super::check_io(&sessions.mask_decoder, what, &decoder_inputs, &decoder_outputs)?;
        super::check_io(
            &sessions.memory_encoder,
            what,
            &["feats2", "high_res_mask", "object_score_logits", "binarize"],
            &["memory_tokens", "memory_pos"],
        )?;
        super::check_io(
            &sessions.memory_attention,
            what,
            &["current_vision_features", "current_vision_position_embeddings", "memory", "memory_pos"],
            &["conditioned_feats"],
        )?;
        super::check_io(&sessions.pointer_tpos, what, &["normalized_diffs"], &["pointer_pos"])?;
        Ok(Self {
            sessions,
            mean: c.image_mean,
            std: c.image_std,
            resize: Resize::new(IMAGE_SIZE as u32, IMAGE_SIZE as u32, FilterType::Bilinear),
            pixels: vec![0.0; 3 * IMAGE_SIZE * IMAGE_SIZE],
            feats: Vec::with_capacity(FEAT_TOKENS * memory::HIDDEN),
            positions: Vec::new(),
            bank: MemoryBank::new(FEAT_TOKENS, c.memory_temporal_positional_encoding)?,
            frame: 0,
        })
    }

    /// 指したフレームがあるか（start の後、reset の前）。
    pub fn is_started(&self) -> bool {
        self.bank.is_started()
    }

    /// 全部忘れる。次は start から。
    pub fn reset(&mut self) {
        self.bank.reset();
        self.frame = 0;
    }

    /// image の rect（元の画像の px）の物を指して、追い始める。前に追っていた物は忘れる。
    /// 返した found が false（箱の所に物が見えない）なら、追っても見つからないので、探し直す。
    pub fn start(&mut self, image: &Image, rect: Rect) -> Result<Track> {
        image.check()?;
        let rect = rect.clamp(image.width, image.height);
        ensure!(rect.w >= 1.0 && rect.h >= 1.0, "指す箱が小さすぎます（{rect:?}）");
        self.reset();
        let mut took = Took::default();
        let t = Instant::now();
        self.prepare(image)?;
        let Self { sessions, pixels, positions, bank, .. } = self;
        let pixel_values = TensorRef::from_array_view(([1usize, 3, IMAGE_SIZE, IMAGE_SIZE], pixels.as_slice()))?;
        let vision = sessions.vision_encoder.run(ort::inputs!["pixel_values" => pixel_values])?;
        if positions.is_empty() {
            let (_, pos) = vision["vision_pos_embed"].try_extract_tensor::<f32>()?;
            prep::transpose(pos, memory::HIDDEN, positions);
        }
        took.encode = t.elapsed();

        let t = Instant::now();
        let points = box_points(&rect, image.width, image.height);
        let labels = [2i32, 3];
        let decoded = sessions.prompt_decoder.run(ort::inputs![
            "feats0" => &vision["feats0"],
            "feats1" => &vision["feats1"],
            "feats2_cond" => &vision["feats2_no_mem"],
            "input_points" => TensorRef::from_array_view(([1usize, 1, 2, 2], points.as_slice()))?,
            "input_labels" => TensorRef::from_array_view(([1usize, 1, 2], labels.as_slice()))?,
        ])?;
        let out = Decoded::read(&decoded)?;
        took.decode = t.elapsed();

        // 指したフレームは、見えていなくても覚える（追う物の手本）
        let t = Instant::now();
        let score = [out.object_score];
        let binarize = [1.0f32];
        let memory = sessions.memory_encoder.run(ort::inputs![
            "feats2" => &vision["feats2"],
            "high_res_mask" => &decoded["high_res_mask"],
            "object_score_logits" => TensorRef::from_array_view(([1usize, 1], score.as_slice()))?,
            "binarize" => TensorRef::from_array_view(((), binarize.as_slice()))?,
        ])?;
        let (_, spatial) = memory["memory_pos"].try_extract_tensor::<f32>()?;
        bank.set_spatial(spatial)?;
        let (_, tokens) = memory["memory_tokens"].try_extract_tensor::<f32>()?;
        bank.condition(0, tokens, &out.pointer)?;
        took.remember = t.elapsed();

        let track = result(0, out, true, true, image, took);
        tracing::debug!(
            "追う: 指した（iou {:.2}・物 {:.1}・{} ms）",
            track.iou,
            track.object_score,
            took.total().as_millis()
        );
        Ok(track)
    }

    /// 次のフレームで、指した物を追う。
    pub fn step(&mut self, image: &Image) -> Result<Track> {
        image.check()?;
        ensure!(self.bank.is_started(), "追う物を指していません（start が先）");
        self.frame += 1;
        let frame = self.frame;
        let mut took = Took::default();
        let t = Instant::now();
        self.prepare(image)?;
        let Self { sessions, pixels, feats, positions, bank, .. } = self;
        let pixel_values = TensorRef::from_array_view(([1usize, 3, IMAGE_SIZE, IMAGE_SIZE], pixels.as_slice()))?;
        let vision = sessions.vision_encoder.run(ort::inputs!["pixel_values" => pixel_values])?;
        let (_, feats2) = vision["feats2"].try_extract_tensor::<f32>()?;
        prep::transpose(feats2, memory::HIDDEN, feats);
        took.encode = t.elapsed();

        let t = Instant::now();
        let diffs = bank.assemble(frame)?;
        {
            let tpos = sessions.pointer_tpos.run(
                ort::inputs!["normalized_diffs" => TensorRef::from_array_view(([diffs.len()], diffs.as_slice()))?],
            )?;
            let (_, pointer_pos) = tpos["pointer_pos"].try_extract_tensor::<f32>()?;
            bank.set_pointer_positions(pointer_pos)?;
        }
        let tokens = [FEAT_TOKENS, 1, memory::HIDDEN];
        let rows = [bank.rows(), 1, memory::MEM_DIM];
        let attended = sessions.memory_attention.run(ort::inputs![
            "current_vision_features" => TensorRef::from_array_view((tokens, feats.as_slice()))?,
            "current_vision_position_embeddings" => TensorRef::from_array_view((tokens, positions.as_slice()))?,
            "memory" => TensorRef::from_array_view((rows, bank.memory.as_slice()))?,
            "memory_pos" => TensorRef::from_array_view((rows, bank.memory_pos.as_slice()))?,
        ])?;
        took.recall = t.elapsed();

        // 指さないフレームは、埋めの点 1 つ（0, 0・ラベル −1）でマスクを出す（SAM 2 の動画の予測と同じ）
        let t = Instant::now();
        let points = [0.0f32, 0.0];
        let labels = [-1i32];
        let decoded = sessions.mask_decoder.run(ort::inputs![
            "feats0" => &vision["feats0"],
            "feats1" => &vision["feats1"],
            "feats2_cond" => &attended["conditioned_feats"],
            "input_points" => TensorRef::from_array_view(([1usize, 1, 1, 2], points.as_slice()))?,
            "input_labels" => TensorRef::from_array_view(([1usize, 1, 1], labels.as_slice()))?,
        ])?;
        let out = Decoded::read(&decoded)?;
        took.decode = t.elapsed();

        let reliable = out.object_score > 0.0 && out.iou >= RELIABLE_IOU;
        if reliable {
            let t = Instant::now();
            let score = [out.object_score];
            let binarize = [0.0f32];
            let memory = sessions.memory_encoder.run(ort::inputs![
                "feats2" => &vision["feats2"],
                "high_res_mask" => &decoded["high_res_mask"],
                "object_score_logits" => TensorRef::from_array_view(([1usize, 1], score.as_slice()))?,
                "binarize" => TensorRef::from_array_view(((), binarize.as_slice()))?,
            ])?;
            let (_, tokens) = memory["memory_tokens"].try_extract_tensor::<f32>()?;
            bank.push(frame, tokens, &out.pointer)?;
            took.remember = t.elapsed();
        }
        let track = result(frame, out, false, reliable, image, took);
        tracing::debug!(
            "追う: {frame} フレーム目（{}・iou {:.2}・物 {:.1}・{} ms）",
            if track.found { "見えている" } else { "見えない" },
            track.iou,
            track.object_score,
            took.total().as_millis()
        );
        Ok(track)
    }

    /// image を 1024×1024 に縮め、constants.json の平均と分散で正規化して pixels に置く。
    fn prepare(&mut self, image: &Image) -> Result<()> {
        let rgb = self.resize.run(image)?;
        prep::to_planes(rgb, IMAGE_SIZE, &mut self.pixels, IMAGE_SIZE, IMAGE_SIZE, (0, 0), self.mean, self.std);
        Ok(())
    }
}

/// マスクのグラフの出力を、返す形にする。指したフレームは、モデルの出した物をそのまま返す。追ったフレームは、
/// IoU の見込みが低ければ見えないとする。
fn result(frame: u64, out: Decoded, prompted: bool, remembered: bool, image: &Image, took: Took) -> Track {
    let plausible = prompted || out.iou >= PLAUSIBLE_IOU;
    let found = plausible && out.object_score > 0.0 && !out.mask.is_empty();
    let mask = if found { out.mask } else { Mask::empty() };
    Track {
        frame,
        found,
        rect: mask.rect(image.width, image.height),
        area_ratio: mask.area_ratio(),
        object_score: out.object_score,
        iou: out.iou,
        mask,
        remembered,
        took,
    }
}

/// 箱の左上と右下を、1024 の入力の px（x, y, x, y）にする。
fn box_points(rect: &Rect, width: u32, height: u32) -> [f32; 4] {
    let (sx, sy) = (IMAGE_SIZE as f32 / width as f32, IMAGE_SIZE as f32 / height as f32);
    [rect.x * sx, rect.y * sy, rect.right() * sx, rect.bottom() * sy]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 格子の (l, t)〜(r, b)（右と下も含む）を物にしたロジット。
    fn logits(l: usize, t: usize, r: usize, b: usize) -> Vec<f32> {
        let mut v = vec![-5.0; MASK_SIZE * MASK_SIZE];
        for y in t..=b {
            for x in l..=r {
                v[y * MASK_SIZE + x] = 3.0;
            }
        }
        v
    }

    #[test]
    fn mask_bounds_and_area() {
        let mask = Mask::from_logits(&logits(64, 32, 127, 95));
        assert_eq!(mask.bounds, Some((64, 32, 127, 95)));
        assert_eq!(mask.area_ratio(), (64.0 * 64.0) / (256.0 * 256.0));
        // 960×720 の画像では、x 240〜480・y 90〜270
        let r = mask.rect(960, 720).unwrap();
        assert_eq!(r, Rect { x: 240.0, y: 90.0, w: 240.0, h: 180.0 });
        assert!(mask.at(0.3, 0.2));
        assert!(!mask.at(0.1, 0.2));
        assert!(!mask.at(1.0, 0.2) && !mask.at(-0.1, 0.2));
    }

    #[test]
    fn mask_with_holes_and_empty() {
        let mut v = logits(10, 10, 20, 20);
        v[15 * MASK_SIZE + 15] = -1.0; // 穴
        v[200 * MASK_SIZE + 5] = 0.5; // 離れた 1 つ
        let mask = Mask::from_logits(&v);
        assert_eq!(mask.count, 11 * 11 - 1 + 1);
        assert_eq!(mask.bounds, Some((5, 10, 20, 200)));
        let empty = Mask::from_logits(&[-1024.0; MASK_SIZE * MASK_SIZE]);
        assert!(empty.is_empty());
        assert_eq!(empty.rect(960, 720), None);
        assert_eq!(empty, Mask::empty());
    }

    #[test]
    fn box_to_sam_points() {
        let p = box_points(&Rect { x: 480.0, y: 180.0, w: 240.0, h: 360.0 }, 960, 720);
        for (got, want) in p.iter().zip([512.0, 256.0, 768.0, 768.0]) {
            assert!((got - want).abs() < 1e-3, "{p:?}");
        }
    }
}
