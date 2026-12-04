//! 映像が無い時に流す待機画面（Tello の映像と同じ 960x720 の JPEG）。
//!
//! 形と色は Python 版の待機画面（升目・円・左右の線）と同じ。大きさ・色・品質は描画の中身なので、設定にはしない。
//! 字（"NO SIGNAL" など）は段 2（映像）で足す。

const W: usize = 960;
const H: usize = 720;
const BACK: [u8; 3] = [11, 15, 23];
const GRID: [u8; 3] = [24, 30, 40];
const MARK: [u8; 3] = [55, 70, 90];
const QUALITY: u8 = 70;

fn put(img: &mut [u8], x: usize, y: usize, color: [u8; 3]) {
    if x < W && y < H {
        let at = (y * W + x) * 3;
        img[at..at + 3].copy_from_slice(&color);
    }
}

pub fn render() -> Vec<u8> {
    let mut img = BACK.repeat(W * H);
    for y in 0..H {
        for x in 0..W {
            if x % 48 == 0 || y % 48 == 0 {
                put(&mut img, x, y, GRID);
            }
        }
    }
    let (cx, cy) = (W as f64 / 2.0, H as f64 / 2.0);
    let steps = 2000;
    for i in 0..steps {
        let a = i as f64 / steps as f64 * std::f64::consts::TAU;
        put(&mut img, (cx + 90.0 * a.cos()).round() as usize, (cy + 90.0 * a.sin()).round() as usize, MARK);
    }
    let (cx, cy) = (W / 2, H / 2);
    for x in (cx - 130..=cx - 30).chain(cx + 30..=cx + 130) {
        put(&mut img, x, cy, MARK);
    }
    let mut out = Vec::new();
    let encoder = jpeg_encoder::Encoder::new(&mut out, QUALITY);
    encoder.encode(&img, W as u16, H as u16, jpeg_encoder::ColorType::Rgb).expect("待機画面の JPEG を作れません");
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn is_a_jpeg() {
        let jpeg = super::render();
        assert_eq!(&jpeg[..2], &[0xFF, 0xD8]);
        assert!(jpeg.len() > 1000);
    }
}
