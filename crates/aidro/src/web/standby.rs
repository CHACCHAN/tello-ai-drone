//! 映像が無い時に流す待機画面（Tello の映像と同じ 960x720 の JPEG）。
//!
//! 形と色は Python 版の待機画面（升目・円・左右の線・英字の見出し）と同じ。字は 8×8 の点の字（font8x8）を大きくして描く
//! （日本語の字を描くには字の形のデータが要るので、Python 版と同じに英字だけ）。大きさ・色・品質は描画の中身なので、設定にはしない。

use crate::tello::Connection;

const W: usize = 960;
const H: usize = 720;
const BACK: [u8; 3] = [11, 15, 23];
const GRID: [u8; 3] = [24, 30, 40];
const MARK: [u8; 3] = [55, 70, 90];
const TITLE: [u8; 3] = [215, 225, 235];
const SUBTITLE: [u8; 3] = [135, 150, 170];
const FOOT: [u8; 3] = [100, 115, 130];
const QUALITY: u8 = 70;

/// 待機画面の種類（接続の様子と、映像が一度でも来たかで決める）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    Connecting,
    SignalLost,
    WaitingForVideo,
    Failed,
    NoSignal,
}

impl Screen {
    pub const ALL: [Screen; 5] =
        [Screen::Connecting, Screen::SignalLost, Screen::WaitingForVideo, Screen::Failed, Screen::NoSignal];

    pub fn pick(connection: Connection, had_video: bool) -> Self {
        match connection {
            Connection::Connecting => Self::Connecting,
            Connection::Connected if had_video => Self::SignalLost,
            Connection::Connected => Self::WaitingForVideo,
            Connection::Error => Self::Failed,
            Connection::Disconnected => Self::NoSignal,
        }
    }

    fn words(self) -> (&'static str, &'static str) {
        match self {
            Self::Connecting => ("CONNECTING...", "Linking with Tello over Wi-Fi"),
            Self::SignalLost => ("VIDEO SIGNAL LOST", "Waiting for the video stream to resume"),
            Self::WaitingForVideo => ("WAITING FOR VIDEO", "Video stream (UDP 11111) not received yet"),
            Self::Failed => ("CONNECTION FAILED", "Check the Tello Wi-Fi, then press CONNECT again"),
            Self::NoSignal => ("NO SIGNAL", "Press CONNECT to link with Tello"),
        }
    }
}

fn put(img: &mut [u8], x: usize, y: usize, color: [u8; 3]) {
    if x < W && y < H {
        let at = (y * W + x) * 3;
        img[at..at + 3].copy_from_slice(&color);
    }
}

/// 字を scale 倍の点で描く（左上が x, y）。
fn text(img: &mut [u8], s: &str, x: usize, y: usize, scale: usize, color: [u8; 3]) {
    for (i, ch) in s.chars().enumerate() {
        let glyph = font8x8::legacy::BASIC_LEGACY.get(ch as usize).copied().unwrap_or([0; 8]);
        for (row, bits) in glyph.iter().enumerate() {
            for col in 0..8 {
                // 下の位のビットが左の点
                if (bits >> col) & 1 == 1 {
                    for dy in 0..scale {
                        for dx in 0..scale {
                            put(img, x + (i * 8 + col) * scale + dx, y + row * scale + dy, color);
                        }
                    }
                }
            }
        }
    }
}

/// 字を横の真ん中に描く。
fn centered(img: &mut [u8], s: &str, y: usize, scale: usize, color: [u8; 3]) {
    let width = s.chars().count() * 8 * scale;
    text(img, s, W.saturating_sub(width) / 2, y, scale, color);
}

pub fn render(screen: Screen) -> Vec<u8> {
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
    let (title, subtitle) = screen.words();
    centered(&mut img, title, cy - 182, 4, TITLE);
    centered(&mut img, subtitle, cy + 144, 2, SUBTITLE);
    text(&mut img, "AI.dro", 24, H - 40, 2, FOOT);
    let mut out = Vec::new();
    let encoder = jpeg_encoder::Encoder::new(&mut out, QUALITY);
    encoder.encode(&img, W as u16, H as u16, jpeg_encoder::ColorType::Rgb).expect("待機画面の JPEG を作れません");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_a_jpeg() {
        let jpeg = render(Screen::NoSignal);
        assert_eq!(&jpeg[..2], &[0xFF, 0xD8]);
        assert!(jpeg.len() > 1000);
    }

    #[test]
    fn picks_the_words_by_the_connection() {
        assert_eq!(Screen::pick(Connection::Connected, true), Screen::SignalLost);
        assert_eq!(Screen::pick(Connection::Connected, false), Screen::WaitingForVideo);
        assert_eq!(Screen::pick(Connection::Disconnected, true), Screen::NoSignal);
        // 見出しは 4 倍で画面に収まる
        for s in Screen::ALL {
            assert!(s.words().0.len() * 8 * 4 < W && s.words().1.len() * 8 * 2 < W);
        }
    }

    #[test]
    fn draws_the_title() {
        let mut img = BACK.repeat(W * H);
        text(&mut img, "A", 0, 0, 1, TITLE);
        // 'A' の 1 行目は 0x0C（左から 3・4 番目の点）
        let row: Vec<bool> = (0..8).map(|x| img[x * 3..x * 3 + 3] == TITLE).collect();
        assert_eq!(row, [false, false, true, true, false, false, false, false]);
    }
}
