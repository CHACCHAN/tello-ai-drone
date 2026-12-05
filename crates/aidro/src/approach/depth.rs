//! 深度の読みを、接近の止まる判定と前進の可否に使える形にする（始めとの倍率・到達率・画面の言葉）。
//!
//! 読みは Depth Anything V2 の相対の逆深度（大きいほど近い。メートルではない）。決まりは docs/behavior.md の「深度」。

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::vision::Readings;

/// 逆深度が始めのこの倍（距離が始めの約 3 割）で止まる。シミュレーターで決めた値
pub const DANGER_RATIO: f64 = 3.0;
/// 最後の結果が届いてからこれを超えたら「無い」（前進しない）。CPU の深度 1 回 約 2.3 秒の 1.5 倍。GPU で測り直す
pub const STALE: Duration = Duration::from_millis(3500);
/// 画面に「前の物に近づいています」を出す境目（止まる判定には使わない）
const NEAR_PROGRESS: f64 = 0.6;
/// 下限 = 最初の深度マップの 99 パーセンタイルのこの割合。遠くの物の逆深度は 0 に近く、わずかな揺れで倍率が跳ねるため
const FLOOR_OF_NEAREST: f64 = 0.05;
/// 倍率は直近この回数の平均（止まる判定を遅らせないための、最小のならし）
const SMOOTHING: usize = 2;

/// どちらで決まったか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Which {
    Target,
    Center,
}

/// 画面に出す前の様子（app.js の WORDS.ahead）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Measuring,
    Stale,
    Clear,
    Near,
    Danger,
}

#[derive(Debug, Default)]
pub struct Gauge {
    floor: f64,
    base_target: f64,
    base_center: f64,
    target: VecDeque<f64>,
    center: VecDeque<f64>,
    /// 中央（前の障害物）・目標の値が最後に届いた時刻。前進してよいかは、撮った時刻ではなくこちらから測る
    /// （遅い PC では、届いた時にもう古い）。別々に持つ（目標の値が届き続けても、中央が欠けたら前進しない）
    center_at: Option<Instant>,
    target_at: Option<Instant>,
    took: Duration,
    count: u64,
}

impl Gauge {
    /// 結果を 1 つ受ける。最初の結果で基準を決める。
    ///
    /// 0 以下・NaN・無限の値（GPU の fp16 の桁あふれなど）は使わない。基準は、使える値が初めて来た時に決める
    /// （目標と中央は別々に）。使えない値では、その値の届いた時刻を進めない（古くなって前進しない）。
    pub fn update(&mut self, now: Instant, reading: Readings, took: Duration) {
        let usable = |v: Option<f32>| v.map(f64::from).filter(|v| v.is_finite() && *v > 0.0);
        if self.floor <= 0.0 {
            let Some(p99) = usable(Some(reading.p99)) else {
                tracing::debug!("深度: 使える値がありません（99 パーセンタイル {}）", reading.p99);
                return;
            };
            self.floor = FLOOR_OF_NEAREST * p99;
        }
        let target = usable(reading.target);
        let center = usable(reading.center);
        if let Some(t) = target {
            if self.base_target <= 0.0 {
                self.base_target = t.max(self.floor);
            }
            push(&mut self.target, t.max(self.floor) / self.base_target);
            self.target_at = Some(now);
        }
        if let Some(c) = center {
            if self.base_center <= 0.0 {
                // 始めに目標がまだ中央に無くても、後から中央に入っただけで「急に近づいた」としないよう、目標の値も含める
                self.base_center = c.max(target.unwrap_or(0.0)).max(self.floor);
            }
            push(&mut self.center, c.max(self.floor) / self.base_center);
            self.center_at = Some(now);
        }
        if target.is_none() && center.is_none() {
            return;
        }
        self.took = took;
        self.count += 1;
        if self.count == 1 || self.count.is_multiple_of(10) {
            let (t, c) = self.ratios();
            tracing::debug!(
                "深度 {} 回目: 目標 ×{:.2}・中央 ×{:.2}（{} ms）",
                self.count,
                t.unwrap_or(0.0),
                c.unwrap_or(0.0),
                took.as_millis()
            );
        }
    }

    /// 始めに対する（目標, 中央）の倍率（直近の平均）。
    pub fn ratios(&self) -> (Option<f64>, Option<f64>) {
        (mean(&self.target), mean(&self.center))
    }

    fn fresh(at: Option<Instant>, now: Instant) -> bool {
        at.is_some_and(|at| now.saturating_duration_since(at) <= STALE)
    }

    /// 新しい（目標, 中央）の倍率。古い方は None。
    fn fresh_ratios(&self, now: Instant) -> (Option<f64>, Option<f64>) {
        let (t, c) = self.ratios();
        (t.filter(|_| Self::fresh(self.target_at, now)), c.filter(|_| Self::fresh(self.center_at, now)))
    }

    /// 深度から見た到達率（1 で止まる）と、それを決めたのが目標か中央か。まだ無い・古い間は None（前進しない）。
    /// 中央（前の障害物）はいつも新しい事が要る。接近では、目標の値が一度でも届いたら、目標も新しい事が要る。
    /// 追従では目標が動くので、目標の始めとの比は使わない（前の物の近さだけを見る）。
    pub fn progress(&self, now: Instant, follow: bool) -> Option<(f64, Which)> {
        let (t, c) = self.fresh_ratios(now);
        c?;
        if !follow && self.base_target > 0.0 && t.is_none() {
            return None;
        }
        let span = DANGER_RATIO - 1.0;
        let cp = ((c.unwrap_or(1.0) - 1.0) / span).max(0.0);
        if follow {
            return Some((cp, Which::Center));
        }
        let tp = ((t.unwrap_or(1.0) - 1.0) / span).max(0.0);
        Some(if tp >= cp { (tp, Which::Target) } else { (cp, Which::Center) })
    }

    pub fn status(&self, now: Instant) -> Status {
        if self.count == 0 {
            return Status::Measuring;
        }
        let (t, c) = self.fresh_ratios(now);
        if c.is_none() {
            return Status::Stale;
        }
        let worst = t.unwrap_or(1.0).max(c.unwrap_or(1.0));
        match (worst - 1.0) / (DANGER_RATIO - 1.0) {
            p if p >= 1.0 => Status::Danger,
            p if p >= NEAR_PROGRESS => Status::Near,
            _ => Status::Clear,
        }
    }

    /// 画面に出す様子。
    pub fn telemetry(&self, now: Instant) -> Telemetry {
        let (t, c) = self.ratios();
        Telemetry {
            status: self.status(now),
            target_ratio: t.map(round2),
            center_ratio: c.map(round2),
            danger_ratio: DANGER_RATIO,
            age_s: self.center_at.map(|at| round2(now.saturating_duration_since(at).as_secs_f64())),
            infer_ms: self.took.as_millis() as u64,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Telemetry {
    pub status: Status,
    pub target_ratio: Option<f64>,
    pub center_ratio: Option<f64>,
    pub danger_ratio: f64,
    pub age_s: Option<f64>,
    pub infer_ms: u64,
}

fn push(values: &mut VecDeque<f64>, v: f64) {
    values.push_back(v);
    while values.len() > SMOOTHING {
        values.pop_front();
    }
}

fn mean(values: &VecDeque<f64>) -> Option<f64> {
    (!values.is_empty()).then(|| values.iter().sum::<f64>() / values.len() as f64)
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reading(target: f32, center: f32) -> Readings {
        Readings { target: Some(target), center: Some(center), p99: 10.0 }
    }

    #[test]
    fn baseline_and_ratios() {
        let t0 = Instant::now();
        let mut g = Gauge::default();
        assert_eq!(g.status(t0), Status::Measuring);
        assert_eq!(g.progress(t0, false), None);
        g.update(t0, reading(2.0, 1.0), Duration::from_millis(100));
        // 中央の基準は、目標の値も含める（2.0）
        assert_eq!(g.ratios(), (Some(1.0), Some(0.5)));
        assert_eq!(g.progress(t0, false), Some((0.0, Which::Target)));
        g.update(t0, reading(6.0, 1.0), Duration::from_millis(100));
        // 直近 2 回の平均: (1 + 3) / 2 = 2 → 到達率 0.5
        assert_eq!(g.progress(t0, false), Some((0.5, Which::Target)));
        assert_eq!(g.status(t0), Status::Clear);
        g.update(t0, reading(6.0, 1.0), Duration::from_millis(100));
        assert_eq!(g.progress(t0, false), Some((1.0, Which::Target)));
        assert_eq!(g.status(t0), Status::Danger);
        // 追従は目標を見ない
        assert_eq!(g.progress(t0, true), Some((0.0, Which::Center)));
    }

    #[test]
    fn unusable_values_do_not_set_the_baseline() {
        let t0 = Instant::now();
        let mut g = Gauge::default();
        // 99 パーセンタイルが NaN・0: 基準を決めず、届いた事にもしない（測り中のまま）
        g.update(t0, Readings { target: Some(1.0), center: Some(1.0), p99: f32::NAN }, Duration::ZERO);
        g.update(t0, Readings { target: Some(1.0), center: Some(1.0), p99: 0.0 }, Duration::ZERO);
        assert_eq!(g.status(t0), Status::Measuring);
        // 目標がまだ無い: 中央だけで始め、目標の基準は後で初めて来た時に決める（2 回目で急に近づいたとしない）
        g.update(t0, Readings { target: None, center: Some(1.0), p99: 10.0 }, Duration::ZERO);
        g.update(t0, Readings { target: Some(2.0), center: Some(1.0), p99: 10.0 }, Duration::ZERO);
        assert_eq!(g.ratios(), (Some(1.0), Some(1.0)));
        // NaN・無限の目標は使わない
        g.update(t0, Readings { target: Some(f32::NAN), center: Some(f32::INFINITY), p99: 10.0 }, Duration::ZERO);
        assert_eq!(g.ratios(), (Some(1.0), Some(1.0)));
        assert_eq!(g.status(t0), Status::Clear);
    }
    #[test]
    fn each_reading_must_be_fresh_on_its_own() {
        let t0 = Instant::now();
        let later = t0 + STALE + Duration::from_millis(1);
        // 中央が欠け続け、目標だけ届く: 前の障害物が見えないので前進しない（追従でも接近でも）
        let mut g = Gauge::default();
        g.update(t0, reading(2.0, 2.0), Duration::ZERO);
        g.update(later, Readings { target: Some(2.0), center: Some(f32::NAN), p99: 10.0 }, Duration::ZERO);
        assert_eq!(g.progress(later, true), None);
        assert_eq!(g.progress(later, false), None);
        assert_eq!(g.status(later), Status::Stale);
        // 接近で、届いていた目標が欠け続ける: 前進しない
        let mut g = Gauge::default();
        g.update(t0, reading(2.0, 2.0), Duration::ZERO);
        g.update(later, Readings { target: None, center: Some(2.0), p99: 10.0 }, Duration::ZERO);
        assert_eq!(g.progress(later, false), None);
        assert_eq!(g.progress(later, true), Some((0.0, Which::Center)), "追従は中央だけを見る");
    }

    #[test]
    fn far_values_use_the_floor() {
        let t0 = Instant::now();
        let mut g = Gauge::default();
        // 遠い目標（0.01）は下限（10 × 0.05 = 0.5）に上げる。0.02 になっても倍率は跳ねない
        g.update(t0, reading(0.01, 0.01), Duration::ZERO);
        g.update(t0, reading(0.02, 0.02), Duration::ZERO);
        assert_eq!(g.ratios(), (Some(1.0), Some(1.0)));
    }

    #[test]
    fn stale_after_a_while() {
        let t0 = Instant::now();
        let mut g = Gauge::default();
        g.update(t0, reading(2.0, 2.0), Duration::ZERO);
        let later = t0 + STALE + Duration::from_millis(1);
        assert_eq!(g.progress(later, false), None);
        assert_eq!(g.status(later), Status::Stale);
    }
}
