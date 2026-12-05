//! 接近・追従（視覚サーボ）: 追尾の枠から、1 フレームごとに機体の rc を決め、止まる時を決める。
//!
//! 決まりは docs/behavior.md の「止まる条件と、接近・追従の制御則」（Python 版 `c9191e6:src/tello_llm/tracking.py`）。
//! ここは時刻と値だけで動き、映像・機体・推論にはつながない（つなぐのは、映像を受けて追尾を回す側）。
//! そのため、試験で時刻を進めながら、近づいて止まるまでを確かめられる。
//!
//! - `law`: 1 フレームの制御則（近さ・ずれ・rc）
//! - `depth`: 深度の読みを、始めとの倍率・到達率・画面の言葉にする
//! - `servo`: 接近・追従 1 回分の状態と、止まる条件

pub mod depth;
pub mod law;
mod servo;

use serde::Serialize;

/// Tello の rc（左右・前後・上下・旋回。各 −100〜100）。機体の側と同じ型
pub use crate::tello::Rc;
/// 画面の中の枠（画素。左上と幅・高さ）。見る部品と同じ型
pub use crate::vision::Rect;
pub use servo::{
    APPROACH_MAX, FOLLOW_MAX, FRAME_TIMEOUT, Flight, Level, Servo, Step, Stop, StopKind, Telemetry, Tracked, too_small,
};

/// 接近（停止ラインの手前で止まる）か、追従（距離を保ってついていく。着いても止まらない）か。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Approach,
    Follow,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rc_is_rounded_and_clamped() {
        assert_eq!(Rc::new(0.4, 35.6, -250.0, 49.5).as_array(), [0, 36, -100, 50]);
        assert_eq!(
            Rc::new(f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 20.0).as_array(),
            [0, 0, 0, 20],
            "NaN・無限は 0"
        );
    }
}
