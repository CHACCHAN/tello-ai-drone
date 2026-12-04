"""設定。値は次の 2 か所からだけ読む（Python には値を書かない）。

- 秘密の値（LLM_BASE_URL / LLM_API_KEY）: プロジェクトルートの .env、または環境変数
- それ以外のすべての設定: プロジェクトルートの config/ の *.toml（環境変数 TELLO_LLM_CONFIG で別のディレクトリ・ファイルも使える）
  接続先・ポート・モデルなど一部の項目は、環境変数でも一時的に上書きできる（環境変数 > config/）。

項目の型と許す範囲は config_schema.py、説明は docs/config.md。読み込みは import した時に 1 回。
誤りがあれば、すべての誤りを集めた ConfigError を出す（main.py が一覧を表示して終了する）。
試験では、import の前に環境変数を置けば上書きできる。
"""

from __future__ import annotations

import os
from dataclasses import dataclass
from pathlib import Path
from typing import Any

from dotenv import load_dotenv

from .config_schema import FIELDS, PROJECT_ROOT, SECRET_ENVS, ConfigError, Field, apply_env, load_config, source_label

# .env を先に読む（既にある環境変数は上書きしない）。どの変数が .env から来たかだけを覚える（値は覚えない）
_ENV_BEFORE_DOTENV = frozenset(os.environ)
load_dotenv(PROJECT_ROOT / ".env", override=False)
_FROM_DOTENV = frozenset(os.environ) - _ENV_BEFORE_DOTENV

_LOADED = load_config(os.environ)
CONFIG_PATH: Path = _LOADED.path
CONFIG_FILES: tuple[Path, ...] = _LOADED.files  # 読んだ設定ファイル（起動時のログ用）

# ---------------------------------------------------------------------------
# config/ の値（import 時に下の _fill() が入れる）。drone.py などは C.MOVE_MAX_CM のように使う。
# 環境変数で上書きできる項目（接続先・ポート・モデル・スレッド数）はここではなく Settings に入る。
# ---------------------------------------------------------------------------

# [llm]
LLM_MAX_RETRIES: int
LLM_TEMPERATURE: float
LLM_MAX_TOKENS: int
LLM_MAX_TOKENS_REASONING: int
LLM_HISTORY_TURNS: int
LLM_VERIFY_ROUNDS: int  # 動いた後に、映像で結果を確かめ直す回数の上限
LLM_IMAGE_WIDTH: int
LLM_IMAGE_JPEG_QUALITY: int
# [guard]
GUARD_PEOPLE: str  # "avoid" / "allow"
GUARD_OBSTACLES: str  # "strict" / "loose"
GUARD_CUSHION: bool  # 機体にクッションが付いている（軽く当たっても安全なことを LLM に伝える）
# [instruction]
MAX_INSTRUCTION_CHARS: int
STOP_PHRASES: tuple[str, ...]
# [tello]
AIRBORNE_HEIGHT_CM: int
GROUNDED_HEIGHT_CM: int
GROUNDED_TOF_CM: int
NO_REPLY_LIMIT: int
# [web]
WS_PING_INTERVAL_S: float
TELEMETRY_HZ_ACTIVE: float
TELEMETRY_HZ_IDLE: float
EVENT_LOG_SIZE: int
# [logging]
LOG_CONSOLE_LEVEL: str
LOG_FILE_LEVEL: str
LOG_FILE: Path
LOG_ROTATION: int  # バイト
LOG_RETENTION: int
LOG_ACCESS: bool
# [safety] LLM がどんな値を返しても、drone.py がこの範囲に必ず収める
MOVE_MIN_CM: int
MOVE_MAX_CM: int
ROTATE_MIN_DEG: int
ROTATE_MAX_DEG: int
MAX_STEPS_PER_INSTRUCTION: int
MAX_HEIGHT_CM: int
MIN_BATTERY_TAKEOFF: int
MIN_BATTERY_FLIP: int
MANUAL_DEFAULT_DEG: int
MANUAL_DEFAULT_CM: int
EMERGENCY_REPEATS: int
EMERGENCY_INTERVAL_S: float
EMERGENCY_LAND_GAP_S: float
RC_ZERO_REPEATS: int
RC_ZERO_INTERVAL_S: float
# [timeouts]
CONNECT_TIMEOUT_S: float
CONNECT_ATTEMPTS: int
STATE_WAIT_S: float
QUERY_TIMEOUT_S: float
MOVE_TIMEOUT_S: float
TAKEOFF_TIMEOUT_S: float
LAND_TIMEOUT_S: float
KEEPALIVE_INTERVAL_S: float
HANDSHAKE_IDLE_S: float
HANDSHAKE_TIMEOUT_S: float
HANDSHAKE_ATTEMPTS: int
TAKEOFF_RESEND_AFTER_S: float
TAKEOFF_SETTLE_S: float
TAKEOFF_SECOND_REPLY_S: float
LAND_ATTEMPTS: int
LAND_CONFIRM_S: float
LAND_RETRY_WAIT_S: float
STATE_CATCHUP_S: float
LINK_LOST_AFTER_S: float
MANUAL_AFTER_CANCEL_S: float
# [video]
VIDEO_STALE_AFTER_S: float
STREAM_JPEG_QUALITY: int
VIDEO_READ_TIMEOUT_S: float
VIDEO_REOPEN_WAIT_S: float
# [tracking]
TRACK_SCORE_MIN: float
TRACK_LOST_FRAMES: int
TRACK_MAX_DURATION_S: float
TRACK_FRAME_TIMEOUT_S: float
TRACK_RC_MAX_HZ: float
TRACK_MIN_BOX_PX: int
TRACK_MIN_BATTERY: int
TRACK_ABORT_BATTERY: int
TRACK_MIN_HEIGHT_CM: int
APPROACH_SNAPSHOT_MAX_AGE_S: float
TRACK_BASELINE_FRAMES: int
RELOCATE_SETTLE_S: float
TRACKER_UPDATE_INTERVAL: int
TRACKER_UPDATE_MIN_SCORE: float
# [tracking.control]
YAW_GAIN: float
YAW_MAX: int
YAW_DEADZONE: float
UD_GAIN: float
UD_MAX: int
UD_DEADZONE: float
FB_MAX: int
FB_MIN: int
FB_SLOW_START: float
FB_ACCEL_PER_S: float
FB_ALIGN_START: float
FB_ALIGN_STOP: float
UD_CEILING_MARGIN_CM: int
CONTROL_MODE: str
DISTANCE_GAIN: float
TTC_S: float
RATE_WINDOW_S: float
# [tracking.follow]
FOLLOW_HOLD: float
FOLLOW_DEADBAND: float
FOLLOW_FB_MAX: int
FOLLOW_BACK_MAX: int
FOLLOW_MAX_DURATION_S: float
FOLLOW_RECHECK_S: float
FOLLOW_RECHECK_IOU: float
FOLLOW_RECHECK_MISSES: int
# [tracking.stop]
STOP_WIDTH_RATIO: float
STOP_AREA_RATIO: float
STOP_GROWTH_RATIO: float
STOP_CONFIRM_FRAMES: int
# [depth]
DEPTH_DANGER_RATIO: float
DEPTH_STALE_S: float
DEPTH_MAX_HZ: float
DEPTH_CENTER_REGION: tuple[float, float, float, float]
DEPTH_NEAR_PROGRESS: float
# [models]
TRACKER_MODEL_URL: str
TRACKER_MODEL_SHA256: str
DEPTH_MODEL_URL: str
DEPTH_MODEL_SHA256: str
MODEL_DOWNLOAD_TIMEOUT_S: float
# [ui]（ブラウザに渡す）
UI_POLL_MS: int
UI_MAX_EVENTS: int
UI_LOG_PAGE: int
UI_LAST_RESULT_SHOWN_S: float
UI_CAPTION_S: float
UI_RECONNECT_S: float
UI_VIDEO_RETRY_S: float


def _fill() -> None:
    """検証済みの値をモジュール変数に入れる。上の宣言とスキーマの食い違い（コードの誤り）はここで見つける。"""
    named = {f.name: f for f in FIELDS if f.name}
    declared = {n for n in __annotations__ if n.isupper() and n not in {"CONFIG_PATH", "CONFIG_FILES"}}
    if named.keys() != declared:
        raise RuntimeError(f"config.py の宣言と config_schema.py が食い違っています: "
                           f"宣言だけ {sorted(declared - named.keys())} / スキーマだけ {sorted(named.keys() - declared)}")
    for name, f in named.items():
        globals()[name] = _LOADED.values[f.id]


_fill()


# ---------------------------------------------------------------------------
# 実行時設定（秘密の値と、環境変数で上書きできる項目）
# ---------------------------------------------------------------------------


@dataclass(frozen=True, slots=True)
class Settings:
    """実行時設定。秘密の値は .env / 環境変数から、それ以外は config/（環境変数があればそちらが優先）から。"""

    llm_base_url: str | None
    llm_api_key: str | None
    llm_model: str
    llm_reasoning_effort: str | None
    llm_timeout_s: float
    tello_host: str
    tello_local_ip: str | None
    web_host: str
    web_port: int
    tracker_model_path: Path
    depth_model_path: Path
    tracker_threads: int
    depth_threads: int

    @property
    def llm_configured(self) -> bool:
        return bool(self.llm_base_url and self.llm_api_key)


def _secret(name: str) -> str | None:
    value = (os.getenv(name) or "").strip()
    return value or None


def _threads(configured: int, share: int, cap: int) -> int:
    """0 は自動: 論理コア数の 1/share を 2〜cap に収める（追尾と深度を同時に動かしても映像のデコードを詰まらせない）。

    share と cap は「自動」の決め方そのもの（追尾 5 と 6、深度 4 と 8）なので設定にはしない。
    """
    return configured if configured > 0 else max(2, min(cap, (os.cpu_count() or 4) // share))


def _resolve_env() -> tuple[dict[str, Any], tuple[Field, ...]]:
    """config/ の値に、いまの環境変数の上書きを当てる（誤りは ConfigError）。"""
    problems: list[str] = []
    values, used = apply_env(_LOADED.file_values, os.environ, problems)
    if problems:
        raise ConfigError(_LOADED.path, problems)
    return values, used


def load_settings() -> Settings:
    """実行時設定を返す。.env を読み直し（既存の環境変数は上書きしない）、環境変数の上書きをいまの値で当てる。"""
    load_dotenv(PROJECT_ROOT / ".env", override=False)
    v, _ = _resolve_env()
    base_url, api_key = (_secret(name) for name in SECRET_ENVS)
    return Settings(
        llm_base_url=base_url,
        llm_api_key=api_key,
        llm_model=v["llm.model"],
        llm_reasoning_effort=v["llm.reasoning_effort"] or None,
        llm_timeout_s=v["llm.timeout_s"],
        tello_host=v["tello.host"],
        tello_local_ip=v["tello.local_ip"] or None,
        web_host=v["web.host"],
        web_port=v["web.port"],
        tracker_model_path=v["models.tracker_path"],
        depth_model_path=v["models.depth_path"],
        tracker_threads=_threads(v["models.tracker_threads"], share=5, cap=6),
        depth_threads=_threads(v["models.depth_threads"], share=4, cap=8),
    )


def override_notes() -> list[str]:
    """環境変数で上書きしている項目の説明（起動時のログ用）。値は出さない。"""
    _, used = _resolve_env()
    return [f"{f.env} は{'環境変数（.env）' if f.env in _FROM_DOTENV else '環境変数'}の値を使います"
            f"（{source_label(_LOADED.sources[f.id])} の {f.label} より優先）" for f in used]


def ui_config() -> dict[str, Any]:
    """ブラウザ（app.js）に渡す値: [ui] のすべてのキー（poll_ms・max_events・log_page・last_result_shown_s・caption_s・
    reconnect_s・video_retry_s）と battery_low_pct。

    battery_low_pct は電池の数に「残り少ない」を付ける境目。接近を始められない境目（[tracking] min_battery）と同じにする。
    """
    values = {f.key: _LOADED.values[f.id] for f in FIELDS if f.section == "ui"}
    return values | {"battery_low_pct": _LOADED.values["tracking.min_battery"]}
