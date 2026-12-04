"""視覚サーボ: LLM がロックした目標へ、rc 指令で連続的に近づき、停止ラインの手前で止まる（接近）。
または、目標との距離を保ってついていく（追従。着いても終わらず、離れたら進み、近すぎたら下がる）。

    LLM（1 回だけ）: 目標の枠を決める
        │
        ▼
    追尾ループ（新しいフレームごと、20〜30Hz）: MixFormerV2-S で枠を更新 → 4 軸の速度を計算 → rc a b c d
    深度ワーカー（別スレッド、DEPTH_MAX_HZ まで）: Depth Anything V2 Small で目標の枠と画面中央の「近さ」を測る

前後の速さの決め方（[tracking.control] mode）:
- "distance": 枠の大きさは距離にほぼ反比例するので、ln(枠の近さ) から「止まる所（追従は保つ所）までの残りの距離の比」と、
  その変わる速さ（= 近づく速さ ÷ 距離）を毎フレーム測る。速さは残りの距離の比に比例させ、さらに
  「いまの近づき方のままだと、止まる所に TTC_S 秒より早く着く」なら、その分だけ絞る（深度の結果を待たずに効く）。
- "progress": 以前の作り。到達率で段階的に減速する。追従は前後に動くので、常に "distance" で動かす。

止まる条件（どれか 1 つで rc 0 0 0 0 を送り、待機に戻る。追従は「着いた」「深度」では止まらない）:
- 枠が停止ライン（幅 STOP_WIDTH_RATIO または面積 STOP_AREA_RATIO。値は config/）に達した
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
    closeness: float = 0.0  # 停止ラインに対する近さ（距離にほぼ反比例。1 で停止ラインの距離）
    ttc_s: float | None = None  # いまの近づき方のまま、止まる所（追従は停止ライン）に着くまでの秒数（離れている時は None）


def closeness_of(box: Box, frame_w: int, frame_h: int, base_wh: tuple[float, float] | None) -> float:
    """停止ラインに対する近さ。距離にほぼ反比例する量（2 倍なら、停止ラインの距離の半分の所にいる）。

    幅の割合はそのまま、面積の割合は平方根を取って、どちらも「長さ」の比にそろえる。開始時の大きさがあれば、
    その STOP_GROWTH_RATIO 倍も停止ラインとみなす（細い物のための安全網。approach_command の growth と同じ）。
    """
    x, y, w, h = box
    near = max((w / frame_w) / C.STOP_WIDTH_RATIO, ((w * h) / (frame_w * frame_h) / C.STOP_AREA_RATIO) ** 0.5)
    if base_wh is not None and base_wh[0] > 0 and base_wh[1] > 0:
        near = max(near, max(w / base_wh[0], h / base_wh[1]) / C.STOP_GROWTH_RATIO)
    return max(near, 1e-6)


def closing_rate(history: deque[tuple[float, float]]) -> float | None:
    """ln(近さ) の時間の傾き（1/秒。正 = 近づいている）。最小二乗で枠の揺れをならす。点が足りなければ None。"""
    if len(history) < 3:
        return None
    t0 = history[0][0]
    ts = [t - t0 for t, _ in history]
    if ts[-1] < 0.2:  # 0.2 秒に満たない幅では傾きが揺れすぎる（内部の作り）
        return None
    vs = [v for _, v in history]
    mt, mv = sum(ts) / len(ts), sum(vs) / len(vs)
    den = sum((t - mt) ** 2 for t in ts)
    return sum((t - mt) * (v - mv) for t, v in zip(ts, vs)) / den if den > 0 else None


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
    floor_progress: float = 0.0,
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
    # 速さを決める到達率は、それまでの最大より下げない（目標が画面の端からはみ出すと枠が小さく見え、
    # 遠いと見なして速くなるため。止まる判定は、このフレームで測った値だけで行う）
    speed_progress = max(progress, floor_progress)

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
        if speed_progress <= C.FB_SLOW_START:
            fb_target = float(C.FB_MAX)
        else:
            ratio = (1.0 - min(speed_progress, 1.0)) / (1.0 - C.FB_SLOW_START)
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


def distance_command(
    box: Box,
    frame_w: int,
    frame_h: int,
    *,
    depth_progress: float | None,
    height_cm: int | None,
    prev_fb: float,
    dt: float,
    base_wh: tuple[float, float] | None,
    rate: float | None,
    hold: float | None = None,
    floor_near: float = 0.0,
) -> ApproachCommand:
    """距離をリアルタイムに見る前後の制御（mode = "distance"）。hold があれば追従（その近さを保つ。前後に動く）。

    e = ln(目指す近さ / いまの近さ) ≒ ln(いまの距離 / 目指す距離)。前後の速さは DISTANCE_GAIN × e。
    rate（ln(近さ) の傾き）から、停止ラインに着くまでの秒数 = ln(1/近さ) / rate を出し、TTC_S 秒より早く着きそうなら
    前進を rate に合わせて絞る（速さと距離の換算は分からなくても、測った近づき方との比で絞れる）。
    floor_near は接近の時の、それまでの近さの最大。止まっている物へ前に進むだけなら近さは減らないので、
    目標が画面の端からはみ出して枠が小さく見えても、遠いと見なして速くならないよう、これより下げない。
    """
    base = approach_command(box, frame_w, frame_h, depth_progress=depth_progress, height_cm=height_cm,
                            prev_fb=prev_fb, dt=dt, base_wh=None if hold is not None else base_wh)
    near = closeness_of(box, frame_w, frame_h, None if hold is not None else base_wh)
    if hold is None:
        near = max(near, floor_near)
    to_stop = -np.log(near)  # 停止ラインまでの残り（ln。0 以下 = 停止ラインの内側）
    target = hold if hold is not None else 1.0
    e = float(np.log(target / near))
    ttc = to_stop / rate if rate is not None and rate > 0 and to_stop > 0 else None

    if hold is not None and abs(e) < C.FOLLOW_DEADBAND:
        fb_target = 0.0
    elif e > 0:
        floor = 0.0 if hold is not None else float(C.FB_MIN)  # 接近は止まる所まで進み切る。追従は保つ所の前で緩める
        cap = C.FOLLOW_FB_MAX if hold is not None else C.FB_MAX
        fb_target = min(float(cap), max(floor, C.DISTANCE_GAIN * e))
        # 前進は、深度が無い・古い間と、向きが合っていない間は絞る（approach_command と同じ決まり）。
        # 前の物に近すぎる間（追従。接近はこの前に止まっている）も進まない
        off = abs(base.ex)
        if depth_progress is None or depth_progress >= 1.0 or off >= C.FB_ALIGN_STOP:
            fb_target = 0.0
        elif off > C.FB_ALIGN_START:
            fb_target *= (C.FB_ALIGN_STOP - off) / (C.FB_ALIGN_STOP - C.FB_ALIGN_START)
        # 近づく速さの上限: 停止ラインに TTC_S 秒より早く着く近づき方なら、その比で絞る
        if fb_target > 0 and rate is not None and rate > 0 and prev_fb > 0:
            allowed = max(to_stop, 0.0) / C.TTC_S
            if rate > allowed:
                # 接近は FB_MIN（止まる直前の這う速さ）までしか絞らない。残りが 0 に近づくと allowed も 0 に近づき、
                # 停止ラインの手前で進まなくなるため
                fb_target = min(fb_target, max(floor, prev_fb * allowed / rate))
    elif hold is None:
        fb_target = 0.0  # 接近は下がらない（止まる所に着いた。止まる判定は追尾ループが確かめてから行う）
    else:
        # 追従で近すぎる: 下がる（後ろは見えないので BACK_MAX まで。0 なら下がらない）
        fb_target = max(-float(C.FOLLOW_BACK_MAX), C.DISTANCE_GAIN * e)

    if fb_target > 0:  # 前への加速だけをなめらかにする（減速・停止・後退はすぐに効かせる）
        fb = min(fb_target, max(prev_fb, 0.0) + C.FB_ACCEL_PER_S * max(dt, 0.0))
    else:
        fb = fb_target
    progress = near / target if hold is not None else base.progress
    return ApproachCommand((0, round(fb), base.rc[2], base.rc[3]), progress, base.size_progress, base.growth_progress,
                           base.ex, base.ey, near, ttc)


@dataclass(slots=True)
class _Depth:
    base_target: float | None = None
    base_center: float | None = None
    floor: float = 0.0
    # 直近 2 回の平均で揺れをならす（止まる判定を遅らせないための最小の平滑化。アルゴリズムの中身なので設定にしない）
    target_ratios: deque[float] = field(default_factory=lambda: deque(maxlen=2))
    center_ratios: deque[float] = field(default_factory=lambda: deque(maxlen=2))
    captured_at: float = 0.0  # 結果のもとになったフレームの撮影時刻
    # 結果が届いた時刻。前進してよいかは、こちらからの経過で見る（DEPTH_STALE_S）。撮影時刻から測ると、
    # 推論に stale_s 近くかかる PC では、届いた瞬間にもう古く、前進がほぼずっと止まってしまう
    updated_at: float = 0.0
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
    follow: bool  # True: 追従（距離を保つ）。False: 接近（停止ラインで止まる）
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
    closeness: float = 0.0
    ttc_s: float | None = None
    # 接近: 直近 STOP_CONFIRM_FRAMES フレームの (近さ, 大きさの到達率, 拡大率の到達率, 到達率)。その最小が「確かめた値」
    recent: deque[tuple[float, float, float, float]] = field(
        default_factory=lambda: deque(maxlen=C.STOP_CONFIRM_FRAMES))
    # 接近: 確かめた値のそれまでの最大。速さを決める時はこれより下げず（目標が画面からはみ出して枠が小さく見えても
    # 遠いと見なさない）、大きさか拡大率が 1 に達したら着いたとする（追尾の枠が 1 フレームだけ跳ねても止まらない）
    peak_near: float = 0.0
    peak_size: float = 0.0
    peak_growth: float = 0.0
    peak_progress: float = 0.0
    # 追従: LLM が見直した枠で追尾を掛け直す（そのフレームと枠）。追尾ループが次のフレームの前に使う
    relock: tuple[np.ndarray, Box] | None = None
    # ln(近さ) の直近の値（近づく速さを測る。確かなフレームだけ）
    near_history: deque[tuple[float, float]] = field(default_factory=lambda: deque(maxlen=120))
    base_samples: list[tuple[float, float]] = field(default_factory=list)  # 開始直後の確かな枠の (幅, 高さ)
    base_wh: tuple[float, float] | None = None
    lock_wh: tuple[float, float] = (0.0, 0.0)  # LLM がロックした枠の (幅, 高さ)（記録用）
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
              should_start: Callable[[], bool] | None = None, follow: bool = False) -> bool:
        """目標をロックして接近（follow なら追従）を始める（すぐ戻る）。始めたら True。使えない時は VisionError。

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
                run = _Run(id=self._next_id, label=label, tracker=tracker, follow=follow, frame_w=frame.shape[1],
                           frame_h=frame.shape[0], box=box, last_seq=frame_seq, started_at=now,
                           last_frame_at=now, last_cmd_at=now, lock_wh=(float(box[2]), float(box[3])))
                self._run = run
            run.thread = threading.Thread(target=self._loop, args=(run,), name=f"servo-{run.id}", daemon=True)
            run.depth_thread = threading.Thread(target=self._depth_loop, args=(run,), name=f"depth-{run.id}",
                                                daemon=True)
            run.thread.start()
            run.depth_thread.start()
        logger.info("{}を開始（{}）: {} box={} frame={}x{}", "追従" if follow else "接近",
                    "distance" if follow else C.CONTROL_MODE, label, tuple(round(v) for v in box), run.frame_w, run.frame_h)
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
        logger.info("{}を終了 ({}): {}  到達率 {:.0f}%", "追従" if run.follow else "接近", kind, message, progress * 100)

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
            with self._lock:
                relock, run.relock = run.relock, None
            if relock is not None:
                # LLM が見直した枠で掛け直す（枠はそのフレームの物なので、そのフレームで初期化してから今のフレームを追う）
                run.tracker.init(*relock)
                run.lost = 0
                run.near_history.clear()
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
            limit = C.FOLLOW_MAX_DURATION_S if run.follow else C.TRACK_MAX_DURATION_S
            if now - run.started_at > limit:
                message = (f"{limit:.0f} 秒ついていったので止まりました" if run.follow
                           else f"{limit:.0f} 秒以内に到達できなかったため停止しました")
                self._finish(run, message, "timeout", "warn")
                return

            depth_progress, depth_kind = self._depth_progress(run, now)
            confident = result.score >= C.TRACK_SCORE_MIN
            run.lost = 0 if confident else run.lost + 1
            if run.base_wh is None and confident:
                # 開始時の大きさ: LLM の枠は粗いので、追尾が合わせた最初の数フレームの中央値にする
                run.base_samples.append((result.box[2], result.box[3]))
                if len(run.base_samples) >= C.TRACK_BASELINE_FRAMES:
                    ws, hs = zip(*run.base_samples)
                    # 拡大率は、追尾の枠どうしで比べる（LLM の枠を混ぜると、小さな目標で LLM の枠が追尾の枠より
                    # ずっと小さい時、動く前から「始めの 5 倍」になって止まる。2026-12-04 の実機の記録）
                    lock_w, lock_h = run.lock_wh
                    run.base_wh = (float(np.median(ws)), float(np.median(hs)))
                    run.near_history.clear()  # 近さの測り方が変わる（拡大率が加わる）ので、近づく速さを測り直す
                    logger.debug("開始時の枠の大きさ: {:.0f}x{:.0f}（追尾 {:.0f}x{:.0f} / LLM {:.0f}x{:.0f}）", *run.base_wh,
                              float(np.median(ws)), float(np.median(hs)), lock_w, lock_h)
            raw_near = closeness_of(result.box, run.frame_w, run.frame_h, None if run.follow else run.base_wh)
            if confident:
                near = raw_near if run.follow else max(raw_near, run.peak_near)  # distance_command の floor_near と同じ
                run.near_history.append((now, float(np.log(near))))
            while run.near_history and now - run.near_history[0][0] > C.RATE_WINDOW_S:
                run.near_history.popleft()
            if run.follow or C.CONTROL_MODE == "distance":
                cmd = distance_command(result.box, run.frame_w, run.frame_h, depth_progress=depth_progress,
                                       height_cm=info.get("height"), prev_fb=run.fb, dt=now - run.last_cmd_at,
                                       base_wh=run.base_wh, rate=closing_rate(run.near_history),
                                       hold=C.FOLLOW_HOLD if run.follow else None,
                                       floor_near=0.0 if run.follow else run.peak_near)
            else:
                cmd = approach_command(result.box, run.frame_w, run.frame_h, depth_progress=depth_progress,
                                       height_cm=info.get("height"), prev_fb=run.fb, dt=now - run.last_cmd_at,
                                       base_wh=run.base_wh, floor_progress=run.peak_progress)
            if confident and run.base_wh is not None and not run.follow:
                run.recent.append((raw_near, cmd.size_progress, cmd.growth_progress, cmd.progress))
                if len(run.recent) == run.recent.maxlen:
                    confirmed = [min(values) for values in zip(*run.recent)]
                    run.peak_near = max(run.peak_near, confirmed[0])
                    run.peak_size = max(run.peak_size, confirmed[1])
                    run.peak_growth = max(run.peak_growth, confirmed[2])
                    run.peak_progress = max(run.peak_progress, confirmed[3])
            # 確かでないフレーム・開始時の大きさが決まる前は動かない
            rc = cmd.rc if confident and run.base_wh is not None else RC_ZERO
            with self._lock:
                run.box, run.score = result.box, result.score
                run.progress, run.size_progress, run.growth_progress = (cmd.progress, cmd.size_progress,
                                                                        cmd.growth_progress)
                run.closeness, run.ttc_s = cmd.closeness, cmd.ttc_s
                run.rc, run.fb, run.last_cmd_at = rc, float(rc[1]), now
                run.updates.append(now)
                run.depth_input = (seq, frame, self._norm(run, result.box), captured_at)

            # 止まる判定は、信頼度に関係なく効かせる（止まる側は常に安全）
            if run.lost >= C.TRACK_LOST_FRAMES:
                self._finish(run, "ターゲット見失いにより停止しました", "lost", "warn")
                return
            # 着いた判定は、STOP_CONFIRM_FRAMES フレーム続けて測れた値（その最大）で行う
            if run.follow:
                pass  # 追従は着いても止まらない（近すぎれば下がる。前の物に近すぎる間は進まない）
            elif run.peak_size >= 1.0:
                self._finish(run, f"「{run.label}」の手前に着きました", "arrived", "system")
                return
            elif run.peak_growth >= 1.0:
                self._finish(run, f"「{run.label}」に十分近づいたため止まりました（始めの距離の約 1/{C.STOP_GROWTH_RATIO:g}）",
                             "arrived", "system")
                return
            elif depth_progress is not None and depth_progress >= 1.0:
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
            if not depth.count or now - depth.updated_at > C.DEPTH_STALE_S:
                return None, ""
            t, c = depth.ratios()
        span = C.DEPTH_DANGER_RATIO - 1.0
        if run.follow:
            t = None  # 追従では目標が動くので、目標の奥行きの開始時との比は使わない（前の物の近さだけを見る）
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
                    d.updated_at = time.monotonic()
                if d.count == 1 or d.count % 10 == 0:  # ログは 10 回に 1 回（内部の作り）
                    t, c = d.ratios()
                    logger.debug("depth #{}: target={:.3f} (x{:.2f}) center={:.3f} (x{:.2f}) {:.0f}ms", d.count, target or 0,
                              t or 0, center or 0, c or 0, elapsed * 1000)
                run.halt.wait(max(0.0, 1.0 / C.DEPTH_MAX_HZ - elapsed))
        except Exception:  # noqa: BLE001
            logger.exception("深度推定で例外")
            self._finish(run, "奥行きの推定に失敗したため接近をやめ、ホバリングします", "error", "error")

    # ------------------------------------------------------------ follow check

    def follow_state(self) -> dict[str, Any] | None:
        """追従中なら、その番号・目標の名前・いまの枠（0〜1 の正規化座標）。LLM が枠を見直すのに使う。"""
        with self._lock:
            run = self._run
            if run is None or run.halt.is_set() or not run.follow:
                return None
            return {"run_id": run.id, "label": run.label, "box": self._norm(run, run.box)}

    def relock(self, run_id: int, frame: np.ndarray, box: Box) -> bool:
        """追従中の目標を、LLM が見直した枠で掛け直す（box はそのフレームの px）。追従が変わっていれば False。"""
        with self._lock:
            run = self._run
            if run is None or run.halt.is_set() or run.id != run_id:
                return False
            run.relock = (frame, box)
        logger.info("追従の目標を掛け直します: {} box={}", run.label, tuple(round(v) for v in box))
        return True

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
            depth_age = now - d.updated_at if d.count else None  # 最後の結果が届いてからの秒数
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
                "mode": "follow" if run.follow else "approach",
                "label": run.label,
                "box": [x / fw, y / fh, w / fw, h / fh],
                "score": round(run.score, 3),
                "confident": run.score >= C.TRACK_SCORE_MIN,
                "progress": round(run.progress, 3),
                "size_progress": round(run.size_progress, 3),
                "growth_progress": round(run.growth_progress, 3),
                "closeness": round(run.closeness, 3),
                "ttc_s": round(run.ttc_s, 2) if run.ttc_s is not None else None,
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
                "mode": ("follow" if run.follow else "approach") if active and run else None,
                "label": run.label if active and run else None,
                "progress": round(run.progress, 2) if active and run else None,
                "last": {k: self._last[k] for k in ("label", "kind", "message", "progress")} if self._last else None,
            }
