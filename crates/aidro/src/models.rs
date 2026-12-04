//! 推論のモデル（取得元・SHA-256・ライセンス）。起動の時に prepare が models/ に揃える。
//!
//! 役目と流れ（pilot が接近・追従で使う）:
//! 1. LLM が、近づく物を英語の短い言葉にする（例: "red backpack"）。
//! 2. CLIP の文の側（TEXT_ENCODER・TOKENIZER）が、言葉を特徴（512 次元）にする。
//! 3. YOLO-World（DETECTOR）が、その特徴で映像から物の箱を見つける（学習に無い物も言葉で指せる）。
//! 4. SAM 2.1（TRACKER）が、箱から物の形（マスク）を毎フレーム追う（前のフレームを覚えて追う）。見失ったら 3 に戻る。
//! 5. Depth Anything V2（DEPTH）が、マスクの所の近さを測る。
//!
//! 版は取得元のコミットで固定する（Hugging Face の resolve/<コミット>）。替える時は SHA-256 も直す
//! （Hugging Face の「Files」の LFS の SHA-256、または取ったファイルの sha256sum）。
//! ライセンスは dist/README.txt にも書く。YOLO-World の重み（Ultralytics）は AGPL-3.0。

use std::path::{Path, PathBuf};

/// モデルの置き場（置き場の中）。
pub const DIR: &str = "models";

/// models/ に置くファイル 1 つ。
pub struct File {
    /// models/ の中の場所
    pub path: &'static str,
    pub url: &'static str,
    pub sha256: &'static str,
}

impl File {
    pub fn at(&self, base: &Path) -> PathBuf {
        base.join(DIR).join(self.path)
    }
}

/// Hugging Face のファイルの URL（コミットで固定）。
macro_rules! hf {
    ($repo:literal, $rev:literal, $path:literal) => {
        concat!("https://huggingface.co/", $repo, "/resolve/", $rev, "/", $path)
    };
}

/// SAM 2.1 の動画版の ONNX（diffusionstudio。Hiera-Small・fp16 で計算し、入出力は float32）。
macro_rules! sam {
    ($path:literal) => {
        hf!("diffusionstudio/sam2.1-small-video-onnx-fp16", "927ecec6e6ae2727d0af7720eefdb07f2efe4689", $path)
    };
}

/// CLIP ViT-B/32 の ONNX（Xenova。MIT。重みは OpenAI）。
macro_rules! clip {
    ($path:literal) => {
        hf!("Xenova/clip-vit-base-patch32", "6b7c523703ae26e39be4b03774966f8571c7f523", $path)
    };
}

/// 見つける: YOLO-World v2-L（AGPL-3.0。Ultralytics の重みを Instemic が ONNX にした物）。
/// 入力は画像（RGB・0〜1）と、CLIP の文の特徴（長さ 1 にそろえた物）。出力の点数はシグモイドの後（0〜1）。
pub const DETECTOR: File = File {
    path: "yolo-world/yolov8l-worldv2.onnx",
    url: hf!("Instemic/yolo-world-onnx", "7e1d02c9467c32b141df81890737490764776785", "yolov8l-worldv2.onnx"),
    sha256: "4650301de54c8a17a4924edb2e68b9f6209a803e02e26b786e5e3a37a5193e35",
};

/// 言葉の特徴: CLIP ViT-B/32 の文の側（fp16）。出力は長さが 1 でないので、YOLO-World に渡す前にそろえる。
pub const TEXT_ENCODER: File = File {
    path: "clip-vit-base-patch32/text_model_fp16.onnx",
    url: clip!("onnx/text_model_fp16.onnx"),
    sha256: "df587ffbf248bf20d44fa6e16adc5ebc27ead691860e5333dbdaab5fd6bf3f6e",
};

/// 言葉を CLIP の番号の列にする表（Hugging Face の tokenizers の形）。
pub const TOKENIZER: File = File {
    path: "clip-vit-base-patch32/tokenizer.json",
    url: clip!("tokenizer.json"),
    sha256: "f7f3b7af117d467b58374797691a6438d3e6b9e9cef800dfd5dced7f697a90cd",
};

/// 追う: SAM 2.1 Hiera-Small の動画版（Apache-2.0。重みは Meta）。5 つのグラフと定数で 1 組。
/// 覚えるのは、指したフレームと直近の 6 フレーム（memory_frames 7）と、物の手がかり 16 個。
pub struct Sam2 {
    /// 画像の特徴（1024×1024 の入力）
    pub vision_encoder: File,
    /// 点・箱と特徴から、マスクを出す
    pub mask_decoder: File,
    /// 出したマスクを、覚える形にする
    pub memory_encoder: File,
    /// 覚えた物で、今のフレームの特徴を整える
    pub memory_attention: File,
    /// 物の手がかりの、時の隔たりの埋め込み
    pub pointer_tpos: File,
    /// 正規化の値・時の埋め込み（JSON）
    pub constants: File,
}

pub const TRACKER: Sam2 = Sam2 {
    vision_encoder: File {
        path: "sam2.1-hiera-small/vision_encoder.onnx",
        url: sam!("onnx/vision_encoder.onnx"),
        sha256: "fb570036f5afac59ef20848958b075c84da746e333efd863104d94604652efc4",
    },
    mask_decoder: File {
        path: "sam2.1-hiera-small/mask_decoder.onnx",
        url: sam!("onnx/mask_decoder.onnx"),
        sha256: "999b3b47bf2e924d522ed6cc011fa2c9b651754cc07895eb0da16a28a5ce7c4d",
    },
    memory_encoder: File {
        path: "sam2.1-hiera-small/memory_encoder.onnx",
        url: sam!("onnx/memory_encoder.onnx"),
        sha256: "f36324e383dbf21fcd549169aedf698db00c307fd9a49538c0e5f0aa168e4f99",
    },
    memory_attention: File {
        path: "sam2.1-hiera-small/memory_attention.onnx",
        url: sam!("onnx/memory_attention.onnx"),
        sha256: "6666be8ca502b5c16e9a113d3d3934996d32f27e93bee5e66a8317fcceec9985",
    },
    pointer_tpos: File {
        path: "sam2.1-hiera-small/pointer_tpos.onnx",
        url: sam!("onnx/pointer_tpos.onnx"),
        sha256: "f9c1b36e0aa9dc6b7c05b02a8fdaa17cc671d967ffcacc14fcd3177e65ec25e9",
    },
    constants: File {
        path: "sam2.1-hiera-small/constants.json",
        url: sam!("constants.json"),
        sha256: "09397f7251c159b64a2d581cc3ea0dbb3cf720c2e60777cb14e244405ed1c305",
    },
};

/// 近さ: Depth Anything V2 Small（Apache-2.0。fabio-sim/Depth-Anything-ONNX v2.0.0）。入力は 518×518。
/// Base・Large は CC-BY-NC-4.0（商用不可）なので使わない。
pub const DEPTH: File = File {
    path: "depth_anything_v2_vits.onnx",
    url: "https://github.com/fabio-sim/Depth-Anything-ONNX/releases/download/v2.0.0/depth_anything_v2_vits.onnx",
    sha256: "d2b11a11c1d4a12b47608fa65a17ee9a4c605b55ee1730c8e3b526304f2562be",
};

/// 揃えるファイルの全部（合わせて約 530 MB）。
pub fn all() -> [&'static File; 10] {
    let t = &TRACKER;
    [
        &DETECTOR,
        &TEXT_ENCODER,
        &TOKENIZER,
        &t.vision_encoder,
        &t.mask_decoder,
        &t.memory_encoder,
        &t.memory_attention,
        &t.pointer_tpos,
        &t.constants,
        &DEPTH,
    ]
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn files_are_pinned_and_distinct() {
        let files = all();
        let paths: HashSet<_> = files.iter().map(|f| f.path).collect();
        assert_eq!(paths.len(), files.len(), "置き場が重なっている");
        for f in files {
            assert_eq!(f.sha256.len(), 64, "{}", f.path);
            assert!(f.sha256.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()), "{}", f.path);
            assert!(f.url.starts_with("https://") && !f.url.contains("/resolve/main/"), "版を固定する: {}", f.url);
        }
    }
}
