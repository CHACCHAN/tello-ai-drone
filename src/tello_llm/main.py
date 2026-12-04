"""アプリケーションのエントリーポイント。

    .\\uv.exe run tello-llm

設定（config/・.env）は、このモジュールの関数の中で初めて読む。設定に誤りがあれば、
main() がその一覧を表示して終了する（トレースバックは出さない）。そのため、設定を読むモジュール
（config・drone・routes など）は、ここでは関数の中で import する。
"""

from __future__ import annotations

import inspect
import logging
import re
import socket
import sys
from pathlib import Path
from typing import TYPE_CHECKING

from loguru import logger

from .config_schema import ConfigError

if TYPE_CHECKING:
    from flask import Flask

    from .config import Settings

# 記録の形。コンソールは時刻・重さ・モジュール、ファイルはスレッド名も残す（以前の logging と同じ並び）
_CONSOLE_FORMAT = ("<green>{time:YYYY-MM-DD HH:mm:ss,SSS}</green> <level>{level: <7}</level> "
                   "<cyan>{name}</cyan>: <level>{message}</level>")
_FILE_FORMAT = "{time:YYYY-MM-DD HH:mm:ss,SSS} {level: <7} {thread.name} {name}: {message}"
# 量が多い・秘密を含みうるライブラリは警告だけにする（httpx は INFO で LLM の接続先 URL を記録するため）
_QUIET_LIBRARIES = ("httpx", "httpx2", "httpcore", "openai", "djitellopy", "libav")
_ANSI_RE = re.compile(r"\x1b\[[0-9;]*[A-Za-z]")  # werkzeug は colorama があると色の符号を付ける


class InterceptHandler(logging.Handler):
    """標準の logging（werkzeug・Flask・djitellopy など）の記録を Loguru に流す（Loguru の説明書の作り方）。"""

    def emit(self, record: logging.LogRecord) -> None:
        try:
            level: str | int = logger.level(record.levelname).name
        except ValueError:
            level = record.levelno
        # 記録した元の場所（logging の中を飛ばした呼び出し元）を探し、Loguru の {name} をそこにする
        frame, depth = inspect.currentframe(), 0
        while frame:
            filename = frame.f_code.co_filename
            is_logging = filename == logging.__file__
            is_frozen = "importlib" in filename and "_bootstrap" in filename
            if depth > 0 and not (is_logging or is_frozen):
                break
            frame = frame.f_back
            depth += 1
        # 引数を渡さないので、文中の { } は書式として読まれない
        logger.opt(depth=depth, exception=record.exc_info).log(level, _ANSI_RE.sub("", record.getMessage()))


def _console_filter(record: dict) -> bool:
    """werkzeug のアクセス記録（INFO）はファイルにだけ残し、コンソールには出さない。"""
    return not (record["name"].startswith("werkzeug") and record["level"].no < logger.level("WARNING").no)


def create_app(settings: Settings | None = None) -> Flask:
    from flask import Flask

    from . import config as C
    from .drone import DroneController
    from .llm_agent import LLMAgent
    from .routes import EventLog, create_blueprint

    settings = settings or C.load_settings()
    events = EventLog()
    drone = DroneController(settings, on_event=events.add)
    agent = LLMAgent(settings)

    app = Flask("tello_llm")  # templates/ と static/ はパッケージ内
    app.json.ensure_ascii = False  # type: ignore[attr-defined]
    # WebSocket: 応答の無い画面（スリープ・回線断）を定期的な ping で見つけて切る → 追尾を止める
    app.config["SOCK_SERVER_OPTIONS"] = {"ping_interval": C.WS_PING_INTERVAL_S}
    app.register_blueprint(create_blueprint(drone, agent, events))
    app.extensions["tello_llm"] = {"settings": settings, "drone": drone, "agent": agent, "events": events}

    if agent.available:
        events.add("system", "サーバーを起動しました")
    else:
        events.add("error", "LLM が未設定です。.env に LLM_BASE_URL と LLM_API_KEY を定義してください。")
    return app


def _safe_streams() -> None:
    """パイプ出力時（cp932 など）に表示できない文字があってもログで落ちないようにする。"""
    for stream in (sys.stdout, sys.stderr):
        if hasattr(stream, "reconfigure"):
            stream.reconfigure(errors="replace")


def _setup_logging() -> Path:
    """記録の出し先（Loguru）を整える。値は config/app.toml の [logging]。何度呼んでも出し先は 2 つのまま。

    - コンソール（stderr）: console_level 以上。werkzeug のアクセス記録は出さない
    - ファイル: file_level 以上（既定は本アプリの DEBUG = コマンド送受信まで）。rotation の大きさで次のファイルへ移り、
      古いファイルを retention 個残す
    - 標準の logging（ライブラリ）は InterceptHandler で同じ出し先へ流す。ライブラリは INFO まで
    - diagnose=False: 例外の記録に変数の値を出さない（API キーなどを記録に残さない）
    """
    from . import config as C

    _safe_streams()
    logger.remove()
    # 色の符号は画面（端末）の時だけ。ファイルやパイプに流す時は付けない
    # （Loguru は Windows で TERM があると色を付けるため。端末なら Loguru の判断に任せる）
    colorize = None if sys.stderr.isatty() else False
    logger.add(sys.stderr, level=C.LOG_CONSOLE_LEVEL, format=_CONSOLE_FORMAT, filter=_console_filter,
               colorize=colorize, backtrace=False, diagnose=False)
    log_path = C.LOG_FILE
    log_path.parent.mkdir(parents=True, exist_ok=True)
    logger.add(log_path, level=C.LOG_FILE_LEVEL, format=_FILE_FORMAT, rotation=C.LOG_ROTATION,
               retention=C.LOG_RETENTION, encoding="utf-8", backtrace=False, diagnose=False)
    logger.enable("tello_llm")  # __init__.py で止めてある本アプリの記録を出す

    logging.basicConfig(handlers=[InterceptHandler()], level=logging.INFO, force=True)
    for name in list(logging.root.manager.loggerDict):  # 先に読み込んだライブラリが自分で付けた出し先を外す
        std = logging.getLogger(name)
        std.handlers.clear()
        std.propagate = True
    for name in _QUIET_LIBRARIES:
        logging.getLogger(name).setLevel(logging.WARNING)
    logging.getLogger("werkzeug").setLevel(logging.INFO if C.LOG_ACCESS else logging.WARNING)
    return log_path


def _already_running(host: str, port: int) -> bool:
    """同じポートで、もうアプリが待ち受けているか。

    Windows では同じポートを 2 つのプロセスが待ち受けられてしまい、画面の操作がどちらに届くか定まらない
    （2026-12-04 に 2 つ同時に動き、両方が機体に問い合わせを送り、記録も混ざった）。
    """
    target = "127.0.0.1" if host in {"", "0.0.0.0"} else host
    try:
        with socket.create_connection((target, port), timeout=0.5):  # 確かめるだけの待ち（内部の作り）
            return True
    except OSError:
        return False


def main() -> None:
    _safe_streams()
    try:
        from . import config as C

        settings = C.load_settings()
        notes = C.override_notes()
    except ConfigError as exc:
        print(exc.report(), file=sys.stderr, flush=True)
        sys.exit(2)

    log_path = _setup_logging()
    logger.info("ログファイル: {}", log_path)
    logger.info("設定: {}（{}）", C.CONFIG_PATH, "・".join(f.name for f in C.CONFIG_FILES))
    for note in notes:  # 環境変数で上書きしている項目（値は出さない）
        logger.info(note)

    if _already_running(settings.web_host, settings.web_port):
        logger.error("ポート {} で、もう AI.dro が動いています。2 つ同時には動かせないので終了します"
                     "（前のウィンドウを Ctrl+C で止めてから起動してください）", settings.web_port)
        sys.exit(3)

    app = create_app(settings)
    drone = app.extensions["tello_llm"]["drone"]

    shown_host = "localhost" if settings.web_host in {"127.0.0.1", "0.0.0.0", ""} else settings.web_host
    logger.info("Web UI: http://{}:{}  (Ctrl+C で終了。飛行中なら着陸してから終了します)", shown_host, settings.web_port)
    logger.info("Tello: {}  local bind: {}  LLM model: {}", settings.tello_host,
             settings.tello_local_ip or "(全インターフェース)", settings.llm_model)
    try:
        # use_reloader=False: 2 重起動すると UDP ポートが衝突するため
        app.run(host=settings.web_host, port=settings.web_port, threaded=True, debug=False, use_reloader=False)
    finally:
        drone.shutdown()


if __name__ == "__main__":
    main()
