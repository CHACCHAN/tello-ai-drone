//! 接近・追従（視覚サーボ）: 追尾の枠から、1 フレームごとに機体の rc を決め、止まる時を決める。
//!
//! 決まりは docs/behavior.md の「止まる条件と、接近・追従の制御則」（Python 版 `c9191e6:src/tello_llm/tracking.py`）。
//! ここは時刻と値だけで動き、映像・機体・推論にはつながない（つなぐのは、映像を受けて追尾を回す側）。
//! そのため、試験で時刻を進めながら、近づいて止まるまでを確かめられる。
//!
//! - `law`: 1 フレームの制御則（近さ・ずれ・rc）
//! - `depth`: 深度の読みを、始めとの倍率・到達率・画面の言葉にする
//! - `servo`: 接近・追従 1 回分の状態と、止まる条件

#![allow(dead_code, unused_imports, reason = "段 4b で映像・追尾・機体とつなぐまでは、試験だけが使う")]

pub mod depth;
pub mod law;
mod servo;

use serde::Serialize;
pub use servo::{FRAME_TIMEOUT, Flight, Level, SCORE_MIN, Servo, Step, Stop, StopKind, Telemetry, Tracked, too_small};

/// 接近（停止ラインの手前で止まる）か、追従（距離を保ってついていく。着いても止まらない）か。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Approach,
    Follow,
}

/// 画面の中の枠（画素。左上と幅・高さ）。
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// Tello の rc（左右・前後・上下・旋回。各 −100〜100）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rc {
    pub lr: i32,
    pub fb: i32,
    pub ud: i32,
    pub yaw: i32,
}

impl Rc {
    pub const ZERO: Self = Self { lr: 0, fb: 0, ud: 0, yaw: 0 };
    /// Tello の rc の範囲
    const LIMIT: f64 = 100.0;

    /// 各値を整数にして −100〜100 に収める。
    pub fn new(lr: f64, fb: f64, ud: f64, yaw: f64) -> Self {
        let v = |x: f64| x.round().clamp(-Self::LIMIT, Self::LIMIT) as i32;
        Self { lr: v(lr), fb: v(fb), ud: v(ud), yaw: v(yaw) }
    }

    /// Tello に送る並び（`rc a b c d` の a b c d）。
    pub fn as_array(self) -> [i32; 4] {
        [self.lr, self.fb, self.ud, self.yaw]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rc_is_rounded_and_clamped() {
        assert_eq!(Rc::new(0.4, 35.6, -250.0, 49.5).as_array(), [0, 36, -100, 50]);
    }
}
