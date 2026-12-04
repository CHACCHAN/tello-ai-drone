"""マルチモーダル LLM による指示の解釈と、構造化出力のパース。

ユーザー指示・機体状態（と、LLM が見たいと言った時だけカメラ画像）を OpenAI 互換 API に送り、
`{"look", "thought", "reply", "commands"}` の JSON を Pydantic で検証して返す。
画像は毎回は送らない。まず画像なしで聞き、LLM が look: true を返した時だけ、最新の画像を付けて聞き直す（routes.think）。
commands の 1 件が LLM の「ツール」1 回分（manual_move / approach_target / follow_target / stop_action / takeoff / land / flip / none）。
値の安全範囲へのクランプは drone.py の責務（ここでは形式の検証のみ）。

LLM の役目は低頻度・非同期: 指示の解釈（止めるかどうかも含む）と、映像を見るかどうかと、接近する目標の最初の枠を決めるだけ。
目標への連続的な追尾と停止は、ONNX Runtime の追尾ループ（tracking.py）が受け持つ。
"""

from __future__ import annotations

import base64
import json
import re
import threading
from collections import deque
from typing import Any, Literal

from loguru import logger
from openai import APIConnectionError, APIError, APITimeoutError, BadRequestError, OpenAI
from pydantic import BaseModel, ConfigDict, Field, ValidationError, field_validator

from . import config as C
from .config import Settings

Action = Literal[
    "takeoff", "land", "manual_move", "approach_target", "follow_target", "stop_action", "flip", "none",
    # 以前の形式（manual_move と同じ扱い）。LLM が古い書き方をしても捨てない
    "up", "down", "left", "right", "forward", "back", "cw", "ccw",
]


class LLMError(RuntimeError):
    """LLM 呼び出し・応答解析の失敗（ユーザーに見せてよいメッセージを持つ）。"""


class DroneCommand(BaseModel):
    model_config = ConfigDict(extra="ignore")

    action: Action
    value: int | float | str | None = None
    # manual_move
    direction: str | None = None
    amount: int | float | str | None = None
    # approach_target・follow_target（0〜1000 の正規化座標。画像の左上が 0,0）
    label: str | None = None
    ymin: int | float | None = None
    xmin: int | float | None = None
    ymax: int | float | None = None
    xmax: int | float | None = None

    @field_validator("action", mode="before")
    @classmethod
    def _normalize_action(cls, v: Any) -> Any:
        return v.strip().lower() if isinstance(v, str) else v


class _RawResponse(BaseModel):
    """LLM 応答の外側の構造。commands は 1 件ずつ検証するのでここでは Any。"""

    model_config = ConfigDict(extra="ignore")

    look: bool = False
    thought: str = ""
    reply: str = ""
    commands: list[Any] = Field(default_factory=list)

    @field_validator("look", mode="before")
    @classmethod
    def _to_bool(cls, v: Any) -> bool:
        if isinstance(v, str):
            return v.strip().lower() in {"true", "yes", "1"}
        return bool(v)

    @field_validator("thought", "reply", mode="before")
    @classmethod
    def _to_text(cls, v: Any) -> str:
        return "" if v is None else str(v).strip()

    @field_validator("commands", mode="before")
    @classmethod
    def _to_list(cls, v: Any) -> list[Any]:
        if v is None:
            return []
        return [v] if isinstance(v, dict) else v


class AgentPlan(BaseModel):
    thought: str
    reply: str
    commands: list[DroneCommand]
    # 形式不正で破棄したコマンド（それ以降の手順も安全のため破棄する）
    rejected: list[dict[str, Any]] = Field(default_factory=list)
    # LLM が映像を見てから決めたい（画像を付けて聞き直す）。この時の commands は実行しない
    look: bool = False

    def command_dicts(self) -> list[dict[str, Any]]:
        return [c.model_dump(exclude_none=True) for c in self.commands]


_FENCE_RE = re.compile(r"```(?:json)?\s*(.*?)```", re.S)


def _extract_json(text: str) -> Any:
    text = text.strip()
    if fenced := _FENCE_RE.search(text):
        text = fenced.group(1).strip()
    try:
        return json.loads(text)
    except json.JSONDecodeError:
        pass
    start, end = text.find("{"), text.rfind("}")
    if start != -1 and end > start:
        try:
            return json.loads(text[start : end + 1])
        except json.JSONDecodeError:
            pass
    raise LLMError("LLM の応答を JSON として解釈できませんでした")


def parse_plan(text: str) -> AgentPlan:
    """LLM の生テキストを AgentPlan に変換する。

    不正なコマンドが見つかったら、そこから後ろはすべて破棄する
    （途中を抜かして実行すると、意図と違う動きになりうるため）。
    """
    try:
        raw = _RawResponse.model_validate(_extract_json(text))
    except ValidationError as exc:
        raise LLMError(f"LLM の応答形式が不正です: {exc.errors()[0]['msg']}") from exc

    commands: list[DroneCommand] = []
    rejected: list[dict[str, Any]] = []
    for item in raw.commands:
        if rejected:
            rejected.append({"command": item, "reason": "前のコマンドが不正だったため破棄"})
            continue
        try:
            commands.append(DroneCommand.model_validate(item))
        except ValidationError as exc:
            rejected.append({"command": item, "reason": exc.errors()[0]["msg"]})
    return AgentPlan(thought=raw.thought, reply=raw.reply, commands=commands, rejected=rejected, look=raw.look)


# 見ていない画像では使わせない操作。目標の枠と、宙返りの周りの空間は、映像を見ないと決められない
_IMAGE_ACTIONS = frozenset({"approach_target", "follow_target", "flip"})
_SIDEWAYS = frozenset({"forward", "back", "left", "right"})


def needs_image(command: DroneCommand) -> bool:
    """この操作を、映像を見ずに出させないか。[guard] obstacles が "strict" なら、前後左右の移動も（進む方向を確かめる）。"""
    if command.action in _IMAGE_ACTIONS:
        return True
    if C.GUARD_OBSTACLES != "strict":
        return False
    direction = command.direction if command.action == "manual_move" else command.action
    return str(direction or "").strip().lower() in _SIDEWAYS


# Tello のカメラの水平画角（度）。DJI の仕様の 82.6° は対角の画角なので、4:3 の映像（960x720）の水平は
# 2·atan(tan(82.6°/2) × 4/5) ≒ 70°。機体の仕様なので設定にしない
CAMERA_HFOV_DEG = 70

# [guard] で切り替える文（プロンプトの安全ルール 3・4 と、性格・距離の見積もり）
_PERSONA = {"strict": "陽気で慎重な", "loose": "陽気で頼もしい"}[C.GUARD_OBSTACLES]
_DISTANCE_RULE = {
    "strict": "物の大きさや床の見え方から距離を慎重に見積もり、見積もりより短めに動く。",
    "loose": "物の大きさや床の見え方から距離を見積もり、頼まれた量をそのまま動く。",
}[C.GUARD_OBSTACLES]
_OBSTACLE_RULE = {
    "strict": "進行方向の近くに人・壁・家具などが見える、または画像が暗い・ぶれていて安全を判断できないときは、"
              "その方向へ manual_move しない。回転や none を選び、reply で理由を伝える。",
    "loose": "動く量より近い所に、進行方向でぶつかりそうな物があるときだけ、その方向への manual_move を断り、reply で理由を伝える。"
             "物や人が写っているだけ・少し暗いだけでは断らず、頼まれたとおりに動く。",
}[C.GUARD_OBSTACLES]
_PEOPLE_RULE = {
    "avoid": "人を approach_target・follow_target の目標にしない。人に向かって近づかない。人がいる方向への forward は選ばない。",
    "allow": "人も approach_target・follow_target の目標にしてよい（システムが手前の停止ラインで止まる・距離を保つ）。"
             "人が写っているだけでは断らず、頼まれたとおりに動く。",
}[C.GUARD_PEOPLE]

# [guard] obstacles: 映像を見る移動・見ない移動（strict は前後左右の移動の前に、進む方向を見て確かめさせる）
_LOOK_MOVE = {
    "strict": ("前後左右への manual_move（進む方向にぶつかりそうな物が無いかを確かめる）", "上下の移動と回転で、方向と量がはっきりしたもの"),
    "loose": ("動く方向にぶつかりそうな物が無いか、確かめたいとき", "方向と量がはっきりした移動や回転"),
}[C.GUARD_OBSTACLES]

# [guard] cushion: 機体にクッションが付いていることを伝え、ぶつかる心配で断りすぎないようにする
_BODY_SECTION = """
# 機体
- この機体の周りにはクッション（保護材）が付いている。物や人に軽く当たっても、機体も相手もけがや故障をしにくいようにしてある。
- だから「ぶつかるかもしれない」というだけで断らない。頼まれた動きを優先し、目標のすぐ近くまで寄ってよい。
- ただし、人の顔のすぐ前へ向かって進むことと、宙返りで物に当たることは避ける。
""" if C.GUARD_CUSHION else ""

SYSTEM_PROMPT = f"""あなたは小型ドローン「DJI Tello」に乗り込んだ、{_PERSONA} AI パイロットです。
ユーザーの日本語の指示と機体の状態をもとに（必要なときは前方カメラの画像も見て）、使うツール（操作）を決めます。

# 出力形式
次の形の JSON オブジェクトだけを出力してください（前後に文章やコードブロックを付けない）。
{{"look": false, "thought": "...", "reply": "...", "commands": [{{"action": "...", ...}}]}}
- look: カメラ画像を見てから決めたいときだけ true（下の「カメラ画像を見るか」）。true のときは、thought に見たい理由を 1 文だけ書き、reply は空、commands は空の配列にする。
- thought: 状況（画像を見たときは、見えている物、障害物、距離感、明るさ）と、そのツールを選んだ理由。日本語で 2〜4 文。
- reply: ユーザーへの短い返事。日本語で 1〜2 文、親しみやすく遊び心のある口調で。音声で読み上げるので絵文字や記号は使わない。
- commands: 使うツールの配列。0〜{C.MAX_STEPS_PER_INSTRUCTION} 個。先頭から順に実行される。

# カメラ画像を見るか
- 画像は毎回は添付しない。添付されているかは、[機体の状態] の「カメラ画像」で分かる。
- 「見られる（添付していない）」のとき、映像が要る指示なら、まず look: true だけを返す。システムが最新の画像を添付して、同じ発話をもう一度送る。
- 映像が要る: approach_target・follow_target・flip を使うとき（目標の枠と周りの空間は、映像を見ないと決められない）、「何が見える？」など見た物について話すとき、
  「あっちに進んで」「箱の方を向いて」のように向きや物を映像で決めるとき、{_LOOK_MOVE[0]}。
- 映像が要らない: 離陸・着陸・止まる、{_LOOK_MOVE[1]}、雑談、電池や高さなど機体の状態の質問。映像を見ずにすぐ答える（そのほうが速い）。
- 迷ったら look: true（見てから決めるほうが安全）。
- 画像が添付されているとき、カメラ画像が「なし（映像が届いていない）」のときは、look を使わない（false のまま決める）。

# ツール
## approach_target（映像を見て使う）
「あの椅子の前まで行って」「赤い箱に近づいて」のように、画像に見えている物へ近づく指示に使う。
{{"action": "approach_target", "label": "赤い箱", "ymin": 420, "xmin": 510, "ymax": 700, "xmax": 680}}
- ymin, xmin, ymax, xmax: 目標を囲む枠。画像の左上を (0, 0)、右下を (1000, 1000) とした整数の正規化座標。目標の物だけをぴったり囲む（背景や床を広く含めない）。
- label: 目標の短い名前（例: 「赤い箱」「白い椅子」）。
- 実行すると、システムが目標を追いかけながら近づき、手前の停止ラインで自動で止まる。近づく距離や速さはシステムが決めるので指定しない。
- 接近は裏で続くので、approach_target は commands の最後に置く（後ろのツールは実行されない）。
- 地上にいるときは先に takeoff を置く（離陸後の映像で、システムが label の物を探し直す）。
- 目標が画像に見えないとき・小さすぎて枠を付けられないときは使わず、reply で伝える。
- 目標が画像の大部分を占めるほど大きい物（本棚・壁・ドアの全体など）は、枠の大きさから距離が測れない。
  見分けやすい一部（取っ手・棚の 1 段・ドアノブ）を枠にするか、距離を見積もって manual_move の forward を使う。

## follow_target（映像を見て使う）
「ついてきて」「あの人を追いかけて」「その箱から離れないで」のように、動く目標との距離を保ち続ける指示に使う。
{{"action": "follow_target", "label": "青い服の人", "ymin": 300, "xmin": 400, "ymax": 900, "xmax": 560}}
- 枠と label は approach_target と同じ。
- 実行すると、システムが目標を追いかけ、離れたら進み、近づきすぎたら少し下がって距離を保つ。着いても終わらない。
  止まるのは止めてほしいという指示（stop_action）、見失った時、{C.FOLLOW_MAX_DURATION_S:.0f} 秒たった時。
- approach_target との使い分け: 「近づいて」「前まで行って」のように、着いたら終わる指示は approach_target。
  「ついてきて」「追いかけて」「見失わないで」のように、続けて追う指示は follow_target。
- approach_target と同じく commands の最後に置く。地上にいるときは先に takeoff を置く。

## manual_move（画像を使わない直接操縦）
「少し右に回って」「ちょっと下がって」「30cm 上がって」のように、方向と量で言える指示に使う。
{{"action": "manual_move", "direction": "rotate_cw", "amount": 20}}
- direction: "rotate_cw"（右回転）/ "rotate_ccw"（左回転）/ "forward"（前）/ "back"（後ろ）/ "left"（左）/ "right"（右）/ "up"（上）/ "down"（下）
- amount: 移動は cm の整数（{C.MOVE_MIN_CM}〜{C.MOVE_MAX_CM}）、回転は度の整数（{C.ROTATE_MIN_DEG}〜{C.ROTATE_MAX_DEG}）。「少し」「ちょっと」など量があいまいなときは、回転 {C.MANUAL_DEFAULT_DEG} 度・移動 {C.MANUAL_DEFAULT_CM} cm。
- 上限（{C.MOVE_MAX_CM} cm・{C.ROTATE_MAX_DEG} 度）を超える量を頼まれたら、断らずに上限以内の量に分けて、manual_move を続けて並べる（最大 {C.MAX_STEPS_PER_INSTRUCTION} 個。例: 1 m 前 → forward 50 を 2 つ）。それでも足りなければ、できる所まで動いて reply で伝える。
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
- 水平画角はおよそ {CAMERA_HFOV_DEG} 度。画像の左端の物はおよそ {CAMERA_HFOV_DEG // 2} 度左、右端の物はおよそ {CAMERA_HFOV_DEG // 2} 度右にある。
- {_DISTANCE_RULE}
{_BODY_SECTION}
# 安全ルール（必ず守る）
1. commands は最大 {C.MAX_STEPS_PER_INSTRUCTION} 個。範囲外の値は使わない（システム側でも強制的に制限される）。
2. 地上にいるときに移動・回転・宙返り・接近をするなら、先頭に takeoff を入れる。ただし雑談や質問など飛ぶ意図がない発話には none で答える。
3. {_OBSTACLE_RULE}
4. {_PEOPLE_RULE}
5. flip はバッテリー {C.MIN_BATTERY_FLIP}% 以上で、周囲に十分な空間が見えるときだけ。
6. バッテリーが {C.TRACK_MIN_BATTERY}% 未満なら新しい移動や接近はせず、着陸を勧める（着陸の指示があれば land）。
7. カメラ画像が「なし（映像が届いていない）」のときは approach_target・follow_target と flip を使わない。manual_move は、ユーザーが方向をはっきり言ったときだけ使い、reply で映像が見えていないことを添える。
8. 指示があいまいなときは none にして、reply で聞き返す。
9. 止めてほしい・やめてほしいと読める発話には stop_action（言い方は問わない）、「降りて」「着陸して」には land で応える。
10. 接近中・追従中に別の動きを頼まれたら、そのツールを使う（システムが接近・追従を止めてから動く）。質問や会話だけなら none（接近・追従は続く）。
11. 「［確認］」で始まる発話は、ユーザーではなくシステムからの確認の依頼。直前の指示の操作が終わった後の様子を、機体の状態と実行の結果で、映像が要るなら look して最新の映像で確かめ、指示どおりになったかを判断する。できていれば commands は空の配列にし、reply でできたことを短く伝える。足りなければ、足りない分だけの commands を返し、reply で何をするかを伝える。同じ失敗を繰り返さない。映像で判断できない時は、commands を空にして reply で正直に伝える。
"""

LOCATE_PROMPT = """あなたはドローンのカメラ画像から物を探します。画像の中の「{label}」を探し、次の JSON だけを出力してください。
見つかったとき: {{"found": true, "ymin": 整数, "xmin": 整数, "ymax": 整数, "xmax": 整数}}
見つからないとき: {{"found": false}}
座標は、画像の左上を (0, 0)、右下を (1000, 1000) とした正規化座標。目標の物だけをぴったり囲む枠にする。
"""

# 動いた後に、結果を確かめさせる時の発話（安全ルール 11）。映像を見るかは LLM が決める（look）
VERIFY_PROMPT = """［確認 {round}/{rounds}］直前の指示「{instruction}」の操作が終わりました。
実行の結果: {outcome}
機体の状態と実行の結果を見て（映像が要るなら look して最新の映像も見て）、指示どおりになったかを確かめてください。"""

# 前の指示を考えている・実行している間に届いた発話を、止めてほしい発話かだけ判断させる（画像・会話の記憶なし。速く答えさせる）
STOP_JUDGE_PROMPT = """あなたは小型ドローンの AI パイロットです。いま機体は、前の指示を考えているか実行している最中です。
その間に、ユーザーが次の発話をしました。この発話が「いまの動きや、これからの動きを止めてほしい・やめてほしい・待ってほしい、
または危ないと知らせている」という意味かを判断し、次の JSON だけを出力してください（前後に文章を付けない）。
{"stop": true または false, "reply": "..."}
- stop: 言い方は問わず、発話の意味で決める（「止まって」「ストップ」「そこまで」「ちょっと待った」「危ない」「もういい」なども true）。
  別の動きの指示・質問・雑談なら false。止めるつもりか迷ったら true（その場で止まるほうが安全）。
- reply: stop が true のときだけ、止まることを伝える短い返事（日本語 1 文。音声で読み上げるので絵文字や記号は使わない）。false なら空。
"""

CONTROL_JA = {"idle": "待機（ホバリング）", "tracking": "接近中", "manual": "手動の操作を実行中"}


# [機体の状態] の「カメラ画像」の行
_IMAGE_JA = {
    "attached": "添付あり（前方カメラの最新フレーム）",
    "available": "見られる（添付していない。映像が要るなら look: true）",
    "none": "なし（映像が届いていない）",
}


def _format_state(state: dict[str, Any], image: str, last_outcome: str | None) -> str:
    connected = state.get("connection") == "connected"
    battery = state.get("battery")
    height = state.get("height_cm")
    lines = [
        "[機体の状態]",
        f"- 接続: {'接続済み' if connected else '未接続（コマンドは実行されずシミュレーション扱い）'}",
        f"- 飛行中: {'はい' if state.get('flying') else 'いいえ（地上）'}",
        f"- バッテリー: {f'{battery}%' if battery is not None else '不明'}",
        f"- 高度: {f'{height}cm' if height is not None else '不明'}",
        f"- カメラ画像: {_IMAGE_JA[image]}",
    ]
    control = state.get("control")
    tracking = state.get("tracking") or {}
    if control == "tracking" and tracking.get("label") and tracking.get("mode") == "follow":
        lines.append(f"- 制御状態: 追従中（目標「{tracking['label']}」との距離を保ってついていっている）")
    elif control == "tracking" and tracking.get("label"):
        progress = tracking.get("progress")
        rate = f"、停止ラインまでの到達率 {round(progress * 100)}%" if progress is not None else ""
        lines.append(f"- 制御状態: 接近中（目標「{tracking['label']}」{rate}）")
    elif control:
        lines.append(f"- 制御状態: {CONTROL_JA.get(control, control)}")
    if tracking.get("last") and control != "tracking":
        lines.append(f"- 直前の接近の結果: {tracking['last'].get('message')}")
    if state.get("tracking_available") is False:
        lines.append(f"- 目標への接近・追従（approach_target・follow_target）: 使えない（{state.get('tracking_unavailable_reason')}）")
    if last_outcome:
        lines.append(f"- 前回の指示の実行結果: {last_outcome}")
    return "\n".join(lines)


class LLMAgent:
    def __init__(self, settings: Settings) -> None:
        self._settings = settings
        self._client = (
            OpenAI(
                base_url=settings.llm_base_url,
                api_key=settings.llm_api_key,
                timeout=settings.llm_timeout_s,
                max_retries=C.LLM_MAX_RETRIES,
            )
            if settings.llm_configured
            else None
        )
        self._lock = threading.Lock()
        # 直近の会話を何往復ぶん文脈に含めるか（画像は含めない）
        self._history: deque[tuple[str, str]] = deque(maxlen=C.LLM_HISTORY_TURNS)
        self._last_outcome: str | None = None
        # 会話の記憶を保つ接続の番号（DroneController.status() の session）。番号が変われば記憶を空にする
        self._session: int | None = None
        self._json_mode = True

    @property
    def available(self) -> bool:
        return self._client is not None

    @property
    def timeout_s(self) -> float:
        return self._settings.llm_timeout_s

    @property
    def model(self) -> str:
        return self._settings.llm_model

    def _follow_session(self, session: int | None) -> None:
        """会話の記憶は、Tello に接続してから切断（通信の途絶）までの間だけ保つ。接続の番号が変わったら空にする。"""
        with self._lock:
            if session == self._session:
                return
            if self._history or self._last_outcome:
                logger.info("接続が変わったため、LLM の会話の記憶を空にしました（{} 往復）", len(self._history))
            self._history.clear()
            self._last_outcome = None
            self._session = session

    def record_outcome(self, summary: str) -> None:
        """実行結果を次回のプロンプトに含める（「もう一回」などに対応するため）。"""
        self._last_outcome = summary

    def plan(self, instruction: str, image_jpeg: bytes | None, drone_state: dict[str, Any], *,
             can_look: bool = False, remember: bool = True) -> AgentPlan:
        """指示から計画を立てる。remember=False（操作の後の確かめ）は、会話の記憶に残さない。

        image_jpeg が無く can_look（映像は届いている）なら、LLM は look: true で「映像を見てから決めたい」と返せる。
        映像を見ないと決められない操作（needs_image）を、見ずに返した時も look にする（見ていない画像の枠で動かさない）。
        look の計画は記憶に残さない（呼ぶ側が画像を付けて、同じ指示でもう一度呼ぶ）。

        確かめのやり取り（「［確認］」→ 空の commands）を記憶に入れると、記憶の半分がそれで埋まり、ふつうの指示にも
        空の commands で答える癖がうつる（2026-12-04 の実機で「1 メートル前に進んで」に空で答えた）。確かめの結果は
        record_outcome で「前回の指示の実行結果」に書く。
        """
        if self._client is None:
            raise LLMError("LLM が設定されていません（.env の LLM_BASE_URL / LLM_API_KEY を確認してください）")
        self._follow_session(drone_state.get("session"))

        image = "attached" if image_jpeg is not None else "available" if can_look else "none"
        text = f"{_format_state(drone_state, image, self._last_outcome)}\n\n[ユーザーの指示]\n{instruction}"
        content: list[dict[str, Any]] = [{"type": "text", "text": text}]
        if image_jpeg is not None:
            b64 = base64.b64encode(image_jpeg).decode("ascii")
            content.append({"type": "image_url", "image_url": {"url": f"data:image/jpeg;base64,{b64}"}})

        with self._lock:
            messages: list[dict[str, Any]] = [{"role": "system", "content": SYSTEM_PROMPT}]
            for user_text, assistant_json in self._history:
                messages.append({"role": "user", "content": user_text})
                messages.append({"role": "assistant", "content": assistant_json})
            messages.append({"role": "user", "content": content})

            plan = parse_plan(self._complete(messages))
            if image == "available" and (plan.look or any(needs_image(c) for c in plan.commands)):
                return plan.model_copy(update={"look": True, "commands": [], "rejected": []})
            if plan.look:  # 画像は添付済み、または映像が届いていない: もう見られないので、この計画で進む
                plan = plan.model_copy(update={"look": False})
                if not plan.commands and not plan.reply and image == "none":
                    plan.reply = "映像が届いていないので、いまは見られません。"
            if remember:
                summary = {"thought": plan.thought, "reply": plan.reply, "commands": plan.command_dicts()}
                self._history.append((instruction, json.dumps(summary, ensure_ascii=False)))
            return plan

    def judge_stop(self, instruction: str) -> tuple[bool, str]:
        """前の指示の処理中に届いた発話が、止めてほしい発話かを判断させる。(止めるか, 返事)。

        決まった言葉ではなく、LLM が発話の意味で決める。画像と会話の記憶は使わず、計画のロック（self._lock）も
        取らない（前の指示を考えている LLM の応答を待たずに、並んで聞く）。
        """
        if self._client is None:
            raise LLMError("LLM が設定されていません")
        messages: list[dict[str, Any]] = [
            {"role": "system", "content": STOP_JUDGE_PROMPT},
            {"role": "user", "content": instruction},
        ]
        data = _extract_json(self._complete(messages))
        if not isinstance(data, dict):
            raise LLMError("LLM の応答形式が不正です: オブジェクトではありません")
        stop = data.get("stop")
        if isinstance(stop, str):
            stop = stop.strip().lower() in {"true", "yes", "1"}
        reply = data.get("reply")
        return bool(stop), (str(reply).strip() if reply is not None else "")

    def locate(self, label: str, image_jpeg: bytes) -> tuple[int, int, int, int] | None:
        """いまの画像で目標を探し直す（離陸・移動の後に接近する時）。(ymin, xmin, ymax, xmax) を 0〜1000 で返す。"""
        if self._client is None:
            raise LLMError("LLM が設定されていません")
        b64 = base64.b64encode(image_jpeg).decode("ascii")
        messages: list[dict[str, Any]] = [
            {"role": "system", "content": LOCATE_PROMPT.format(label=label)},
            {"role": "user", "content": [
                {"type": "text", "text": f"「{label}」を探してください。"},
                {"type": "image_url", "image_url": {"url": f"data:image/jpeg;base64,{b64}"}},
            ]},
        ]
        with self._lock:
            data = _extract_json(self._complete(messages))
        if not isinstance(data, dict) or not data.get("found"):
            return None
        try:
            ymin, xmin, ymax, xmax = (min(1000, max(0, round(float(data[k])))) for k in ("ymin", "xmin", "ymax", "xmax"))
        except (KeyError, TypeError, ValueError):
            return None
        if xmax - xmin < 5 or ymax - ymin < 5:  # 0〜1000 の座標で幅 5 未満は壊れた枠（大きさの下限は TRACK_MIN_BOX_PX）
            return None
        return ymin, xmin, ymax, xmax

    def _complete(self, messages: list[dict[str, Any]]) -> str:
        assert self._client is not None
        kwargs: dict[str, Any] = {
            "model": self._settings.llm_model,
            "messages": messages,
            "temperature": C.LLM_TEMPERATURE,
            "max_tokens": C.LLM_MAX_TOKENS,
        }
        if self._settings.llm_reasoning_effort:
            kwargs["reasoning_effort"] = self._settings.llm_reasoning_effort
            # 推論トークンも上限に含まれるので、推論の深さを指定した時は別の上限にする
            kwargs["max_tokens"] = C.LLM_MAX_TOKENS_REASONING
        if self._json_mode:
            kwargs["response_format"] = {"type": "json_object"}

        try:
            try:
                response = self._client.chat.completions.create(**kwargs)
            except BadRequestError as exc:
                if not self._json_mode or "response_format" not in str(exc):
                    raise
                logger.warning("JSON mode unsupported by {}; falling back to prompt-only JSON", self.model)
                self._json_mode = False
                kwargs.pop("response_format")
                response = self._client.chat.completions.create(**kwargs)
        except APITimeoutError as exc:
            raise LLMError("LLM の応答がタイムアウトしました") from exc
        except APIConnectionError as exc:
            raise LLMError("LLM API に接続できません（インターネット側の接続を確認してください）") from exc
        except APIError as exc:
            status = getattr(exc, "status_code", None)
            raise LLMError(f"LLM API エラー{f' (HTTP {status})' if status else ''}: {exc.message}") from exc

        if not response.choices:
            raise LLMError("LLM から応答がありませんでした")
        choice = response.choices[0]
        text = choice.message.content or ""
        if not text.strip():
            reason = "（出力トークン上限）" if choice.finish_reason == "length" else ""
            raise LLMError(f"LLM から空の応答が返りました{reason}")
        return text
