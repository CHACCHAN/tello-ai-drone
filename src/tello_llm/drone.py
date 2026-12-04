"""DJI Tello 制御ラッパー。

`DroneController` が機体とのやり取りをすべて受け持つ。

- 送信→応答待ちのコマンドは `_cmd_lock` で直列化する（djitellopy は応答キューを
  1 本しか持たないため、並行に送ると応答が入れ違う）。
- 緊急着陸はこのロックを通さず UDP を直接送るので、移動中でも LLM 推論中でもすぐ届く。
- LLM が返した値は `sanitize_command` で必ず安全範囲にクランプしてから送る。
- 接続中は Keep-Alive スレッドが `battery?` を送る。飛行中は 15 秒無通信の自動着陸を防ぎ、
  地上ではコマンド応答が届いているかを確かめる（映像が見えていても命令が届かない状態を検知する）。
- 機体を動かす前に、しばらく応答が無ければ 'command' で通信を確認する。離陸・着陸は応答に加えて
  状態パケットの高さでも判定する（応答だけが欠けても状態を取り違えない）。
- 映像は専用スレッドで受信し、最新フレームだけを保持する。未接続時はプレースホルダー画像を返す。
- 制御の状態は 待機 (idle) / 追尾 (tracking) / 手動 (manual)。追尾は tracking.VisualServo が rc 指令で行い、
  手動の操作（離着陸・移動・回転・宙返り）を始める前には必ず追尾を解除して rc 0 を送る。
"""

from __future__ import annotations

import logging
import re
import socket
import threading
import time
from collections.abc import Callable, Iterable, Mapping
from dataclasses import asdict, dataclass
from datetime import datetime
from typing import Any

import av
import cv2
import djitellopy.tello as _tello_mod
import numpy as np
from djitellopy import Tello
from loguru import logger

from . import config as C
from .config import Settings
from .tracking import VisualServo
from .vision import VisionError

# djitellopy は import した時に自分の stderr 出力を付ける。外して、記録は root（→ Loguru）だけに流す
Tello.LOGGER.removeHandler(Tello.HANDLER)

EventSink = Callable[..., None]  # (kind: str, message: str, **data) -> None
# 目標を見直す（離陸や移動の後は、LLM が見た画像と視点が変わるため）: 目標の名前 -> (枠 0〜1000, その時のフレーム, 番号)
Relocator = Callable[[str], "tuple[tuple[int, int, int, int], np.ndarray, int] | None"]

MOVE_ACTIONS = frozenset({"up", "down", "left", "right", "forward", "back"})
ROTATE_ACTIONS = frozenset({"cw", "ccw"})
SIMPLE_ACTIONS = frozenset({"takeoff", "land", "none", "stop_action"})
# LLM のツール: manual_move（画像なしの直接操縦）・approach_target（画像から目標をロックして接近）・
# follow_target（目標との距離を保ってついていく）・stop_action
TARGET_ACTIONS = frozenset({"approach_target", "follow_target"})
MANUAL_DIRECTIONS = {
    "rotate_cw": "cw", "rotate_ccw": "ccw", "forward": "forward", "back": "back",
    "left": "left", "right": "right", "up": "up", "down": "down",
}
ALL_ACTIONS = MOVE_ACTIONS | ROTATE_ACTIONS | SIMPLE_ACTIONS | TARGET_ACTIONS | {"flip", "manual_move"}
MOTION_ACTIONS = MOVE_ACTIONS | ROTATE_ACTIONS | {"takeoff", "land", "flip"}  # 手動の操作（実行中は MANUAL）

ACTION_LABELS = {
    "takeoff": "離陸",
    "land": "着陸",
    "up": "上昇",
    "down": "下降",
    "left": "左へ移動",
    "right": "右へ移動",
    "forward": "前進",
    "back": "後退",
    "cw": "右回転",
    "ccw": "左回転",
    "flip": "宙返り",
    "none": "観察のみ",
    "approach_target": "目標へ接近",
    "follow_target": "目標についていく",
    "stop_action": "停止",
    "manual_move": "手動の移動",  # 方向が不正で却下した時だけ、この名前のまま残る（正しければ up・cw などに変わる）
}
FLIP_LABELS = {"l": "左", "r": "右", "f": "前", "b": "後ろ"}
FLIP_DIRECTIONS = frozenset(FLIP_LABELS)  # Tello SDK の flip の方向（仕様なので設定にしない）


class DroneError(RuntimeError):
    """機体との通信・実行に失敗した。"""


# ---------------------------------------------------------------------------
# 安全クランプ
# ---------------------------------------------------------------------------


@dataclass(slots=True)
class PlannedStep:
    """安全範囲に収めた後のコマンド。"""

    action: str
    value: int | str | None
    requested: Any = None
    note: str = ""
    box: tuple[int, int, int, int] | None = None  # approach_target の枠 (ymin, xmin, ymax, xmax)。0〜1000

    @property
    def sdk_command(self) -> str:
        return self.action if self.value is None else f"{self.action} {self.value}"


@dataclass(frozen=True, slots=True)
class Snapshot:
    """LLM に渡した 1 枚（JPEG）と、その元のフレーム（目標のロックに使う）。"""

    jpeg: bytes | None
    frame: np.ndarray | None
    frame_seq: int
    state: dict[str, Any]
    taken_at: float = 0.0  # monotonic


@dataclass(slots=True)
class StepResult:
    action: str
    value: int | str | None
    requested: Any
    status: str  # ok | skipped | rejected | aborted | error
    note: str = ""
    tracking_started: bool = False  # approach_target・follow_target で追尾ループを始めた（画面には出さない）

    @property
    def label(self) -> str:
        name = ACTION_LABELS.get(self.action, self.action or "?")
        if self.action in MOVE_ACTIONS and self.value is not None:
            return f"{name} {self.value}cm"
        if self.action in ROTATE_ACTIONS and self.value is not None:
            return f"{name} {self.value}°"
        if self.action == "flip" and self.value is not None:
            return f"{name}（{FLIP_LABELS.get(str(self.value), self.value)}）"
        if self.action in TARGET_ACTIONS and self.value:
            return f"{name}（{self.value}）"
        return name

    def to_dict(self) -> dict[str, Any]:
        data = asdict(self)
        del data["tracking_started"]
        return data | {"label": self.label}


_NUMBER_RE = re.compile(r"-?\d+(?:\.\d+)?")


def _to_number(value: Any) -> float:
    if isinstance(value, bool) or value is None:
        raise ValueError("数値の指定がありません")
    if isinstance(value, (int, float)):
        return float(value)
    match = _NUMBER_RE.search(str(value))
    if not match:
        raise ValueError(f"数値として解釈できません: {value!r}")
    return float(match.group())


def _box_1000(raw: Mapping[str, Any], action: str = "approach_target") -> tuple[int, int, int, int]:
    """approach_target・follow_target の枠（0〜1000 の正規化座標）を検証する。"""
    try:
        ymin, xmin, ymax, xmax = (min(1000, max(0, round(_to_number(raw.get(k))))) for k in ("ymin", "xmin", "ymax", "xmax"))
    except ValueError as exc:
        raise ValueError(f"{action} の座標が不正です（ymin, xmin, ymax, xmax が必要）: {exc}") from exc
    # 0〜1000 の座標で幅 5 未満は、枠として壊れている（追えるかどうかは追尾側の TRACK_MIN_BOX_PX が見る）
    if xmax - xmin < 5 or ymax - ymin < 5:
        raise ValueError(f"{action} の枠が不正です: ({ymin}, {xmin}, {ymax}, {xmax})")
    return ymin, xmin, ymax, xmax


def sanitize_command(raw: Mapping[str, Any]) -> PlannedStep:
    """LLM の出力 1 件を検証し、安全範囲にクランプする。使えない場合は ValueError。"""
    action = str(raw.get("action") or "").strip().lower()
    requested = raw.get("value")

    if action not in ALL_ACTIONS:
        raise ValueError(f"許可されていないアクションです: {action or '(空)'}")
    if action in SIMPLE_ACTIONS:
        return PlannedStep(action, None, requested)
    if action in TARGET_ACTIONS:
        box = _box_1000(raw, action)
        label = str(raw.get("label") or requested or "目標").strip()[:40] or "目標"  # 表示用に短くする
        return PlannedStep(action, label, list(box), box=box)
    if action == "flip":
        direction = str(requested or "").strip().lower()[:1]  # "left" -> "l" なども許容
        if direction not in FLIP_DIRECTIONS:
            raise ValueError(f"flip の方向が不正です: {requested!r}")
        return PlannedStep(action, direction, requested)

    note = ""
    if action == "manual_move":
        direction = str(raw.get("direction") or "").strip().lower()
        if direction not in MANUAL_DIRECTIONS:
            raise ValueError(f"manual_move の方向が不正です: {direction or '(空)'}")
        action = MANUAL_DIRECTIONS[direction]
        requested = raw.get("amount", requested)
    if requested is None or str(requested).strip() == "":
        # 「少し」などで量の指定が無い時の既定値（以前の形式の up・cw なども manual_move と同じ扱い）
        requested = C.MANUAL_DEFAULT_DEG if action in ROTATE_ACTIONS else C.MANUAL_DEFAULT_CM
        note = "量の指定が無いため既定値"

    amount = _to_number(requested)
    if amount <= 0:
        # 負の量を絶対値にすると、頼まれたのと同じ向きに動いてしまう（向きは direction で決める）
        raise ValueError(f"量は正の数で指定してください（向きは direction で指定）: {requested!r}")
    if action in MOVE_ACTIONS:
        lo, hi, unit = C.MOVE_MIN_CM, C.MOVE_MAX_CM, "cm"
    else:
        lo, hi, unit = C.ROTATE_MIN_DEG, C.ROTATE_MAX_DEG, "°"
    clamped = min(max(round(amount), lo), hi)
    if clamped != amount:
        note = f"安全制限: {amount:g}{unit} → {clamped}{unit}"  # 頼まれた字（"10cm" など）ではなく数で書く
    return PlannedStep(action, clamped, requested, note)


# ---------------------------------------------------------------------------
# UDP 受信（djitellopy の内部ソケットを差し替える）
# ---------------------------------------------------------------------------


def _bind_udp(ip: str, port: int) -> socket.socket:
    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    try:
        sock.bind((ip, port))
    except OSError as exc:
        sock.close()
        where = f"{ip or '0.0.0.0'}:{port}"
        raise DroneError(
            f"UDP {where} を開けません（他の Tello アプリが使用中、または IP がこの PC のものではありません）: {exc}"
        ) from exc
    return sock


def _rx_loop(sock: socket.socket, field: str) -> None:
    """djitellopy の受信ループと同じ役割。ただし一時的なソケットエラーで停止しない。

    このスレッドが止まると、映像は届くのにコマンドの応答だけが一切届かなくなるため、
    ソケットが閉じられたとき以外は記録して受信を続ける。
    """
    errors = 0  # 受信エラーのログは最初の 5 回と 100 回ごとだけにする（内部の作り。設定にしない）
    while True:
        try:
            data, address = sock.recvfrom(4096)  # Tello の応答・状態パケットは 1 KB 未満
        except ConnectionResetError:
            continue  # 直前の送信先が ICMP port unreachable を返しただけ。ソケットは生きている
        except OSError as exc:
            if sock.fileno() == -1:
                return  # close() された
            errors += 1
            if errors <= 5 or errors % 100 == 0:
                logger.warning("UDP 受信エラー ({}, {} 回目): {}", field, errors, exc)
            time.sleep(0.05)  # エラーが続く時に空回りしない（内部の作り）
            continue
        drone = _tello_mod.drones.get(address[0])
        if drone is None:
            logger.debug("rx {} from unknown host {}: {!r}", field, address, data[:60])
            continue
        if field == "responses":
            logger.debug("rx {!r}", data)
            drone["responses"].append(data)
        else:
            try:
                drone["state"] = Tello.parse_state(data.decode("ascii", "replace"))
            except Exception:  # noqa: BLE001 - 壊れたパケットは捨てる
                continue


def _init_udp_transport(local_ip: str | None) -> None:
    """djitellopy は最初の Tello() で 0.0.0.0 に固定バインドする。

    その前に自前でソケットを作って差し込むことで、
    - TELLO_LOCAL_IP 指定時は Tello 側 NIC の IP に限定してバインドでき、
    - 受信スレッドが Windows 特有の例外で止まらないようにする。
    """
    if _tello_mod.threads_initialized:
        return
    bind_ip = local_ip or ""
    cmd_sock = _bind_udp(bind_ip, Tello.CONTROL_UDP_PORT)
    try:
        state_sock = _bind_udp(bind_ip, Tello.STATE_UDP_PORT)
    except DroneError:
        cmd_sock.close()
        raise
    _tello_mod.client_socket = cmd_sock
    threading.Thread(target=_rx_loop, args=(cmd_sock, "responses"), name="tello-cmd-rx", daemon=True).start()
    threading.Thread(target=_rx_loop, args=(state_sock, "state"), name="tello-state-rx", daemon=True).start()
    _tello_mod.threads_initialized = True


# ---------------------------------------------------------------------------
# 映像受信
# ---------------------------------------------------------------------------


class _VideoReceiver(threading.Thread):
    """Tello の H.264 UDP ストリームをデコードし、最新フレームをコールバックに渡す。"""

    def __init__(self, url: str, on_frame: Callable[[np.ndarray], None]) -> None:
        super().__init__(name="tello-video", daemon=True)
        self._url = url
        self._on_frame = on_frame
        self._halt = threading.Event()

    def stop(self) -> None:
        self._halt.set()

    def run(self) -> None:
        while not self._halt.is_set():
            container = None
            try:
                # (開くまでの待ち時間, 受信が途切れてから諦めるまでの時間)
                container = av.open(self._url, timeout=(C.CONNECT_TIMEOUT_S, C.VIDEO_READ_TIMEOUT_S))
                for packet in container.demux(video=0):
                    if self._halt.is_set():
                        break
                    try:
                        frames = packet.decode()
                    except av.error.FFmpegError:
                        continue  # 欠けたパケットは捨てて次のキーフレームを待つ
                    for frame in frames:
                        self._on_frame(frame.to_ndarray(format="bgr24"))
            except Exception as exc:  # noqa: BLE001 - タイムアウト等。少し待って開き直す
                logger.debug("video receiver restart: {}", exc)
            finally:
                if container is not None:
                    try:
                        container.close()
                    except Exception:  # noqa: BLE001
                        pass
            self._halt.wait(C.VIDEO_REOPEN_WAIT_S)


def _render_placeholder(title: str, subtitle: str) -> bytes:
    """映像が無いときに配信する待機画面（ASCII のみ: cv2.putText は日本語非対応）。

    大きさ・色・品質は Tello の映像（960x720）に合わせた描画の中身なので、設定にはしない。
    """
    w, h = 960, 720
    img = np.zeros((h, w, 3), np.uint8)
    img[:] = (23, 15, 11)
    for x in range(0, w, 48):
        cv2.line(img, (x, 0), (x, h), (40, 30, 24), 1)
    for y in range(0, h, 48):
        cv2.line(img, (0, y), (w, y), (40, 30, 24), 1)
    cx, cy = w // 2, h // 2
    cv2.circle(img, (cx, cy), 90, (90, 70, 55), 1, cv2.LINE_AA)
    cv2.line(img, (cx - 130, cy), (cx - 30, cy), (90, 70, 55), 1, cv2.LINE_AA)
    cv2.line(img, (cx + 30, cy), (cx + 130, cy), (90, 70, 55), 1, cv2.LINE_AA)

    def centered(text: str, y: int, scale: float, color: tuple[int, int, int], thick: int) -> None:
        (tw, _), _ = cv2.getTextSize(text, cv2.FONT_HERSHEY_DUPLEX, scale, thick)
        cv2.putText(img, text, ((w - tw) // 2, y), cv2.FONT_HERSHEY_DUPLEX, scale, color, thick, cv2.LINE_AA)

    centered(title, cy - 150, 1.6, (235, 225, 215), 2)
    centered(subtitle, cy + 160, 0.8, (170, 150, 135), 1)
    cv2.putText(img, datetime.now().strftime("%H:%M:%S"), (w - 150, h - 24),
                cv2.FONT_HERSHEY_SIMPLEX, 0.7, (130, 115, 100), 1, cv2.LINE_AA)
    cv2.putText(img, "AI.dro", (24, h - 24), cv2.FONT_HERSHEY_SIMPLEX, 0.7, (130, 115, 100), 1, cv2.LINE_AA)
    ok, buf = cv2.imencode(".jpg", img, [cv2.IMWRITE_JPEG_QUALITY, 70])
    return buf.tobytes() if ok else b""


_CONTROL_REPLY_RE = re.compile(r"^(ok|error\b.*|unknown command.*|out of range.*|forced stop.*)$",
                               re.IGNORECASE | re.DOTALL)


def _is_control_reply(text: str) -> bool:
    """制御コマンドへの応答（ok / error ...）か。問い合わせの応答（"87" など）なら False。"""
    return bool(_CONTROL_REPLY_RE.match(text))


def _int_or_none(value: Any) -> int | None:
    try:
        return int(value)
    except (TypeError, ValueError):
        return None


# ---------------------------------------------------------------------------
# DroneController
# ---------------------------------------------------------------------------


class DroneController:
    """Tello をスレッドセーフに操作する。ドローン未接続でも全メソッドが安全に呼べる。"""

    def __init__(self, settings: Settings, on_event: EventSink | None = None) -> None:
        self._settings = settings
        self._on_event = on_event
        self._tello: Tello | None = None

        self._cmd_lock = threading.Lock()  # 送信→応答待ちを直列化
        self._lock = threading.Lock()  # 以下の共有状態を保護
        self._connection = "disconnected"  # disconnected | connecting | connected | error
        self._connection_error: str | None = None
        # 一度でも接続できたか。接続し直しの途中・失敗の後も、機体への送信（指示・Keep-Alive）は止めない
        self._linked = False
        self._flying = False
        self._flight_changed_at = 0.0  # 飛行フラグを最後に切り替えた時刻 (monotonic)
        self._epoch = 0  # 停止・緊急操作のたびに増え、それ以前の計画を無効にする
        # 接続の番号。接続に成功した時と、通信が途絶えた時に増える。LLM の会話の記憶はこの番号の間だけ保つ
        self._session = 0
        self._cancel_reason = "緊急操作"  # 最後に epoch を進めた理由（記録の「…によりキャンセルされました」）
        self._executing = False
        self._battery_query: int | None = None
        self._landing_guard: threading.Thread | None = None

        self._last_tx = 0.0  # 最後に機体へ送信した時刻 (monotonic)
        self._last_reply_at = 0.0  # 最後にコマンド応答を受け取った時刻 (monotonic)
        self._no_reply_count = 0  # 応答が無かったコマンドの連続回数
        self._state_obj: dict | None = None
        self._state_at = 0.0
        self._link_warned = False

        self._frame_cond = threading.Condition()
        self._frame: np.ndarray | None = None
        self._frame_seq = 0
        self._frame_at = 0.0
        self._jpeg_lock = threading.Lock()
        self._jpeg_seq = -1
        self._jpeg = b""
        self._placeholder_key: tuple[str, int] | None = None
        self._placeholder = b""
        self._video: _VideoReceiver | None = None

        self._manual = False  # 手動の操作（離着陸・移動・回転・宙返り）を機体へ送っている間 True
        self._last_rc: tuple[int, int, int, int] | None = None
        self._servo = VisualServo(settings, frames=self._wait_frame, rc=self._send_rc, flight=self._flight_info,
                                  emit=self._emit)
        self._servo.preload()

        self._stop = threading.Event()
        self._monitor = threading.Thread(target=self._monitor_loop, name="tello-monitor", daemon=True)
        self._monitor.start()

    # ------------------------------------------------------------------ events

    def _emit(self, kind: str, message: str, **data: Any) -> None:
        level = "WARNING" if kind in {"warn", "error", "emergency"} else "INFO"
        logger.log(level, "[{}] {}", kind, message)  # 文は引数で渡す（文中の { } は書式として読まれない）
        if self._on_event is not None:
            try:
                self._on_event(kind, message, **data)
            except Exception:  # noqa: BLE001 - ログ表示の失敗で制御を止めない
                logger.exception("event sink failed")

    # -------------------------------------------------------------- connection

    def connect(self) -> bool:
        """接続処理をバックグラウンドで開始する。すでに接続処理中なら False。"""
        with self._lock:
            if self._connection == "connecting":
                return False
            was_connected = self._connection == "connected"
            self._connection = "connecting"
            self._connection_error = None
        threading.Thread(target=self._connect_worker, args=(was_connected,), name="tello-connect",
                         daemon=True).start()
        return True

    def _connect_worker(self, was_connected: bool) -> None:
        try:
            self._connect_steps()
        except Exception as exc:  # noqa: BLE001 - どんな失敗でも「接続中」のまま固まらせない
            expected = isinstance(exc, (DroneError, OSError))
            if not expected:
                logger.exception("connect failed")
            with self._lock:
                # 接続し直しに失敗しても「接続済み」に戻す。「失敗」にすると Keep-Alive と指示が止まり、
                # 飛んでいる機体に着陸の指示も送れなくなる（通信の様子は link・responding で画面に出る）
                self._connection = "connected" if was_connected else "error"
                self._connection_error = str(exc)
            hint = "" if expected else "（内部エラー）"
            if was_connected:
                self._emit("error", f"接続し直せませんでした{hint}: {exc}  機体との通信は引き続き確かめます。")
            else:
                self._emit("error", f"接続に失敗しました{hint}: {exc}  PC が Tello の Wi-Fi に接続されているか確認してください。")

    def _connect_steps(self) -> None:
        s = self._settings
        logger.info("Tello ({}) に接続します", s.tello_host)
        self._emit("system", "Tello に接続しています…")
        if self._tello is None:
            _init_udp_transport(s.tello_local_ip)
            # タイムアウト等はこのクラスが日本語で通知するので、djitellopy 自身の警告（二重表示）は抑える
            Tello.LOGGER.setLevel(logging.ERROR)
            self._tello = Tello(host=s.tello_host)
        with self._cmd_lock:
            self._send("command", C.CONNECT_TIMEOUT_S, attempts=C.CONNECT_ATTEMPTS)

        if not self._wait_for_state(C.STATE_WAIT_S):
            self._emit("warn", "機体の状態パケット (UDP 8890) が届きません。"
                               "Windows ファイアウォールで Python の受信が許可されているか確認してください。")
        battery = None
        with self._cmd_lock:
            try:
                self._send("streamon", C.CONNECT_TIMEOUT_S, attempts=C.CONNECT_ATTEMPTS)
            except DroneError as exc:
                self._emit("warn", f"映像ストリームを開始できませんでした: {exc}")
            try:
                battery = self._query_int("battery?")
            except DroneError:
                pass
        self._start_video()
        with self._lock:
            self._connection = "connected"
            self._linked = True
            self._session += 1
            if battery is not None:
                self._battery_query = battery
        suffix = f"（バッテリー {battery}%）" if battery is not None else ""
        self._emit("system", f"Tello に接続しました{suffix}")

    def _wait_for_state(self, timeout: float) -> bool:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if self._current_state():
                return True
            time.sleep(0.05)  # 見に行く間隔（内部の作り）
        return False

    def _start_video(self) -> None:
        if self._video is not None and self._video.is_alive():
            return
        url = f"udp://@{self._settings.tello_local_ip or '0.0.0.0'}:{Tello.VS_UDP_PORT}"
        self._video = _VideoReceiver(url, self._on_frame)
        self._video.start()

    # --------------------------------------------------------------- low level

    def _require_tello(self) -> Tello:
        if self._tello is None:
            raise DroneError("Tello に接続されていません")
        return self._tello

    # 送受信はすべて `_cmd_lock` を保持して行う（緊急用の `_send_raw` を除く）。
    # djitellopy の send_command_with_return は「最初に届いたもの」を応答とみなすため、
    # 前の問い合わせへの遅れた応答（例: battery? の "87"）を takeoff の応答と取り違える。
    # ここでは制御コマンドには ok/error 系だけ、問い合わせには ok 以外だけを応答として受け取る。

    def _transmit(self, command: str, *, clear: bool = True) -> None:
        tello = self._require_tello()
        if clear:
            tello.get_own_udp_object()["responses"].clear()  # 前のコマンドへの遅れた応答を捨てる
        logger.debug("tx {!r}", command)
        self._last_tx = time.monotonic()
        _tello_mod.client_socket.sendto(command.encode("utf-8"), tello.address)

    def _await_reply(self, command: str, deadline: float, *, control: bool) -> str | None:
        """deadline (monotonic) まで応答を待つ。届かなければ None。"""
        responses = self._require_tello().get_own_udp_object()["responses"]
        while True:
            while responses:
                text = responses.pop(0).decode("utf-8", "replace").strip()
                if _is_control_reply(text) == control:
                    self._note_reply()
                    logger.debug("   {!r} -> {!r}", command, text)
                    return text
                logger.debug("   {!r}: 別コマンドへの遅れた応答 {!r} を無視", command, text)
            if time.monotonic() >= deadline:
                return None
            time.sleep(0.02)  # 応答を見に行く間隔（内部の作り。待つ長さは deadline が決める）

    def _note_reply(self) -> None:
        with self._lock:
            self._last_reply_at = time.monotonic()
            recovered = self._no_reply_count >= C.NO_REPLY_LIMIT
            self._no_reply_count = 0
        if recovered:
            self._emit("system", "Tello のコマンド応答が戻りました")

    def _note_no_reply(self, command: str) -> None:
        with self._lock:
            self._no_reply_count += 1
            count = self._no_reply_count
        # 機体の電源を切ったまま接続していると、Keep-Alive のたびに出続ける（実機で 24 分に 179 行）。
        # 「応答なし」と判定するまでは毎回、その後は 30 回に 1 回だけ出す（内部の作り）
        if count <= C.NO_REPLY_LIMIT or count % 30 == 0:
            logger.warning("'{}' に応答がありません（連続 {} 回）", command, count)

    def _send(self, command: str, timeout: float, attempts: int = 1) -> str:
        """制御コマンドを送り 'ok' を待つ。

        応答が無いときだけ再送する（error 応答は機体に届いた証拠なので再送しない）。
        移動系は attempts=1 にする（応答だけ欠落した場合に再送すると二重に動くため）。
        """
        for attempt in range(max(1, attempts)):
            started = time.monotonic()
            self._transmit(command)
            reply = self._await_reply(command, started + timeout, control=True)
            if reply is None:
                self._note_no_reply(command)
                continue
            if reply.lower() == "ok":
                if attempt:
                    logger.info("'{}' は {} 回目の送信で応答がありました", command, attempt + 1)
                return reply
            raise DroneError(f"Tello が '{command}' を拒否しました（{reply}）")
        raise DroneError(f"'{command}' に {timeout:.0f} 秒以内に応答がありません"
                         f"{'（' + str(attempts) + ' 回送信）' if attempts > 1 else ''}")

    def _query(self, command: str) -> str:
        """読み取りクエリ（例: battery?）。"""
        started = time.monotonic()
        self._transmit(command)
        reply = self._await_reply(command, started + C.QUERY_TIMEOUT_S, control=False)
        if reply is None:
            self._note_no_reply(command)
            raise DroneError(f"'{command}' に応答がありません")
        return reply

    def _handshake(self) -> None:
        """しばらく応答が無かったら、機体を動かす前に 'command' で通信を確かめる（何度送っても無害）。"""
        with self._lock:
            idle = time.monotonic() - self._last_reply_at
        if idle <= C.HANDSHAKE_IDLE_S:
            return
        try:
            self._send("command", C.HANDSHAKE_TIMEOUT_S, attempts=C.HANDSHAKE_ATTEMPTS)
        except DroneError as exc:
            raise DroneError("Tello がコマンドに応答しないため送信を中止しました。"
                             "Wi-Fi の電波状況と機体の電源を確認してください") from exc

    def _query_int(self, command: str) -> int:
        response = self._query(command)
        value = _int_or_none(response)
        if value is None:
            raise DroneError(f"'{command}' の応答を解釈できません: {response!r}")
        return value

    def _send_raw(self, command: str) -> None:
        """応答を待たずに送る。ロック不要（緊急用）。"""
        self._require_tello().send_command_without_return(command)
        self._last_tx = time.monotonic()

    def _send_rc(self, lr: int, fb: int, ud: int, yaw: int) -> None:
        """連続速度指令（応答は返らない）。_cmd_lock を取らない: 問い合わせの応答待ちと並行して送ってよい。

        Keep-Alive の時計（_last_tx）は進めない。追尾中も battery? で応答の有無を確かめ続けるため。
        """
        tello = self._tello
        if tello is None:
            return
        rc = tuple(max(-100, min(100, int(v))) for v in (lr, fb, ud, yaw))  # Tello SDK の rc は -100〜100
        command = "rc {} {} {} {}".format(*rc)
        _tello_mod.client_socket.sendto(command.encode("ascii"), tello.address)
        if rc != self._last_rc:  # 30Hz で同じ値を送り続けるので、変わった時だけ記録する
            logger.debug("tx {!r}", command)
            self._last_rc = rc  # type: ignore[assignment]

    def _wait_frame(self, last_seq: int, timeout: float) -> tuple[int, np.ndarray | None, float]:
        """追尾ループ用: last_seq より新しいフレームを待つ。(番号, フレーム, 受信時刻)。"""
        with self._frame_cond:
            self._frame_cond.wait_for(lambda: self._frame_seq != last_seq, timeout)
            return self._frame_seq, self._frame, self._frame_at

    def _flight_info(self) -> dict[str, Any]:
        s = self.status()
        return {"connected": s["connection"] == "connected", "flying": s["flying"], "link": s["link"],
                "battery": s["battery"], "height": s["height_cm"]}

    def _current_state(self) -> dict[str, Any]:
        if self._tello is None:
            return {}
        try:
            return self._tello.get_own_udp_object()["state"]
        except KeyError:
            return {}

    # ------------------------------------------------------- monitor/keepalive

    def _monitor_loop(self) -> None:
        while not self._stop.wait(0.25):  # 見回りの間隔（内部の作り。判定の秒数は設定で決める）
            try:
                self._track_link()
                self._keepalive_tick()
            except Exception:  # noqa: BLE001
                logger.exception("monitor loop error")

    def _track_link(self) -> None:
        state = self._current_state()
        now = time.monotonic()
        if state and state is not self._state_obj:  # 状態パケットごとに新しい dict になる
            self._state_obj = state
            self._state_at = now
            if self._link_warned:
                self._link_warned = False
                self._emit("system", "機体との通信が回復しました")
        with self._lock:
            connected = self._connection == "connected"
        if connected and self._state_at and now - self._state_at > C.LINK_LOST_AFTER_S and not self._link_warned:
            self._link_warned = True
            with self._lock:
                self._session += 1  # 切断: 会話の記憶を区切る
            self._emit("warn", "機体からの状態パケットが途絶えました（Wi-Fi 切断の可能性）")

    def _keepalive_tick(self) -> None:
        """接続中は地上でも定期的に battery? を送る。

        飛行中は 15 秒の自動着陸を防ぎ、地上ではコマンド応答が生きているかを常に確かめる
        （届かなくなっていれば、ユーザーが指示を出す前に画面へ警告を出す）。
        """
        with self._lock:
            linked = self._linked  # 接続し直しの途中も送る（飛行中に 15 秒途切れると自動で着陸する）
            flying = self._flying
        if not linked or time.monotonic() - self._last_tx < C.KEEPALIVE_INTERVAL_S:
            return
        if not self._cmd_lock.acquire(blocking=False):
            return  # 別のコマンドを実行中 = 通信が続いている
        try:
            battery = self._query_int("battery?")
            with self._lock:
                self._battery_query = battery
        except DroneError:
            with self._lock:
                count = self._no_reply_count
            # 飛行中は自動着陸が近いので 1 回目で、地上では「応答なし」と同じ回数で知らせる
            if count == (1 if flying else C.NO_REPLY_LIMIT):
                hint = ("飛行中の場合、Tello は 15 秒間コマンドが届かないと自動で着陸します。" if flying else
                        "Wi-Fi の電波状況と、機体の電源（地上で放置すると自動で切れます）を確認してください。")
                self._emit("warn", f"Tello がコマンドに応答していません。{hint}")
        finally:
            self._cmd_lock.release()

    # ------------------------------------------------------------------- video

    def _on_frame(self, frame: np.ndarray) -> None:
        with self._frame_cond:
            self._frame = frame
            self._frame_seq += 1
            self._frame_at = time.monotonic()
            self._frame_cond.notify_all()

    def _video_state(self) -> str:
        if self._frame is None:
            return "off"
        return "live" if time.monotonic() - self._frame_at <= C.VIDEO_STALE_AFTER_S else "stale"

    def next_stream_jpeg(self, last_seq: int, timeout: float = 0.5) -> tuple[int, bytes | None]:
        """MJPEG 配信用。新しいフレームを待って JPEG を返す。映像が無ければ待機画面を返す。

        timeout は待機画面を描き直す間隔（内部の作り）。
        """
        with self._frame_cond:
            self._frame_cond.wait_for(lambda: self._frame_seq != last_seq, timeout)
            seq, frame, at = self._frame_seq, self._frame, self._frame_at
        if frame is not None and time.monotonic() - at <= C.VIDEO_STALE_AFTER_S:
            if seq == last_seq:
                return seq, None
            with self._jpeg_lock:  # 複数クライアントで同じフレームを二重にエンコードしない
                if self._jpeg_seq != seq:
                    ok, buf = cv2.imencode(".jpg", frame, [cv2.IMWRITE_JPEG_QUALITY, C.STREAM_JPEG_QUALITY])
                    if ok:
                        self._jpeg, self._jpeg_seq = buf.tobytes(), seq
                return seq, self._jpeg
        return seq, self._placeholder_jpeg()

    def _placeholder_jpeg(self) -> bytes:
        with self._lock:
            connection = self._connection
        if connection == "connecting":
            title, sub = "CONNECTING...", "Linking with Tello over Wi-Fi"
        elif connection == "connected":
            title, sub = ("VIDEO SIGNAL LOST", "Waiting for the video stream to resume") if self._frame is not None \
                else ("WAITING FOR VIDEO", "Video stream (UDP 11111) not received yet")
        elif connection == "error":
            title, sub = "CONNECTION FAILED", "Check the Tello Wi-Fi, then press CONNECT again"
        else:
            title, sub = "NO SIGNAL", "Press CONNECT to link with Tello"
        key = (title, int(time.time()))
        with self._jpeg_lock:
            if key != self._placeholder_key:
                self._placeholder = _render_placeholder(title, sub)
                self._placeholder_key = key
            return self._placeholder

    def llm_snapshot(self) -> Snapshot:
        """LLM に渡す最新フレームの JPEG（古い映像は渡さない）と、その元のフレーム・機体状態。"""
        with self._frame_cond:
            frame, at, seq = self._frame, self._frame_at, self._frame_seq
        image = None
        if frame is not None and time.monotonic() - at <= C.VIDEO_STALE_AFTER_S:
            small = frame
            h, w = frame.shape[:2]
            if w > C.LLM_IMAGE_WIDTH:
                small = cv2.resize(frame, (C.LLM_IMAGE_WIDTH, round(h * C.LLM_IMAGE_WIDTH / w)),
                                   interpolation=cv2.INTER_AREA)
            ok, buf = cv2.imencode(".jpg", small, [cv2.IMWRITE_JPEG_QUALITY, C.LLM_IMAGE_JPEG_QUALITY])
            image = buf.tobytes() if ok else None
        return Snapshot(image, frame if image is not None else None, seq, self.status(), time.monotonic())

    # ------------------------------------------------------------------ status

    @property
    def epoch(self) -> int:
        return self._epoch

    def status(self) -> dict[str, Any]:
        state = self._current_state()
        now = time.monotonic()
        with self._lock:
            connection = self._connection
            error = self._connection_error
            flying = self._flying
            executing = self._executing
            battery_query = self._battery_query
            no_reply = self._no_reply_count
            manual = self._manual
        servo = self._servo.summary()
        tracking_ok, tracking_reason = self._servo.availability()
        battery = _int_or_none(state.get("bat")) if state else None
        if battery is None:
            battery = battery_query
        templ, temph = _int_or_none(state.get("templ")), _int_or_none(state.get("temph"))
        if connection != "connected":
            link = "offline"
        elif not self._state_at:
            link = "unknown"
        else:
            link = "lost" if now - self._state_at > C.LINK_LOST_AFTER_S else "ok"
        return {
            "connection": connection,
            "session": self._session,
            "error": error,
            "link": link,
            # コマンド応答が続けて欠けていれば False（状態パケットや映像が届いていても命令は届いていない）
            "responding": None if connection != "connected" else no_reply < C.NO_REPLY_LIMIT,
            "flying": flying,
            "executing": executing,
            "battery": battery,
            "height_cm": _int_or_none(state.get("h")) if state else None,
            "tof_cm": _int_or_none(state.get("tof")) if state else None,
            "temperature_c": (templ + temph) / 2 if templ is not None and temph is not None else None,
            "flight_time_s": _int_or_none(state.get("time")) if state else None,
            "video": self._video_state(),
            "host": self._settings.tello_host,
            # 制御の状態: idle（待機・ホバリング）/ tracking（目標へ接近中）/ manual（手動の操作を実行中）
            "control": "tracking" if servo["active"] else "manual" if manual else "idle",
            "tracking": servo,
            "tracking_available": tracking_ok,
            "tracking_unavailable_reason": tracking_reason,
        }

    def telemetry(self) -> dict[str, Any]:
        """WebSocket でオーバーレイに流す値（追尾中は毎フレーム変わる）。"""
        with self._lock:
            manual = self._manual
            flying = self._flying
        servo = self._servo.telemetry()
        control = "tracking" if servo["active"] else "manual" if manual else "idle"
        return {"control": control, "flying": flying, "servo": servo, "ts": time.time()}

    # --------------------------------------------------------------- execution

    def execute(self, commands: Iterable[Mapping[str, Any]], epoch: int, *, snapshot: Snapshot | None = None,
                relocate: Relocator | None = None, watched: Callable[[], bool] | None = None) -> list[StepResult]:
        """LLM の計画を検証・クランプして順に実行する。

        `epoch` は計画を立て始めた時点の値。途中で停止・緊急操作があれば残りは破棄する。
        `snapshot` は LLM に見せた 1 枚（approach_target の枠はこの画像の座標）。計画の途中で機体が動いた後は、
        視点が変わっているので `relocate` で目標を見直す。接近は非同期に始まり、それより後のステップは実行しない。
        `watched` は、いま操作画面が開いているか（Web 画面から呼ぶ時だけ渡す）。開いていなければ接近を始めない
        （画面が閉じると接近は止まるので、見ていない所で始めない）。
        """
        results: list[StepResult] = []
        halted = False
        moved = False  # この計画で機体が動いた（LLM が見た画像と視点が変わった）
        approaching = False
        with self._lock:
            self._executing = True
        try:
            for index, raw in enumerate(commands):
                raw = raw if isinstance(raw, Mapping) else {}
                action = str(raw.get("action") or "")
                if index >= C.MAX_STEPS_PER_INSTRUCTION:
                    result = StepResult(action, None, raw.get("value"), "skipped",
                                        f"1 回の指示で実行できるのは {C.MAX_STEPS_PER_INSTRUCTION} ステップまでです")
                else:
                    try:
                        step = sanitize_command(raw)
                    except ValueError as exc:
                        result = StepResult(action, None, raw.get("value"), "rejected", str(exc))
                    else:
                        if self._epoch != epoch:
                            result = StepResult(step.action, step.value, step.requested, "aborted",
                                                self._cancelled())
                        elif halted:
                            result = StepResult(step.action, step.value, step.requested, "skipped",
                                                "前のステップが失敗したため実行しません")
                        elif approaching:
                            result = StepResult(step.action, step.value, step.requested, "skipped",
                                                "目標への接近を始めたため実行しません（次の指示を待ちます）")
                        else:
                            result = self._run_step(step, epoch, snapshot=None if moved else snapshot,
                                                    relocate=relocate, watched=watched)
                        if result.status == "ok":
                            moved = moved or step.action in MOTION_ACTIONS
                            # 「すでに目標の手前」で始めなかった時は、後ろのステップを止めない
                            approaching = approaching or result.tracking_started
                halted = halted or result.status in {"error", "rejected", "aborted"}
                results.append(result)
                self._emit("command", result.label, **result.to_dict())
        finally:
            with self._lock:
                self._executing = False
        return results

    def _bump_epoch(self, reason: str) -> None:
        """それより前の計画（実行待ち・推論中）をすべて無効にする。reason は記録に出す止めた理由（「停止の指示」など）。"""
        with self._lock:
            self._epoch += 1
            self._cancel_reason = reason

    def _cancelled(self, what: str = "キャンセルされました") -> str:
        return f"{self._cancel_reason}により{what}"

    def _run_step(self, step: PlannedStep, epoch: int, *, snapshot: Snapshot | None = None,
                  relocate: Relocator | None = None, watched: Callable[[], bool] | None = None) -> StepResult:
        def result(status: str, note: str = "") -> StepResult:
            notes = "／".join(n for n in (step.note, note) if n)
            return StepResult(step.action, step.value, step.requested, status, notes)

        if step.action == "none":
            return result("ok", "移動なし")
        if step.action == "stop_action":
            return result("ok", self._hover("停止の指示により接近をやめ、ホバリングします"))

        with self._lock:
            linked = self._linked
            flying = self._flying
        if not linked:
            return result("skipped", "未接続のため実行しません（シミュレーション）")
        status = self.status()
        battery, height = status["battery"], status["height_cm"]
        if status["link"] == "lost":
            if step.action != "land":
                return result("error", "機体との通信が途絶しているため中止しました")
            # 着陸だけは、届くかもしれないので送る（応答は待たず、着地は状態パケットで確かめる）
            sent, note = self._land_blind()
            return result("ok" if sent else "error", note)

        if step.action in TARGET_ACTIONS:
            if not flying:
                return result("skipped", "飛行中ではありません（先に離陸が必要です）")
            return self._start_approach(step, epoch, snapshot, relocate, battery, result, watched)

        if step.action == "takeoff":
            # 状態パケットは応答より少し遅れる（着陸直後はまだ高さが残る）ので、ここでは飛行フラグだけを見る
            if flying:
                return result("skipped", "すでに飛行中です")
            if battery is not None and battery < C.MIN_BATTERY_TAKEOFF:
                return result("error", f"バッテリー {battery}% では離陸できません（{C.MIN_BATTERY_TAKEOFF}% 以上が必要）")
        elif step.action == "land":
            # 飛行フラグだけで判断しない（離陸の応答が欠けていても機体は浮いているかもしれない）。
            # 離着陸の直後は状態パケットが追いついていないことがあるので、その間は省略しない。
            settled = time.monotonic() - self._flight_changed_at > C.STATE_CATCHUP_S
            if not flying and settled and self._is_grounded():
                return result("skipped", "すでに着陸しています")
        else:
            if not flying:
                return result("skipped", "飛行中ではありません（先に離陸が必要です）")
            if step.action == "flip" and battery is not None and battery < C.MIN_BATTERY_FLIP:
                return result("skipped", f"宙返りにはバッテリー {C.MIN_BATTERY_FLIP}% 以上が必要です（現在 {battery}%）")
            if step.action == "up" and height is None:
                # 高さが分からないと、高度の上限を守れない（状態パケットが届いていない）
                return result("skipped", "高さが分からないため上昇しません（機体の状態パケットが届いていません）")
            if step.action == "up" and height is not None and isinstance(step.value, int):
                room = C.MAX_HEIGHT_CM - height
                if room < C.MOVE_MIN_CM:
                    return result("skipped", f"高度上限 {C.MAX_HEIGHT_CM}cm に達しています")
                if step.value > room:
                    step.note = "／".join(n for n in (step.note, f"高度上限により {step.value}cm → {room}cm") if n)
                    step.value = room

        # 手動の操作は、追尾中でも先に解除して rc 0 でホバリングさせてから送る
        if self._servo.cancel("手動の操作のため接近をやめました"):
            time.sleep(C.MANUAL_AFTER_CANCEL_S)

        timeout = {"takeoff": C.TAKEOFF_TIMEOUT_S, "land": C.LAND_TIMEOUT_S}.get(step.action, C.MOVE_TIMEOUT_S)
        # 前のコマンドの終わりを待つ上限は、いちばん長く待つ着陸から決める（設定を増やさない）
        if not self._cmd_lock.acquire(timeout=C.LAND_TIMEOUT_S * 2):
            return result("error", self._busy_message())
        sent = False  # 機体へ送り始めた（この後に止められたら、離着陸の結果は状態パケットで確かめる）
        try:
            if self._epoch != epoch:
                return result("aborted", self._cancelled())
            self._handshake()
            if self._epoch != epoch:
                return result("aborted", self._cancelled())
            with self._lock:
                self._manual = True
            sent = True
            if step.action == "takeoff":
                extra = self._do_takeoff()
            elif step.action == "land":
                extra = self._do_land()
            else:
                self._send(step.sdk_command, timeout)
                extra = ""
        except DroneError as exc:
            if self._epoch != epoch:
                return self._interrupted(step, sent, result)
            return result("error", str(exc))
        finally:
            with self._lock:
                self._manual = False
            self._cmd_lock.release()

        with self._lock:
            # 送信中に停止・緊急操作が入った場合、受け取った ok は stop/land への応答かもしれない
            interrupted = self._epoch != epoch
            if not interrupted and step.action in {"takeoff", "land"}:
                self._flying = step.action == "takeoff"
                self._flight_changed_at = time.monotonic()
        if interrupted:
            return self._interrupted(step, sent, result)
        return result("ok", extra)

    def _interrupted(self, step: PlannedStep, sent: bool, result: Callable[..., StepResult]) -> StepResult:
        """送っている途中で止められた。離着陸なら、飛行フラグは状態パケットの高さで後から合わせる。"""
        if sent and step.action in {"takeoff", "land"}:
            self._start_flight_check()
        return result("aborted", self._cancelled("中断されました"))

    def _busy_message(self) -> str:
        guard = self._landing_guard
        if guard is not None and guard.is_alive():
            return "着陸を確かめている間は実行できません。着地してから、もう一度指示してください"
        return "機体がビジー状態のため実行できませんでした"

    def _start_flight_check(self) -> None:
        threading.Thread(target=self._check_flight, name="tello-flight-check", daemon=True).start()

    def _check_flight(self) -> None:
        """離着陸の途中で止めた後: 離陸・着陸を終える（または止まる）のを待ってから、高さで飛行フラグを合わせる。

        応答の ok は stop への物かもしれないので当てにしない。待つ長さは、緊急着陸の確認と同じ LAND_CONFIRM_S。
        """
        with self._lock:
            changed_at = self._flight_changed_at
        if self._stop.wait(C.LAND_CONFIRM_S):
            return
        airborne, grounded = self._is_airborne(), self._is_grounded()
        was = None
        with self._lock:
            guard = self._landing_guard
            if guard is not None and guard.is_alive():
                return  # 緊急着陸の確認が動いている: 飛行フラグはそちらが決める
            if self._flight_changed_at != changed_at:
                return  # その後の離着陸の結果で、もう合わせてある
            if airborne or grounded:
                was = self._flying
                self._flying = airborne
                self._flight_changed_at = time.monotonic()
        if not (airborne or grounded):
            self._emit("warn", "離着陸の途中で止めた後の高さが分かりません。機体の様子を確かめてください。")
        elif was != airborne:
            self._emit("system", "機体は浮いています（止めた後の高さから判断）" if airborne
                       else "機体は地上にいます（止めた後の高さから判断）")

    def _land_blind(self) -> tuple[bool, str]:
        """通信が途絶えている時の着陸: 応答を待たずに land を送り、着地は着陸確認スレッドで確かめる。(送れたか, 説明)"""
        self._servo.cancel("着陸のため接近をやめました")
        try:
            self._send_raw("land")
        except OSError as exc:
            return False, f"着陸命令を送れませんでした: {exc}"
        self._start_landing_guard()
        return True, "通信が途絶えているため、応答を待たずに着陸命令を送りました（着地は機体の高さで確かめます）"

    def _start_approach(self, step: PlannedStep, epoch: int, snapshot: Snapshot | None, relocate: Relocator | None,
                        battery: int | None, result: Callable[..., StepResult],
                        watched: Callable[[], bool] | None) -> StepResult:
        """approach_target・follow_target: 目標の枠からテンプレートを作り、追尾ループを始めてすぐ戻る（LLM のターンを待たせない）。"""
        label = str(step.value or "目標")
        follow = step.action == "follow_target"
        what = "追従" if follow else "接近"
        if watched is not None and not watched():
            return result("error", f"操作画面との接続が無いため{what}を始めません（画面を開いたまま指示してください）")
        available, reason = self._servo.availability()
        if not available:
            return result("error", f"目標への接近は使えません: {reason}")
        if battery is not None and battery < C.TRACK_MIN_BATTERY:
            return result("error", f"バッテリー {battery}% では{what}を始めません（{C.TRACK_MIN_BATTERY}% 以上が必要）")

        note = ""
        fresh = (snapshot is not None and snapshot.frame is not None
                 and time.monotonic() - snapshot.taken_at <= C.APPROACH_SNAPSHOT_MAX_AGE_S)
        if fresh and step.box is not None:
            assert snapshot is not None and snapshot.frame is not None
            box, frame, seq = step.box, snapshot.frame, snapshot.frame_seq
        else:
            # 離陸・移動の後、または考えている間に時間が経った: いまの映像で目標を探し直す
            if relocate is None:
                return result("error", "視点が変わったため目標の位置が分かりません。もう一度指示してください")
            found = relocate(label)
            if self._epoch != epoch:
                return result("aborted", self._cancelled())
            if found is None:
                return result("error", f"いまの映像で「{label}」を見つけられませんでした")
            box, frame, seq = found
            note = "視点が変わったため、いまの映像で目標を探し直しました"

        height, width = frame.shape[:2]
        ymin, xmin, ymax, xmax = box
        box_px = (xmin / 1000 * width, ymin / 1000 * height, (xmax - xmin) / 1000 * width, (ymax - ymin) / 1000 * height)
        if min(box_px[2], box_px[3]) < C.TRACK_MIN_BOX_PX:
            return result("error", "目標が小さすぎて追えません。もう少し近づいてから指示してください")
        # 追従は、近すぎれば下がって距離を保つので、手前にいても始める
        if not follow and (box_px[2] / width >= C.STOP_WIDTH_RATIO
                or box_px[2] * box_px[3] / (width * height) >= C.STOP_AREA_RATIO):
            # 大きな物（本棚・壁・ドアの全体）は、遠くても枠が停止ラインを超える。LLM が確かめで続きを決められるよう、
            # 枠からは距離が分からないことを結果に書く
            return result("ok", "目標の枠が停止ラインより大きいため、接近しませんでした（すでに手前にいるか、"
                                "画面に収まらないほど大きな物で、枠の大きさからは距離が分かりません）")

        # 機体を動かす前の通信確認（手動の操作と同じ。待つ上限も同じく着陸の待ちから決める）
        if not self._cmd_lock.acquire(timeout=C.LAND_TIMEOUT_S * 2):
            return result("error", self._busy_message())
        try:
            if self._epoch != epoch:
                return result("aborted", self._cancelled())
            self._handshake()
        except DroneError as exc:
            return result("error", str(exc))
        finally:
            self._cmd_lock.release()

        def should_start() -> bool:
            # モデルの読み込み・テンプレート作りの間に、停止・緊急操作・画面の切断が無かったか。
            # 追尾ループの取り消しと同じロックの中で見るので、「まだ始まっていない接近」を取り消しが見落とさない
            return self._epoch == epoch and (watched is None or watched())

        try:
            started = self._servo.start(frame, box_px, label, seq, should_start=should_start, follow=follow)
        except VisionError as exc:
            return result("error", str(exc))
        if not started:
            if watched is not None and not watched():
                return result("error", f"操作画面との接続が切れたため{what}を始めませんでした")
            return result("aborted", self._cancelled())
        done = result("ok", "／".join(n for n in (note, f"{what}を始めました") if n))
        done.tracking_started = True
        return done

    def _hover(self, reason: str) -> str:
        """追尾を解除してホバリングさせる（計画は止めない）。戻り値は結果の説明。"""
        if self._servo.cancel(reason):
            return "接近をやめてホバリングします"
        with self._lock:
            flying = self._flying
        if flying and self._tello is not None:
            try:
                self._send_rc(0, 0, 0, 0)
            except OSError as exc:
                logger.warning("rc 0 を送れませんでした: {}", exc)
            return "ホバリングしています"
        return "動いている操作はありません"

    def stop_motion(self, reason: str) -> dict[str, Any]:
        """その場で止まる（画面の停止ボタン・「止まって」）。追尾を解除し、手動の移動中なら 'stop' を送り、
        実行待ちの計画と推論中の計画も破棄する。着陸はしない。"""
        self._bump_epoch("停止の指示")  # 追尾の取り消しより先に（始まりかけの接近も、これで始まらない）
        with self._lock:
            manual = self._manual
        if self._tello is None:
            self._emit("system", "停止: 機体は未接続です（実行予定のコマンドはキャンセルしました）")
            return {"ok": False, "message": "未接続です。実行予定のコマンドはキャンセルしました。"}
        try:
            if manual:
                self._send_raw("stop")  # SDK 2.0: 移動中でもその場でホバリング
                self._servo.cancel(None)
                message = "移動を止めてホバリングします"
            else:
                message = self._hover(reason)
        except OSError as exc:
            self._emit("error", f"停止コマンドを送信できませんでした: {exc}")
            return {"ok": False, "message": str(exc)}
        if message != "接近をやめてホバリングします":  # 追尾の解除は cancel がログに出している
            self._emit("system", f"停止: {message}")
        return {"ok": True, "message": message}

    def follow_state(self) -> dict[str, Any] | None:
        """追従中なら、その番号・目標の名前・いまの枠（0〜1）。"""
        return self._servo.follow_state()

    def relock_target(self, run_id: int, frame: np.ndarray, box: tuple[int, int, int, int]) -> bool:
        """追従中の目標を、LLM が見直した枠（0〜1000 の (ymin, xmin, ymax, xmax)。frame の座標）で掛け直す。"""
        height, width = frame.shape[:2]
        ymin, xmin, ymax, xmax = box
        box_px = (xmin / 1000 * width, ymin / 1000 * height, (xmax - xmin) / 1000 * width, (ymax - ymin) / 1000 * height)
        if min(box_px[2], box_px[3]) < C.TRACK_MIN_BOX_PX:
            return False
        return self._servo.relock(run_id, frame, box_px)

    def stop_tracking(self, reason: str) -> bool:
        """Web 画面との接続がすべて切れた時: 追尾を止め、実行待ち・推論中の計画も破棄する（見ていない所で動かさない）。"""
        self._bump_epoch("操作画面との接続切れ")
        return self._servo.cancel(reason, level="warn")

    def _do_takeoff(self) -> str:
        """離陸。'ok' だけでなく状態パケットの高さでも判定する。戻り値は結果の補足。

        - 応答も上昇も無いまま TAKEOFF_RESEND_AFTER_S 秒経ったら、コマンドが届かなかったとみなし 1 回だけ再送
          （離陸中の再送は機体に無視されるだけなので安全）
        - 浮いたのに 'ok' が来ない（応答だけ欠けた）ときは、高度を根拠に成功とみなす
        """
        started = time.monotonic()
        deadline = started + C.TAKEOFF_TIMEOUT_S
        airborne_at: float | None = None
        resent = False
        self._transmit("takeoff")
        while True:
            # 0.2 秒ごとに高さも見る（内部の作り。待つ長さは deadline が決める）
            reply = self._await_reply("takeoff", min(deadline, time.monotonic() + 0.2), control=True)
            now = time.monotonic()
            if airborne_at is None and self._is_airborne():
                airborne_at = now
                deadline = min(deadline, now + C.TAKEOFF_SETTLE_S)
            if reply is not None:
                if reply.lower() == "ok":
                    if not resent:
                        return ""
                    # 2 回分の応答が来ることがある。次のコマンドの応答と取り違えないよう少し待って捨てる
                    self._await_reply("takeoff (2 回目)", time.monotonic() + C.TAKEOFF_SECOND_REPLY_S, control=True)
                    return "1 回目の送信が届かなかったため再送しました"
                if airborne_at is None:
                    raise DroneError(f"Tello が離陸を拒否しました（{reply}）")
                logger.info("takeoff: {!r} を受信しましたが機体は浮いています（再送分への応答）", reply)
                continue
            if now >= deadline:
                if airborne_at is not None:
                    logger.warning("takeoff: 'ok' は届きませんでしたが高度から離陸を確認しました")
                    return "応答は届きませんでしたが、高度から離陸を確認しました"
                self._note_no_reply("takeoff")
                raise DroneError(f"'takeoff' に {C.TAKEOFF_TIMEOUT_S:.0f} 秒以内に応答がありません"
                                 f"{'（再送済み）' if resent else ''}")
            if (not resent and airborne_at is None and now - started >= C.TAKEOFF_RESEND_AFTER_S
                    and self._state_fresh()):
                resent = True
                logger.warning("takeoff: {:.0f} 秒たっても応答も上昇も無いため再送します", now - started)
                self._emit("warn", "離陸コマンドが届いていない可能性があるため、もう一度送ります")
                self._transmit("takeoff", clear=False)

    def _do_land(self) -> str:
        """着陸。応答が無ければ再送し（着陸は繰り返しても安全）、最後は状態パケットで着地を確かめる。"""
        try:
            self._send("land", C.LAND_TIMEOUT_S / C.LAND_ATTEMPTS, attempts=C.LAND_ATTEMPTS)
            return ""
        except DroneError:
            if self._is_grounded():
                return "応答は届きませんでしたが、着地を確認しました"
            raise

    # --------------------------------------------------------------- emergency

    def emergency_land(self) -> dict[str, Any]:
        """LLM・実行キュー・コマンドロックをすべてバイパスして即座に着陸させる。"""
        # 推論中・実行中の計画をすべて無効化する。追尾を止めるより先に（始まりかけの接近も、これで始まらない）
        self._bump_epoch("緊急着陸")
        self._servo.halt_now()  # 追尾の rc を先に止める（この後の stop / land を上書きさせない）
        if self._tello is None:
            self._emit("emergency", "緊急着陸: 機体は未接続です（実行予定のコマンドはキャンセルしました）")
            return {"ok": False, "message": "未接続です。実行予定のコマンドはキャンセルしました。"}
        try:
            self._send_raw("stop")  # SDK 2.0: 移動中でもその場でホバリング（非対応機では無視される）
            time.sleep(C.EMERGENCY_LAND_GAP_S)
            self._send_raw("land")
        except OSError as exc:
            self._emit("error", f"緊急着陸コマンドを送信できませんでした: {exc}")
            return {"ok": False, "message": str(exc)}
        self._emit("emergency", "緊急着陸: 実行待ちのコマンドを破棄し、着陸命令を送信しました")
        self._start_landing_guard()
        return {"ok": True, "message": "着陸命令を送信しました"}

    def emergency_stop(self) -> dict[str, Any]:
        """モーターを即時停止する（機体は落下する）。最終手段。"""
        self._bump_epoch("モーターの緊急停止")
        self._servo.halt_now()
        if self._tello is None:
            return {"ok": False, "message": "未接続です"}
        try:
            for _ in range(C.EMERGENCY_REPEATS):  # UDP の取りこぼし対策
                self._send_raw("emergency")
                time.sleep(C.EMERGENCY_INTERVAL_S)
        except OSError as exc:
            self._emit("error", f"緊急停止コマンドを送信できませんでした: {exc}")
            return {"ok": False, "message": str(exc)}
        with self._lock:
            self._flying = False
        self._emit("emergency", "モーター緊急停止を送信しました")
        return {"ok": True, "message": "モーター停止命令を送信しました"}

    def _start_landing_guard(self) -> None:
        with self._lock:
            if self._landing_guard is not None and self._landing_guard.is_alive():
                return
            self._landing_guard = threading.Thread(target=self._confirm_landed, name="tello-landing", daemon=True)
            self._landing_guard.start()

    def _state_fresh(self) -> bool:
        return bool(self._state_at) and time.monotonic() - self._state_at <= C.LINK_LOST_AFTER_S

    def _is_grounded(self) -> bool:
        state = self._current_state()
        if not state or not self._state_fresh():
            return False
        height, tof = _int_or_none(state.get("h")), _int_or_none(state.get("tof"))
        return (height is not None and height <= C.GROUNDED_HEIGHT_CM
                and (tof is None or tof <= C.GROUNDED_TOF_CM))

    def _is_airborne(self) -> bool:
        state = self._current_state()
        if not state or not self._state_fresh():
            return False
        height = _int_or_none(state.get("h"))
        return height is not None and height > C.AIRBORNE_HEIGHT_CM

    def _confirm_landed(self) -> None:
        """生の land が効いたかを確認し、だめならロックを取って確実に land を送り直す。

        送り直しの 1 回の待ちは、ふつうの着陸と同じ LAND_TIMEOUT_S ÷ LAND_ATTEMPTS。ロックを持つのは全部で
        LAND_TIMEOUT_S ほどなので、その間に来た指示はロックの待ち（LAND_TIMEOUT_S × 2）の中で順番を待てる。
        """
        deadline = time.monotonic() + C.LAND_CONFIRM_S
        while time.monotonic() < deadline:
            if self._is_grounded():
                self._mark_landed()
                return
            time.sleep(0.2)  # 見に行く間隔（内部の作り）

        if not self._cmd_lock.acquire(timeout=C.LAND_TIMEOUT_S * 2):  # 待つ上限は着陸の待ちから決める
            self._emit("error", "着陸を確認できません（機体がビジー）。必要ならモーター緊急停止を使ってください。")
            return
        try:
            with self._lock:
                attempts = C.LAND_ATTEMPTS if self._flying else 1  # 地上なら 1 回で確かめるだけ
            for _ in range(attempts):
                if self._is_grounded():
                    break
                try:
                    self._send("land", C.LAND_TIMEOUT_S / C.LAND_ATTEMPTS)
                    break
                except DroneError as exc:
                    logger.warning("confirm land: {}", exc)
                    time.sleep(C.LAND_RETRY_WAIT_S)
            else:
                if not self._is_grounded():
                    self._emit("error", "着陸を確認できませんでした。機体の様子を確認し、必要ならモーター緊急停止を使ってください。")
                    return
        finally:
            self._cmd_lock.release()
        self._mark_landed()

    def _mark_landed(self) -> None:
        with self._lock:
            was_flying, self._flying = self._flying, False
            self._flight_changed_at = time.monotonic()
        self._emit("system", "着陸を確認しました" if was_flying else "機体は地上にいます")

    # ---------------------------------------------------------------- shutdown

    def shutdown(self) -> None:
        """アプリ終了時: 飛行中なら着陸させてから後片付けする（着陸確認に監視スレッドを使うので停止は最後）。"""
        self._servo.cancel(None)
        with self._lock:
            flying = self._flying
        if flying and self._tello is not None:
            self.emergency_land()
            guard = self._landing_guard
            if guard is not None:
                guard.join(timeout=C.LAND_TIMEOUT_S * 3)  # 着陸の送り直しを待ち切れる長さ（着陸の待ちから決める）
        self._stop.set()
        if self._video is not None:
            self._video.stop()
