//! 1 フレーム分の制御則: 目標の枠から、近さ・ずれを測り、rc（左右・前後・上下・旋回）を決める。
//!
//! 前後は「距離」の作り（Python 版の `distance_command()`。docs/behavior.md の「前後」）。枠の大きさは距離に
//! ほぼ反比例するので、ln(近さ) から止まる所（追従は保つ所）までの残りの距離の比と、その変わる速さを毎フレーム測り、
//! 速さを残りの比に比例させ、「いまの近づき方だと TTC_S 秒より早く着く」ならその分だけ絞る。
//! Python 版の前の作り（`"progress"`。到達率で段階的に減速する）は持ってこない（実機で使っていなかった）。

use std::collections::VecDeque;
use std::time::Instant;

use super::{Mode, Rc, Rect};
use crate::limits::{MAX_HEIGHT_CM, STOP_AREA_RATIO, STOP_GROWTH_RATIO, STOP_WIDTH_RATIO};

/// 旋回: 横のずれ 1（画面の端）あたりの rc・上限・動かない幅
const YAW_GAIN: f64 = 60.0;
const YAW_MAX: f64 = 50.0;
const YAW_DEADZONE: f64 = 0.05;
/// 上下: 縦のずれ 1 あたりの rc・上限・動かない幅。前進中は機首が下がって目標が上へずれて見えるので、
/// 不感帯を狭めすぎない
const UD_GAIN: f64 = 30.0;
const UD_MAX: f64 = 20.0;
const UD_DEADZONE: f64 = 0.15;
/// 接近中、この高さ（cm）以下では下がらない（床に近づきすぎない）
const MIN_HEIGHT_CM: i32 = 20;
/// 接近中、高さの上限からこれ（cm）手前より上へは上がらない
const CEILING_MARGIN_CM: i32 = 10;
/// 接近の前の速さの上限・止まる手前の這う速さ。深度が遅く（CPU で 1 回 約 2.3 秒）、速いと近さに気づく前に進みすぎる。
/// 2026-12-04 のドアへの衝突の後、「おすすめ」の範囲に戻した値
const FB_MAX: f64 = 35.0;
const FB_MIN: f64 = 12.0;
/// 前の速さを上げる速さの上限（1 秒あたり）。0 から 35 まで約 0.9 秒。減速と停止はすぐ効かせる
const FB_ACCEL_PER_S: f64 = 40.0;
/// 横のずれがこれを超えたら前進を絞り始める・止める（横にずれたまま進まない）
const FB_ALIGN_START: f64 = 0.3;
const FB_ALIGN_STOP: f64 = 0.6;
/// 残りの距離の比の対数 1 あたりの rc。残りが停止ラインの距離の 2 倍で約 35、1.4 倍で約 17
const DISTANCE_GAIN: f64 = 50.0;
/// いまの近づき方で止まる所に着くまでが、これ（秒）より短くならないよう絞る（慣性で行き過ぎない）
const TTC_S: f64 = 1.5;
/// 追従で保つ近さ（停止ラインの距離の約 1.4 倍）と、その前後で動かない幅（残りの比の対数。約 ±10%）
pub const FOLLOW_HOLD: f64 = 0.7;
const FOLLOW_DEADBAND: f64 = 0.1;
/// 追従の前・後ろの速さの上限。前は歩く人に追いつくため速く、後ろは見えないので遅く
const FOLLOW_FB_MAX: f64 = 50.0;
const FOLLOW_BACK_MAX: f64 = 15.0;
/// 近づく速さを測るのに要る点の数と時間の幅（少ない・短いと、枠の揺れで傾きが跳ねる）
const RATE_MIN_POINTS: usize = 3;
const RATE_MIN_SPAN_S: f64 = 0.2;
/// 近さの下限（ln を取るので 0 にしない）
const NEAR_EPSILON: f64 = 1e-6;

/// 1 フレームの目標の位置と大きさ。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Measure {
    /// 横のずれ。−1（左端）〜 1（右端）
    pub ex: f64,
    /// 縦のずれ。−1（上端）〜 1（下端）
    pub ey: f64,
    /// 大きさの到達率（1 で停止ライン: 幅が画面の STOP_WIDTH_RATIO か、面積が STOP_AREA_RATIO）
    pub size: f64,
    /// 拡大率の到達率（始めの STOP_GROWTH_RATIO 倍で 1。始めの大きさが無ければ 0）
    pub growth: f64,
    /// 近さ ≒ 停止ラインの距離 ÷ いまの距離（1 で停止ライン。距離にほぼ反比例）
    pub near: f64,
}

/// 枠を測る。base は始めの枠の（幅, 高さ）（追従・決まる前は None）。
pub fn measure(rect: Rect, frame: (u32, u32), base: Option<(f64, f64)>) -> Measure {
    let (fw, fh) = (f64::from(frame.0), f64::from(frame.1));
    let [x, y, w, h] = [rect.x, rect.y, rect.w, rect.h].map(f64::from);
    let width = w / fw / STOP_WIDTH_RATIO;
    let area = w * h / (fw * fh) / STOP_AREA_RATIO;
    // 拡大率は、幅か高さの大きい方（片方が画面の端で切れても、もう片方で測れる）
    let grown = base.filter(|(bw, bh)| *bw > 0.0 && *bh > 0.0).map(|(bw, bh)| (w / bw).max(h / bh));
    // 近さは「長さ」の比にそろえる（面積は平方根）
    let mut near = width.max(area.sqrt());
    if let Some(g) = grown {
        near = near.max(g / STOP_GROWTH_RATIO);
    }
    Measure {
        ex: (x + w / 2.0 - fw / 2.0) / (fw / 2.0),
        ey: (y + h / 2.0 - fh / 2.0) / (fh / 2.0),
        size: width.max(area),
        growth: grown.map_or(0.0, |g| ((g - 1.0) / (STOP_GROWTH_RATIO - 1.0)).max(0.0)),
        near: near.max(NEAR_EPSILON),
    }
}

/// ln(近さ) の時間の傾き（1/秒。正 = 近づいている）。最小二乗で枠の揺れをならす。点が足りなければ None。
pub fn closing_rate(history: &VecDeque<(Instant, f64)>) -> Option<f64> {
    let (first, last) = (history.front()?, history.back()?);
    if history.len() < RATE_MIN_POINTS || last.0.duration_since(first.0).as_secs_f64() < RATE_MIN_SPAN_S {
        return None;
    }
    let n = history.len() as f64;
    let ts: Vec<f64> = history.iter().map(|(t, _)| t.duration_since(first.0).as_secs_f64()).collect();
    let mt = ts.iter().sum::<f64>() / n;
    let mv = history.iter().map(|(_, v)| v).sum::<f64>() / n;
    let den: f64 = ts.iter().map(|t| (t - mt).powi(2)).sum();
    let num: f64 = ts.iter().zip(history).map(|(t, (_, v))| (t - mt) * (v - mv)).sum();
    (den > 0.0).then(|| num / den)
}

/// 制御則に渡す、枠の外の様子。
#[derive(Debug, Clone, Copy, Default)]
pub struct Input {
    /// 深度から見た到達率（None = まだ無い・古い。その間は前進しない）
    pub depth: Option<f64>,
    /// 高さ（cm。分からない間は上下に動かない）
    pub height_cm: Option<i32>,
    /// 前のフレームで送った前後の速さ
    pub prev_fb: f64,
    /// 前のフレームからの秒数
    pub dt: f64,
    /// 近づく速さ（closing_rate）
    pub rate: Option<f64>,
    /// 接近: それまでに確かめた近さの最大（これより遠いと見なさない）。追従は 0
    pub floor_near: f64,
}

/// 1 フレーム分の指令と、画面・止まる判定に使う値。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Command {
    pub rc: Rc,
    /// 接近: 到達率（大きさ・拡大率・深度の大きい方。1 で止まる）。追従: 保つ近さに対する近さ
    pub progress: f64,
    pub measure: Measure,
    /// 速さを決めた近さ（接近は floor_near より下げない）
    pub near: f64,
    /// いまの近づき方のまま、停止ラインに着くまでの秒数（近づいていない時は None）
    pub ttc_s: Option<f64>,
}

/// 1 フレーム分の指令。左右はいつも 0（旋回で正対する）。
pub fn command(rect: Rect, frame: (u32, u32), mode: Mode, base: Option<(f64, f64)>, input: Input) -> Command {
    let follow = mode == Mode::Follow;
    // 追従では拡大率を使わない（目標が動くので、始めとの比に意味が無い）
    let m = measure(rect, frame, if follow { None } else { base });

    let yaw = if m.ex.abs() < YAW_DEADZONE { 0.0 } else { (YAW_GAIN * m.ex).clamp(-YAW_MAX, YAW_MAX) };
    let mut ud = match input.height_cm {
        Some(_) if m.ey.abs() >= UD_DEADZONE => (-UD_GAIN * m.ey).clamp(-UD_MAX, UD_MAX),
        _ => 0.0, // 高さが分からない間は、上限・下限を守れないので上下に動かない
    };
    if let Some(height) = input.height_cm
        && ((ud > 0.0 && height >= MAX_HEIGHT_CM as i32 - CEILING_MARGIN_CM) || (ud < 0.0 && height <= MIN_HEIGHT_CM))
    {
        ud = 0.0;
    }

    // 目標が画面の端からはみ出すと枠が小さく見え、遠いと見なして速くなるので、接近ではそれまでの最大より下げない
    // （2026-12-04、机の天板に近づく最後に 35 まで上がった）
    let near = if follow { m.near } else { m.near.max(input.floor_near) };
    let to_stop = -near.ln(); // 停止ラインまでの残り（ln。0 以下 = 停止ラインの内側）
    let target = if follow { FOLLOW_HOLD } else { 1.0 };
    let e = (target / near).ln(); // ≒ ln(いまの距離 / 目指す距離)
    let closing = input.rate.filter(|r| *r > 0.0);
    let ttc_s = closing.filter(|_| to_stop > 0.0).map(|r| to_stop / r);

    let fb_target = if follow && e.abs() < FOLLOW_DEADBAND {
        0.0
    } else if e > 0.0 {
        // 接近は止まる所まで這って進み切る（下限 FB_MIN）。追従は保つ所の前で緩める
        let floor = if follow { 0.0 } else { FB_MIN };
        let cap = if follow { FOLLOW_FB_MAX } else { FB_MAX };
        let mut fb = (DISTANCE_GAIN * e).clamp(floor, cap);
        // 深度が無い・古い間、前の物に近すぎる間（追従。接近はこの前に止まっている）、向きが合っていない間は進まない
        let off = m.ex.abs();
        if input.depth.is_none_or(|d| d >= 1.0) || off >= FB_ALIGN_STOP {
            fb = 0.0;
        } else if off > FB_ALIGN_START {
            fb *= (FB_ALIGN_STOP - off) / (FB_ALIGN_STOP - FB_ALIGN_START);
        }
        // 近づく速さの上限: 停止ラインに TTC_S 秒より早く着く近づき方なら、その比で絞る。接近は FB_MIN までしか
        // 絞らない（残りが 0 に近づくと許す近づき方も 0 に近づき、停止ラインの手前で進まなくなる）
        if let Some(rate) = closing
            && fb > 0.0
            && input.prev_fb > 0.0
        {
            let allowed = to_stop.max(0.0) / TTC_S;
            if rate > allowed {
                fb = fb.min(floor.max(input.prev_fb * allowed / rate));
            }
        }
        fb
    } else if follow {
        // 追従で近すぎる: 下がる（後ろは見えないので遅く）
        (DISTANCE_GAIN * e).max(-FOLLOW_BACK_MAX)
    } else {
        0.0 // 接近は下がらない（止まる所に着いた。止まる判定は確かめてから Servo が行う）
    };
    // 前への加速だけをなめらかにする（減速・停止・後退はすぐ効かせる）
    let fb = if fb_target > 0.0 {
        fb_target.min(input.prev_fb.max(0.0) + FB_ACCEL_PER_S * input.dt.max(0.0))
    } else {
        fb_target
    };

    let progress = if follow { near / target } else { m.size.max(m.growth).max(input.depth.unwrap_or(0.0)) };
    Command { rc: Rc::new(0.0, fb, ud, yaw), progress, measure: m, near, ttc_s }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    const FRAME: (u32, u32) = (960, 720);

    /// 画面の中央に置いた幅 w・高さ h の枠
    fn centered(w: f64, h: f64) -> Rect {
        Rect { x: (480.0 - w / 2.0) as f32, y: (360.0 - h / 2.0) as f32, w: w as f32, h: h as f32 }
    }

    fn input(depth: f64, prev_fb: f64) -> Input {
        Input { depth: Some(depth), height_cm: Some(100), prev_fb, dt: 1.0 / 30.0, rate: None, floor_near: 0.0 }
    }

    #[test]
    fn measures_offsets_and_closeness() {
        let m = measure(Rect { x: 720.0, y: 0.0, w: 240.0, h: 360.0 }, FRAME, None);
        assert!((m.ex - 0.75).abs() < 1e-9 && (m.ey + 0.5).abs() < 1e-9);
        // 幅 0.25 / 0.6 と、面積 0.125 / 0.35 の大きい方
        assert!((m.size - (0.25 / 0.6_f64).max(0.125 / 0.35)).abs() < 1e-9);
        assert!((m.near - (0.25 / 0.6_f64).max((0.125_f64 / 0.35).sqrt())).abs() < 1e-9);
        assert_eq!(m.growth, 0.0);
        // 停止ラインの幅ちょうど
        assert!((measure(centered(576.0, 100.0), FRAME, None).size - 1.0).abs() < 1e-9);
    }

    #[test]
    fn growth_uses_the_larger_side() {
        // 始めの 5 倍の高さ（幅は画面で切れて 2 倍にしか見えない）
        let m = measure(centered(100.0, 500.0), FRAME, Some((50.0, 100.0)));
        assert!((m.growth - 1.0).abs() < 1e-9);
        assert!(m.near >= 1.0);
    }

    #[test]
    fn closing_rate_needs_enough_points_and_time() {
        let t0 = Instant::now();
        let at = |s: f64| t0 + Duration::from_secs_f64(s);
        let mut h = VecDeque::from([(at(0.0), 0.0), (at(0.1), 0.1)]);
        assert_eq!(closing_rate(&h), None);
        h.push_back((at(0.15), 0.15));
        assert_eq!(closing_rate(&h), None, "幅が 0.2 秒に満たない");
        h.push_back((at(0.4), 0.4));
        assert!((closing_rate(&h).unwrap() - 1.0).abs() < 1e-9);
    }

    #[test]
    fn far_target_goes_forward_with_acceleration_limit() {
        let rect = centered(96.0, 72.0); // 遠い（近さ ≒ 0.17）
        let first = command(rect, FRAME, Mode::Approach, Some((96.0, 72.0)), input(0.0, 0.0));
        // 0 から 1 フレームで上げられるのは 40 / 30 ≒ 1.3
        assert_eq!(first.rc.fb, 1);
        let cruising = command(rect, FRAME, Mode::Approach, Some((96.0, 72.0)), input(0.0, 35.0));
        assert_eq!(cruising.rc.fb, FB_MAX as i32);
        assert_eq!((cruising.rc.lr, cruising.rc.ud, cruising.rc.yaw), (0, 0, 0));
    }

    #[test]
    fn no_forward_without_depth_or_when_off_center() {
        let rect = centered(96.0, 72.0);
        let mut no_depth = input(0.0, 35.0);
        no_depth.depth = None;
        assert_eq!(command(rect, FRAME, Mode::Approach, None, no_depth).rc.fb, 0);
        // 右端に寄った目標: 前進せず、右に回る
        let right = Rect { x: 860.0, y: 324.0, w: 96.0, h: 72.0 };
        let c = command(right, FRAME, Mode::Approach, None, input(0.0, 35.0));
        assert_eq!(c.rc.fb, 0);
        assert_eq!(c.rc.yaw, YAW_MAX as i32);
    }

    #[test]
    fn crawls_near_the_stop_line_and_never_backs_off_when_approaching() {
        // 停止ラインの少し手前（近さ 0.95）: 下限の 12 で這う
        let near = centered(0.95 * 0.6 * 960.0, 100.0);
        assert_eq!(command(near, FRAME, Mode::Approach, None, input(0.0, 12.0)).rc.fb, FB_MIN as i32);
        // 停止ラインの内側: 接近は下がらない
        let inside = centered(0.9 * 960.0, 600.0);
        assert_eq!(command(inside, FRAME, Mode::Approach, None, input(0.0, 12.0)).rc.fb, 0);
    }

    #[test]
    fn fast_closing_is_throttled_by_time_to_contact() {
        let rect = centered(0.5 * 0.6 * 960.0, 100.0); // 近さ 0.5: 残り ln 2 ≒ 0.69
        let mut fast = input(0.0, 35.0);
        fast.rate = Some(1.0); // 1 秒で ln 1 進む → 着くまで 0.69 秒 < 1.5 秒
        let c = command(rect, FRAME, Mode::Approach, None, fast);
        let allowed = 2.0_f64.ln() / TTC_S;
        assert_eq!(c.rc.fb, (35.0 * allowed).round() as i32);
        assert!((c.ttc_s.unwrap() - 2.0_f64.ln()).abs() < 1e-9);
    }

    #[test]
    fn floor_near_keeps_speed_down_when_target_leaves_the_frame() {
        let small = centered(96.0, 72.0);
        let mut i = input(0.0, 35.0);
        i.floor_near = 0.98;
        assert_eq!(command(small, FRAME, Mode::Approach, None, i).rc.fb, FB_MIN as i32);
    }

    #[test]
    fn follow_holds_distance_both_ways() {
        let hold = FOLLOW_HOLD * 0.6 * 960.0;
        // 保つ近さの中: 動かない
        assert_eq!(command(centered(hold, 300.0), FRAME, Mode::Follow, None, input(0.0, 0.0)).rc.fb, 0);
        // 近すぎる: 下がる（上限 15）
        assert_eq!(command(centered(0.95 * 960.0, 700.0), FRAME, Mode::Follow, None, input(0.0, 0.0)).rc.fb, -15);
        // 遠い: 50 まで速く（加速の上限の後）
        assert_eq!(command(centered(48.0, 50.0), FRAME, Mode::Follow, None, input(0.0, 50.0)).rc.fb, 50);
    }

    #[test]
    fn vertical_respects_height_limits() {
        let low = Rect { x: 432.0, y: 600.0, w: 96.0, h: 100.0 }; // 目標が下: 下がりたい
        let mut i = input(0.0, 0.0);
        i.height_cm = Some(MIN_HEIGHT_CM);
        assert_eq!(command(low, FRAME, Mode::Approach, None, i).rc.ud, 0);
        i.height_cm = Some(100);
        assert!(command(low, FRAME, Mode::Approach, None, i).rc.ud < 0);
        i.height_cm = None;
        assert_eq!(command(low, FRAME, Mode::Approach, None, i).rc.ud, 0);
        let high = Rect { x: 432.0, y: 0.0, w: 96.0, h: 100.0 };
        i.height_cm = Some(MAX_HEIGHT_CM as i32 - CEILING_MARGIN_CM);
        assert_eq!(command(high, FRAME, Mode::Approach, None, i).rc.ud, 0);
    }
}
