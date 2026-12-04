//! H.264（Annex-B）の組み立てとデコード。
//!
//! Tello は 1 枚の絵（アクセスユニット）を 1460 バイトずつの UDP に分けて送り、最後の 1 つだけが短い。
//! 組み立ては 2 つの見分けを使う:
//! - 規格の切れ目: 開始コード（00 00 01）で NAL に分け、新しい絵の始まり（AUD・SPS・PPS・SEI、
//!   スライスの最初のマクロブロックが 0）で絵を閉じる。次の絵が来るまで閉じられない（1 枚分遅れる）。
//! - Tello の切れ目: 短いパケットで絵を閉じる（DJI の Tello-Python の例と同じ見分け方。遅れが無い）。
//!   短いパケットの次が開始コードで始まらなければ、この見分けは合っていないので、やめて規格の切れ目だけにする。

use anyhow::{Context, Result, anyhow};
use openh264::decoder::Decoder as OpenH264;
use openh264::formats::YUVSource;

/// Tello の映像の 1 パケットの大きさ（これより短いパケットで 1 枚が終わる）
pub const FULL_DATAGRAM: usize = 1460;
/// 組み立て中の絵の上限。超えたら壊れた流れとみなして捨てる（960×720 の I フレームでも 200 KB ほど）
const MAX_ACCESS_UNIT: usize = 4 * 1024 * 1024;

/// NAL の種類（nal_unit_type）
const NAL_SLICE: u8 = 1;
const NAL_IDR: u8 = 5;
const NAL_SEI: u8 = 6;
const NAL_SPS: u8 = 7;
const NAL_PPS: u8 = 8;
const NAL_AUD: u8 = 9;

/// UDP のパケットから、1 枚ずつの絵（Annex-B のバイト列）を組み立てる。
pub struct Assembler {
    /// まだ終わりが分からない NAL（開始コードから）
    pending: Vec<u8>,
    /// 組み立て中の絵
    unit: Vec<u8>,
    unit_has_slice: bool,
    /// 短いパケットで絵を閉じるか（Tello の切れ目）
    short_ends_unit: bool,
    /// 短いパケットで閉じた直後（次は開始コードで始まるはず）
    expect_start: bool,
}

impl Default for Assembler {
    fn default() -> Self {
        Self::new()
    }
}

impl Assembler {
    pub fn new() -> Self {
        Self {
            pending: Vec::new(),
            unit: Vec::new(),
            unit_has_slice: false,
            short_ends_unit: true,
            expect_start: false,
        }
    }

    /// 流れが途切れた時に、組み立て中の物を捨てる（次の絵から始め直す）。
    pub fn reset(&mut self) {
        self.pending.clear();
        self.unit.clear();
        self.unit_has_slice = false;
        self.expect_start = false;
    }

    /// パケットを 1 つ足し、組み上がった絵を返す。
    pub fn push(&mut self, datagram: &[u8]) -> Vec<Vec<u8>> {
        let mut done = Vec::new();
        if self.expect_start {
            self.expect_start = false;
            if self.short_ends_unit && start_code_at(datagram, 0).is_none() {
                tracing::info!("映像のパケットの切れ目が絵の切れ目と合わないので、開始コードだけで組み立てます");
                self.short_ends_unit = false;
            }
        }
        self.pending.extend_from_slice(datagram);
        self.split_complete(&mut done);
        if self.short_ends_unit && datagram.len() < FULL_DATAGRAM {
            let tail = std::mem::take(&mut self.pending);
            if !tail.is_empty() {
                self.add_nal(tail, &mut done);
            }
            self.close_unit(&mut done);
            self.expect_start = true;
        }
        if self.unit.len() + self.pending.len() > MAX_ACCESS_UNIT {
            tracing::debug!("映像の絵が大きすぎるので捨てました（{} バイト）", self.unit.len() + self.pending.len());
            self.reset();
        }
        done
    }

    /// pending から、次の開始コードまでで終わる NAL を取り出す。
    fn split_complete(&mut self, done: &mut Vec<Vec<u8>>) {
        // 先頭が開始コードでなければ、次の開始コードまでを捨てる（欠けたパケットの続き）
        match start_code_at(&self.pending, 0) {
            Some(_) => {}
            None => match find_start_code(&self.pending, 0) {
                Some(at) => drop(self.pending.drain(..at)),
                None => {
                    // 開始コードがパケットの境目で切れているかもしれないので、終わりの 3 バイトは残す
                    let keep = self.pending.len().min(3);
                    self.pending.drain(..self.pending.len() - keep);
                    return;
                }
            },
        }
        loop {
            let first = start_code_at(&self.pending, 0).unwrap_or(3);
            let Some(next) = find_start_code(&self.pending, first) else {
                return;
            };
            let rest = self.pending.split_off(next);
            let nal = std::mem::replace(&mut self.pending, rest);
            self.add_nal(nal, done);
        }
    }

    /// NAL を 1 つ足す。新しい絵の始まりなら、前の絵を閉じてから。
    fn add_nal(&mut self, nal: Vec<u8>, done: &mut Vec<Vec<u8>>) {
        let Some(start) = start_code_at(&nal, 0) else {
            return;
        };
        let Some(&header) = nal.get(start) else {
            return;
        };
        let kind = header & 0x1f;
        let is_slice = (NAL_SLICE..=NAL_IDR).contains(&kind);
        // first_mb_in_slice は ue(v)。0 は「1」の 1 ビットなので、次のバイトの上の 1 ビットで分かる
        let first_slice = is_slice && nal.get(start + 1).is_some_and(|b| b & 0x80 != 0);
        let starts_unit = matches!(kind, NAL_SEI | NAL_SPS | NAL_PPS | NAL_AUD | 14..=18) || first_slice;
        if self.unit_has_slice && starts_unit {
            self.close_unit(done);
        }
        self.unit.extend_from_slice(&nal);
        self.unit_has_slice |= is_slice;
    }

    fn close_unit(&mut self, done: &mut Vec<Vec<u8>>) {
        if !self.unit.is_empty() {
            done.push(std::mem::take(&mut self.unit));
        }
        self.unit_has_slice = false;
    }
}

/// data[at..] が開始コード（00 00 01 か 00 00 00 01）で始まれば、その後ろの位置。
fn start_code_at(data: &[u8], at: usize) -> Option<usize> {
    let d = data.get(at..)?;
    if d.starts_with(&[0, 0, 1]) {
        Some(at + 3)
    } else if d.starts_with(&[0, 0, 0, 1]) {
        Some(at + 4)
    } else {
        None
    }
}

/// from から後ろで、最初の開始コードの位置（4 バイトの開始コードなら、その頭の 0）。
fn find_start_code(data: &[u8], from: usize) -> Option<usize> {
    let at = data.get(from..)?.windows(3).position(|w| w == [0, 0, 1])? + from;
    Some(if at > from && data[at - 1] == 0 { at - 1 } else { at })
}

/// openh264 のデコーダー。絵を 1 枚ずつ渡し、RGB8 にして返す。
pub struct Decoder {
    inner: OpenH264,
}

/// デコードした 1 枚（RGB8）。
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<u8>,
}

impl Decoder {
    pub fn new() -> Result<Self> {
        Ok(Self { inner: OpenH264::new().context("H.264 のデコーダーを用意できません")? })
    }

    /// 絵 1 枚分を渡す。SPS・PPS だけの時などは None。壊れていれば誤り（次のキーフレームから戻る）。
    pub fn decode(&mut self, unit: &[u8]) -> Result<Option<Picture>> {
        let Some(yuv) = self.inner.decode(unit).map_err(|e| anyhow!("{e}"))? else {
            return Ok(None);
        };
        let (w, h) = yuv.dimensions();
        if w == 0 || h == 0 {
            return Ok(None);
        }
        let mut rgb = vec![0u8; w * h * 3];
        yuv.write_rgb8(&mut rgb);
        Ok(Some(Picture { width: u32::try_from(w)?, height: u32::try_from(h)?, rgb }))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use openh264::OpenH264API;
    use openh264::encoder::{Encoder, EncoderConfig};
    use openh264::formats::{RgbSliceU8, YUVBuffer};

    /// 試験の映像: color に ±12 の市松模様を重ねた絵（平均は color）を、openh264 で H.264 にする（1 枚ずつのバイト列）。
    /// 模様は、I フレームを何パケットかに分かれる大きさにするため。
    pub(crate) fn encode(width: usize, height: usize, color: [u8; 3], frames: usize) -> Vec<Vec<u8>> {
        let mut rgb = Vec::with_capacity(width * height * 3);
        for y in 0..height {
            for x in 0..width {
                let d: i16 = if (x / 8 + y / 8) % 2 == 0 { 12 } else { -12 };
                rgb.extend(color.map(|c| (i16::from(c) + d).clamp(0, 255) as u8));
            }
        }
        let yuv = YUVBuffer::from_rgb8_source(RgbSliceU8::new(&rgb, (width, height)));
        // 1 枚ずつ必ず出す（既定では、速さの調整で絵を飛ばすことがある）
        let config = EncoderConfig::new().skip_frames(false);
        let mut encoder = Encoder::with_api_config(OpenH264API::from_source(), config).unwrap();
        (0..frames).map(|_| encoder.encode(&yuv).unwrap().to_vec()).collect()
    }

    /// Tello と同じに、1 枚を 1460 バイトずつに分ける（最後だけ短い）。
    pub(crate) fn packets(unit: &[u8]) -> Vec<&[u8]> {
        unit.chunks(FULL_DATAGRAM).collect()
    }

    fn nal(kind: u8, first_slice: bool, len: usize) -> Vec<u8> {
        let mut n = vec![0, 0, 0, 1, 0x60 | kind, if first_slice { 0x88 } else { 0x08 }];
        n.resize(len, 0x55);
        n
    }

    #[test]
    fn splits_units_by_the_standard() {
        let mut asm = Assembler::new();
        asm.short_ends_unit = false;
        let sps = nal(NAL_SPS, false, 12);
        let pps = nal(NAL_PPS, false, 8);
        let idr = nal(NAL_IDR, true, 3000);
        let p1 = nal(NAL_SLICE, true, 900);
        let p1b = nal(NAL_SLICE, false, 700); // 同じ絵の 2 つ目のスライス
        let p2 = nal(NAL_SLICE, true, 500);
        let p3 = nal(NAL_SLICE, true, 40); // p2 の終わりを知らせる（p3 はまだ終わりが分からない）
        let stream = [&sps[..], &pps, &idr, &p1, &p1b, &p2, &p3].concat();
        let mut units = Vec::new();
        // 開始コードがパケットの境目で切れても組み立てられる
        for chunk in stream.chunks(7) {
            units.extend(asm.push(chunk));
        }
        assert_eq!(units, vec![[&sps[..], &pps, &idr].concat(), [&p1[..], &p1b].concat()]);
    }

    #[test]
    fn a_short_packet_closes_the_unit() {
        let mut asm = Assembler::new();
        let idr = [nal(NAL_SPS, false, 12), nal(NAL_PPS, false, 8), nal(NAL_IDR, true, 3000)].concat();
        let mut units = Vec::new();
        for p in packets(&idr) {
            units.extend(asm.push(p));
        }
        assert_eq!(units, vec![idr.clone()], "次の絵を待たずに出る");
        // 先頭の欠けた流れ（開始コードの無いパケット）は、次の開始コードまで捨てる
        let p = nal(NAL_SLICE, true, 100);
        assert!(asm.push(&[1, 2, 3]).is_empty());
        assert!(!asm.short_ends_unit, "合わない見分けはやめる");
        assert!(asm.push(&p).is_empty());
        assert!(asm.push(&nal(NAL_SLICE, true, 50)).is_empty(), "終わりの分からない NAL は待つ");
        assert_eq!(asm.push(&nal(NAL_SLICE, true, 60)), vec![p]);
    }

    #[test]
    fn decodes_what_openh264_encodes() {
        let units = encode(320, 240, [200, 40, 40], 3);
        let mut asm = Assembler::new();
        let mut dec = Decoder::new().unwrap();
        let mut pictures = Vec::new();
        for unit in &units {
            for p in packets(unit) {
                for u in asm.push(p) {
                    pictures.extend(dec.decode(&u).unwrap());
                }
            }
        }
        assert_eq!(pictures.len(), 3);
        let pic = &pictures[0];
        assert_eq!((pic.width, pic.height, pic.rgb.len()), (320, 240, 320 * 240 * 3));
        let mean = |c: usize| pic.rgb.iter().skip(c).step_by(3).map(|&v| f64::from(v)).sum::<f64>() / (320.0 * 240.0);
        assert!((mean(0) - 200.0).abs() < 12.0 && (mean(1) - 40.0).abs() < 12.0 && (mean(2) - 40.0).abs() < 12.0);
    }
}
