//! Tello SDK の文字列（応答の見分け・状態パケット・rc・手動のコマンド）。通信をしない所なので、ここだけで試験できる。

use crate::limits;

/// 制御コマンドへの応答（`ok`・`error…` など）か。そうでなければ問い合わせの応答（`battery?` の `87` など）。
///
/// 合わない応答は捨てる（前の `battery?` の遅れた `87` を、`takeoff` の応答と取り違えない）。
pub fn is_control_reply(text: &str) -> bool {
    let t = text.trim().to_ascii_lowercase();
    // "error" の後ろは、語の切れ目（"error" だけ・"error Not joystick"・"error: …"）
    let error =
        t.strip_prefix("error").is_some_and(|rest| !rest.starts_with(|c: char| c.is_alphanumeric() || c == '_'));
    t == "ok"
        || error
        || t.starts_with("unknown command")
        || t.starts_with("out of range")
        || t.starts_with("forced stop")
}

/// 状態パケット（UDP 8890 の `pitch:0;roll:0;…;h:30;bat:87;…`）のうち、使う項目。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct State {
    /// 高さ（cm。離陸した所から）
    pub h: Option<i32>,
    /// 床までの距離（cm。ToF センサー）
    pub tof: Option<i32>,
    /// 電池（%）
    pub bat: Option<i32>,
    /// 温度の下限・上限（℃）
    pub templ: Option<i32>,
    pub temph: Option<i32>,
    /// 飛んでいる時間（秒）
    pub time: Option<i32>,
}

impl State {
    /// 温度（下限と上限の平均）。
    pub fn temperature(&self) -> Option<f64> {
        Some((f64::from(self.templ?) + f64::from(self.temph?)) / 2.0)
    }
}

/// 状態パケットを読む。`key:value` が 1 つも無ければ None（壊れたパケットは捨てる）。
/// 読めない値の項目だけを捨て、ほかの項目は使う（djitellopy と同じ）。
pub fn parse_state(text: &str) -> Option<State> {
    let mut state = State::default();
    let mut fields = 0;
    for part in text.trim().split(';') {
        let Some((key, value)) = part.split_once(':') else {
            continue;
        };
        fields += 1;
        let slot = match key.trim() {
            "h" => &mut state.h,
            "tof" => &mut state.tof,
            "bat" => &mut state.bat,
            "templ" => &mut state.templ,
            "temph" => &mut state.temph,
            "time" => &mut state.time,
            _ => continue,
        };
        *slot = parse_int(value);
    }
    (fields > 0).then_some(state)
}

/// 整数の値（`"87"`）。小数（`"87.0"`）は切り捨てる。
pub fn parse_int(value: &str) -> Option<i32> {
    let v = value.trim();
    v.parse::<i32>().ok().or_else(|| {
        v.parse::<f64>().ok().filter(|f| f.is_finite() && f.abs() < f64::from(i32::MAX)).map(|f| f.trunc() as i32)
    })
}

/// rc の 4 つの速さ（左右・前後・上下・旋回）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Rc {
    pub lr: i32,
    pub fb: i32,
    pub ud: i32,
    pub yaw: i32,
}

/// rc の値の範囲（SDK の決まり）。送る前に収める
const RC_LIMIT: i32 = 100;

impl Rc {
    pub const ZERO: Rc = Rc { lr: 0, fb: 0, ud: 0, yaw: 0 };

    /// 制御則の速さから作る（各値を整数にして −100〜100 に収める）。
    pub fn new(lr: f64, fb: f64, ud: f64, yaw: f64) -> Self {
        let v = |x: f64| x.round().clamp(-f64::from(RC_LIMIT), f64::from(RC_LIMIT)) as i32;
        Self { lr: v(lr), fb: v(fb), ud: v(ud), yaw: v(yaw) }
    }

    /// 送る並び（`rc a b c d` の a b c d。画面にも出す）。
    pub fn as_array(self) -> [i32; 4] {
        [self.lr, self.fb, self.ud, self.yaw]
    }

    /// 送る文字列（各値を −100〜100 に収める）。
    pub fn command(self) -> String {
        let c = |v: i32| v.clamp(-RC_LIMIT, RC_LIMIT);
        format!("rc {} {} {} {}", c(self.lr), c(self.fb), c(self.ud), c(self.yaw))
    }
}

/// 移動の向き（SDK の `up`・`forward` など）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Move {
    Up,
    Down,
    Left,
    Right,
    Forward,
    Back,
}

/// 回転の向き（`cw` は右回り）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Turn {
    Cw,
    Ccw,
}

/// 宙返りの向き（SDK の `flip l` など）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flip {
    Left,
    Right,
    Forward,
    Back,
}

impl Flip {
    /// 1 文字目（小文字）で決める（SDK の決まり。`"left"` → `l`）。
    pub fn from_letter(text: &str) -> Option<Self> {
        match text.trim().chars().next()?.to_ascii_lowercase() {
            'l' => Some(Self::Left),
            'r' => Some(Self::Right),
            'f' => Some(Self::Forward),
            'b' => Some(Self::Back),
            _ => None,
        }
    }

    fn letter(self) -> char {
        match self {
            Self::Left => 'l',
            Self::Right => 'r',
            Self::Forward => 'f',
            Self::Back => 'b',
        }
    }
}

/// 応答を待つ手動の操作（離着陸・移動・回転・宙返り）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Manual {
    Takeoff,
    Land,
    /// cm
    Move(Move, u32),
    /// 度
    Rotate(Turn, u32),
    Flip(Flip),
}

impl Manual {
    /// 量を安全の範囲（limits.rs）に収める。収めた時は (元, 後, 単位)。
    pub fn clamped(self) -> (Self, Option<(u32, u32, &'static str)>) {
        let (amount, range, unit) = match self {
            Self::Move(_, cm) => (cm, limits::MOVE_CM, "cm"),
            Self::Rotate(_, deg) => (deg, limits::ROTATE_DEG, "°"),
            _ => return (self, None),
        };
        let clamped = amount.clamp(*range.start(), *range.end());
        let step = match self {
            Self::Move(m, _) => Self::Move(m, clamped),
            Self::Rotate(t, _) => Self::Rotate(t, clamped),
            other => other,
        };
        (step, (clamped != amount).then_some((amount, clamped, unit)))
    }

    /// SDK のコマンド。
    pub fn sdk(self) -> String {
        match self {
            Self::Takeoff => "takeoff".into(),
            Self::Land => "land".into(),
            Self::Move(m, cm) => {
                let name = match m {
                    Move::Up => "up",
                    Move::Down => "down",
                    Move::Left => "left",
                    Move::Right => "right",
                    Move::Forward => "forward",
                    Move::Back => "back",
                };
                format!("{name} {cm}")
            }
            Self::Rotate(Turn::Cw, deg) => format!("cw {deg}"),
            Self::Rotate(Turn::Ccw, deg) => format!("ccw {deg}"),
            Self::Flip(f) => format!("flip {}", f.letter()),
        }
    }

    /// 画面と記録に出す名前（「前進 50cm」など）。
    pub fn label(self) -> String {
        match self {
            Self::Takeoff => "離陸".into(),
            Self::Land => "着陸".into(),
            Self::Move(m, cm) => {
                let name = match m {
                    Move::Up => "上昇",
                    Move::Down => "下降",
                    Move::Left => "左へ移動",
                    Move::Right => "右へ移動",
                    Move::Forward => "前進",
                    Move::Back => "後退",
                };
                format!("{name} {cm}cm")
            }
            Self::Rotate(Turn::Cw, deg) => format!("右回転 {deg}°"),
            Self::Rotate(Turn::Ccw, deg) => format!("左回転 {deg}°"),
            Self::Flip(f) => {
                let side = match f {
                    Flip::Left => "左",
                    Flip::Right => "右",
                    Flip::Forward => "前",
                    Flip::Back => "後ろ",
                };
                format!("宙返り（{side}）")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_control_replies_from_queries() {
        for reply in ["ok", "OK", " ok\r\n", "error", "error Not joystick", "Error: no", "unknown command: foo"] {
            assert!(is_control_reply(reply), "{reply:?}");
        }
        for reply in ["out of range", "forced stop", "FORCED STOP"] {
            assert!(is_control_reply(reply), "{reply:?}");
        }
        for reply in ["87", "100\r\n", "okay", "errors", "error_x", "", "10dm"] {
            assert!(!is_control_reply(reply), "{reply:?}");
        }
    }

    #[test]
    fn reads_the_state_packet() {
        let text = "pitch:0;roll:0;yaw:-12;vgx:0;vgy:0;vgz:0;templ:83;temph:85;tof:10;h:0;bat:87;baro:192.43;time:0;agx:-2.00;agy:-1.00;agz:-999.00;\r\n";
        let s = parse_state(text).unwrap();
        assert_eq!(
            s,
            State { h: Some(0), tof: Some(10), bat: Some(87), templ: Some(83), temph: Some(85), time: Some(0) }
        );
        assert_eq!(s.temperature(), Some(84.0));
    }

    #[test]
    fn keeps_the_readable_fields() {
        let s = parse_state("h:abc;bat:55.0;tof:;mpry:0,0,0;").unwrap();
        assert_eq!((s.h, s.bat, s.tof), (None, Some(55), None));
        assert_eq!(s.temperature(), None);
        assert_eq!(parse_state("ok"), None);
        assert_eq!(parse_state(""), None);
    }

    #[test]
    fn rc_is_clamped() {
        assert_eq!(Rc { lr: 0, fb: 150, ud: -300, yaw: 42 }.command(), "rc 0 100 -100 42");
        assert_eq!(Rc::ZERO.command(), "rc 0 0 0 0");
    }

    #[test]
    fn manual_commands() {
        assert_eq!(Manual::Move(Move::Forward, 50).sdk(), "forward 50");
        assert_eq!(Manual::Rotate(Turn::Ccw, 90).sdk(), "ccw 90");
        assert_eq!(Manual::Flip(Flip::Back).sdk(), "flip b");
        assert_eq!(Manual::Takeoff.sdk(), "takeoff");
        assert_eq!(Manual::Move(Move::Forward, 50).label(), "前進 50cm");
        assert_eq!(Manual::Rotate(Turn::Cw, 90).label(), "右回転 90°");
        assert_eq!(Manual::Flip(Flip::Left).label(), "宙返り（左）");
        assert_eq!(Flip::from_letter("left"), Some(Flip::Left));
        assert_eq!(Flip::from_letter(" Back"), Some(Flip::Back));
        assert_eq!(Flip::from_letter("x"), None);
    }

    #[test]
    fn amounts_are_clamped_to_the_limits() {
        assert_eq!(Manual::Move(Move::Up, 500).clamped(), (Manual::Move(Move::Up, 80), Some((500, 80, "cm"))));
        assert_eq!(Manual::Move(Move::Up, 10).clamped().0, Manual::Move(Move::Up, 20));
        assert_eq!(Manual::Move(Move::Up, 50).clamped(), (Manual::Move(Move::Up, 50), None));
        assert_eq!(Manual::Rotate(Turn::Cw, 720).clamped().0, Manual::Rotate(Turn::Cw, 180));
        assert_eq!(Manual::Rotate(Turn::Cw, 5).clamped().0, Manual::Rotate(Turn::Cw, 15));
        assert_eq!(Manual::Land.clamped(), (Manual::Land, None));
    }
}
