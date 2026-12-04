"""設定ファイル（config/ の *.toml）の決まり（スキーマ）と、読み込み・検証。

項目ごとに「区分とキー・型・許す範囲・config.py での名前・上書きできる環境変数」だけを持つ。値はここに書かない
（値は config/ の設定ファイルだけにある）。許す範囲は、Tello SDK の 20〜500 cm のように、それを超えると意味が無い・
壊れる限界だけにしている。おすすめの範囲は設定ファイルのコメントと docs/config.md に書く。

config/ の *.toml はすべて読み、区分ごとに 1 つにまとめてから検証する。区分（[llm] など）をどのファイルに置くかは自由で、
同じ区分を 2 つのファイルに分けて書いてもよい。ただし同じ項目を 2 つのファイルに書くと誤りにする（どちらが効くか迷わないように）。

誤りは 1 件目で止めずにすべて集め、まとめて ConfigError にする（起動時に一度に直せるように）。
このモジュールは import しても何も読まない（main.py が設定の誤りを受け止めるために、先に import する）。
"""

from __future__ import annotations

import difflib
import math
import re
import tomllib
from collections.abc import Callable, Mapping
from dataclasses import dataclass
from pathlib import Path
from typing import Any

# src/tello_llm/config_schema.py -> プロジェクトルート
PROJECT_ROOT = Path(__file__).resolve().parents[2]
CONFIG_ENV = "TELLO_LLM_CONFIG"  # 別の設定を使う時の環境変数。ディレクトリか 1 つのファイル（相対パスはプロジェクトルートから）
CONFIG_DIR = "config"
SECRET_ENVS = ("LLM_BASE_URL", "LLM_API_KEY")  # 秘密の値。.env / 環境変数だけから読む

# 秘密の値らしいキー（設定ファイルに書かせない）。max_tokens のような「…tokens」は当たらない
_SECRET_KEY_RE = re.compile(r"(?:^|_)(?:api_?key|key|secret|password|passwd|token|credentials?|base_url)$",
                            re.IGNORECASE)
_SHA256_RE = re.compile(r"^[0-9a-f]{64}$")
# ファイルの大きさ（"2 MB" など）。単位は 10 進（1 MB = 1,000,000 バイト）。大文字・小文字は区別しない
_SIZE_RE = re.compile(r"^(\d+(?:\.\d+)?)\s*(B|KB|MB|GB)$", re.IGNORECASE)
_SIZE_UNITS = {"B": 1, "KB": 1000, "MB": 1000**2, "GB": 1000**3}
_LOG_LEVELS = ("DEBUG", "INFO", "WARNING", "ERROR")


class ConfigError(Exception):
    """設定ファイル・環境変数の誤り。problems に 1 件ずつの説明（日本語）を持つ。"""

    def __init__(self, path: Path | None, problems: list[str]) -> None:
        self.path = path
        self.problems = list(problems)
        super().__init__(self.report())

    def report(self) -> str:
        where = f"（{self.path}）" if self.path else ""
        lines = [f"設定に誤りがあるため起動できません{where}: {len(self.problems)} 件"]
        lines += [f"  - {p}" for p in self.problems]
        lines.append("  直してから、もう一度起動してください。項目の説明は docs/config.md にあります。")
        return "\n".join(lines)


# ---------------------------------------------------------------------------
# 項目の定義
# ---------------------------------------------------------------------------


@dataclass(frozen=True, slots=True)
class Field:
    section: str  # "tracking.control" のようにドットで区切る
    key: str
    kind: str  # int / number / str / path / words / region / sha256 / url
    lo: float | None = None
    hi: float | None = None
    lo_open: bool = False  # True なら lo ちょうどは許さない（より大きい）
    hi_open: bool = False  # True なら hi ちょうどは許さない（より小さい）
    name: str | None = None  # config.py のモジュール変数の名前（環境変数で上書きできる項目は Settings に入るので無し）
    env: str | None = None  # 上書きできる環境変数（環境変数 > config/）
    choices: tuple[str, ...] | None = None
    empty_ok: bool = False  # str で "" を許す（「指定なし」）
    safety: bool = False  # 機体の安全に関わる（docs/config.md に印を付ける）

    @property
    def id(self) -> str:
        return f"{self.section}.{self.key}"

    @property
    def label(self) -> str:
        return f"[{self.section}] {self.key}"


def _int(section: str, key: str, lo: float, hi: float, name: str | None = None, *, env: str | None = None,
         safety: bool = False) -> Field:
    return Field(section, key, "int", lo, hi, name=name, env=env, safety=safety)


def _num(section: str, key: str, lo: float, hi: float, name: str | None = None, *, env: str | None = None,
         lo_open: bool = False, hi_open: bool = False, safety: bool = False) -> Field:
    return Field(section, key, "number", lo, hi, lo_open, hi_open, name=name, env=env, safety=safety)


def _str(section: str, key: str, name: str | None = None, *, env: str | None = None, empty_ok: bool = False,
         choices: tuple[str, ...] | None = None, kind: str = "str", safety: bool = False) -> Field:
    return Field(section, key, kind, name=name, env=env, choices=choices, empty_ok=empty_ok, safety=safety)


FIELDS: tuple[Field, ...] = (
    # --- [llm] 秘密の値（接続先 URL・API キー）は .env だけ ---
    _str("llm", "model", env="LLM_MODEL"),
    _str("llm", "reasoning_effort", env="LLM_REASONING_EFFORT", empty_ok=True),
    _num("llm", "timeout_s", 1, 600, env="LLM_TIMEOUT_S"),
    _int("llm", "max_retries", 0, 5, "LLM_MAX_RETRIES"),
    _num("llm", "temperature", 0, 2, "LLM_TEMPERATURE"),
    _int("llm", "max_tokens", 100, 200_000, "LLM_MAX_TOKENS"),
    _int("llm", "max_tokens_reasoning", 100, 200_000, "LLM_MAX_TOKENS_REASONING"),
    _int("llm", "history_turns", 0, 50, "LLM_HISTORY_TURNS"),
    _int("llm", "verify_rounds", 0, 5, "LLM_VERIFY_ROUNDS"),
    _int("llm", "image_width", 160, 1920, "LLM_IMAGE_WIDTH"),
    _int("llm", "image_jpeg_quality", 10, 100, "LLM_IMAGE_JPEG_QUALITY"),
    # --- [guard] LLM への依頼（プロンプトの安全ルール）のきびしさ。コードでの強制ではない ---
    _str("guard", "people", "GUARD_PEOPLE", choices=("avoid", "allow"), safety=True),
    _str("guard", "obstacles", "GUARD_OBSTACLES", choices=("strict", "loose"), safety=True),
    Field("guard", "cushion", "bool", name="GUARD_CUSHION", safety=True),
    # --- [instruction] ---
    _int("instruction", "max_chars", 10, 5000, "MAX_INSTRUCTION_CHARS"),
    Field("instruction", "stop_words", "words", name="STOP_PHRASES", safety=True),
    # --- [tello] ---
    _str("tello", "host", env="TELLO_HOST"),
    _str("tello", "local_ip", env="TELLO_LOCAL_IP", empty_ok=True),
    _int("tello", "airborne_height_cm", 5, 100, "AIRBORNE_HEIGHT_CM", safety=True),
    _int("tello", "grounded_height_cm", 0, 50, "GROUNDED_HEIGHT_CM", safety=True),
    _int("tello", "grounded_tof_cm", 0, 200, "GROUNDED_TOF_CM", safety=True),
    _int("tello", "no_reply_limit", 1, 10, "NO_REPLY_LIMIT", safety=True),
    # --- [web] ---
    _str("web", "host", env="WEB_HOST"),
    _int("web", "port", 1, 65535, env="WEB_PORT"),
    _num("web", "ws_ping_interval_s", 1, 60, "WS_PING_INTERVAL_S", safety=True),
    _num("web", "telemetry_hz_active", 1, 60, "TELEMETRY_HZ_ACTIVE"),
    _num("web", "telemetry_hz_idle", 0.2, 60, "TELEMETRY_HZ_IDLE"),
    _int("web", "event_log_size", 10, 10_000, "EVENT_LOG_SIZE"),
    # --- [logging] ---
    _str("logging", "console_level", "LOG_CONSOLE_LEVEL", choices=_LOG_LEVELS),
    _str("logging", "file_level", "LOG_FILE_LEVEL", choices=_LOG_LEVELS),
    _str("logging", "file", "LOG_FILE", kind="path"),
    Field("logging", "rotation", "size", 10_000, 1_000_000_000, name="LOG_ROTATION"),  # バイト
    _int("logging", "retention", 0, 100, "LOG_RETENTION"),
    Field("logging", "access_log", "bool", name="LOG_ACCESS"),
    # --- [safety] LLM がどんな値を返しても、drone.py がこの範囲に収める ---
    _int("safety", "move_min_cm", 20, 500, "MOVE_MIN_CM", safety=True),  # Tello SDK の移動は 20〜500 cm
    _int("safety", "move_max_cm", 20, 500, "MOVE_MAX_CM", safety=True),
    _int("safety", "rotate_min_deg", 1, 360, "ROTATE_MIN_DEG", safety=True),  # Tello SDK の回転は 1〜360°
    _int("safety", "rotate_max_deg", 1, 360, "ROTATE_MAX_DEG", safety=True),
    _int("safety", "max_steps_per_instruction", 1, 10, "MAX_STEPS_PER_INSTRUCTION", safety=True),
    _int("safety", "max_height_cm", 30, 1000, "MAX_HEIGHT_CM", safety=True),
    _int("safety", "min_battery_takeoff", 0, 100, "MIN_BATTERY_TAKEOFF", safety=True),
    _int("safety", "min_battery_flip", 50, 100, "MIN_BATTERY_FLIP", safety=True),  # Tello は 50% 未満の flip を拒否する
    _int("safety", "manual_default_deg", 1, 360, "MANUAL_DEFAULT_DEG", safety=True),
    _int("safety", "manual_default_cm", 20, 500, "MANUAL_DEFAULT_CM", safety=True),
    _int("safety", "emergency_repeats", 1, 10, "EMERGENCY_REPEATS", safety=True),
    _num("safety", "emergency_interval_s", 0, 0.5, "EMERGENCY_INTERVAL_S", safety=True),
    _num("safety", "emergency_land_gap_s", 0, 1, "EMERGENCY_LAND_GAP_S", safety=True),
    _int("safety", "rc_zero_repeats", 1, 10, "RC_ZERO_REPEATS", safety=True),
    _num("safety", "rc_zero_interval_s", 0, 0.5, "RC_ZERO_INTERVAL_S", safety=True),
    # --- [timeouts] ---
    _num("timeouts", "connect_timeout_s", 0.5, 60, "CONNECT_TIMEOUT_S"),
    _int("timeouts", "connect_attempts", 1, 10, "CONNECT_ATTEMPTS"),
    _num("timeouts", "state_wait_s", 0, 30, "STATE_WAIT_S"),
    _num("timeouts", "query_timeout_s", 0.5, 30, "QUERY_TIMEOUT_S"),
    _num("timeouts", "move_timeout_s", 1, 60, "MOVE_TIMEOUT_S"),
    _num("timeouts", "takeoff_timeout_s", 5, 60, "TAKEOFF_TIMEOUT_S", safety=True),
    _num("timeouts", "land_timeout_s", 3, 60, "LAND_TIMEOUT_S", safety=True),
    _num("timeouts", "keepalive_interval_s", 1, 14, "KEEPALIVE_INTERVAL_S", safety=True),  # Tello は 15 秒無通信で自動着陸
    _num("timeouts", "handshake_idle_s", 0, 60, "HANDSHAKE_IDLE_S"),
    _num("timeouts", "handshake_timeout_s", 0.2, 10, "HANDSHAKE_TIMEOUT_S"),
    _int("timeouts", "handshake_attempts", 1, 10, "HANDSHAKE_ATTEMPTS"),
    _num("timeouts", "takeoff_resend_after_s", 1, 30, "TAKEOFF_RESEND_AFTER_S", safety=True),
    _num("timeouts", "takeoff_settle_s", 1, 14, "TAKEOFF_SETTLE_S", safety=True),  # 15 秒の自動着陸より前に次へ進む
    _num("timeouts", "takeoff_second_reply_s", 0, 5, "TAKEOFF_SECOND_REPLY_S"),
    _int("timeouts", "land_attempts", 1, 10, "LAND_ATTEMPTS", safety=True),
    _num("timeouts", "land_confirm_s", 1, 30, "LAND_CONFIRM_S", safety=True),
    _num("timeouts", "land_retry_wait_s", 0, 5, "LAND_RETRY_WAIT_S", safety=True),
    _num("timeouts", "state_catchup_s", 0, 10, "STATE_CATCHUP_S", safety=True),
    _num("timeouts", "link_lost_after_s", 0.5, 30, "LINK_LOST_AFTER_S", safety=True),
    _num("timeouts", "manual_after_cancel_s", 0, 2, "MANUAL_AFTER_CANCEL_S", safety=True),
    # --- [video] ---
    _num("video", "stale_after_s", 0.2, 30, "VIDEO_STALE_AFTER_S", safety=True),
    _int("video", "stream_jpeg_quality", 10, 100, "STREAM_JPEG_QUALITY"),
    _num("video", "read_timeout_s", 0.5, 30, "VIDEO_READ_TIMEOUT_S"),
    _num("video", "reopen_wait_s", 0.1, 10, "VIDEO_REOPEN_WAIT_S"),
    # --- [tracking] ---
    _num("tracking", "score_min", 0, 1, "TRACK_SCORE_MIN", safety=True),
    _int("tracking", "lost_frames", 1, 300, "TRACK_LOST_FRAMES", safety=True),
    _num("tracking", "max_duration_s", 1, 600, "TRACK_MAX_DURATION_S", safety=True),
    _num("tracking", "frame_timeout_s", 0.05, 5, "TRACK_FRAME_TIMEOUT_S", safety=True),
    _num("tracking", "rc_max_hz", 1, 100, "TRACK_RC_MAX_HZ"),
    _int("tracking", "min_box_px", 4, 480, "TRACK_MIN_BOX_PX"),
    _int("tracking", "min_battery", 0, 100, "TRACK_MIN_BATTERY", safety=True),
    _int("tracking", "abort_battery", 0, 100, "TRACK_ABORT_BATTERY", safety=True),
    _int("tracking", "min_height_cm", 0, 1000, "TRACK_MIN_HEIGHT_CM", safety=True),
    _num("tracking", "snapshot_max_age_s", 0, 120, "APPROACH_SNAPSHOT_MAX_AGE_S", safety=True),
    _int("tracking", "baseline_frames", 1, 100, "TRACK_BASELINE_FRAMES", safety=True),
    _num("tracking", "relocate_settle_s", 0, 10, "RELOCATE_SETTLE_S"),
    _int("tracking", "template_update_interval", 1, 10_000, "TRACKER_UPDATE_INTERVAL"),
    _num("tracking", "template_update_min_score", 0, 1, "TRACKER_UPDATE_MIN_SCORE"),
    # --- [tracking.control] rc の値は -100〜100（Tello SDK） ---
    _num("tracking.control", "yaw_gain", 0, 500, "YAW_GAIN"),
    _int("tracking.control", "yaw_max", 0, 100, "YAW_MAX", safety=True),
    _num("tracking.control", "yaw_deadzone", 0, 1, "YAW_DEADZONE", hi_open=True),
    _num("tracking.control", "ud_gain", 0, 500, "UD_GAIN"),
    _int("tracking.control", "ud_max", 0, 100, "UD_MAX", safety=True),
    _num("tracking.control", "ud_deadzone", 0, 1, "UD_DEADZONE", hi_open=True),
    _int("tracking.control", "fb_max", 0, 100, "FB_MAX", safety=True),
    _int("tracking.control", "fb_min", 0, 100, "FB_MIN", safety=True),
    _num("tracking.control", "fb_slow_start", 0, 1, "FB_SLOW_START", hi_open=True),
    _num("tracking.control", "fb_accel_per_s", 0, 1000, "FB_ACCEL_PER_S", lo_open=True, safety=True),
    _num("tracking.control", "fb_align_start", 0, 1, "FB_ALIGN_START"),
    _num("tracking.control", "fb_align_stop", 0, 1, "FB_ALIGN_STOP", lo_open=True, safety=True),
    _int("tracking.control", "ceiling_margin_cm", 0, 200, "UD_CEILING_MARGIN_CM", safety=True),
    _str("tracking.control", "mode", "CONTROL_MODE", choices=("distance", "progress"), safety=True),
    _num("tracking.control", "distance_gain", 0, 500, "DISTANCE_GAIN", lo_open=True),
    _num("tracking.control", "ttc_s", 0, 10, "TTC_S", lo_open=True, safety=True),
    _num("tracking.control", "rate_window_s", 0.2, 5, "RATE_WINDOW_S"),
    # --- [tracking.follow] ---
    _num("tracking.follow", "hold", 0, 1, "FOLLOW_HOLD", lo_open=True, safety=True),
    _num("tracking.follow", "deadband", 0, 1, "FOLLOW_DEADBAND"),
    _int("tracking.follow", "fb_max", 0, 100, "FOLLOW_FB_MAX", safety=True),
    _int("tracking.follow", "back_max", 0, 100, "FOLLOW_BACK_MAX", safety=True),
    _num("tracking.follow", "max_duration_s", 1, 1800, "FOLLOW_MAX_DURATION_S", safety=True),
    _num("tracking.follow", "recheck_s", 0, 120, "FOLLOW_RECHECK_S"),
    _num("tracking.follow", "recheck_iou", 0, 1, "FOLLOW_RECHECK_IOU"),
    _int("tracking.follow", "recheck_misses", 1, 10, "FOLLOW_RECHECK_MISSES", safety=True),
    # --- [tracking.stop] ---
    _num("tracking.stop", "width_ratio", 0, 1, "STOP_WIDTH_RATIO", lo_open=True, safety=True),
    _num("tracking.stop", "area_ratio", 0, 1, "STOP_AREA_RATIO", lo_open=True, safety=True),
    _num("tracking.stop", "growth_ratio", 1, 20, "STOP_GROWTH_RATIO", lo_open=True, safety=True),
    _int("tracking.stop", "confirm_frames", 1, 30, "STOP_CONFIRM_FRAMES", safety=True),
    # --- [depth] ---
    _num("depth", "danger_ratio", 1, 20, "DEPTH_DANGER_RATIO", lo_open=True, safety=True),
    _num("depth", "stale_s", 0.1, 10, "DEPTH_STALE_S", safety=True),
    _num("depth", "max_hz", 0.5, 30, "DEPTH_MAX_HZ"),
    Field("depth", "center_region", "region", name="DEPTH_CENTER_REGION", safety=True),
    _num("depth", "near_progress", 0, 1, "DEPTH_NEAR_PROGRESS", lo_open=True, hi_open=True),
    # --- [models] パスはプロジェクトルートからの相対（絶対パスも可） ---
    _str("models", "tracker_path", env="TRACKER_MODEL_PATH", kind="path"),
    _str("models", "tracker_url", "TRACKER_MODEL_URL", kind="url"),
    _str("models", "tracker_sha256", "TRACKER_MODEL_SHA256", kind="sha256"),
    _int("models", "tracker_threads", 0, 64, env="ONNX_TRACKER_THREADS"),
    _str("models", "depth_path", env="DEPTH_MODEL_PATH", kind="path"),
    _str("models", "depth_url", "DEPTH_MODEL_URL", kind="url"),
    _str("models", "depth_sha256", "DEPTH_MODEL_SHA256", kind="sha256"),
    _int("models", "depth_threads", 0, 64, env="ONNX_DEPTH_THREADS"),
    _num("models", "download_timeout_s", 5, 3600, "MODEL_DOWNLOAD_TIMEOUT_S"),
    # --- [ui] ブラウザ側（app.js）に渡す ---
    _int("ui", "poll_ms", 100, 10_000, "UI_POLL_MS"),
    _int("ui", "max_events", 10, 10_000, "UI_MAX_EVENTS"),
    _int("ui", "log_page", 5, 1000, "UI_LOG_PAGE"),
    _num("ui", "last_result_shown_s", 0, 3600, "UI_LAST_RESULT_SHOWN_S"),
    _num("ui", "caption_s", 1, 60, "UI_CAPTION_S"),
    _num("ui", "reconnect_s", 0.5, 60, "UI_RECONNECT_S"),
    _num("ui", "video_retry_s", 0.5, 60, "UI_VIDEO_RETRY_S"),
)

FIELDS_BY_ID: dict[str, Field] = {f.id: f for f in FIELDS}
SECTIONS: tuple[str, ...] = tuple(dict.fromkeys(f.section for f in FIELDS))

assert len(FIELDS_BY_ID) == len(FIELDS), "同じ項目が 2 回定義されています"
assert not [f.key for f in FIELDS if _SECRET_KEY_RE.search(f.key)], "秘密の値に見えるキー名は使わない"


# ---------------------------------------------------------------------------
# 1 項目の検証
# ---------------------------------------------------------------------------

_KIND_JA = {"int": "整数", "number": "数", "str": "文字列", "path": "パス（文字列）", "words": "文字列の配列",
            "region": "[x1, y1, x2, y2] の 4 つの数", "sha256": "SHA-256（16 進 64 文字）",
            "url": "URL（https:// で始まる文字列）", "size": "大きさ（\"2 MB\" など）", "bool": "true か false"}


def _fmt(value: float) -> str:
    return str(int(value)) if float(value).is_integer() else f"{value:g}"


def _size_text(value: float | None) -> str:
    """バイト数を「10 KB」「1 GB」のように書く（説明用）。"""
    value = value or 0
    for unit in ("GB", "MB", "KB"):
        if value >= _SIZE_UNITS[unit]:
            return f"{_fmt(value / _SIZE_UNITS[unit])} {unit}"
    return f"{_fmt(value)} B"


def describe(f: Field) -> str:
    """許す値の説明（例: 「20〜500 の整数」）。docs/config.md の表にも使う。"""
    if f.choices:
        return " / ".join(f'"{c}"' for c in f.choices) + " のどれか"
    if f.kind == "size":
        return f'"500 KB"・"2 MB"・"1 GB" のような大きさ（{_size_text(f.lo)}〜{_size_text(f.hi)}）'
    kind = _KIND_JA[f.kind]
    if f.lo is None or f.hi is None:
        return kind + ("（空 \"\" も可）" if f.empty_ok else "")
    lo, hi = _fmt(f.lo), _fmt(f.hi)
    if not f.lo_open and not f.hi_open:
        return f"{lo}〜{hi} の{kind}"
    left = f"{lo} より大きく" if f.lo_open else f"{lo} 以上"
    right = f"{hi} 未満" if f.hi_open else f"{hi} 以下"
    return f"{left} {right}の{kind}"


def _show(value: Any) -> str:
    """誤りの説明に添える、いまの値（TOML の書き方に寄せる）。"""
    if isinstance(value, bool):
        return "true" if value else "false"
    if isinstance(value, str):
        return f'"{value}"'
    if isinstance(value, dict):
        return "{…}"
    if isinstance(value, list):
        return "[" + ", ".join(_show(v) for v in value) + "]"
    return str(value)


def _is(subject: str, problem: str) -> str:
    """「[safety] move_max_cm は 20〜500 の…」のように、英数字の前にだけ空白を入れてつなぐ。"""
    before = " " if subject[-1:].isascii() else ""
    after = " " if problem[:1].isascii() else ""
    return f"{subject}{before}は{after}{problem}"


def _in_range(f: Field, value: float) -> bool:
    if f.lo is not None and (value <= f.lo if f.lo_open else value < f.lo):
        return False
    return not (f.hi is not None and (value >= f.hi if f.hi_open else value > f.hi))


def _check(f: Field, raw: Any) -> tuple[Any, str | None]:
    """TOML の値を検証して Python の値にする。(値, 誤りの説明)。説明は「…にしてください」の形。"""
    need = f"{describe(f)}にしてください"
    if f.kind == "int":
        if isinstance(raw, bool) or not isinstance(raw, int):
            return None, f"{describe(f)}で書いてください"
        return (raw, None) if _in_range(f, raw) else (None, need)
    if f.kind == "number":
        if isinstance(raw, bool) or not isinstance(raw, (int, float)) or not math.isfinite(raw):
            return None, f"{describe(f)}で書いてください"
        return (float(raw), None) if _in_range(f, raw) else (None, need)
    if f.kind == "words":
        if not isinstance(raw, list) or not all(isinstance(w, str) for w in raw):
            return None, '文字列の配列で書いてください（例: ["止まって", "stop"]）'
        words = tuple(w.strip() for w in raw)
        if not words or not all(words):
            return None, "空でない言葉を 1 つ以上並べてください"
        return words, None
    if f.kind == "bool":
        return (raw, None) if isinstance(raw, bool) else (None, "true か false で書いてください")
    if f.kind == "region":
        if (not isinstance(raw, list) or len(raw) != 4
                or not all(isinstance(v, (int, float)) and not isinstance(v, bool) for v in raw)):
            return None, "[x1, y1, x2, y2] の 4 つの数で書いてください（画面の左上が 0、右下が 1）"
        x1, y1, x2, y2 = (float(v) for v in raw)
        if not (0 <= x1 < x2 <= 1 and 0 <= y1 < y2 <= 1):
            return None, "0 ≦ x1 < x2 ≦ 1、0 ≦ y1 < y2 ≦ 1 にしてください"
        return (x1, y1, x2, y2), None
    # 文字列の仲間
    if not isinstance(raw, str):
        return None, f"{describe(f)}で書いてください"
    text = raw.strip()
    if not text and not f.empty_ok:
        return None, f"空にできません（{describe(f)}）"
    if f.choices and text not in f.choices:
        return None, need
    if f.kind == "path":
        path = Path(text).expanduser()
        return (path if path.is_absolute() else PROJECT_ROOT / path), None
    if f.kind == "sha256" and not _SHA256_RE.match(text.lower()):
        return None, need
    if f.kind == "size":
        m = _SIZE_RE.match(text)
        size = round(float(m.group(1)) * _SIZE_UNITS[m.group(2).upper()]) if m else None
        return (size, None) if size is not None and _in_range(f, size) else (None, need)
    if f.kind == "url" and not text.startswith(("https://", "http://")):
        return None, need
    return (text.lower() if f.kind == "sha256" else text), None


def _from_env(f: Field, text: str) -> tuple[Any, str | None]:
    """環境変数の文字列を、その項目の型に直してから検証する。"""
    raw: Any = text
    if f.kind == "int":
        try:
            raw = int(text)
        except ValueError:
            return None, f"{describe(f)}にしてください"
    elif f.kind == "number":
        try:
            raw = float(text)
        except ValueError:
            return None, f"{describe(f)}にしてください"
    return _check(f, raw)


# ---------------------------------------------------------------------------
# ファイル全体の検証
# ---------------------------------------------------------------------------


def _is_secret_key(key: str) -> bool:
    return bool(_SECRET_KEY_RE.search(key))


def _secret_problem(label: str) -> str:
    return (f"{label}: API キーや接続先 URL などの秘密の値は config/ に書けません。"
            f".env の {' / '.join(SECRET_ENVS)} に書いてください（値はここに表示しません）")


def _suggest(word: str, candidates: list[str]) -> str:
    close = difflib.get_close_matches(word, candidates, n=1, cutoff=0.6)
    return f"（{close[0]} の書き間違いではありませんか）" if close else ""


def _walk(table: Mapping[str, Any], prefix: str, problems: list[str]) -> None:
    """知らない区分・知らない項目・秘密の値を探す（書き間違いを見逃さない）。"""
    for key, value in table.items():
        path = f"{prefix}.{key}" if prefix else key
        label = f"[{prefix}] {key}" if prefix else key
        if _is_secret_key(key):
            problems.append(_secret_problem(label))
        elif path in SECTIONS:
            if isinstance(value, dict):
                _walk(value, path, problems)
            else:
                problems.append(f"[{path}] は区分です。[{path}] の見出しの下に項目を書いてください")
        elif path in FIELDS_BY_ID:
            continue
        elif not prefix:
            owners = [f.section for f in FIELDS if f.key == key]
            if owners:
                problems.append(f"{key}: 項目は区分の下に書いてください（[{owners[0]}] の下）")
            else:
                problems.append(f"[{key}] は知らない区分です{_suggest(key, list(SECTIONS))}")
        else:
            here = [f.key for f in FIELDS if f.section == prefix] + [
                s.rsplit(".", 1)[1] for s in SECTIONS if s.startswith(prefix + ".")]
            problems.append(f"{label} は知らない項目です{_suggest(key, here)}")


def _table(doc: Mapping[str, Any], section: str) -> Mapping[str, Any] | None:
    node: Any = doc
    for part in section.split("."):
        if not isinstance(node, Mapping):
            return None
        node = node.get(part)
    return node if isinstance(node, Mapping) else None


def _cross_checks(v: Mapping[str, Any]) -> list[str]:
    """項目どうしの決まり（どちらかが既に誤りなら、ここでは見ない）。"""
    problems: list[str] = []

    def need(ids: tuple[str, ...], ok: Callable[..., bool], message: str) -> None:
        if all(i in v for i in ids) and not ok(*(v[i] for i in ids)):
            problems.append(message.format(*(_fmt(v[i]) for i in ids)))

    def le(a: float, b: float) -> bool:
        return a <= b

    def lt(a: float, b: float) -> bool:
        return a < b

    need(("safety.move_min_cm", "safety.move_max_cm"), le,
         "[safety] move_min_cm（{0}）は move_max_cm（{1}）以下にしてください")
    need(("safety.rotate_min_deg", "safety.rotate_max_deg"), le,
         "[safety] rotate_min_deg（{0}）は rotate_max_deg（{1}）以下にしてください")
    need(("safety.manual_default_cm", "safety.move_min_cm", "safety.move_max_cm"), lambda d, a, b: a <= d <= b,
         "[safety] manual_default_cm（{0}）は move_min_cm〜move_max_cm（{1}〜{2}）の中にしてください")
    need(("safety.manual_default_deg", "safety.rotate_min_deg", "safety.rotate_max_deg"),
         lambda d, a, b: a <= d <= b,
         "[safety] manual_default_deg（{0}）は rotate_min_deg〜rotate_max_deg（{1}〜{2}）の中にしてください")
    need(("tracking.abort_battery", "tracking.min_battery"), le,
         "[tracking] abort_battery（{0}）は min_battery（{1}）以下にしてください（始められるのに、すぐ止まるため）")
    need(("tracking.min_height_cm", "safety.max_height_cm", "tracking.control.ceiling_margin_cm"),
         lambda lo, hi, m: lo < hi - m,
         "[tracking] min_height_cm（{0}）は [safety] max_height_cm（{1}）から "
         "[tracking.control] ceiling_margin_cm（{2}）を引いた高さより低くしてください")
    need(("tracking.control.fb_min", "tracking.control.fb_max"), le,
         "[tracking.control] fb_min（{0}）は fb_max（{1}）以下にしてください")
    need(("tracking.control.fb_align_start", "tracking.control.fb_align_stop"), lt,
         "[tracking.control] fb_align_start（{0}）は fb_align_stop（{1}）より小さくしてください")
    need(("tello.grounded_height_cm", "tello.airborne_height_cm"), lt,
         "[tello] grounded_height_cm（{0}）は airborne_height_cm（{1}）より小さくしてください")
    need(("timeouts.takeoff_resend_after_s", "timeouts.takeoff_timeout_s"), lt,
         "[timeouts] takeoff_resend_after_s（{0}）は takeoff_timeout_s（{1}）より短くしてください")
    need(("web.telemetry_hz_idle", "web.telemetry_hz_active"), le,
         "[web] telemetry_hz_idle（{0}）は telemetry_hz_active（{1}）以下にしてください")
    need(("llm.max_tokens", "llm.max_tokens_reasoning"), le,
         "[llm] max_tokens（{0}）は max_tokens_reasoning（{1}）以下にしてください（推論のトークンも上限に含まれるため）")
    need(("ui.log_page", "ui.max_events"), le, "[ui] log_page（{0}）は max_events（{1}）以下にしてください")
    return problems


def validate(doc: Mapping[str, Any]) -> tuple[dict[str, Any], list[str]]:
    """config/ の中身を検証する。(項目 id -> 値, 誤りの一覧)。"""
    problems: list[str] = []
    _walk(doc, "", problems)
    values: dict[str, Any] = {}
    missing_sections: list[str] = []
    for f in FIELDS:
        table = _table(doc, f.section)
        if table is None:
            if f.section not in missing_sections:
                missing_sections.append(f.section)
                count = sum(1 for g in FIELDS if g.section == f.section)
                problems.append(f"[{f.section}] の区分がありません（{f.key} など {count} 項目）")
            continue
        if f.key not in table:
            problems.append(f"{f.label} がありません（{describe(f)}）")
            continue
        value, problem = _check(f, table[f.key])
        if problem is None:
            values[f.id] = value
        else:
            problems.append(f"{_is(f.label, problem)}（いま {_show(table[f.key])}）")
    problems += _cross_checks(values)
    return values, problems


def apply_env(values: Mapping[str, Any], environ: Mapping[str, str],
              problems: list[str]) -> tuple[dict[str, Any], tuple[Field, ...]]:
    """環境変数での上書きを当てる（環境変数 > config/）。(上書き後の値, 上書きに使った項目)。

    空の環境変数は「指定なし」として扱う（これまでと同じ）。ただし "" を許す項目（TELLO_LOCAL_IP など）は、
    空にすることで「使わない」と上書きできる。誤りの説明には値を出さない（.env の値を表示しない）。
    """
    out = dict(values)
    used: list[Field] = []
    for f in FIELDS:
        raw = environ.get(f.env) if f.env else None
        if raw is None:
            continue
        text = raw.strip()
        if not text and not f.empty_ok:
            continue
        value, problem = _from_env(f, text)
        if problem is not None:
            problems.append(_is(f"環境変数 {f.env}（設定ファイルの {f.label} を上書き）", problem))
            continue
        out[f.id] = value
        used.append(f)
    return out, tuple(used)


# ---------------------------------------------------------------------------
# 読み込み
# ---------------------------------------------------------------------------


@dataclass(frozen=True, slots=True)
class Loaded:
    path: Path
    files: tuple[Path, ...]  # 読んだ設定ファイル（path が 1 つのファイルなら、そのファイルだけ）
    sources: dict[str, Path]  # 項目 id -> その項目を書いたファイル
    file_values: dict[str, Any]  # 設定ファイルの値（検証済み）
    values: dict[str, Any]  # 環境変数で上書きした後の値
    overrides: tuple[Field, ...]  # 環境変数で上書きした項目


@dataclass(frozen=True, slots=True)
class RawConfig:
    doc: dict[str, Any]  # すべてのファイルをまとめた中身（検証前）
    files: tuple[Path, ...]
    sources: dict[str, Path]  # 項目 id（"tracking.stop.width_ratio" のようにドットで区切る）-> ファイル


def source_label(path: Path) -> str:
    """設定ファイルを、プロジェクトルートからの相対パスで書く（"config/llm.toml"）。ルートの外ならそのまま。"""
    try:
        return path.resolve().relative_to(PROJECT_ROOT).as_posix()
    except ValueError:
        return str(path)


def config_path(environ: Mapping[str, str]) -> Path:
    """TELLO_LLM_CONFIG があればその場所（ディレクトリか 1 つのファイル。相対パスはプロジェクトルートから）、無ければ config/。"""
    raw = (environ.get(CONFIG_ENV) or "").strip()
    if not raw:
        return PROJECT_ROOT / CONFIG_DIR
    path = Path(raw).expanduser()
    return path if path.is_absolute() else PROJECT_ROOT / path


def read_toml(path: Path) -> dict[str, Any]:
    """1 つの TOML ファイルを読む。読めなければ ConfigError（path はそのファイル）。"""
    try:
        data = path.read_bytes()
    except FileNotFoundError:
        raise ConfigError(path, [f"設定ファイルがありません: {path}"]) from None
    except OSError as exc:
        raise ConfigError(path, [f"設定ファイルを読めません: {exc}"]) from None
    try:
        text = data.decode("utf-8-sig")  # メモ帳の「UTF-8（BOM 付き）」でも読めるように
    except UnicodeDecodeError:
        raise ConfigError(path, [f"{path.name}: 設定ファイルは UTF-8 で保存してください"]) from None
    try:
        return tomllib.loads(text)
    except tomllib.TOMLDecodeError as exc:
        where = f"{exc.lineno} 行目 {exc.colno} 文字目" if getattr(exc, "lineno", None) else ""
        detail = getattr(exc, "msg", str(exc))
        raise ConfigError(path, [f"{path.name}: TOML の書き方に誤りがあります（{where}: {detail}）"]) from None


def _merge(into: dict[str, Any], doc: Mapping[str, Any], file: Path, prefix: str,
           sources: dict[str, Path], problems: list[str]) -> None:
    """doc を into に足す。表（区分）は中まで混ぜ、同じ項目が 2 つのファイルにあれば誤りにする。"""
    for key, value in doc.items():
        path = f"{prefix}.{key}" if prefix else key
        if key not in into:
            into[key] = value
            _mark(value, file, path, sources)
            continue
        if isinstance(into[key], dict) and isinstance(value, Mapping):
            _merge(into[key], value, file, path, sources, problems)
            continue
        section, _, name = path.rpartition(".")
        label = f"[{section}] {name}" if section else name
        problems.append(f"{label} が {sources[path].name} と {file.name} の両方にあります。どちらか 1 つにしてください")


def _mark(value: Any, file: Path, path: str, sources: dict[str, Path]) -> None:
    sources[path] = file
    if isinstance(value, Mapping):
        for key, inner in value.items():
            _mark(inner, file, f"{path}.{key}", sources)


def read_config(path: Path, *, from_env: bool = False) -> RawConfig:
    """設定を読む。ディレクトリなら中の *.toml をすべて（ファイル名の順に）読み、区分ごとに 1 つにまとめる。

    同じ区分を 2 つのファイルに分けて書いてもよいが、同じ項目が 2 つのファイルにあれば誤り。
    読めないファイル・書き方の誤りも、すべてのファイルの分を集めてから 1 度に ConfigError にする。
    """
    if not path.exists():
        how = (f"環境変数 {CONFIG_ENV} の指す場所を確かめてください" if from_env
               else f"プロジェクトルートに {CONFIG_DIR}/ を置くか、環境変数 {CONFIG_ENV} で場所を指定してください")
        raise ConfigError(path, [f"設定がありません: {path}。{how}"])
    files = (path,) if not path.is_dir() else tuple(sorted(p for p in path.glob("*.toml") if p.is_file()))
    if not files:
        raise ConfigError(path, [f"{path} に設定ファイル（*.toml）がありません"])
    merged: dict[str, Any] = {}
    sources: dict[str, Path] = {}
    problems: list[str] = []
    for file in files:
        try:
            doc = read_toml(file)
        except ConfigError as exc:
            problems += exc.problems
            continue
        _merge(merged, doc, file, "", sources, problems)
    if problems:
        raise ConfigError(path, problems)
    return RawConfig(merged, files, sources)


def load_config(environ: Mapping[str, str]) -> Loaded:
    """設定を読み、検証し、環境変数の上書きを当てる。誤りがあればすべてまとめて ConfigError。"""
    path = config_path(environ)
    raw = read_config(path, from_env=bool((environ.get(CONFIG_ENV) or "").strip()))
    file_values, problems = validate(raw.doc)
    values, overrides = apply_env(file_values, environ, problems)
    if problems:
        raise ConfigError(path, problems)
    return Loaded(path, raw.files, raw.sources, file_values, values, overrides)
