"""Flask Blueprint: 操作画面・API・MJPEG ストリーミング・追尾のテレメトリー (WebSocket)。"""

from __future__ import annotations

import json
import threading
import time
from collections import deque
from collections.abc import Iterator
from dataclasses import replace
from typing import Any

import numpy as np
from flask import Blueprint, Response, jsonify, render_template, request
from flask_sock import Sock
from loguru import logger

from . import config as C
from .drone import MOVE_ACTIONS, ROTATE_ACTIONS, TARGET_ACTIONS, DroneController, Snapshot, StepResult
from .llm_agent import VERIFY_PROMPT, AgentPlan, LLMAgent, LLMError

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
        # 接近・追従は、成功でも始めなかった訳（枠が大きすぎる など）があれば書く（LLM が確かめで続きを決める）
        if r.note and (r.status != "ok" or (r.action in TARGET_ACTIONS and not r.tracking_started)):
            text += f"（{r.note}）"
        parts.append(text)
    return "、".join(parts) or "コマンドなし"


# 動いた後に、映像で結果を確かめ直す操作（離陸・着陸・停止・宙返り・会話だけの時は確かめない）
_CHECKED_ACTIONS = MOVE_ACTIONS | ROTATE_ACTIONS | {"approach_target", "follow_target"}


def _iou(a: tuple[float, float, float, float], b: tuple[float, float, float, float]) -> float:
    """2 つの枠 (x, y, w, h) の重なり（Intersection over Union）。"""
    ix = max(0.0, min(a[0] + a[2], b[0] + b[2]) - max(a[0], b[0]))
    iy = max(0.0, min(a[1] + a[3], b[1] + b[3]) - max(a[1], b[1]))
    inter = ix * iy
    union = a[2] * a[3] + b[2] * b[3] - inter
    return inter / union if union > 0 else 0.0


def _log_thinking(plan: Any) -> None:
    """AI の考えと返事をログに残す（断った訳を後から読めるように。画面の記録は再起動で消える）。"""
    logger.info("AI の考え: {} ／ 返事: {}", plan.thought or "-", plan.reply or "-")


def _needs_check(results: list[StepResult]) -> bool:
    return C.LLM_VERIFY_ROUNDS > 0 and any(r.status == "ok" and r.action in _CHECKED_ACTIONS for r in results)


def create_blueprint(drone: DroneController, agent: LLMAgent, events: EventLog) -> Blueprint:
    bp = Blueprint("tello", __name__)
    sock = Sock()
    instruct_lock = threading.Lock()  # 指示は 1 件ずつ処理する（計画の混線を防ぐ）
    watchers = {"count": 0}
    watchers_lock = threading.Lock()
    # 指示の番号。新しい指示が来たら増え、前の指示の確かめ直しをやめさせる。verifying は確かめ直しで考えている間 True
    turn = {"n": 0, "verifying": False}

    def wait_until_still(epoch: int, my_turn: int) -> bool:
        """機体の動き（接近を含む）が終わるまで待つ。停止・緊急操作・新しい指示があれば False。"""
        # 接近・追従の長い方の上限 + 操作 1 回分
        deadline = time.monotonic() + max(C.TRACK_MAX_DURATION_S, C.FOLLOW_MAX_DURATION_S) + C.MOVE_TIMEOUT_S
        while time.monotonic() < deadline:
            if drone.epoch != epoch or turn["n"] != my_turn:
                return False
            current = drone.status()
            if current["control"] == "idle" and not current["executing"]:
                time.sleep(C.RELOCATE_SETTLE_S)  # 揺れが収まってから見る
                return drone.epoch == epoch and turn["n"] == my_turn
            time.sleep(0.2)  # 様子を見に行く間隔（内部の作り）
        return False

    def think(text: str, *, remember: bool = True) -> tuple[AgentPlan, Snapshot]:
        """LLM にまず映像なしで聞き、LLM が映像を見たいと言った時（look）だけ、最新の映像を付けて聞き直す。

        返す Snapshot は LLM が見た 1 枚。見ていない時は画像を外す（見ていない画像の枠で接近を始めない）。
        """
        snap = drone.llm_snapshot()
        started = time.monotonic()
        plan = agent.plan(text, None, snap.state, can_look=snap.jpeg is not None, remember=remember)
        if not plan.look:
            return plan, replace(snap, jpeg=None, frame=None)
        logger.info("AI が映像を見ると決めました ({:.1f}s): {}", time.monotonic() - started, plan.thought or "-")
        snap = drone.llm_snapshot()  # 見ると決めた時の、いちばん新しい映像
        return agent.plan(text, snap.jpeg, snap.state, remember=remember), snap

    def verify_loop(instruction: str, epoch: int, my_turn: int, outcome: str) -> None:
        """動いた後、LLM に「指示どおりになったか」を確かめさせ、足りなければ続きを実行する（映像を見るかは LLM が決める）。"""
        for round_no in range(1, C.LLM_VERIFY_ROUNDS + 1):
            if not wait_until_still(epoch, my_turn):
                return
            if not instruct_lock.acquire(blocking=False):
                return  # 別の指示を処理している
            try:
                if drone.epoch != epoch or turn["n"] != my_turn:
                    return
                last = (drone.status().get("tracking") or {}).get("last")
                if last and last.get("message"):
                    outcome = f"{outcome}。接近の結果: {last['message']}"
                prompt = VERIFY_PROMPT.format(round=round_no, rounds=C.LLM_VERIFY_ROUNDS, instruction=instruction,
                                              outcome=outcome)
                events.add("system", f"結果を確かめています（{round_no}/{C.LLM_VERIFY_ROUNDS}）")
                turn["verifying"] = True
                started = time.monotonic()
                try:
                    plan, snap = think(prompt, remember=False)
                except LLMError as exc:
                    logger.warning("結果の確かめで LLM エラー ({:.1f}s): {}", time.monotonic() - started, exc)
                    events.add("error", f"結果を確かめられませんでした: {exc}")
                    return
                finally:
                    turn["verifying"] = False
                commands = [c for c in plan.command_dicts() if c.get("action") != "none"]
                logger.info("結果の確かめ {}/{} ({:.1f}s): {}", round_no, C.LLM_VERIFY_ROUNDS, time.monotonic() - started,
                            json.dumps(commands, ensure_ascii=False))
                _log_thinking(plan)
                if drone.epoch != epoch or turn["n"] != my_turn:
                    return  # 考えている間に止められた・新しい指示が来た
                if plan.thought:
                    events.add("thought", plan.thought, image=snap.jpeg is not None, check=True)
                events.add("reply", plan.reply or ("できました。" if not commands else "続けます。"), check=True)
                if not commands:
                    # 指示どおりになった（または判断できない）。確かめは記憶に残さないので、結果に書いておく
                    agent.record_outcome(f"{outcome}。確かめた結果: {plan.reply}")
                    return
                results = drone.execute(commands, epoch, snapshot=snap, relocate=relocate,
                                        watched=lambda: watchers["count"] > 0)
                outcome = _summarize(results)
                logger.info("確かめの後の実行結果: {}", outcome)
                agent.record_outcome(f"確かめた後に足した操作: {outcome}（{plan.reply}）")
                start_follow_check(results, epoch)
                if not _needs_check(results):
                    return
            finally:
                instruct_lock.release()

    def start_follow_check(results: list[StepResult], epoch: int) -> None:
        """追従を始めたら、LLM が定期的に目標の枠を見直すスレッドを起こす。"""
        if C.FOLLOW_RECHECK_S <= 0:
            return
        if any(r.action == "follow_target" and r.tracking_started for r in results):
            threading.Thread(target=follow_check_safely, args=(epoch,), name="follow-check", daemon=True).start()

    def follow_check_safely(epoch: int) -> None:
        try:
            follow_check(epoch)
        except Exception:  # noqa: BLE001 - 見直しが止まっても、追従そのもの（見失い・時間の上限）は止まる
            logger.exception("追従の見直しで例外")

    def follow_check(epoch: int) -> None:
        """追従中、FOLLOW_RECHECK_S 秒ごとに、いまの映像で LLM に目標を探してもらい、追尾の枠と比べる。

        重なりが FOLLOW_RECHECK_IOU 未満なら LLM の枠で追尾を掛け直す（追尾が別の物に移ったまま追い続けない）。
        見つからない回が FOLLOW_RECHECK_MISSES 回続いたら、追従をやめてホバリングする（その後は操作の後の確認が見直す）。
        """
        first = drone.follow_state()
        if first is None:
            return
        run_id, label, misses = first["run_id"], first["label"], 0
        while True:
            time.sleep(C.FOLLOW_RECHECK_S)
            state = drone.follow_state()
            if drone.epoch != epoch or state is None or state["run_id"] != run_id:
                return
            snap = drone.llm_snapshot()
            tracked = (drone.follow_state() or {}).get("box")  # 映像を取ったのとほぼ同じ時の追尾の枠
            if snap.jpeg is None or snap.frame is None or tracked is None:
                continue
            started = time.monotonic()
            try:
                found = agent.locate(label, snap.jpeg)
            except LLMError as exc:
                logger.warning("追従の見直しで LLM エラー ({:.1f}s): {}", time.monotonic() - started, exc)
                continue
            state = drone.follow_state()
            if drone.epoch != epoch or state is None or state["run_id"] != run_id:
                return  # 考えている間に止められた
            if found is None:
                misses += 1
                logger.info("追従の見直し ({:.1f}s): {} が見つかりません（{}/{}）", time.monotonic() - started, label,
                            misses, C.FOLLOW_RECHECK_MISSES)
                if misses >= C.FOLLOW_RECHECK_MISSES:
                    drone.stop_tracking(f"「{label}」が映像に見当たらないため、追従をやめてホバリングします")
                    return
                continue
            misses = 0
            ymin, xmin, ymax, xmax = found
            iou = _iou((xmin / 1000, ymin / 1000, (xmax - xmin) / 1000, (ymax - ymin) / 1000), tracked)
            logger.info("追従の見直し ({:.1f}s): {} 重なり {:.2f}", time.monotonic() - started, label, iou)
            if iou < C.FOLLOW_RECHECK_IOU and drone.relock_target(run_id, snap.frame, found):
                events.add("system", f"「{label}」の枠を、いまの映像で掛け直しました")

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

        turn["n"] += 1  # 前の指示の確かめ直しをやめさせる
        my_turn = turn["n"]
        acquired = instruct_lock.acquire(blocking=False)
        if not acquired and turn["verifying"]:
            # 確かめ直しで考えている最中（機体は止まっている）: その答えは捨てられるので、終わるのを待ってから処理する
            acquired = instruct_lock.acquire(timeout=agent.timeout_s)
        if not acquired:
            # 前の指示を考えている・実行している最中: 止めてほしい発話かを LLM に聞き、そうなら止める
            return interrupt(text, source)

        try:
            epoch = drone.epoch  # 推論中に緊急着陸されたら、この計画は実行しない
            events.add("user", text, source=source)
            state = drone.status()
            logger.info("指示 ({}): {}  [接続 {}, 飛行 {}, link {}, 制御 {}]", source, text, state.get("connection"),
                        state.get("flying"), state.get("link"), state.get("control"))
            started = time.monotonic()
            try:
                plan, snap = think(text)
            except LLMError as exc:
                logger.warning("LLM エラー ({:.1f}s): {}", time.monotonic() - started, exc)
                events.add("error", str(exc))
                return jsonify(ok=False, error=str(exc)), 502
            image = snap.jpeg
            logger.info("LLM 計画 ({:.1f}s, 映像 {}): {}", time.monotonic() - started, "見た" if image else "見ていない",
                        json.dumps(plan.command_dicts(), ensure_ascii=False))
            _log_thinking(plan)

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
            start_follow_check(results, epoch)
            if _needs_check(results):
                # 動きが終わってから、結果を確かめ直す（この応答は先に返す。接近は裏で続いている）
                threading.Thread(target=verify_loop, args=(text, epoch, my_turn, summary), name="verify",
                                 daemon=True).start()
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

    def interrupt(text: str, source: str) -> Response | tuple[Response, int]:
        """前の指示の処理中に届いた発話: 止めてほしい発話かを LLM に判断させ、そうならその場で止める。

        決まった言葉では判断しない（言い方を変えても止められるように）。止めると計画のエポックが変わるので、
        考え中・実行中の計画は取り消される。止める発話でなければ、前の指示が終わるまで受け付けない（409）。
        """
        events.add("user", text, source=source)
        started = time.monotonic()
        try:
            stop, reply = agent.judge_stop(text)
        except LLMError as exc:
            logger.warning("処理中の発話の判断で LLM エラー ({:.1f}s): {}", time.monotonic() - started, exc)
            events.add("error", f"止めるかどうかを判断できませんでした: {exc}")
            return jsonify(ok=False, error=f"止めるかどうかを判断できませんでした: {exc}"), 502
        logger.info("処理中の発話 ({}, {:.1f}s): {} -> {}", source, time.monotonic() - started, text,
                    "止める" if stop else "止めない")
        if not stop:
            events.add("system", "前の指示を処理中のため、この指示は受け付けませんでした")
            return jsonify(ok=False, error="前の指示を処理中です。少し待ってからもう一度どうぞ"), 409
        stopped = drone.stop_motion(f"「{text}」により接近をやめ、ホバリングします")
        if not stopped.get("ok"):
            reply = stopped.get("message", "")
        reply = reply or "止まります。"
        events.add("reply", reply)
        return jsonify(ok=True, reply=reply, thought="前の指示の処理中に、止めてほしいという発話だと判断したので、止めました。",
                       used_image=False, results=[], rejected=[], stopped=stopped)

    @bp.app_errorhandler(500)
    def internal_error(exc: Exception) -> Response | tuple[Response, int]:
        if request.path.startswith("/api/"):
            return jsonify(ok=False, error="サーバー内部エラーが発生しました"), 500
        return Response("Internal Server Error", status=500)

    return bp
