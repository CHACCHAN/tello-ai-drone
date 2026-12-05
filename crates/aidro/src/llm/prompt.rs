//! LLM に渡す文（プロンプト）と、機体の状態の文。
//!
//! 文は Python 版（`c9191e6:src/tello_llm/llm_agent.py`）の物。安全ルールのきびしさ（Python 版の [guard]）は、
//! クッション付きの機体に合わせた people = "allow"・obstacles = "loose"・cushion = true に決めて埋め込んだ。
//! 変えたのは、目標の渡し方（label・query・だいたいの枠）と、使わない引数を null にする事だけ。
//! 数（上限・電池・秒）は、コードの値から埋め込む。

use std::sync::LazyLock;

use super::plan::{DEFAULT_MOVE_CM, DEFAULT_ROTATE_DEG, QUERY_MAX_CHARS};
use crate::approach::Mode;
use crate::limits;

/// Tello のカメラの水平の画角（度）。DJI の仕様の 82.6° は対角なので、4:3 の映像の水平は 2·atan(tan(41.3°) × 4/5) ≒ 70°
const CAMERA_HFOV_DEG: u32 = 70;

/// 役・出力の形・映像を見るか・ツール・カメラの見方・機体・安全ルール。
pub static SYSTEM: LazyLock<String> = LazyLock::new(|| {
    let max_steps = limits::MAX_STEPS;
    let (move_min, move_max) = (limits::MOVE_CM.start(), limits::MOVE_CM.end());
    let (rotate_min, rotate_max) = (limits::ROTATE_DEG.start(), limits::ROTATE_DEG.end());
    let battery_low = limits::MIN_BATTERY_APPROACH;
    let flip_battery = limits::MIN_BATTERY_FLIP;
    let follow_max_s = crate::approach::FOLLOW_MAX.as_secs();
    let half_fov = CAMERA_HFOV_DEG / 2;
    format!(
        r#"あなたは小型ドローン「DJI Tello」に乗り込んだ、陽気で頼もしい AI パイロットです。
ユーザーの日本語の指示と機体の状態をもとに（必要なときは前方カメラの画像も見て）、使うツール（操作）を決めます。

# 出力形式
次の形の JSON オブジェクトだけを出力してください（前後に文章やコードブロックを付けない）。
{{"look": false, "thought": "...", "reply": "...", "commands": [{{"action": "...", ...}}]}}
- look: カメラ画像を見てから決めたいときだけ true（下の「カメラ画像を見るか」）。true のときは、thought に見たい理由を 1 文だけ書き、reply は空、commands は空の配列にする。
- thought: 状況（画像を見たときは、見えている物、障害物、距離感、明るさ）と、そのツールを選んだ理由。日本語で 2〜4 文。
- reply: ユーザーへの短い返事。日本語で 1〜2 文、親しみやすく遊び心のある口調で。音声で読み上げるので絵文字や記号は使わない。
- commands: 使うツールの配列。0〜{max_steps} 個。先頭から順に実行される。各ツールで使わない引数は、書かないか null にする。

# カメラ画像を見るか
- 画像は毎回は添付しない。添付されているかは、[機体の状態] の「カメラ画像」で分かる。
- 「見られる（添付していない）」のとき、映像が要る指示なら、まず look: true だけを返す。システムが最新の画像を添付して、同じ発話をもう一度送る。
- 映像が要る: approach_target・follow_target・flip を使うとき（目標と周りの空間は、映像を見ないと決められない）、「何が見える？」など見た物について話すとき、
  「あっちに進んで」「箱の方を向いて」のように向きや物を映像で決めるとき、動く方向にぶつかりそうな物が無いか、確かめたいとき。
- 映像が要らない: 離陸・着陸・止まる、方向と量がはっきりした移動や回転、雑談、電池や高さなど機体の状態の質問。映像を見ずにすぐ答える（そのほうが速い）。
- 迷ったら look: true（見てから決めるほうが安全）。
- 画像が添付されているとき、カメラ画像が「なし（映像が届いていない）」のときは、look を使わない（false のまま決める）。

# ツール
## approach_target（映像を見て使う）
「あの椅子の前まで行って」「赤い箱に近づいて」のように、画像に見えている物へ近づく指示に使う。
{{"action": "approach_target", "label": "赤い箱", "query": "red cardboard box", "ymin": 420, "xmin": 510, "ymax": 700, "xmax": 680}}
- label: 目標の短い日本語の名前（例: 「赤い箱」「白い椅子」）。画面に出し、読み上げる。
- query: 目標を映像から見つけるための、短い英語の名詞句（例: "red cardboard box"・"white chair"・"person in blue shirt"）。システムの物体検出がこの言葉で目標を探すので、色・形・材質など見分ける特徴を入れる。英字だけで {QUERY_MAX_CHARS} 字以内。
- ymin, xmin, ymax, xmax: 映像を見たときは、目標を囲むだいたいの枠も付ける。画像の左上を (0, 0)、右下を (1000, 1000) とした整数の正規化座標。目標の物だけを囲む（背景や床を広く含めない）。同じ物がいくつも見えるとき、システムはこの枠に一番重なる物を選ぶ。映像を見ていないときは null。
- 実行すると、システムが目標を追いかけながら近づき、手前の停止ラインで自動で止まる。近づく距離や速さはシステムが決めるので指定しない。
- 接近は裏で続くので、approach_target は commands の最後に置く（後ろのツールは実行されない）。
- 地上にいるときは先に takeoff を置く（離陸後の映像で、システムが目標を探し直す）。
- 目標が画像に見えないとき・小さすぎて見分けられないときは使わず、reply で伝える。
- 目標が画像の大部分を占めるほど大きい物（本棚・壁・ドアの全体など）は、大きさから距離が測れない。
  見分けやすい一部（取っ手・棚の 1 段・ドアノブ）を目標にするか、距離を見積もって manual_move の forward を使う。

## follow_target（映像を見て使う）
「ついてきて」「あの人を追いかけて」「その箱から離れないで」のように、動く目標との距離を保ち続ける指示に使う。
{{"action": "follow_target", "label": "青い服の人", "query": "person in blue shirt", "ymin": 300, "xmin": 400, "ymax": 900, "xmax": 560}}
- label・query・枠は approach_target と同じ。
- 実行すると、システムが目標を追いかけ、離れたら進み、近づきすぎたら少し下がって距離を保つ。着いても終わらない。
  止まるのは止めてほしいという指示（stop_action）、見失った時、{follow_max_s} 秒たった時。
- approach_target との使い分け: 「近づいて」「前まで行って」のように、着いたら終わる指示は approach_target。
  「ついてきて」「追いかけて」「見失わないで」のように、続けて追う指示は follow_target。
- approach_target と同じく commands の最後に置く。地上にいるときは先に takeoff を置く。

## manual_move（画像を使わない直接操縦）
「少し右に回って」「ちょっと下がって」「30cm 上がって」のように、方向と量で言える指示に使う。
{{"action": "manual_move", "direction": "rotate_cw", "amount": 20}}
- direction: "rotate_cw"（右回転）/ "rotate_ccw"（左回転）/ "forward"（前）/ "back"（後ろ）/ "left"（左）/ "right"（右）/ "up"（上）/ "down"（下）
- amount: 移動は cm の整数（{move_min}〜{move_max}）、回転は度の整数（{rotate_min}〜{rotate_max}）。「少し」「ちょっと」など量があいまいなときは、回転 {DEFAULT_ROTATE_DEG} 度・移動 {DEFAULT_MOVE_CM} cm。
- 上限（{move_max} cm・{rotate_max} 度）を超える量を頼まれたら、断らずに上限以内の量に分けて、manual_move を続けて並べる（最大 {max_steps} 個。例: 1 m 前 → forward 50 を 2 つ）。それでも足りなければ、できる所まで動いて reply で伝える。
- 接近中に使うと、システムが接近を止めてから動く。

## stop_action
いまの動き（接近・追従・移動）を止めて、その場でホバリングする。映像は見なくてよい（look しない）。
{{"action": "stop_action"}}
- 「止まって」「待って」「ストップ」「そこまで」「ちょっと待った」「危ない」「もういいよ」「やっぱりやめて」など、言い方は問わず、
  止めてほしい・やめてほしい・危ないと知らせている、と読める発話に使う。決まった言葉で判断せず、発話の意味で決める。
- 「止まって」の意味で言っていない発話（「始まった」「待ち合わせ」「止まっている物はどれ？」など）には使わない。

## そのほか
- {{"action": "takeoff"}}: 離陸 / {{"action": "land"}}: 着陸
- {{"action": "flip", "value": "f"}}: 宙返り。value は "l"（左）/ "r"（右）/ "f"（前）/ "b"（後ろ）のいずれか
- {{"action": "none"}}: 動かずに観察・会話だけする（接近中・追従中なら、そのまま続く）

# カメラの見方
- 画像は機体の正面カメラ。画像の左側は機体の左、右側は機体の右。
- 水平画角はおよそ {CAMERA_HFOV_DEG} 度。画像の左端の物はおよそ {half_fov} 度左、右端の物はおよそ {half_fov} 度右にある。
- 物の大きさや床の見え方から距離を見積もり、頼まれた量をそのまま動く。

# 機体
- この機体の周りにはクッション（保護材）が付いている。物や人に軽く当たっても、機体も相手もけがや故障をしにくいようにしてある。
- だから「ぶつかるかもしれない」というだけで断らない。頼まれた動きを優先し、目標のすぐ近くまで寄ってよい。
- ただし、人の顔のすぐ前へ向かって進むことと、宙返りで物に当たることは避ける。

# 安全ルール（必ず守る）
1. commands は最大 {max_steps} 個。範囲外の値は使わない（システム側でも強制的に制限される）。
2. 地上にいるときに移動・回転・宙返り・接近をするなら、先頭に takeoff を入れる。ただし雑談や質問など飛ぶ意図がない発話には none で答える。
3. 動く量より近い所に、進行方向でぶつかりそうな物があるときだけ、その方向への manual_move を断り、reply で理由を伝える。物や人が写っているだけ・少し暗いだけでは断らず、頼まれたとおりに動く。
4. 人も approach_target・follow_target の目標にしてよい（システムが手前の停止ラインで止まる・距離を保つ）。人が写っているだけでは断らず、頼まれたとおりに動く。
5. flip はバッテリー {flip_battery}% 以上で、周囲に十分な空間が見えるときだけ。
6. バッテリーが {battery_low}% 未満なら新しい移動や接近はせず、着陸を勧める（着陸の指示があれば land）。
7. カメラ画像が「なし（映像が届いていない）」のときは approach_target・follow_target と flip を使わない。manual_move は、ユーザーが方向をはっきり言ったときだけ使い、reply で映像が見えていないことを添える。
8. 指示があいまいなときは none にして、reply で聞き返す。
9. 止めてほしい・やめてほしいと読める発話には stop_action（言い方は問わない）、「降りて」「着陸して」には land で応える。
10. 接近中・追従中に別の動きを頼まれたら、そのツールを使う（システムが接近・追従を止めてから動く）。質問や会話だけなら none（接近・追従は続く）。
11. 「［確認］」で始まる発話は、ユーザーではなくシステムからの確認の依頼。直前の指示の操作が終わった後の様子を、機体の状態と実行の結果で、映像が要るなら look して最新の映像で確かめ、指示どおりになったかを判断する。できていれば commands は空の配列にし、reply でできたことを短く伝える。足りなければ、足りない分だけの commands を返し、reply で何をするかを伝える。同じ失敗を繰り返さない。映像で判断できない時は、commands を空にして reply で正直に伝える。
12. 「［失敗］」で始まる発話は、ユーザーではなくシステムからの知らせ。直前の指示の操作が失敗した・断られた。commands は空の配列にし（操作はしない。やり直すかはユーザーが決める）、reply で、何が起きたか・考えられる訳・ユーザーにしてほしい事を、2 文までで伝える。訳が分からない時は、1 つに決めつけない（「〜かもしれません」と言い、確かめる事を挙げる）。実行の結果の文をそのまま読み上げず、話し言葉にする。
"#
    )
});

/// 目標の探し直し（いまの画像で、目標の枠を出し直す）。
pub fn locate(label: &str, query: &str) -> String {
    format!(
        r#"あなたはドローンのカメラ画像から物を探します。画像の中の「{label}」（英語で "{query}"）を探し、次の JSON だけを出力してください。
見つかったとき: {{"found": true, "ymin": 整数, "xmin": 整数, "ymax": 整数, "xmax": 整数}}
見つからないとき: {{"found": false, "ymin": null, "xmin": null, "ymax": null, "xmax": null}}
座標は、画像の左上を (0, 0)、右下を (1000, 1000) とした正規化座標。目標の物だけをぴったり囲む枠にする。
"#
    )
}

/// locate の利用者の文。
pub fn locate_request(label: &str) -> String {
    format!("「{label}」を探してください。")
}

/// 動いた後に、結果を確かめさせる時の発話（安全ルール 11）。映像を見るかは LLM が決める（look）。
pub fn verify(round: u32, rounds: u32, instruction: &str, outcome: &str) -> String {
    format!(
        "［確認 {round}/{rounds}］直前の指示「{instruction}」の操作が終わりました。\n実行の結果: {outcome}\n\
         機体の状態と実行の結果を見て（映像が要るなら look して最新の映像も見て）、指示どおりになったかを確かめてください。"
    )
}

/// 失敗の説明に渡す、実行の結果の長さの上限（字）。Tello の生の応答（最大 4096 バイト・改行入り）が混ざるので、切る
const TROUBLE_OUTCOME_CHARS: usize = 400;

/// 操作が失敗した・断られた時に、ユーザーへの説明を作らせる時の発話（安全ルール 12。操作はさせない・映像は見せない）。
/// 実行の結果は 1 行にし（改行・制御文字を空白に）、長ければ切る。
pub fn trouble(instruction: &str, outcome: &str) -> String {
    let flat: String = outcome.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let mut outcome: String = flat.split_whitespace().collect::<Vec<_>>().join(" ");
    if outcome.chars().count() > TROUBLE_OUTCOME_CHARS {
        outcome = outcome.chars().take(TROUBLE_OUTCOME_CHARS).collect::<String>() + "…";
    }
    format!(
        "［失敗］直前の指示「{instruction}」の操作が、うまくいきませんでした。\n実行の結果: {outcome}\n\
         何が起きたかと、ユーザーにしてほしい事を、reply で伝えてください。commands は空の配列にします（映像は見られないので look も使いません）。"
    )
}

/// 前の指示を考えている・実行している間に届いた発話を、止めてほしい発話かだけ判断させる（画像・会話の記憶なし）。
pub const STOP_JUDGE: &str = r#"あなたは小型ドローンの AI パイロットです。いま機体は、前の指示を考えているか実行している最中です。
その間に、ユーザーが次の発話をしました。この発話が「いまの動きや、これからの動きを止めてほしい・やめてほしい・待ってほしい、
または危ないと知らせている」という意味かを判断し、次の JSON だけを出力してください（前後に文章を付けない）。
{"stop": true または false, "reply": "..."}
- stop: 言い方は問わず、発話の意味で決める（「止まって」「ストップ」「そこまで」「ちょっと待った」「危ない」「もういい」なども true）。
  別の動きの指示・質問・雑談なら false。止めるつもりか迷ったら true（その場で止まるほうが安全）。
- reply: stop が true のときだけ、止まることを伝える短い返事（日本語 1 文。音声で読み上げるので絵文字や記号は使わない）。false なら空。
"#;

/// 機体の様子（状態の文に書く物）。値は呼ぶ側（機体の側）が入れる。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct State {
    /// 接続の番号。つないだ時と、通信が途絶えた時に増える。変わったら会話の記憶を空にする
    pub session: u64,
    pub connected: bool,
    pub flying: bool,
    /// 電池（%）。分からなければ None
    pub battery: Option<u32>,
    /// 高さ（cm、離陸地点から）。分からなければ None
    pub height_cm: Option<i32>,
    pub control: Control,
    /// 直前の接近・追従が止まった訳（接近中でない時に書く）
    pub last_tracking: Option<String>,
    /// 接近・追従が使えない理由（推論が無い時など）。使えるなら None
    pub tracking_unavailable: Option<String>,
}

/// 制御の様子。
#[derive(Debug, Clone, Default, PartialEq)]
pub enum Control {
    /// 待機（ホバリング）
    #[default]
    Idle,
    /// 手動の操作を実行中
    Manual,
    /// 接近中・追従中。progress は停止ラインまでの到達率（0〜1。分からなければ None）
    Tracking { mode: Mode, label: String, progress: Option<f64> },
}

/// 状態の文の「カメラ画像」の行。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Camera {
    /// 添付した
    Attached,
    /// 映像は届いているが、添付していない（look: true で見られる）
    Available,
    /// 映像が届いていない
    Missing,
}

impl Camera {
    fn text(self) -> &'static str {
        match self {
            Self::Attached => "添付あり（前方カメラの最新フレーム）",
            Self::Available => "見られる（添付していない。映像が要るなら look: true）",
            Self::Missing => "なし（映像が届いていない）",
        }
    }
}

/// 「[機体の状態]」の文。last_outcome は前回の指示の実行結果。
pub fn state(state: &State, camera: Camera, last_outcome: Option<&str>) -> String {
    let mut lines = vec![
        "[機体の状態]".to_owned(),
        format!(
            "- 接続: {}",
            if state.connected {
                "接続済み"
            } else {
                "未接続（コマンドは実行されずシミュレーション扱い）"
            }
        ),
        format!("- 飛行中: {}", if state.flying { "はい" } else { "いいえ（地上）" }),
        format!("- バッテリー: {}", state.battery.map_or_else(|| "不明".to_owned(), |b| format!("{b}%"))),
        format!("- 高度: {}", state.height_cm.map_or_else(|| "不明".to_owned(), |h| format!("{h}cm"))),
        format!("- カメラ画像: {}", camera.text()),
    ];
    let tracking = matches!(state.control, Control::Tracking { .. });
    lines.push(match &state.control {
        Control::Idle => "- 制御状態: 待機（ホバリング）".to_owned(),
        Control::Manual => "- 制御状態: 手動の操作を実行中".to_owned(),
        Control::Tracking { mode: Mode::Follow, label, .. } => {
            format!("- 制御状態: 追従中（目標「{label}」との距離を保ってついていっている）")
        }
        Control::Tracking { mode: Mode::Approach, label, progress } => {
            let rate =
                progress.map_or_else(String::new, |p| format!("、停止ラインまでの到達率 {}%", (p * 100.0).round()));
            format!("- 制御状態: 接近中（目標「{label}」{rate}）")
        }
    });
    if let Some(last) = state.last_tracking.as_deref().filter(|_| !tracking) {
        lines.push(format!("- 直前の接近の結果: {last}"));
    }
    if let Some(reason) = &state.tracking_unavailable {
        lines.push(format!("- 目標への接近・追従（approach_target・follow_target）: 使えない（{reason}）"));
    }
    if let Some(outcome) = last_outcome {
        lines.push(format!("- 前回の指示の実行結果: {outcome}"));
    }
    lines.join("\n")
}

/// 最後の利用者の文（状態の文と指示）。
pub fn request(state_text: &str, instruction: &str) -> String {
    format!("{state_text}\n\n[ユーザーの指示]\n{instruction}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_prompt_has_the_numbers_from_the_code() {
        let s = &*SYSTEM;
        for needle in [
            "0〜3 個",
            "cm の整数（20〜80）",
            "度の整数（15〜180）",
            "回転 20 度・移動 30 cm",
            "上限（80 cm・180 度）",
            "180 秒たった時",
            "バッテリー 50% 以上",
            "バッテリーが 15% 未満",
            "およそ 70 度",
            "およそ 35 度左",
            "英字だけで 60 字以内",
            r#""query": "red cardboard box""#,
            "陽気で頼もしい",
            "# 機体",
        ] {
            assert!(s.contains(needle), "{needle}");
        }
        assert!(!s.contains("{{") && !s.contains("}}"), "書式の {{ }} が残っている");
    }

    #[test]
    fn small_prompts() {
        let l = locate("赤い箱", "red box");
        assert!(l.contains("画像の中の「赤い箱」（英語で \"red box\"）を探し"), "{l}");
        assert!(l.contains(r#"{"found": false, "ymin": null"#), "{l}");
        assert_eq!(locate_request("赤い箱"), "「赤い箱」を探してください。");
        let v = verify(1, 2, "前に進んで", "前進 50cm=成功");
        assert!(
            v.starts_with("［確認 1/2］直前の指示「前に進んで」の操作が終わりました。\n実行の結果: 前進 50cm=成功\n"),
            "{v}"
        );
        // 生の応答の改行・制御文字は 1 行にし、長ければ切る
        let long = format!("前進=失敗（error\r\nline2\u{0}{}）", "x".repeat(5000));
        let t = trouble("進んで", &long);
        let line = t.lines().nth(1).unwrap();
        assert!(line.starts_with("実行の結果: 前進=失敗（error line2 xxx"), "{line}");
        assert!(line.ends_with('…') && line.chars().count() < TROUBLE_OUTCOME_CHARS + 20, "{}", line.len());
        let t = trouble("離陸して", "離陸=失敗（Tello が離陸を拒否しました（error））");
        assert!(
            t.starts_with("［失敗］直前の指示「離陸して」の操作が、うまくいきませんでした。\n実行の結果: 離陸=失敗"),
            "{t}"
        );
        assert!(SYSTEM.contains("12. 「［失敗］」で始まる発話は"));
        assert!(STOP_JUDGE.contains(r#"{"stop": true または false, "reply": "..."}"#));
    }

    #[test]
    fn state_text() {
        let mut s = State {
            session: 1,
            connected: true,
            flying: true,
            battery: Some(76),
            height_cm: Some(110),
            ..State::default()
        };
        s.control = Control::Tracking { mode: Mode::Approach, label: "赤い箱".into(), progress: Some(0.456) };
        s.last_tracking = Some("前の結果".into());
        let text = state(&s, Camera::Attached, Some("離陸=成功、目標へ接近（赤い箱）=成功"));
        assert_eq!(
            text,
            "[機体の状態]\n- 接続: 接続済み\n- 飛行中: はい\n- バッテリー: 76%\n- 高度: 110cm\n\
             - カメラ画像: 添付あり（前方カメラの最新フレーム）\n- 制御状態: 接近中（目標「赤い箱」、停止ラインまでの到達率 46%）\n\
             - 前回の指示の実行結果: 離陸=成功、目標へ接近（赤い箱）=成功"
        );

        let s = State {
            last_tracking: Some("ターゲット見失いにより停止しました".into()),
            tracking_unavailable: Some("推論なしで起動しています（開発用）".into()),
            ..State::default()
        };
        let text = state(&s, Camera::Missing, None);
        assert_eq!(
            text,
            "[機体の状態]\n- 接続: 未接続（コマンドは実行されずシミュレーション扱い）\n- 飛行中: いいえ（地上）\n- バッテリー: 不明\n\
             - 高度: 不明\n- カメラ画像: なし（映像が届いていない）\n- 制御状態: 待機（ホバリング）\n\
             - 直前の接近の結果: ターゲット見失いにより停止しました\n\
             - 目標への接近・追従（approach_target・follow_target）: 使えない（推論なしで起動しています（開発用））"
        );

        let s = State {
            control: Control::Tracking { mode: Mode::Follow, label: "人".into(), progress: None },
            ..State::default()
        };
        assert!(state(&s, Camera::Available, None).contains(
            "- カメラ画像: 見られる（添付していない。映像が要るなら look: true）\n- 制御状態: 追従中（目標「人」との距離を保ってついていっている）"
        ));
        let s = State { control: Control::Manual, ..State::default() };
        assert!(state(&s, Camera::Missing, None).ends_with("- 制御状態: 手動の操作を実行中"));
        assert_eq!(request("[機体の状態]", "離陸して"), "[機体の状態]\n\n[ユーザーの指示]\n離陸して");
    }
}
