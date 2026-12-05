//! 本物のモデルを、CPU の ONNX Runtime で動かす試験。遅いので #[ignore]（`cargo nextest run --run-ignored all`）。
//! モデルは $AIDRO_TEST_MODELS（置き場の models/）。無ければ、開発用コンテナのリポジトリの置き場（DEFAULT_MODELS）。
//! モデルが揃っていなければ、何もしないで通す。
//!
//! 絵は docs/panel/panel-assets/concept.png（この作品のイメージ画像: ノート PC の前の人・白いドローン・右の段ボール箱）を、
//! 右寄せで 4:3 に切り、Tello の映像と同じ 960×720 にした物。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use super::*;
use crate::inference::gpu;

/// 開発用コンテナでのリポジトリの置き場の models/（git の worktree などには .aidro/ が無いので、決まった場所を見る）
const DEFAULT_MODELS: &str = "/tello-ai-drone/.aidro/models";

/// 置き場（models/ の親）。モデルが揃っていなければ None。
pub fn models_base() -> Option<PathBuf> {
    let dir = std::env::var_os("AIDRO_TEST_MODELS").map_or_else(|| PathBuf::from(DEFAULT_MODELS), PathBuf::from);
    if dir.file_name()? != crate::models::DIR {
        eprintln!("AIDRO_TEST_MODELS は置き場の {}/ を指してください: {}", crate::models::DIR, dir.display());
        return None;
    }
    let base = dir.parent()?.to_path_buf();
    let missing: Vec<_> = crate::models::all().into_iter().filter(|f| !f.at(&base).is_file()).map(|f| f.path).collect();
    if !missing.is_empty() {
        eprintln!("モデルが無いので試さない（{}）: {}", dir.display(), missing.join("・"));
        return None;
    }
    Some(base)
}

const W: u32 = 960;
const H: u32 = 720;

/// concept.png を 960×720 にした RGB。
fn concept() -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/panel/panel-assets/concept.png");
    let img = image::open(&path).unwrap_or_else(|e| panic!("{} を読めません: {e}", path.display())).to_rgb8();
    let (w, h) = img.dimensions();
    // 右の箱を残すよう、右寄せで 4:3 に切る
    let cw = (h * 4 / 3).min(w);
    let cropped = image::imageops::crop_imm(&img, w - cw, 0, cw, h).to_image();
    image::imageops::resize(&cropped, W, H, image::imageops::FilterType::Triangle).into_raw()
}

/// 絵を右へ dx・下へ dy ずらす（空いた所は端の画素を延ばす）。
fn shifted(rgb: &[u8], dx: usize, dy: usize) -> Vec<u8> {
    let (w, h) = (W as usize, H as usize);
    let mut out = vec![0u8; rgb.len()];
    for y in 0..h {
        let sy = y.saturating_sub(dy);
        for x in 0..w {
            let sx = x.saturating_sub(dx);
            out[(y * w + x) * 3..(y * w + x) * 3 + 3].copy_from_slice(&rgb[(sy * w + sx) * 3..(sy * w + sx) * 3 + 3]);
        }
    }
    out
}

/// rect の所を、色 fill で塗る（物を隠す）。
fn hidden(rgb: &[u8], rect: Rect, fill: [u8; 3]) -> Vec<u8> {
    let mut out = rgb.to_vec();
    let r = rect.clamp(W, H);
    for y in r.y as usize..r.bottom() as usize {
        for x in r.x as usize..r.right() as usize {
            let at = (y * W as usize + x) * 3;
            out[at..at + 3].copy_from_slice(&fill);
        }
    }
    out
}

fn ms(d: std::time::Duration) -> u128 {
    d.as_millis()
}

#[test]
#[ignore = "本物のモデルを CPU で動かす（遅い）。cargo nextest run --run-ignored all"]
fn find_track_and_measure_on_cpu() {
    let Some(base) = models_base() else { return };
    let env = gpu::environment(ort::init()).unwrap();
    let t = Instant::now();
    let models = gpu::load(&base, |graph, path| gpu::session(&env, graph, path, &gpu::plain)).unwrap();
    println!("載せる（9 つ。0 の入力で 2 回ずつ）: {} ms", ms(t.elapsed()));
    let mut vision = Vision::new(models, &base).unwrap();
    let rgb = concept();
    let image = Image { width: W, height: H, rgb: &rgb };

    // 言葉の特徴: 長さ 1。同じ名前（空白・大文字小文字の違い）は覚えた物
    let t = Instant::now();
    let text = vision.text.encode("cardboard box").unwrap();
    println!("言葉の特徴: {} ms", ms(t.elapsed()));
    let norm = text.iter().map(|v| v * v).sum::<f32>().sqrt();
    assert!((norm - 1.0).abs() < 1e-3, "長さ {norm}");
    assert!(Arc::ptr_eq(&text, &vision.text.encode(" Cardboard Box ").unwrap()));

    // 見つける: 右の箱がある。LLM のだいたいの箱で、右の箱を選ぶ。
    // この絵（線画）では YOLO-World の点数がとても低い（右の箱で約 0.006。Python の onnxruntime でも同じ。写真なら
    // person・bus が 0.92）。ここでは見つける場所を確かめるため、点数の下限を下げて探す
    let t = Instant::now();
    let usual = vision.detector.detect(&image, &text).unwrap();
    println!("見つける: {} ms・点数 {} 以上は {} 個", ms(t.elapsed()), detect::SCORE_MIN, usual.len());
    let found = vision.detector.detect_above(&image, &text, 0.001).unwrap();
    for d in &found {
        println!("  {:.4} {:?}", d.score, d.rect);
    }
    let t = Instant::now();
    assert_eq!(vision.detector.detect_above(&image, &text, 0.001).unwrap(), found, "同じ画像なら同じ結果");
    println!("見つける（2 回目）: {} ms", ms(t.elapsed()));
    let best = pick(&found, None).expect("箱が 1 つも見つからない");
    assert!(best.rect.center().0 > 0.6 * W as f32, "点数の一番高い物が右の箱でない: {best:?}");
    let hint = Rect::from_corners(730.0, 350.0, 935.0, 515.0);
    let target = *pick(&found, Some(hint)).expect("箱が 1 つも見つからない");
    let (cx, cy) = target.rect.center();
    assert!(cx > 0.6 * W as f32 && cy > 0.4 * H as f32, "右の箱でない: {target:?}");
    assert!(target.rect.iou(&hint) > 0.5, "LLM の箱とずれている: {target:?}");

    // 追う: 箱で指したマスクは箱に合う。数 px ずつずらした絵で、マスクの箱がついてくる
    let track = vision.tracker.start(&image, target.rect).unwrap();
    println!("追う・指す: {:?}（計 {} ms）", track.took, ms(track.took.total()));
    println!("  iou {:.3}・物 {:.2}・面積 {:.4}・{:?}", track.iou, track.object_score, track.area_ratio, track.rect);
    assert!(track.found && track.remembered && track.frame == 0);
    let first = track.rect.unwrap();
    assert!(first.iou(&target.rect) > 0.7, "マスクの箱 {first:?} が、見つけた箱 {:?} と合わない", target.rect);
    assert!(track.area_ratio > 0.02 && track.area_ratio < first.area() / (W * H) as f32 + 1e-3);
    let mut last = track;
    for k in 1..=4usize {
        let (dx, dy) = (6 * k, 3 * k);
        let moved = shifted(&rgb, dx, dy);
        let track = vision.tracker.step(&Image { width: W, height: H, rgb: &moved }).unwrap();
        println!(
            "追う・{} フレーム目（右へ {dx}・下へ {dy}）: {:?}（計 {} ms）",
            track.frame,
            track.took,
            ms(track.took.total())
        );
        println!(
            "  iou {:.3}・物 {:.2}・面積 {:.4}・{:?}",
            track.iou, track.object_score, track.area_ratio, track.rect
        );
        assert!(track.found && track.remembered && track.frame == k as u64);
        let r = track.rect.unwrap();
        // マスクの格子は 1 つ 3.75×2.8 px なので、その 2 つ分まで許す
        let (ex, ey) = (r.center().0 - first.center().0 - dx as f32, r.center().1 - first.center().1 - dy as f32);
        assert!(ex.abs() <= 7.5 && ey.abs() <= 5.7, "マスクの箱がついてこない: 差 {ex:.1}, {ey:.1}（{r:?}）");
        last = track;
    }

    // 隠すと、見えないと言う（覚えない）。戻すと、また見える。箱の線が残らないよう、縁を 12 px 広げて、箱の上の地の色で塗る
    let moved = shifted(&rgb, 24, 12);
    let r = last.rect.unwrap();
    let above = ((r.y as usize - 20) * W as usize + r.x as usize) * 3;
    let fill = [moved[above], moved[above + 1], moved[above + 2]];
    let cover = Rect { x: r.x - 12.0, y: r.y - 12.0, w: r.w + 24.0, h: r.h + 24.0 };
    let covered = hidden(&moved, cover, fill);
    let track = vision.tracker.step(&Image { width: W, height: H, rgb: &covered }).unwrap();
    println!(
        "追う・隠した: 見える {}・iou {:.3}・物 {:.2}・{:?}",
        track.found, track.iou, track.object_score, track.rect
    );
    assert!(!track.found && track.rect.is_none() && !track.remembered);
    let back = shifted(&rgb, 24, 12);
    let track = vision.tracker.step(&Image { width: W, height: H, rgb: &back }).unwrap();
    println!("追う・戻した: 見える {}・iou {:.3}・物 {:.2}", track.found, track.iou, track.object_score);
    assert!(track.found);

    // 近さ: 数が出る。最初の読みで基準を決めると、倍率は 1
    for _ in 0..2 {
        let t = Instant::now();
        let readings = vision.depth.measure(&image, first.normalized(W, H), Some(&last.mask)).unwrap();
        println!("近さ: {} ms・{readings:?}", ms(t.elapsed()));
        let (target, center) = (readings.target.unwrap(), readings.center.unwrap());
        assert!(target.is_finite() && center.is_finite() && readings.p99.is_finite() && readings.p99 > 0.0);
        let mut gauge = crate::approach::depth::Gauge::default();
        gauge.update(Instant::now(), readings, std::time::Duration::ZERO);
        assert!((gauge.ratios().0.unwrap() - 1.0).abs() < 1e-6);
    }

    vision.tracker.reset();
    assert!(!vision.tracker.is_started());
    assert!(vision.tracker.step(&image).is_err(), "忘れた後は start から");
}
