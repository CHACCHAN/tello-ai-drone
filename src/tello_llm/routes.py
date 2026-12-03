"""Flask Blueprint: 操作画面・API・MJPEG ストリーミング・追尾のテレメトリー (WebSocket)。"""

from __future__ import annotations

import json
import re
import threading
import time
from collections import deque
from collections.abc import Iterable, Iterator
from typing import Any

import numpy as np
from flask import Blueprint, Response, jsonify, render_template, request
from flask_sock import Sock
from loguru import logger

from . import config as C
from .drone import DroneController, StepResult
from .llm_agent import LLMAgent, LLMError


def stop_words_pattern(phrases: Iterable[str]) -> re.Pattern[str]:
    """止める言葉の一覧（config.toml の [instruction] stop_words）から、どれかを含めば当たる正規表現を作る。

    英字の語は単語として一致させる（"stop" は "stopwatch" に当たらない）。大文字・小文字は区別しない。
    ひらがなで始まる語は、直前が漢字なら当てない（「まって」は「始まって」「集まって」に当たらない。
    「ちょっとまって」には当たる）。カタカナで始まる語は、直前がカタカナなら当てない（「ノンストップ」）。
    """
    parts = []
    for phrase in phrases:
        part = re.escape(phrase)
        if phrase.isascii():
            part = (r"\b" if re.match(r"\w", phrase) else "") + part + (r"\b" if re.search(r"\w$", phrase) else "")
        elif re.match(r"[ぁ-ゖ]", phrase):
            part = r"(?<![㐀-鿿々〆])" + part
        elif re.match(r"[ァ-ヺ]", phrase):
            part = r"(?<![ァ-ヺー])" + part
        parts.append(part)
    return re.compile("|".join(parts), re.IGNORECASE)


# 「止まって」などは LLM を待たずにその場で止める（追尾中・操作中・考え中の時だけ）
STOP_WORDS = stop_words_pattern(C.STOP_PHRASES)

STATUS_JA = {"ok": "成功", "skipped": "スキップ", "rejected": "却下", "aborted": "キャンセル", "error": "失敗"}


class EventLog:
    """UI のログパネルに流すイベントのリングバッファ（スレッドセーフ）。"""

    def __init__(self, maxlen: int | None = None) -> None:
        self._events: deque[dict[str, Any]] = deque(maxlen=C.EVENT_LOG_SIZE if maxlen is None else maxlen)
        self._lock = threading.Lock()
        self._last_id = 0

    def add(self, kind: str, message: str, **data: Any) -> dict[str, Any]:
        with self._lock:
            self._last_id += 1
            event = {"id": self._last_id, "ts": time.time(), "kind": kind, "message": message, "data": data}
            self._events.append(event)
            return event

    def since(self, after_id: int) -> tuple[int, list[dict[str, Any]]]:
        with self._lock:
            return self._last_id, [e for e in self._events if e["id"] > after_id]


def _is_stop_message(message: str | bytes) -> bool:
    """WebSocket で届いた文が {"type": "stop"} か。読めない文は無視する（例外で接続を切らない）。"""
    try:
        payload = json.loads(message)
    except (TypeError, ValueError):
        return False
    return isinstance(payload, dict) and payload.get("type") == "stop"


def _summarize(results: list[StepResult]) -> str:
    parts = []
    for r in results:
        text = f"{r.label}={STATUS_JA.get(r.status, r.status)}"
        if r.status != "ok" and r.note:
            text += f"（{r.note}）"
        parts.append(text)
    return "、".join(parts) or "コマンドなし"


def create_blueprint(drone: DroneController, agent: LLMAgent, events: EventLog) -> Blueprint:
    bp = Blueprint("tello", __name__)
    sock = Sock()
    instruct_lock = threading.Lock()  # 指示は 1 件ずつ処理する（計画の混線を防ぐ）
    watchers = {"count": 0}
    watchers_lock = threading.Lock()

    def relocate(label: str) -> tuple[tuple[int, int, int, int], np.ndarray, int] | None:
        """離陸・移動の後に接近する時: いまの映像で、LLM に目標を探し直してもらう。"""
        time.sleep(C.RELOCATE_SETTLE_S)
        snap = drone.llm_snapshot()
        if snap.jpeg is None or snap.frame is None:
            return None
        events.add("system", f"いまの映像で「{label}」を探し直しています…")
        started = time.monotonic()
        try:
            box = agent.locate(label, snap.jpeg)
        except LLMError as exc:
            logger.warning("目標の探し直しに失敗 ({:.1f}s): {}", time.monotonic() - started, exc)
            return None
        logger.info("目標の探し直し ({:.1f}s): {} -> {}", time.monotonic() - started, label, box)
        return (box, snap.frame, snap.frame_seq) if box else None

    @bp.get("/")
    def index() -> str:
        limits = {
            "move": f"{C.MOVE_MIN_CM}〜{C.MOVE_MAX_CM} cm",
            "rotate": f"{C.ROTATE_MIN_DEG}〜{C.ROTATE_MAX_DEG}°",
            "steps": C.MAX_STEPS_PER_INSTRUCTION,
            "height": C.MAX_HEIGHT_CM,
            "stop_width": f"画面の {C.STOP_WIDTH_RATIO:.0%}",
            "stop_growth": f"始めの {C.STOP_GROWTH_RATIO:g} 倍",
            "instruction_chars": C.MAX_INSTRUCTION_CHARS,  # 字の欄の maxlength（/api/instruct も同じ長さで切る）
        }
        return render_template("index.html", model=agent.model, llm_available=agent.available, limits=limits,
                               ui_config=C.ui_config())

    @bp.get("/video_feed")
    def video_feed() -> Response:
        def generate() -> Iterator[bytes]:
            seq = -1
            while True:
                seq, jpeg = drone.next_stream_jpeg(seq)
                if jpeg is None:
                    continue
                yield (
                    b"--frame\r\nContent-Type: image/jpeg\r\nContent-Length: "
                    + str(len(jpeg)).encode()
                    + b"\r\n\r\n"
                    + jpeg
                    + b"\r\n"
                )

        return Response(
            generate(),
            mimetype="multipart/x-mixed-replace; boundary=frame",
            headers={"Cache-Control": "no-store, no-cache, must-revalidate", "Pragma": "no-cache"},
        )

    @bp.get("/api/status")
    def status() -> Response:
        after = request.args.get("after", default=0, type=int)
        last_id, new_events = events.since(after)
        return jsonify(
            drone=drone.status(),
            agent={"model": agent.model, "available": agent.available, "busy": instruct_lock.locked()},
            events=new_events,
            last_id=last_id,
        )

    @bp.post("/api/connect")
    def connect() -> tuple[Response, int]:
        started = drone.connect()
        return jsonify(ok=True, started=started, drone=drone.status()), 202

    @bp.post("/api/land")
    def land() -> Response:
        """緊急着陸。LLM・指示キューを待たずに即実行する。"""
        return jsonify(drone.emergency_land())

    @bp.post("/api/stop")
    def stop() -> Response:
        """その場で停止（ホバリング）。追尾を解除し、実行待ちの計画も破棄する。LLM を待たない。"""
        return jsonify(drone.stop_motion("停止ボタンにより接近をやめ、ホバリングします"))

    @sock.route("/ws/telemetry", bp=bp)
    def telemetry(ws: Any) -> None:
        """オーバーレイ用の追尾テレメトリー。接続が切れた時、ほかに画面が無ければ追尾を止めてホバリングさせる。"""
        with watchers_lock:
            watchers["count"] += 1
        try:
            while True:
                data = drone.telemetry()
                ws.send(json.dumps(data, ensure_ascii=False))
                active = data["control"] != "idle"
                message = ws.receive(timeout=1.0 / (C.TELEMETRY_HZ_ACTIVE if active else C.TELEMETRY_HZ_IDLE))
                if message and _is_stop_message(message):
                    drone.stop_motion("停止ボタンにより接近をやめ、ホバリングします")
        finally:
            with watchers_lock:
                watchers["count"] -= 1
                remaining = watchers["count"]
            if remaining == 0:
                drone.stop_tracking("Web 画面との接続が切れたため、接近をやめてホバリングします")

    @bp.post("/api/emergency_stop")
    def emergency_stop() -> Response | tuple[Response, int]:
        """モーター即時停止（機体は落下する）。誤操作防止のため confirm: true が必須。"""
        body = request.get_json(silent=True) or {}
        if body.get("confirm") is not True:
            return jsonify(ok=False, message="confirm: true が必要です"), 400
        return jsonify(drone.emergency_stop())

    @bp.post("/api/instruct")
    def instruct() -> Response | tuple[Response, int]:
        body = request.get_json(silent=True) or {}
        text = str(body.get("text") or "").strip()[:C.MAX_INSTRUCTION_CHARS]
        source = "voice" if body.get("source") == "voice" else "text"
        if not text:
            return jsonify(ok=False, error="指示が空です"), 400
        if not agent.available:
            return jsonify(ok=False, error="LLM が設定されていません（.env を確認してください）"), 503

        # 「止まって」: 何かが動いている（追尾・操作・考え中）なら、LLM を待たずにその場で止める
        local_stop = None
        if STOP_WORDS.search(text):
            current = drone.status()
            if current["control"] != "idle" or current["executing"] or instruct_lock.locked():
                local_stop = drone.stop_motion(f"「{text}」により接近をやめ、ホバリングします")
                logger.info("停止の言葉 ({}): {} -> {}", source, text, local_stop.get("message"))

        if not instruct_lock.acquire(blocking=False):
            if local_stop is not None:  # 考え中の計画は破棄済み。LLM を待たずに返す
                events.add("user", text, source=source)
                reply = "止まります。" if local_stop.get("ok") else local_stop.get("message", "")
                events.add("reply", reply)
                return jsonify(ok=True, reply=reply, thought="停止の言葉を受け取ったため、AI の判断を待たずに止めました。",
                               used_image=False, results=[], rejected=[], local_stop=local_stop)
            return jsonify(ok=False, error="前の指示を処理中です。少し待ってからもう一度どうぞ"), 409

        try:
            epoch = drone.epoch  # 推論中に緊急着陸されたら、この計画は実行しない
            events.add("user", text, source=source)
            snap = drone.llm_snapshot()
            image, state = snap.jpeg, snap.state
            logger.info("指示 ({}): {}  [画像 {}, 接続 {}, 飛行 {}, link {}, 制御 {}]", source, text,
                     "あり" if image else "なし", state.get("connection"), state.get("flying"), state.get("link"),
                     state.get("control"))
            started = time.monotonic()
            try:
                plan = agent.plan(text, image, state)
            except LLMError as exc:
                logger.warning("LLM エラー ({:.1f}s): {}", time.monotonic() - started, exc)
                events.add("error", str(exc))
                return jsonify(ok=False, error=str(exc)), 502
            logger.info("LLM 計画 ({:.1f}s): {}", time.monotonic() - started,
                     json.dumps(plan.command_dicts(), ensure_ascii=False))

            if plan.thought:
                events.add("thought", plan.thought, image=image is not None)
            if plan.reply:
                events.add("reply", plan.reply)
            for item in plan.rejected:
                raw = json.dumps(item["command"], ensure_ascii=False)[:120]  # 記録に出す長さ（表示用）
                events.add("warn", f"形式が不正なコマンドを破棄しました: {raw}（{item['reason']}）")

            # 操作画面（WebSocket）が 1 つも開いていない時は、接近を始めない（閉じると止まる仕組みが効かないため）
            results = drone.execute(plan.command_dicts(), epoch, snapshot=snap, relocate=relocate,
                                    watched=lambda: watchers["count"] > 0)
            summary = _summarize(results)
            logger.info("実行結果: {}", summary)
            agent.record_outcome(summary)
            return jsonify(
                ok=True,
                thought=plan.thought,
                reply=plan.reply,
                used_image=image is not None,
                results=[r.to_dict() for r in results],
                rejected=plan.rejected,
            )
        finally:
            instruct_lock.release()

    @bp.app_errorhandler(500)
    def internal_error(exc: Exception) -> Response | tuple[Response, int]:
        if request.path.startswith("/api/"):
            return jsonify(ok=False, error="サーバー内部エラーが発生しました"), 500
        return Response("Internal Server Error", status=500)

    return bp
