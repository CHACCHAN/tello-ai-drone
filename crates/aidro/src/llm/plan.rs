//! LLM の返事（JSON）を読み、操作を確かめて安全な範囲に収める。
//!
//! 決まりは docs/behavior.md の「LLM の出力を確かめる」と「返事の形とツール」（Python 版の
//! `c9191e6:src/tello_llm/llm_agent.py` の `parse_plan()` と `drone.py` の `sanitize_command()`）。
//! LLM の出力は信用しない。読み方はゆるく（囲み・前後の文・null・古い形）、値はきびしく（範囲・形）見る。

use serde::Serialize;
use serde_json::{Map, Value, json};

use super::Error;
use crate::approach::Mode;
use crate::limits;

/// 「少し」など量が無い時の移動（cm）。Python 版の MANUAL_DEFAULT_CM
pub const DEFAULT_MOVE_CM: u32 = 30;
/// 「少し」など量が無い時の回転（度）。Python 版の MANUAL_DEFAULT_DEG
pub const DEFAULT_ROTATE_DEG: u32 = 20;
/// 目標の名前（画面に出す日本語）の長さの上限（字）。表示の欄に収めるため
const LABEL_MAX_CHARS: usize = 40;
/// 目標の英語の名前（物体検出に渡す）の長さの上限（字）。CLIP の文の側は 77 トークンまでで、短い名詞句で足りる
pub const QUERY_MAX_CHARS: usize = 60;
/// 0〜1000 の枠で、幅か高さがこれ未満なら壊れた枠（追えるかの大きさは追尾の側が画素で見る）
const BOX_MIN_SIZE: u16 = 5;

/// LLM のツール（新しい形）。スキーマの action の一覧もここから作る
pub const ACTIONS: [&str; 8] =
    ["takeoff", "land", "manual_move", "approach_target", "follow_target", "stop_action", "flip", "none"];
/// 古い形の action（量は value）。LLM が古い書き方をしても捨てず、manual_move と同じに扱う
const LEGACY_MOVES: [&str; 8] = ["up", "down", "left", "right", "forward", "back", "cw", "ccw"];
/// manual_move の direction と、SDK の名前
pub const DIRECTIONS: [(&str, &str); 8] = [
    ("rotate_cw", "cw"),
    ("rotate_ccw", "ccw"),
    ("forward", "forward"),
    ("back", "back"),
    ("left", "left"),
    ("right", "right"),
    ("up", "up"),
    ("down", "down"),
];
/// Tello SDK の flip の向き（SDK の決まり）
pub const FLIP_VALUES: [&str; 4] = ["l", "r", "f", "b"];

/// 確かめて収めた計画。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Plan {
    /// 映像を見てから決めたい（呼ぶ側が、いちばん新しい映像を付けて同じ指示で聞き直す）。この時 commands と rejected は空
    pub look: bool,
    /// 判断の理由（2〜4 文）
    pub thought: String,
    /// 使う人への返事（1〜2 文。読み上げる）
    pub reply: String,
    /// 実行してよい操作（先頭から順に、最大 limits::MAX_STEPS 個）
    pub commands: Vec<Step>,
    /// 断った物（不正な件と、その後ろ全部と、数の上限を超えた件）
    pub rejected: Vec<Rejected>,
}

/// 確かめて収めた操作 1 つ。
#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    pub command: Command,
    /// LLM が返した量・値（画面の requested。接近・追従は [ymin, xmin, ymax, xmax] か null）
    pub requested: Value,
    /// 収めた時の注記（「安全制限: 500cm → 80cm」など。無ければ空）
    pub note: String,
}

/// 機体の操作。値はもう安全な範囲に収めてある。
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    Takeoff,
    Land,
    /// 接近・追従・移動を止めてホバリング（stop_action）
    Stop,
    /// 動かない（none。観察・会話だけ。接近・追従は続く）
    Stay,
    Move {
        dir: Move,
        cm: u32,
    },
    Rotate {
        dir: Rotate,
        deg: u32,
    },
    Flip(Flip),
    /// approach_target・follow_target
    Target(Target),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Move {
    Up,
    Down,
    Left,
    Right,
    Forward,
    Back,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rotate {
    Cw,
    Ccw,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flip {
    Left,
    Right,
    Forward,
    Back,
}

/// 近づく・ついていく目標。
#[derive(Debug, Clone, PartialEq)]
pub struct Target {
    pub mode: Mode,
    /// 画面に出す日本語の名前（40 字まで。無ければ「目標」）
    pub label: String,
    /// 物体検出（YOLO-World + CLIP）に渡す英語の短い名詞句（ASCII・60 字まで）
    pub query: String,
    /// LLM が映像を見て付けた、だいたいの枠。検出がいくつもある時は、これに一番重なる物を選ぶ
    pub bbox: Option<Box1000>,
}

/// 0〜1000 の正規化座標の枠（画像の左上が 0, 0）。縦横比に関係しないので、縮めた画像の枠を元のフレームに当てられる。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Box1000 {
    pub ymin: u16,
    pub xmin: u16,
    pub ymax: u16,
    pub xmax: u16,
}

impl Box1000 {
    /// 左上・幅・高さ（0〜1）。追尾の枠と重なりを比べる時に使う。
    pub fn to_unit_rect(self) -> [f64; 4] {
        let f = |v: u16| f64::from(v) / 1000.0;
        [f(self.xmin), f(self.ymin), f(self.xmax - self.xmin), f(self.ymax - self.ymin)]
    }

    fn as_array(self) -> [u16; 4] {
        [self.ymin, self.xmin, self.ymax, self.xmax]
    }
}

/// 断った 1 件。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Rejected {
    /// LLM が返したままの 1 件
    pub command: Value,
    /// 断った訳（画面と記録に出す）
    pub reason: String,
    pub kind: RejectKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RejectKind {
    /// この件の形・値が不正
    Invalid,
    /// 前の件が不正だった（途中を抜かして実行すると、意図と違う動きになる）
    AfterInvalid,
    /// 1 つの指示で実行する数の上限を超えた（結果は skipped）
    TooMany,
}

impl Command {
    /// 結果の action（SDK の名前。Python 版と同じ）。
    pub fn action(&self) -> &'static str {
        match self {
            Self::Takeoff => "takeoff",
            Self::Land => "land",
            Self::Stop => "stop_action",
            Self::Stay => "none",
            Self::Move { dir, .. } => dir.sdk(),
            Self::Rotate { dir: Rotate::Cw, .. } => "cw",
            Self::Rotate { dir: Rotate::Ccw, .. } => "ccw",
            Self::Flip(_) => "flip",
            Self::Target(t) => match t.mode {
                Mode::Approach => "approach_target",
                Mode::Follow => "follow_target",
            },
        }
    }

    /// 結果の value（収めた後の量・宙返りの向き・目標の名前）。
    pub fn value(&self) -> Value {
        match self {
            Self::Move { cm, .. } => json!(cm),
            Self::Rotate { deg, .. } => json!(deg),
            Self::Flip(f) => json!(f.sdk()),
            Self::Target(t) => json!(t.label),
            Self::Takeoff | Self::Land | Self::Stop | Self::Stay => Value::Null,
        }
    }

    /// 画面に出す名前（「前進 50cm」など）。
    pub fn label(&self) -> String {
        match self {
            Self::Takeoff => "離陸".into(),
            Self::Land => "着陸".into(),
            Self::Stop => "停止".into(),
            Self::Stay => "観察のみ".into(),
            Self::Move { dir, cm } => format!("{} {cm}cm", dir.label()),
            Self::Rotate { dir: Rotate::Cw, deg } => format!("右回転 {deg}°"),
            Self::Rotate { dir: Rotate::Ccw, deg } => format!("左回転 {deg}°"),
            Self::Flip(f) => format!("宙返り（{}）", f.label()),
            Self::Target(t) => match t.mode {
                Mode::Approach => format!("目標へ接近（{}）", t.label),
                Mode::Follow => format!("目標についていく（{}）", t.label),
            },
        }
    }

    /// 映像を見ずに出させない操作か。目標の枠と、宙返りの周りの空間は、映像を見ないと決められない。
    pub fn needs_image(&self) -> bool {
        matches!(self, Self::Target(_) | Self::Flip(_))
    }

    /// 新しい形の JSON（会話の記憶に入れる、確かめた後の 1 件）。
    pub fn to_wire(&self) -> Value {
        match self {
            Self::Move { dir, cm } => {
                json!({"action": "manual_move", "direction": dir.sdk(), "amount": cm})
            }
            Self::Rotate { dir, deg } => {
                let direction = if *dir == Rotate::Cw { "rotate_cw" } else { "rotate_ccw" };
                json!({"action": "manual_move", "direction": direction, "amount": deg})
            }
            Self::Flip(f) => json!({"action": "flip", "value": f.sdk()}),
            Self::Target(t) => {
                let mut v = json!({"action": self.action(), "label": t.label, "query": t.query});
                if let (Some(b), Some(map)) = (t.bbox, v.as_object_mut()) {
                    for (k, n) in [("ymin", b.ymin), ("xmin", b.xmin), ("ymax", b.ymax), ("xmax", b.xmax)] {
                        map.insert(k.into(), json!(n));
                    }
                }
                v
            }
            Self::Takeoff | Self::Land | Self::Stop | Self::Stay => json!({"action": self.action()}),
        }
    }
}

impl Move {
    pub fn sdk(self) -> &'static str {
        match self {
            Self::Up => "up",
            Self::Down => "down",
            Self::Left => "left",
            Self::Right => "right",
            Self::Forward => "forward",
            Self::Back => "back",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Up => "上昇",
            Self::Down => "下降",
            Self::Left => "左へ移動",
            Self::Right => "右へ移動",
            Self::Forward => "前進",
            Self::Back => "後退",
        }
    }
}

impl Flip {
    pub fn sdk(self) -> &'static str {
        match self {
            Self::Left => "l",
            Self::Right => "r",
            Self::Forward => "f",
            Self::Back => "b",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Left => "左",
            Self::Right => "右",
            Self::Forward => "前",
            Self::Back => "後ろ",
        }
    }
}

impl Plan {
    /// 会話の記憶に入れる、確かめた後の {"thought", "reply", "commands"}。
    pub fn to_memory(&self) -> String {
        let commands: Vec<Value> = self.commands.iter().map(|s| s.command.to_wire()).collect();
        json!({"thought": self.thought, "reply": self.reply, "commands": commands}).to_string()
    }
}

/// 読んだ返事と、映像の要る操作を返したか（不正で断った件も数える。見てから聞き直せば、正しく返すかもしれない）。
pub(super) struct Parsed {
    pub plan: Plan,
    pub wants_image: bool,
}

/// LLM の返事の文から JSON を取り出す。前後の空白を除き、```json の囲みがあれば中を使い、
/// 読めなければ最初の { から最後の } までを試す。
pub fn extract_json(text: &str) -> Result<Value, Error> {
    let mut text = text.trim();
    if let Some(start) = text.find("```") {
        let rest = &text[start + 3..];
        let rest = rest.strip_prefix("json").unwrap_or(rest);
        if let Some(end) = rest.find("```") {
            text = rest[..end].trim();
        }
    }
    if let Ok(v) = serde_json::from_str(text) {
        return Ok(v);
    }
    if let (Some(start), Some(end)) = (text.find('{'), text.rfind('}'))
        && start < end
        && let Ok(v) = serde_json::from_str(&text[start..=end])
    {
        return Ok(v);
    }
    Err(Error::reply("LLM の応答を JSON として解釈できませんでした"))
}

/// 返事（JSON）を計画にする。外側の形が合わなければ Err。操作は 1 件ずつ確かめ、不正な件から後ろは断る。
pub(super) fn parse(value: &Value) -> Result<Parsed, Error> {
    let Some(obj) = value.as_object() else {
        return Err(Error::reply("LLM の応答形式が不正です: オブジェクトではありません"));
    };
    let items = match obj.get("commands") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => items.clone(),
        Some(item @ Value::Object(_)) => vec![item.clone()],
        Some(_) => return Err(Error::reply("LLM の応答形式が不正です: commands が配列ではありません")),
    };
    let mut plan = Plan {
        look: obj.get("look").is_some_and(truthy),
        thought: text_of(obj.get("thought")),
        reply: text_of(obj.get("reply")),
        ..Plan::default()
    };
    let mut wants_image = false;
    let mut invalid = false;
    for (index, item) in items.into_iter().enumerate() {
        let action = item.get("action").and_then(Value::as_str).map(|a| a.trim().to_lowercase()).unwrap_or_default();
        wants_image |= matches!(action.as_str(), "approach_target" | "follow_target" | "flip");
        let reject = |reason: String, kind| Rejected { command: item.clone(), reason, kind };
        if invalid {
            plan.rejected.push(reject("前のコマンドが不正だったため破棄".into(), RejectKind::AfterInvalid));
        } else if index >= limits::MAX_STEPS as usize {
            let reason = format!("1 回の指示で実行できるのは {} ステップまでです", limits::MAX_STEPS);
            plan.rejected.push(reject(reason, RejectKind::TooMany));
        } else {
            match sanitize(&action, &item) {
                Ok(step) => plan.commands.push(step),
                Err(reason) => {
                    invalid = true;
                    plan.rejected.push(reject(reason, RejectKind::Invalid));
                }
            }
        }
    }
    Ok(Parsed { plan, wants_image })
}

/// 1 件を確かめ、安全な範囲に収める。だめなら断る訳。
fn sanitize(action: &str, raw: &Value) -> Result<Step, String> {
    let Some(raw) = raw.as_object() else {
        return Err("形式が不正です（オブジェクトではありません）".into());
    };
    let value = present(raw, "value");
    let simple = |command| Ok(Step { command, requested: value.cloned().unwrap_or(Value::Null), note: String::new() });
    match action {
        "takeoff" => simple(Command::Takeoff),
        "land" => simple(Command::Land),
        "stop_action" => simple(Command::Stop),
        "none" => simple(Command::Stay),
        "approach_target" => target(Mode::Approach, action, raw),
        "follow_target" => target(Mode::Follow, action, raw),
        "flip" => {
            let text = value.map(text_value).unwrap_or_default();
            let first = text.trim().to_lowercase().chars().next().map(String::from).unwrap_or_default();
            let flip = match first.as_str() {
                "l" => Flip::Left,
                "r" => Flip::Right,
                "f" => Flip::Forward,
                "b" => Flip::Back,
                _ => return Err(format!("flip の方向が不正です: {}", repr(value))),
            };
            simple(Command::Flip(flip))
        }
        "manual_move" => {
            let direction = present(raw, "direction").map(text_value).unwrap_or_default().trim().to_lowercase();
            let Some((_, sdk)) = DIRECTIONS.iter().find(|(name, _)| *name == direction) else {
                let shown = if direction.is_empty() { "(空)" } else { &direction };
                return Err(format!("manual_move の方向が不正です: {shown}"));
            };
            amount(sdk, present(raw, "amount").or(value))
        }
        legacy if LEGACY_MOVES.contains(&legacy) => amount(legacy, value),
        "" => Err("許可されていないアクションです: (空)".into()),
        other => Err(format!("許可されていないアクションです: {other}")),
    }
}

/// 移動・回転の量を読み、収める。sdk は up・cw などの名前。
fn amount(sdk: &str, requested: Option<&Value>) -> Result<Step, String> {
    let rotate = matches!(sdk, "cw" | "ccw");
    let (range, unit) = if rotate { (limits::ROTATE_DEG, "°") } else { (limits::MOVE_CM, "cm") };
    let blank = requested.is_none_or(|v| v.as_str().is_some_and(|s| s.trim().is_empty()));
    let (requested, mut note) = if blank {
        let default = if rotate { DEFAULT_ROTATE_DEG } else { DEFAULT_MOVE_CM };
        (json!(default), "量の指定が無いため既定値".to_owned())
    } else {
        (requested.cloned().unwrap_or(Value::Null), String::new())
    };
    let n = number(&requested)?;
    if n <= 0.0 {
        // 絶対値にすると、頼まれたのと同じ向きに動いてしまう（向きは direction で決める）
        return Err(format!("量は正の数で指定してください（向きは direction で指定）: {}", repr(Some(&requested))));
    }
    let clamped = n.round_ties_even().clamp(f64::from(*range.start()), f64::from(*range.end())) as u32;
    if f64::from(clamped) != n {
        // 頼まれた字（"10cm" など）ではなく数で書く
        note = format!("安全制限: {}{unit} → {clamped}{unit}", show_number(n));
    }
    let command = match sdk {
        "cw" => Command::Rotate { dir: Rotate::Cw, deg: clamped },
        "ccw" => Command::Rotate { dir: Rotate::Ccw, deg: clamped },
        _ => Command::Move { dir: move_of(sdk), cm: clamped },
    };
    Ok(Step { command, requested, note })
}

fn move_of(sdk: &str) -> Move {
    match sdk {
        "up" => Move::Up,
        "down" => Move::Down,
        "left" => Move::Left,
        "right" => Move::Right,
        "forward" => Move::Forward,
        _ => Move::Back,
    }
}

fn target(mode: Mode, action: &str, raw: &Map<String, Value>) -> Result<Step, String> {
    let bbox = box_1000(raw, action)?;
    let query = query(raw, action)?;
    let label = ["label", "value"]
        .iter()
        .filter_map(|k| present(raw, k))
        .map(text_value)
        .map(|s| s.trim().chars().take(LABEL_MAX_CHARS).collect::<String>().trim().to_owned())
        .find(|s| !s.is_empty())
        .unwrap_or_else(|| "目標".to_owned());
    let requested = bbox.map_or(Value::Null, |b| json!(b.as_array()));
    Ok(Step { command: Command::Target(Target { mode, label, query, bbox }), requested, note: String::new() })
}

/// 目標の英語の名前。要る。ASCII の字だけ・前後の空白を除き・空白を 1 つにまとめ・60 字まで（語の切れ目で切る）。
fn query(raw: &Map<String, Value>, action: &str) -> Result<String, String> {
    let text = present(raw, "query").map(text_value).unwrap_or_default();
    let words: Vec<&str> = text.split_whitespace().collect();
    let joined = words.join(" ");
    if joined.is_empty() {
        return Err(format!("{action} の query（目標を見つける英語の名前）がありません"));
    }
    if !joined.chars().all(|c| c.is_ascii() && !c.is_ascii_control()) {
        return Err(format!("{action} の query は英語（ASCII の字）で書いてください: {joined}"));
    }
    if joined.len() <= QUERY_MAX_CHARS {
        return Ok(joined);
    }
    let cut = &joined[..QUERY_MAX_CHARS];
    let cut = match cut.rfind(' ') {
        Some(space) if joined.as_bytes()[QUERY_MAX_CHARS] != b' ' => &cut[..space],
        _ => cut,
    };
    Ok(cut.trim().to_owned())
}

/// 目標の枠（0〜1000）。4 つとも無い（null）なら無し。あれば整数に丸めて 0〜1000 に収め、幅と高さが 5 以上。
fn box_1000(raw: &Map<String, Value>, action: &str) -> Result<Option<Box1000>, String> {
    const KEYS: [&str; 4] = ["ymin", "xmin", "ymax", "xmax"];
    if KEYS.iter().all(|k| present(raw, k).is_none()) {
        return Ok(None);
    }
    let mut v = [0u16; 4];
    for (slot, key) in v.iter_mut().zip(KEYS) {
        let n = present(raw, key)
            .ok_or_else(|| "数値の指定がありません".to_owned())
            .and_then(number)
            .map_err(|e| format!("{action} の座標が不正です（ymin, xmin, ymax, xmax が必要）: {e}"))?;
        *slot = n.round_ties_even().clamp(0.0, 1000.0) as u16;
    }
    let [ymin, xmin, ymax, xmax] = v;
    if xmax < xmin + BOX_MIN_SIZE || ymax < ymin + BOX_MIN_SIZE {
        return Err(format!("{action} の枠が不正です: ({ymin}, {xmin}, {ymax}, {xmax})"));
    }
    Ok(Some(Box1000 { ymin, xmin, ymax, xmax }))
}

/// 目標の探し直し（locate）の返事から枠を読む。見つからない・壊れた枠は None。
pub(super) fn located(value: &Value) -> Option<Box1000> {
    let obj = value.as_object()?;
    if !obj.get("found").is_some_and(truthy) {
        return None;
    }
    box_1000(obj, "locate").ok().flatten()
}

/// 止めてほしい発話かの返事（stop・reply）を読む。
pub(super) fn stop_judgement(value: &Value) -> Result<(bool, String), Error> {
    let Some(obj) = value.as_object() else {
        return Err(Error::reply("LLM の応答形式が不正です: オブジェクトではありません"));
    };
    Ok((obj.get("stop").is_some_and(truthy), text_of(obj.get("reply"))))
}

/// null でない値。
fn present<'a>(raw: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    raw.get(key).filter(|v| !v.is_null())
}

/// 真偽。文字列の "true"・"yes"・"1" も true（Python の bool() と同じく、0 でない数・空でない配列も true）。
fn truthy(v: &Value) -> bool {
    match v {
        Value::Bool(b) => *b,
        Value::String(s) => matches!(s.trim().to_lowercase().as_str(), "true" | "yes" | "1"),
        Value::Number(n) => n.as_f64().is_some_and(|n| n != 0.0),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
        Value::Null => false,
    }
}

/// 文（thought・reply）。null は空、文字列は前後の空白を除く、ほかは JSON の字。
fn text_of(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(v) => text_value(v).trim().to_owned(),
    }
}

fn text_value(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// 量を数として読む。数か、文字列の最初の数（"30cm" → 30）。真偽値と null は読まない。
fn number(v: &Value) -> Result<f64, String> {
    match v {
        Value::Number(n) => n.as_f64().ok_or_else(|| format!("数値として解釈できません: {n}")),
        Value::String(s) => first_number(s).ok_or_else(|| format!("数値として解釈できません: {}", repr(Some(v)))),
        Value::Bool(_) | Value::Null => Err("数値の指定がありません".into()),
        other => Err(format!("数値として解釈できません: {other}")),
    }
}

/// 文字列の中の最初の数（-?\d+(\.\d+)?）。
fn first_number(s: &str) -> Option<f64> {
    let bytes = s.as_bytes();
    let start = bytes.iter().position(u8::is_ascii_digit)?;
    let negative = start > 0 && bytes[start - 1] == b'-';
    let mut end = start;
    while end < bytes.len() && bytes[end].is_ascii_digit() {
        end += 1;
    }
    if end + 1 < bytes.len() && bytes[end] == b'.' && bytes[end + 1].is_ascii_digit() {
        end += 1;
        while end < bytes.len() && bytes[end].is_ascii_digit() {
            end += 1;
        }
    }
    let n: f64 = s[start..end].parse().ok()?;
    Some(if negative { -n } else { n })
}

/// 注記の数（500.0 → "500"、10.5 → "10.5"）。
fn show_number(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 { format!("{}", n as i64) } else { format!("{n}") }
}

/// 断った訳に出す、LLM の値（JSON の書き方）。
fn repr(v: Option<&Value>) -> String {
    v.map_or_else(|| "null".to_owned(), Value::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(text: &str) -> Plan {
        parse(&extract_json(text).unwrap()).unwrap().plan
    }

    fn one(command: Value) -> Result<Step, String> {
        let parsed = parse(&json!({"commands": [command]})).unwrap();
        match (parsed.plan.commands.first(), parsed.plan.rejected.first()) {
            (Some(step), None) => Ok(step.clone()),
            (None, Some(r)) => Err(r.reason.clone()),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn extracts_json_from_fences_and_surrounding_text() {
        let want = json!({"reply": "はい"});
        assert_eq!(extract_json(r#"  {"reply": "はい"}  "#).unwrap(), want);
        assert_eq!(extract_json("```json\n{\"reply\": \"はい\"}\n```").unwrap(), want);
        assert_eq!(extract_json("```\n{\"reply\": \"はい\"}\n```").unwrap(), want);
        assert_eq!(extract_json("わかりました。{\"reply\": \"はい\"} 以上です").unwrap(), want);
        let e = extract_json("JSON ではありません").unwrap_err();
        assert_eq!(e.to_string(), "LLM の応答を JSON として解釈できませんでした");
        assert!(extract_json("{壊れた}").is_err());
    }

    #[test]
    fn outer_shape_is_lenient() {
        let p = plan(r#"{"look": "yes", "thought": null, "reply": "  やあ  ", "commands": null, "extra": 1}"#);
        assert!(p.look);
        assert_eq!((p.thought.as_str(), p.reply.as_str()), ("", "やあ"));
        assert!(p.commands.is_empty());
        for (look, want) in [(json!("true"), true), (json!("1"), true), (json!("no"), false), (json!(0), false)] {
            assert_eq!(parse(&json!({"look": look})).unwrap().plan.look, want);
        }
        // オブジェクト 1 つは配列に包む
        let p = plan(r#"{"commands": {"action": " TakeOff "}}"#);
        assert_eq!(p.commands[0].command, Command::Takeoff);
        // 外側が合わない
        let e = parse(&json!([1, 2])).err().unwrap();
        assert_eq!(e.to_string(), "LLM の応答形式が不正です: オブジェクトではありません");
        let e = parse(&json!({"commands": "takeoff"})).err().unwrap();
        assert!(e.to_string().starts_with("LLM の応答形式が不正です"), "{e}");
    }

    #[test]
    fn clamps_moves_and_rotations() {
        let cases = [
            (
                json!({"action": "manual_move", "direction": "forward", "amount": 500}),
                "forward",
                80,
                "安全制限: 500cm → 80cm",
            ),
            (json!({"action": "manual_move", "direction": "rotate_cw"}), "cw", 20, "量の指定が無いため既定値"),
            (json!({"action": "manual_move", "direction": "left", "amount": 10}), "left", 20, "安全制限: 10cm → 20cm"),
            (
                json!({"action": "manual_move", "direction": "left", "amount": "10cm"}),
                "left",
                20,
                "安全制限: 10cm → 20cm",
            ),
            (
                json!({"action": "manual_move", "direction": "UP", "amount": "45.5"}),
                "up",
                46,
                "安全制限: 45.5cm → 46cm",
            ),
            (
                json!({"action": "manual_move", "direction": "rotate_ccw", "amount": 720}),
                "ccw",
                180,
                "安全制限: 720° → 180°",
            ),
            (json!({"action": "manual_move", "direction": "back", "amount": 50}), "back", 50, ""),
            (
                json!({"action": "manual_move", "direction": "down", "amount": " "}),
                "down",
                30,
                "量の指定が無いため既定値",
            ),
            // 古い形（量は value）
            (json!({"action": "forward"}), "forward", 30, "量の指定が無いため既定値"),
            (json!({"action": "cw", "value": 90}), "cw", 90, ""),
            (json!({"action": "manual_move", "direction": "right", "amount": null, "value": 40}), "right", 40, ""),
        ];
        for (raw, action, value, note) in cases {
            let step = one(raw.clone()).unwrap_or_else(|e| panic!("{raw}: {e}"));
            assert_eq!(step.command.action(), action, "{raw}");
            assert_eq!(step.command.value(), json!(value), "{raw}");
            assert_eq!(step.note, note, "{raw}");
        }
        // 偶数への丸め（Python の round と同じ）
        assert_eq!(one(json!({"action": "up", "value": 20.5})).unwrap().command.value(), json!(20));
    }

    #[test]
    fn rejects_bad_amounts_and_directions() {
        let cases = [
            (
                json!({"action": "manual_move", "direction": "forward", "amount": -50}),
                "量は正の数で指定してください（向きは direction で指定）: -50",
            ),
            (
                json!({"action": "manual_move", "direction": "forward", "amount": 0}),
                "量は正の数で指定してください（向きは direction で指定）: 0",
            ),
            (json!({"action": "manual_move", "direction": "forward", "amount": true}), "数値の指定がありません"),
            (
                json!({"action": "manual_move", "direction": "forward", "amount": "少し"}),
                "数値として解釈できません: \"少し\"",
            ),
            (
                json!({"action": "manual_move", "direction": "sideways", "amount": 30}),
                "manual_move の方向が不正です: sideways",
            ),
            (json!({"action": "manual_move", "amount": 30}), "manual_move の方向が不正です: (空)"),
            (json!({"action": "spin"}), "許可されていないアクションです: spin"),
            (json!({"value": 3}), "許可されていないアクションです: (空)"),
            (json!({"action": "flip", "value": "x"}), "flip の方向が不正です: \"x\""),
            (json!({"action": "flip"}), "flip の方向が不正です: null"),
            (json!("takeoff"), "形式が不正です（オブジェクトではありません）"),
        ];
        for (raw, reason) in cases {
            assert_eq!(one(raw.clone()).unwrap_err(), reason, "{raw}");
        }
        assert_eq!(one(json!({"action": "flip", "value": "Forward"})).unwrap().command, Command::Flip(Flip::Forward));
        assert_eq!(one(json!({"action": "flip", "value": "left"})).unwrap().command.label(), "宙返り（左）");
    }

    #[test]
    fn drops_everything_after_a_bad_item_and_over_the_limit() {
        let p = plan(
            r#"{"commands": [{"action": "takeoff"}, {"action": "spin"}, {"action": "land"}, {"action": "none"}]}"#,
        );
        assert_eq!(p.commands.len(), 1);
        let kinds: Vec<_> = p.rejected.iter().map(|r| (r.kind, r.reason.as_str())).collect();
        assert_eq!(
            kinds,
            [
                (RejectKind::Invalid, "許可されていないアクションです: spin"),
                (RejectKind::AfterInvalid, "前のコマンドが不正だったため破棄"),
                (RejectKind::AfterInvalid, "前のコマンドが不正だったため破棄"),
            ]
        );
        assert_eq!(p.rejected[0].command, json!({"action": "spin"}));

        let p = plan(r#"{"commands": [{"action": "up"}, {"action": "up"}, {"action": "up"}, {"action": "up"}]}"#);
        assert_eq!(p.commands.len(), limits::MAX_STEPS as usize);
        assert_eq!(p.rejected.len(), 1);
        assert_eq!(p.rejected[0].kind, RejectKind::TooMany);
        assert_eq!(p.rejected[0].reason, "1 回の指示で実行できるのは 3 ステップまでです");
    }

    #[test]
    fn targets_carry_label_query_and_optional_box() {
        let step = one(json!({
            "action": "approach_target", "label": "赤い箱", "query": "  red   cardboard box ",
            "ymin": 420, "xmin": 510.4, "ymax": 1200, "xmax": "680", "extra": true,
        }))
        .unwrap();
        let Command::Target(t) = &step.command else { panic!("{step:?}") };
        assert_eq!(t.mode, Mode::Approach);
        assert_eq!((t.label.as_str(), t.query.as_str()), ("赤い箱", "red cardboard box"));
        assert_eq!(t.bbox, Some(Box1000 { ymin: 420, xmin: 510, ymax: 1000, xmax: 680 }));
        assert_eq!(step.requested, json!([420, 510, 1000, 680]));
        assert_eq!(step.command.label(), "目標へ接近（赤い箱）");
        assert_eq!(step.command.value(), json!("赤い箱"));
        assert!(step.command.needs_image());

        // 枠は無くてよい（映像を見ていない時）。名前が無ければ value・「目標」
        let step = one(json!({"action": "follow_target", "value": "青い服の人", "query": "person in blue shirt",
            "ymin": null, "xmin": null, "ymax": null, "xmax": null}))
        .unwrap();
        let Command::Target(t) = &step.command else { panic!() };
        assert_eq!((t.mode, t.label.as_str(), t.bbox), (Mode::Follow, "青い服の人", None));
        assert_eq!(step.requested, Value::Null);
        let step = one(json!({"action": "approach_target", "label": "  ", "query": "chair"})).unwrap();
        assert_eq!(step.command.value(), json!("目標"));
        let long = "あ".repeat(50);
        let step = one(json!({"action": "approach_target", "label": long, "query": "chair"})).unwrap();
        assert_eq!(step.command.value(), json!("あ".repeat(40)));
    }

    #[test]
    fn query_rules() {
        let q = |query: Value| one(json!({"action": "approach_target", "query": query}));
        assert_eq!(q(Value::Null).unwrap_err(), "approach_target の query（目標を見つける英語の名前）がありません");
        assert_eq!(q(json!("   ")).unwrap_err(), "approach_target の query（目標を見つける英語の名前）がありません");
        assert_eq!(
            q(json!("赤い箱")).unwrap_err(),
            "approach_target の query は英語（ASCII の字）で書いてください: 赤い箱"
        );
        assert!(q(json!("red\u{7}box")).is_err());
        // 60 字を超えたら語の切れ目で切る
        let long = "a very small red cardboard box sitting on the left side of the wooden table";
        let Command::Target(t) = q(json!(long)).unwrap().command else { panic!() };
        assert!(t.query.len() <= QUERY_MAX_CHARS, "{}", t.query);
        assert_eq!(t.query, "a very small red cardboard box sitting on the left side of");
        let Command::Target(t) = q(json!("x".repeat(70))).unwrap().command else { panic!() };
        assert_eq!(t.query.len(), QUERY_MAX_CHARS);
    }

    #[test]
    fn rejects_broken_boxes() {
        let base = |extra: Value| {
            let mut v = json!({"action": "approach_target", "label": "箱", "query": "box"});
            v.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            one(v)
        };
        assert_eq!(
            base(json!({"ymin": 100, "xmin": 100, "ymax": 103, "xmax": 300})).unwrap_err(),
            "approach_target の枠が不正です: (100, 100, 103, 300)"
        );
        assert_eq!(
            base(json!({"ymin": 100, "xmin": 300, "ymax": 300, "xmax": 100})).unwrap_err(),
            "approach_target の枠が不正です: (100, 300, 300, 100)"
        );
        assert_eq!(
            base(json!({"ymin": 100, "xmin": 100, "ymax": 300})).unwrap_err(),
            "approach_target の座標が不正です（ymin, xmin, ymax, xmax が必要）: 数値の指定がありません"
        );
        assert!(base(json!({"ymin": true, "xmin": 1, "ymax": 300, "xmax": 300})).is_err());
        let ok = base(json!({"ymin": -20, "xmin": 0, "ymax": 5, "xmax": 5})).unwrap();
        assert_eq!(ok.requested, json!([0, 0, 5, 5]));
    }

    #[test]
    fn notes_which_items_wanted_the_image() {
        let parsed = parse(&json!({"commands": [{"action": "takeoff"}, {"action": "flip", "value": "zz"}]})).unwrap();
        assert!(parsed.wants_image, "不正で断った宙返りも数える");
        assert!(!parse(&json!({"commands": [{"action": "up"}]})).unwrap().wants_image);
    }

    #[test]
    fn memory_form_uses_the_new_shape_with_clamped_values() {
        let p = plan(
            r#"{"thought": "t", "reply": "r", "commands": [{"action": "forward", "value": 500},
               {"action": "follow_target", "label": "人", "query": "person", "ymin": 1, "xmin": 2, "ymax": 300, "xmax": 400}]}"#,
        );
        let v: Value = serde_json::from_str(&p.to_memory()).unwrap();
        assert_eq!(
            v,
            json!({"thought": "t", "reply": "r", "commands": [
                {"action": "manual_move", "direction": "forward", "amount": 80},
                {"action": "follow_target", "label": "人", "query": "person", "ymin": 1, "xmin": 2, "ymax": 300, "xmax": 400},
            ]})
        );
    }

    #[test]
    fn locate_and_stop_replies() {
        let found = json!({"found": true, "ymin": 500, "xmin": 800.2, "ymax": 700, "xmax": 1001});
        assert_eq!(located(&found), Some(Box1000 { ymin: 500, xmin: 800, ymax: 700, xmax: 1000 }));
        assert_eq!(located(&json!({"found": false, "ymin": null})), None);
        assert_eq!(located(&json!({"found": "true", "ymin": 1, "xmin": 1, "ymax": 3, "xmax": 300})), None);
        assert_eq!(located(&json!({"found": true})), None);
        assert_eq!(
            stop_judgement(&json!({"stop": "true", "reply": " 止まります。 "})).unwrap(),
            (true, "止まります。".into())
        );
        assert_eq!(stop_judgement(&json!({"stop": false, "reply": null})).unwrap(), (false, String::new()));
        assert!(stop_judgement(&json!("stop")).is_err());
    }

    #[test]
    fn unit_rect_for_overlap() {
        let b = Box1000 { ymin: 100, xmin: 200, ymax: 600, xmax: 700 };
        assert_eq!(b.to_unit_rect(), [0.2, 0.1, 0.5, 0.5]);
    }
}
