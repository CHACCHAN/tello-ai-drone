//! 言葉の特徴: LLM の英語の名前を、CLIP ViT-B/32 の文の側で 512 次元の特徴にし、長さを 1 にそろえる（YOLO-World に渡す）。
//! 名前ごとに 1 回だけ動かし、覚えておく。

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result, anyhow, ensure};
use ort::session::Session;
use ort::value::TensorRef;
use tokenizers::Tokenizer;

use crate::inference::gpu::TEXT_TOKENS;
use crate::paths;

/// CLIP の文の始まりの印と終わりの印。足りない所も終わりの印で埋める（CLIP は番号の一番大きい所 = 最初の終わりの印の
/// 特徴を使うので、埋めても特徴は変わらない。2026-12-05 に CPU の onnxruntime で確かめた）
#[cfg(test)]
const START: i64 = 49406;
const END: i64 = 49407;
/// 特徴の次元（CLIP ViT-B/32 の text_embeds・YOLO-World の txt_feats）
pub const DIM: usize = 512;
/// 覚えておく名前の数の上限（1 つ 2 KB。超えたら全部忘れる。LLM が 1 回の飛行で指す物は、ふつうこれより少ない）
const CACHE_MAX: usize = 64;

/// 長さを 1 にそろえた言葉の特徴（DIM 次元）。
pub type TextFeatures = Arc<[f32]>;

pub struct TextEncoder {
    tokenizer: Tokenizer,
    session: Session,
    /// 番号の列（TEXT_TOKENS 個。使い回す）
    ids: Vec<i64>,
    cache: HashMap<String, TextFeatures>,
}

impl TextEncoder {
    /// tokenizer は CLIP の tokenizer.json。
    pub fn new(session: Session, tokenizer: &Path) -> Result<Self> {
        super::check_io(&session, "言葉の特徴（CLIP）", &["input_ids"], &["text_embeds"])?;
        let tokenizer =
            Tokenizer::from_file(tokenizer).map_err(|e| anyhow!("{} を読めません: {e}", paths::show(tokenizer)))?;
        Ok(Self { tokenizer, session, ids: Vec::with_capacity(TEXT_TOKENS as usize), cache: HashMap::new() })
    }

    /// 名前の特徴。前後の空白と大文字小文字は見ない（CLIP の tokenizer も小文字にする）。同じ名前は覚えた物を返す。
    pub fn encode(&mut self, label: &str) -> Result<TextFeatures> {
        let key = label.trim().to_lowercase();
        ensure!(!key.is_empty(), "名前が空です");
        if let Some(found) = self.cache.get(&key) {
            return Ok(found.clone());
        }
        let start = Instant::now();
        tokens(&self.tokenizer, &key, &mut self.ids)?;
        let input = TensorRef::from_array_view(([1usize, TEXT_TOKENS as usize], self.ids.as_slice()))?;
        let outputs = self.session.run(ort::inputs!["input_ids" => input])?;
        let (_, embeds) = outputs["text_embeds"].try_extract_tensor::<f32>().context("CLIP の出力を読めません")?;
        ensure!(embeds.len() == DIM, "CLIP の出力の長さが {DIM} ではありません（{}）", embeds.len());
        let mut features = embeds.to_vec();
        normalize(&mut features)?;
        let features: TextFeatures = features.into();
        tracing::debug!("言葉の特徴「{key}」: {} ms", start.elapsed().as_millis());
        if self.cache.len() >= CACHE_MAX {
            self.cache.clear();
        }
        self.cache.insert(key, features.clone());
        Ok(features)
    }
}

/// 名前を CLIP の番号の列にする（始まりと終わりの印を含めて TEXT_TOKENS 個。足りない所は終わりの印で埋め、
/// 長すぎる名前は終わりの印を残して切る）。
pub fn tokens(tokenizer: &Tokenizer, label: &str, out: &mut Vec<i64>) -> Result<()> {
    let len = TEXT_TOKENS as usize;
    let encoding = tokenizer.encode(label, true).map_err(|e| anyhow!("「{label}」を番号の列にできません: {e}"))?;
    out.clear();
    out.extend(encoding.get_ids().iter().map(|&id| i64::from(id)));
    if out.len() > len {
        out.truncate(len - 1);
        out.push(END);
    }
    out.resize(len, END);
    Ok(())
}

/// 長さを 1 にそろえる（CLIP の出力は約 8〜11。YOLO-World はそろえた特徴で学習している）。
pub fn normalize(v: &mut [f32]) -> Result<()> {
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    ensure!(norm.is_finite() && norm > 0.0, "特徴の長さが 0 か、数ではありません");
    v.iter_mut().for_each(|x| *x /= norm);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_to_unit_length() {
        let mut v = [3.0, 4.0];
        normalize(&mut v).unwrap();
        assert_eq!(v, [0.6, 0.8]);
        assert!(normalize(&mut [0.0, 0.0]).is_err());
        assert!(normalize(&mut [f32::NAN]).is_err());
    }

    /// 本物の tokenizer.json がある時だけ（$AIDRO_TEST_MODELS。無ければ何もしない）。
    #[test]
    fn clip_token_ids() {
        let Some(base) = super::super::tests::models_base() else { return };
        let tokenizer = Tokenizer::from_file(crate::models::TOKENIZER.at(&base)).unwrap();
        let mut ids = Vec::new();
        tokens(&tokenizer, "person", &mut ids).unwrap();
        assert_eq!(ids.len(), TEXT_TOKENS as usize);
        assert_eq!(&ids[..3], &[START, 2533, END]);
        assert!(ids[3..].iter().all(|&id| id == END));
        // 長すぎる名前は切り、終わりの印を残す
        tokens(&tokenizer, &"box ".repeat(100), &mut ids).unwrap();
        assert_eq!(ids.len(), TEXT_TOKENS as usize);
        assert_eq!((ids[0], ids[TEXT_TOKENS as usize - 1]), (START, END));
    }
}
