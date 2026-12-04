//! 安全と接近の決まり（設定にはしない）。LLM がどんな値を返しても、この範囲に収める。
//!
//! 値は Python 版で実機に合わせて決めた物（出典と理由は docs/behavior.md）。段 2〜4（機体・LLM・追尾）で使い、
//! 画面の「表示と安全の決まり」にも出す。

use std::ops::RangeInclusive;

/// 1 回の移動（cm）。Tello SDK の移動は 20〜500 cm
pub const MOVE_CM: RangeInclusive<u32> = 20..=80;
/// 1 回の回転（度）。Tello SDK の回転は 1〜360°
pub const ROTATE_DEG: RangeInclusive<u32> = 15..=180;
/// 1 つの指示で動く数
pub const MAX_STEPS: u32 = 3;
/// 高さの上限（cm）
pub const MAX_HEIGHT_CM: u32 = 200;
/// 接近を止める幅（目標の枠の幅が、画面の幅のこの割合を超えたら）
pub const STOP_WIDTH_RATIO: f64 = 0.6;
/// 接近を止める面積（目標の枠の面積が、画面のこの割合を超えたら）
pub const STOP_AREA_RATIO: f64 = 0.35;
/// 接近を止める大きさ（目標の幅か高さが、始めのこの倍を超えたら。面積ではなく辺の比）
pub const STOP_GROWTH_RATIO: f64 = 5.0;
/// 接近を始められる電池の残り（%）。画面の「残り少ない」の境目も同じ
pub const MIN_BATTERY_APPROACH: u32 = 15;
/// 宙返りに要る電池の残り（%）。Tello が 50% 未満の flip を断る
pub const MIN_BATTERY_FLIP: u32 = 50;
/// 1 つの指示の長さ（字）
pub const INSTRUCTION_MAX_CHARS: usize = 300;
