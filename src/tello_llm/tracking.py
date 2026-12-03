"""視覚サーボ: LLM がロックした目標へ、rc 指令で連続的に近づき、停止ラインの手前で止まる。

    LLM（1 回だけ）: 目標の枠を決める
        │
        ▼
    追尾ループ（新しいフレームごと、20〜30Hz）: MixFormerV2-S で枠を更新 → 4 軸の速度を計算 → rc a b c d
    深度ワーカー（別スレッド、DEPTH_MAX_HZ まで）: Depth Anything V2 Small で目標の枠と画面中央の「近さ」を測る

止まる条件（どれか 1 つで rc 0 0 0 0 を送り、待機に戻る）:
- 枠が停止ライン（幅 STOP_WIDTH_RATIO または面積 STOP_AREA_RATIO。値は config.toml）に達した
- 枠が追尾開始時の STOP_GROWTH_RATIO 倍の大きさになった（細い物で停止ラインに届く前にぶつからない）
- 深度が開始時の DEPTH_DANGER_RATIO 倍に達した（目標・前方の物に近づきすぎ）
- 信頼度の低いフレームが続いた（見失い）、映像が止まった、通信が途絶えた、時間切れ、電池切れ、例外
- 外からの取り消し（新しい操作・停止ボタン・Web 画面との接続切れ・緊急着陸）

安全のため:
- 信頼度の低いフレーム・深度の結果が古い間は前進しない。止まる判定は、信頼度に関係なく常に効かせる。
- rc の送信と取り消しは同じロックで守り、取り消した後に古い rc が 1 つも出ないようにする。
- 停止の rc 0 は、UDP の取りこぼしに備えて続けて送る（RC_ZERO_REPEATS 回）。
"""

from __future__ import annotations

import threading
import time
from collections import deque
from collections.abc import Callable
from dataclasses import dataclass, field
from typing import Any

import numpy as np
from loguru import logger

from . import config as C
from .config import Settings
from .vision import Box, DepthEstimator, MixFormerTracker, VisionError, create_session, depth_readings

FrameSource = Callable[[int, float], tuple[int, np.ndarray | None, float]]  # (last_seq, timeout) -> (seq, frame, 撮影時刻)
RcSink = Callable[[int, int, int, int], None]
FlightInfo = Callable[[], dict[str, Any]]  # connected, flying, link, battery, height
EventSink = Callable[..., None]

RC_ZERO = (0, 0, 0, 0)


def _clamp(value: float, limit: float) -> float:
    return max(-limit, min(limit, value))


@dataclass(frozen=True, slots=True)
class ApproachCommand:
    rc: tuple[int, int, int, int]  # (lr, fb, ud, yaw)
    progress: float  # 停止ラインに対する到達率（枠と深度の大きい方）。1 以上で停止
    size_progress: float
    growth_progress: float  # 開始時からの拡大率による到達率（基準が決まるまでは 0）
    ex: float
    ey: float


def approach_command(
    box: Box,
    frame_w: int,
    frame_h: int,
    *,
    depth_progress: float | None,
    height_cm: int | None,
    prev_fb: float,
    dt: float,
    base_wh: tuple[float, float] | None = None,
) -> ApproachCommand:
    """1 フレーム分の速度指令（比例制御）。depth_progress が None（深度がまだ無い・古い）の間は前進しない。

    base_wh は追尾開始時の枠の幅・高さ。見かけの大きさは距離にほぼ反比例するので、幅か高さの大きい方の倍率で
    「開始時の距離の何分の 1 まで来たか」を見る（片方が画面の端で切れても、もう片方で測れる）。
    """
    x, y, w, h = box
    ex = (x + w / 2 - frame_w / 2) / (frame_w / 2)
    ey = (y + h / 2 - frame_h / 2) / (frame_h / 2)
    size_progress = max((w / frame_w) / C.STOP_WIDTH_RATIO, (w * h) / (frame_w * frame_h) / C.STOP_AREA_RATIO)
    growth_progress = 0.0
    if base_wh is not None and base_wh[0] > 0 and base_wh[1] > 0:
        growth = max(w / base_wh[0], h / base_wh[1])
        growth_progress = max(0.0, (growth - 1.0) / (C.STOP_GROWTH_RATIO - 1.0))
    progress = max(size_progress, growth_progress, depth_progress or 0.0)

    # 左右の旋回: 画面の中央へ正対させる
    yaw = 0 if abs(ex) < C.YAW_DEADZONE else round(_clamp(C.YAW_GAIN * ex, C.YAW_MAX))
    # 上下: 前進中の機首下げで目標が上へずれて見えるので、大きく外れた時だけ緩やかに直す（画面の下 = 降りる）。
    # 高さが分からない間は、上限・下限を守れないので上下に動かない
    ud = 0 if abs(ey) < C.UD_DEADZONE or height_cm is None else round(_clamp(-C.UD_GAIN * ey, C.UD_MAX))
    if ud > 0 and height_cm is not None and height_cm >= C.MAX_HEIGHT_CM - C.UD_CEILING_MARGIN_CM:
        ud = 0
    if ud < 0 and height_cm is not None and height_cm <= C.TRACK_MIN_HEIGHT_CM:
        ud = 0

    # 前後: 停止ラインに近づくほど減速する（最大 FB_MAX、終盤は FB_MIN）
    if depth_progress is None:
        fb_target = 0.0
    else:
        if progress <= C.FB_SLOW_START:
            fb_target = float(C.FB_MAX)
        else:
            ratio = (1.0 - progress) / (1.0 - C.FB_SLOW_START)
            fb_target = max(float(C.FB_MIN), C.FB_MIN + (C.FB_MAX - C.FB_MIN) * ratio)
        # 向きが合うまでは前進を絞る（横にずれたまま進まない）
        off = abs(ex)
        if off >= C.FB_ALIGN_STOP:
            fb_target = 0.0
        elif off > C.FB_ALIGN_START:
            fb_target *= (C.FB_ALIGN_STOP - off) / (C.FB_ALIGN_STOP - C.FB_ALIGN_START)
    # 加速だけをなめらかにする（減速・停止はすぐに効かせる）
    fb = min(fb_target, prev_fb + C.FB_ACCEL_PER_S * max(dt, 0.0)) if fb_target > prev_fb else fb_target
    return ApproachCommand((0, round(fb), ud, yaw), progress, size_progress, growth_progress, ex, ey)


@dataclass(slots=True)
class _Depth:
    base_target: float | None = None
    base_center: float | None = None
    floor: float = 0.0
    # 直近 2 回の平均で揺れをならす（止まる判定を遅らせないための最小の平滑化。アルゴリズムの中身なので設定にしない）
    target_ratios: deque[float] = field(default_factory=lambda: deque(maxlen=2))
    center_ratios: deque[float] = field(default_factory=lambda: deque(maxlen=2))
    captured_at: float = 0.0  # 結果のもとになったフレームの撮影時刻
    infer_ms: float = 0.0
    count: int = 0

    def ratios(self) -> tuple[float | None, float | None]:
        t = sum(self.target_ratios) / len(self.target_ratios) if self.target_ratios else None
        c = sum(self.center_ratios) / len(self.center_ratios) if self.center_ratios else None
        return t, c


@dataclass(slots=True)
class _Run:
    id: int
    label: str
    tracker: MixFormerTracker
    frame_w: int
    frame_h: int
    box: Box
    last_seq: int
    started_at: float
    last_frame_at: float
    halt: threading.Event = field(default_factory=threading.Event)
    score: float = 1.0
    lost: int = 0
    fb: float = 0.0
    rc: tuple[int, int, int, int] = RC_ZERO
    last_cmd_at: float = 0.0
    last_rc_at: float = 0.0
    progress: float = 0.0
    size_progress: float = 0.0
    growth_progress: float = 0.0
    base_samples: list[tuple[float, float]] = field(default_factory=list)  # 開始直後の確かな枠の (幅, 高さ)
    base_wh: tuple[float, float] | None = None
    lock_wh: tuple[float, float] = (0.0, 0.0)  # LLM がロックした枠の (幅, 高さ)
    depth: _Depth = field(default_factory=_Depth)
    depth_input: tuple[int, np.ndarray, Box, float] | None = None
    updates: deque[float] = field(default_factory=lambda: deque(maxlen=60))  # 直近 1 秒の fps を数える（表示用）
    thread: threading.Thread | None = None
    depth_thread: threading.Thread | None = None


class VisualServo:
    """追尾・接近の状態機械（待機 ⇄ 追尾）。手動操作中かどうかは DroneController が持つ。"""

    def __init__(self, settings: Settings, *, frames: FrameSource, rc: RcSink, flight: FlightInfo,
                 emit: EventSink) -> None:
        self._settings = settings
        self._frames = frames
        self._rc = rc
        self._flight = flight
        self._emit = emit
        self._lock = threading.Lock()  # _run・_last・深度の値
        self._rc_lock = threading.Lock()  # rc の送信と取り消しを直列にする
        # start どうしの入れ違いを防ぐ（取り消しとの入れ違いは、start の should_start を _lock の中で見て防ぐ）
        self._start_lock = threading.Lock()
        self._models_lock = threading.Lock()
        self._tracker_session = None
        self._depth: DepthEstimator | None = None
        self._model_error: str | None = None
        self._run: _Run | None = None
        self._next_id = 0
        self._last: dict[str, Any] | None = None

    # ------------------------------------------------------------------ models

    def preload(self) -> None:
        """起動時にバックグラウンドで読み込む（最初の接近の待ち時間を減らす）。"""
        threading.Thread(target=self._load_quietly, name="onnx-load", daemon=True).start()

    def _load_quietly(self) -> None:
        try:
            self._ensure_models()
        except VisionError as exc:
            logger.warning("追尾モデルを読み込めません: {}", exc)

    def _ensure_models(self) -> None:
        with self._models_lock:
            if self._tracker_session is not None and self._depth is not None:
                return
            s = self._settings
            started = time.monotonic()
            try:
                tracker = create_session(s.tracker_model_path, s.tracker_threads)
                depth = DepthEstimator(create_session(s.depth_model_path, s.depth_threads))
            except VisionError as exc:
                self._model_error = str(exc)
                raise
            self._tracker_session, self._depth, self._model_error = tracker, depth, None
            logger.info("ONNX モデルを読み込みました（{:.1f}s）: 追尾 {} ({} threads)・深度 {} {} ({} threads)",
                     time.monotonic() - started, s.tracker_model_path.name, s.tracker_threads,
                     s.depth_model_path.name, depth.input_size, s.depth_threads)

    def availability(self) -> tuple[bool, str | None]:
        if self._tracker_session is not None and self._depth is not None:
            return True, None
        if self._model_error:
            return False, self._model_error
        missing = [p.name for p in (self._settings.tracker_model_path, self._settings.depth_model_path) if not p.is_file()]
        if missing:
            return False, f"モデルファイルがありません: {', '.join(missing)}（.\\uv.exe run tello-llm-models で取得できます）"
        return True, None  # まだ読み込んでいないだけ

    # ---------------------------------------------------------------- control

    @property
    def active(self) -> bool:
        with self._lock:
            return self._run is not None and not self._run.halt.is_set()

    def start(self, frame: np.ndarray, box: Box, label: str, frame_seq: int, *,
              should_start: Callable[[], bool] | None = None) -> bool:
        """目標をロックして接近を始める（すぐ戻る）。始めたら True。使えない時は VisionError。

        should_start は、始める直前に cancel・halt_now と同じロックの中で確かめる条件。モデルの読み込みと
        テンプレート作りの間に停止・緊急操作があった時は False を返して始めない（その時の取り消しは、まだ
        始まっていない接近を見つけられないため）。呼ぶ側は、取り消す前に should_start が False になるようにする。
        """
        self._ensure_models()
        with self._start_lock:
            self.cancel(None)  # 前の目標があれば解除（rc 0 を送ってから切り替える）
            tracker = MixFormerTracker(self._tracker_session)
            tracker.init(frame, box)
            now = time.monotonic()
            with self._lock:
                if should_start is not None and not should_start():
                    logger.info("接近を始めませんでした（始める前に止められました）: {}", label)
                    return False
                self._next_id += 1
                run = _Run(id=self._next_id, label=label, tracker=tracker, frame_w=frame.shape[1],
                           frame_h=frame.shape[0], box=box, last_seq=frame_seq, started_at=now,
                           last_frame_at=now, last_cmd_at=now, lock_wh=(float(box[2]), float(box[3])))
                self._run = run
            run.thread = threading.Thread(target=self._loop, args=(run,), name=f"servo-{run.id}", daemon=True)
            run.depth_thread = threading.Thread(target=self._depth_loop, args=(run,), name=f"depth-{run.id}",
                                                daemon=True)
            run.thread.start()
            run.depth_thread.start()
        logger.info("接近を開始: {} box={} frame={}x{}", label, tuple(round(v) for v in box), run.frame_w, run.frame_h)
        return True

    def cancel(self, reason: str | None, *, level: str = "system", zero: bool = True) -> bool:
        """追尾中なら止めて rc 0 を送る。戻り値は、追尾中だったか。reason があればログとイベントに残す。"""
        with self._rc_lock:  # これを抜けた後は、追尾ループの rc は 1 つも出ない
            with self._lock:
                run = self._run
            if run is None or run.halt.is_set():
                return False
            run.halt.set()
        self._set_last(run, reason or "接近をやめました", "cancelled")
        if zero:
            self._zero_burst()
        self._join(run)
        self._announce(run, reason, "cancelled", level)
        return True

    def halt_now(self) -> bool:
        """緊急用: rc を止めるだけ（rc 0 も送らず、待たない）。この後すぐに stop / land を送るため。"""
        with self._rc_lock:
            with self._lock:
                run = self._run
            if run is None or run.halt.is_set():
                return False
            run.halt.set()
        self._set_last(run, "緊急操作のため接近を中止しました", "emergency")
        return True

    def _join(self, run: _Run) -> None:
        current = threading.current_thread()
        for thread in (run.thread, run.depth_thread):
            if thread is not None and thread is not current and thread.is_alive():
                thread.join(timeout=1.5)  # ループは 0.1 秒ごとに止まる合図を見るので、これで足りる（内部の作り）

    def _zero_burst(self) -> None:
        for i in range(C.RC_ZERO_REPEATS):  # UDP の取りこぼし対策
            try:
                self._rc(*RC_ZERO)
            except OSError as exc:
                logger.warning("rc 0 を送れませんでした: {}", exc)
            if i < C.RC_ZERO_REPEATS - 1:
                time.sleep(C.RC_ZERO_INTERVAL_S)

    def _send_rc(self, run: _Run, rc: tuple[int, int, int, int]) -> None:
        with self._rc_lock:
            if run.halt.is_set():
                return
            self._rc(*rc)

    def _finish(self, run: _Run, message: str, kind: str, level: str) -> None:
        """追尾ループ・深度ワーカーの中から止める。"""
        with self._rc_lock:
            if run.halt.is_set():
                return  # 外から取り消された
            run.halt.set()
        self._set_last(run, message, kind)  # 画面には、止まった理由が「待機」と同時に出る
        self._zero_burst()
        self._announce(run, message, kind, level)

    def _set_last(self, run: _Run, message: str, kind: str) -> None:
        with self._lock:
            progress = run.progress
            self._last = {"label": run.label, "kind": kind, "message": message, "progress": round(progress, 3),
                          "elapsed_s": round(time.monotonic() - run.started_at, 1), "at": time.time()}
        logger.info("接近を終了 ({}): {}  到達率 {:.0f}%", kind, message, progress * 100)

    def _announce(self, run: _Run, message: str | None, kind: str, level: str | None) -> None:
        """フライトログ（イベント）に出す。引数名 kind はイベントの種類と重なるので reason で渡す。"""
        if message and level:
            self._emit(level, message, reason=kind, label=run.label, progress=round(run.progress, 3))

    # ------------------------------------------------------------------- loops

    def _loop(self, run: _Run) -> None:
        try:
            self._track(run)
        except Exception:  # noqa: BLE001 - どんな失敗でも、動いたまま放置しない
            logger.exception("追尾ループで例外")
            self._finish(run, "接近中にエラーが発生したため止まり、ホバリングします", "error", "error")
        finally:
            if not run.halt.is_set():  # ここに来るのは想定外。念のため止める
                self._finish(run, "接近を終えてホバリングします", "error", "warn")

    def _track(self, run: _Run) -> None:
        while not run.halt.is_set():
            # 0.1 秒ごとに止まる合図を見る（内部の作り。映像が止まった判定は TRACK_FRAME_TIMEOUT_S）
            seq, frame, captured_at = self._frames(run.last_seq, 0.1)
            now = time.monotonic()
            if run.halt.is_set():
                return
            fresh = frame is not None and seq != run.last_seq and now - captured_at <= C.TRACK_FRAME_TIMEOUT_S
            if not fresh:
                if now - run.last_frame_at > C.TRACK_FRAME_TIMEOUT_S:
                    self._finish(run, "映像が途切れたため接近をやめ、ホバリングします", "video", "warn")
                    return
                continue
            assert frame is not None
            run.last_seq, run.last_frame_at = seq, now
            result = run.tracker.update(frame)

            info = self._flight()
            if not info.get("connected") or info.get("link") == "lost":
                self._finish(run, "機体との通信が途絶えたため接近をやめました", "link", "warn")
                return
            if not info.get("flying"):
                self._finish(run, "機体が飛行中ではなくなったため接近をやめました", "landed", "warn")
                return
            battery = info.get("battery")
            if battery is not None and battery < C.TRACK_ABORT_BATTERY:
                self._finish(run, f"バッテリーが {battery}% に下がったため接近をやめ、ホバリングします", "battery", "warn")
                return
            if now - run.started_at > C.TRACK_MAX_DURATION_S:
                self._finish(run, f"{C.TRACK_MAX_DURATION_S:.0f} 秒以内に到達できなかったため停止しました", "timeout", "warn")
                return

            depth_progress, depth_kind = self._depth_progress(run, now)
            confident = result.score >= C.TRACK_SCORE_MIN
            run.lost = 0 if confident else run.lost + 1
            if run.base_wh is None and confident:
                # 開始時の大きさ: LLM の枠は粗いので、追尾が合わせた最初の数フレームの中央値にする
                run.base_samples.append((result.box[2], result.box[3]))
                if len(run.base_samples) >= C.TRACK_BASELINE_FRAMES:
                    ws, hs = zip(*run.base_samples)
                    # 細い物では追尾の枠が実物より太りやすい。LLM の枠と小さい方を取り、早めに止まる側へ寄せる
                    lock_w, lock_h = run.lock_wh
                    run.base_wh = (min(float(np.median(ws)), lock_w), min(float(np.median(hs)), lock_h))
                    logger.debug("開始時の枠の大きさ: {:.0f}x{:.0f}（追尾 {:.0f}x{:.0f} / LLM {:.0f}x{:.0f}）", *run.base_wh,
                              float(np.median(ws)), float(np.median(hs)), lock_w, lock_h)
            cmd = approach_command(result.box, run.frame_w, run.frame_h, depth_progress=depth_progress,
                                   height_cm=info.get("height"), prev_fb=run.fb, dt=now - run.last_cmd_at,
                                   base_wh=run.base_wh)
            # 確かでないフレーム・開始時の大きさが決まる前は動かない
            rc = cmd.rc if confident and run.base_wh is not None else RC_ZERO
            with self._lock:
                run.box, run.score = result.box, result.score
                run.progress, run.size_progress, run.growth_progress = (cmd.progress, cmd.size_progress,
                                                                        cmd.growth_progress)
                run.rc, run.fb, run.last_cmd_at = rc, float(rc[1]), now
                run.updates.append(now)
                run.depth_input = (seq, frame, self._norm(run, result.box), captured_at)

            # 止まる判定は、信頼度に関係なく効かせる（止まる側は常に安全）
            if run.lost >= C.TRACK_LOST_FRAMES:
                self._finish(run, "ターゲット見失いにより停止しました", "lost", "warn")
                return
            if cmd.size_progress >= 1.0:
                self._finish(run, f"「{run.label}」の手前に着きました", "arrived", "system")
                return
            if cmd.growth_progress >= 1.0:
                self._finish(run, f"「{run.label}」に十分近づいたため止まりました（始めの距離の約 1/{C.STOP_GROWTH_RATIO:g}）",
                             "arrived", "system")
                return
            if depth_progress is not None and depth_progress >= 1.0:
                message = ("前の物に近づきすぎたため止まりました" if depth_kind == "center"
                           else f"「{run.label}」に十分近づいたため止まりました（奥行きの推定）")
                self._finish(run, message, "depth", "warn")
                return

            # 新しいフレームごとに送る（30fps なら 30Hz）。フレームが速すぎる時だけ間引く
            # （0.8 = フレームの間隔の揺らぎの分 2 割の余裕。上限そのものは TRACK_RC_MAX_HZ）
            if now - run.last_rc_at >= 0.8 / C.TRACK_RC_MAX_HZ:
                self._send_rc(run, rc)
                run.last_rc_at = now

    def _norm(self, run: _Run, box: Box) -> Box:
        x, y, w, h = box
        return x / run.frame_w, y / run.frame_h, w / run.frame_w, h / run.frame_h

    def _depth_progress(self, run: _Run, now: float) -> tuple[float | None, str]:
        """深度から見た到達率（None = まだ無い・古い）と、それを決めたのが目標か中央か。"""
        with self._lock:
            depth = run.depth
            if not depth.count or now - depth.captured_at > C.DEPTH_STALE_S:
                return None, ""
            t, c = depth.ratios()
        span = C.DEPTH_DANGER_RATIO - 1.0
        tp = max(0.0, ((t or 1.0) - 1.0) / span)
        cp = max(0.0, ((c or 1.0) - 1.0) / span)
        return (tp, "target") if tp >= cp else (cp, "center")

    def _depth_loop(self, run: _Run) -> None:
        assert self._depth is not None
        last_seq = -1
        try:
            while not run.halt.is_set():
                with self._lock:
                    item = run.depth_input
                if item is None or item[0] == last_seq:
                    run.halt.wait(0.02)  # 新しいフレームを見に行く間隔（内部の作り）
                    continue
                seq, frame, box_norm, captured_at = item
                last_seq = seq
                started = time.monotonic()
                depth_map = self._depth.infer(frame)
                target, center = depth_readings(depth_map, box_norm)
                elapsed = time.monotonic() - started
                with self._lock:
                    d = run.depth
                    if d.count == 0:
                        # 遠くの物の逆深度は 0 に近く、わずかな揺れで倍率が跳ねるので、画面の近い側の 5% を下限にする
                        # （0.05 と 99 パーセンタイルは深度の正規化の中身なので設定にしない）
                        d.floor = 0.05 * float(np.percentile(depth_map, 99))
                        d.base_target = max(target or 0.0, d.floor)
                        # 開始時に目標がまだ中央に無くても、後から中央に入っただけで「急接近」としないよう、目標の値も含める
                        d.base_center = max(center or 0.0, target or 0.0, d.floor)
                    if target is not None and d.base_target:
                        d.target_ratios.append(max(target, d.floor) / d.base_target)
                    if center is not None and d.base_center:
                        d.center_ratios.append(max(center, d.floor) / d.base_center)
                    d.captured_at, d.infer_ms, d.count = captured_at, elapsed * 1000, d.count + 1
                if d.count == 1 or d.count % 10 == 0:  # ログは 10 回に 1 回（内部の作り）
                    t, c = d.ratios()
                    logger.debug("depth #{}: target={:.3f} (x{:.2f}) center={:.3f} (x{:.2f}) {:.0f}ms", d.count, target or 0,
                              t or 0, center or 0, c or 0, elapsed * 1000)
                run.halt.wait(max(0.0, 1.0 / C.DEPTH_MAX_HZ - elapsed))
        except Exception:  # noqa: BLE001
            logger.exception("深度推定で例外")
            self._finish(run, "奥行きの推定に失敗したため接近をやめ、ホバリングします", "error", "error")

    # --------------------------------------------------------------- telemetry

    def telemetry(self) -> dict[str, Any]:
        """Web 画面のオーバーレイ用（枠は 0〜1 の正規化座標）。"""
        now = time.monotonic()
        with self._lock:
            run = self._run
            last = dict(self._last) if self._last else None
            if last:
                last["ago_s"] = round(time.time() - last.pop("at"), 1)
            if run is None or run.halt.is_set():
                return {"active": False, "last": last}
            x, y, w, h = run.box
            fw, fh = run.frame_w, run.frame_h
            recent = [t for t in run.updates if now - t <= 1.0]  # 直近 1 秒 = fps
            d = run.depth
            t_ratio, c_ratio = d.ratios()
            depth_age = now - d.captured_at if d.count else None
            fresh = depth_age is not None and depth_age <= C.DEPTH_STALE_S
            if not d.count:
                depth_status = "measuring"
            elif not fresh:
                depth_status = "stale"
            else:
                worst = max(t_ratio or 1.0, c_ratio or 1.0)
                dp = (worst - 1.0) / (C.DEPTH_DANGER_RATIO - 1.0)
                depth_status = "danger" if dp >= 1.0 else "near" if dp >= C.DEPTH_NEAR_PROGRESS else "clear"
            return {
                "active": True,
                "label": run.label,
                "box": [x / fw, y / fh, w / fw, h / fh],
                "score": round(run.score, 3),
                "confident": run.score >= C.TRACK_SCORE_MIN,
                "progress": round(run.progress, 3),
                "size_progress": round(run.size_progress, 3),
                "growth_progress": round(run.growth_progress, 3),
                "rc": list(run.rc),
                "fps": len(recent),
                "elapsed_s": round(now - run.started_at, 1),
                "depth": {
                    "status": depth_status,
                    "target_ratio": round(t_ratio, 2) if t_ratio is not None else None,
                    "center_ratio": round(c_ratio, 2) if c_ratio is not None else None,
                    "danger_ratio": C.DEPTH_DANGER_RATIO,
                    "age_s": round(depth_age, 2) if depth_age is not None else None,
                    "infer_ms": round(d.infer_ms),
                },
                "stop_line": {"width": C.STOP_WIDTH_RATIO, "area": C.STOP_AREA_RATIO, "growth": C.STOP_GROWTH_RATIO},
                "last": last,
            }

    def summary(self) -> dict[str, Any]:
        """LLM と /api/status に渡す短いまとめ。"""
        with self._lock:
            run = self._run
            active = run is not None and not run.halt.is_set()
            return {
                "active": active,
                "label": run.label if active and run else None,
                "progress": round(run.progress, 2) if active and run else None,
                "last": {k: self._last[k] for k in ("label", "kind", "message", "progress")} if self._last else None,
            }
