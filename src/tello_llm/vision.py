"""ONNX Runtime（CPUExecutionProvider）による単一物体追尾と単眼深度推定。

- `MixFormerTracker`: MixFormerV2-S。LLM が決めた最初の枠からテンプレートを作り、毎フレーム枠と信頼度を返す。
  前処理・切り出し・枠の戻し方は公式実装（MCG-NJU/MixFormerV2 の lib/test/tracker/mixformer2_vit_online.py）と同じ。
- `DepthEstimator`: Depth Anything V2 Small。相対的な逆深度（大きいほど近い）のマップを返す。

どちらも torch に依存しない（numpy と OpenCV だけで前処理する）。
"""

from __future__ import annotations

import math
from dataclasses import dataclass
from pathlib import Path

import cv2
import numpy as np
import onnxruntime as ort

from . import config as C

# ImageNet の平均・分散（どちらのモデルも学習時にこれで正規化している。モデルの決まりなので設定にしない）
_MEAN = np.array([0.485, 0.456, 0.406], np.float32)
_STD = np.array([0.229, 0.224, 0.225], np.float32)

# MixFormerV2-S の切り出し（公式 experiments/mixformer2_vit_online/224_depth4_mlp1_score.yaml と同じ）。
# 大きさは ONNX の入力の形（112 / 224）で、倍率は学習時の値で決まっているので、設定にはしない
TEMPLATE_SIZE = 112
SEARCH_SIZE = 224
TEMPLATE_FACTOR = 2.0
SEARCH_FACTOR = 4.5

Box = tuple[float, float, float, float]  # (x, y, w, h) ピクセル


class VisionError(RuntimeError):
    """モデルが無い・読み込めない・使えない枠など（ユーザーに見せてよいメッセージ）。"""


def create_session(path: Path, threads: int) -> ort.InferenceSession:
    if not path.is_file():
        raise VisionError(f"モデルファイルがありません: {path}（.\\uv.exe run tello-llm-models で取得できます）")
    options = ort.SessionOptions()
    options.intra_op_num_threads = max(1, threads)
    options.inter_op_num_threads = 1  # 以下は ONNX Runtime の使い方（逐次実行・最適化・警告だけ出す）。設定にしない
    options.execution_mode = ort.ExecutionMode.ORT_SEQUENTIAL
    options.graph_optimization_level = ort.GraphOptimizationLevel.ORT_ENABLE_ALL
    options.log_severity_level = 3
    try:
        return ort.InferenceSession(str(path), options, providers=["CPUExecutionProvider"])
    except Exception as exc:  # noqa: BLE001 - 壊れたファイルなど
        raise VisionError(f"モデルを読み込めません: {path.name}（{exc}）") from exc


def _to_tensor(rgb: np.ndarray) -> np.ndarray:
    """HWC uint8 RGB -> 1CHW float32（ImageNet の平均・分散で正規化）。"""
    x = rgb.astype(np.float32) * (1.0 / 255.0)
    x -= _MEAN
    x /= _STD
    return np.ascontiguousarray(x.transpose(2, 0, 1)[None])


def sample_target(image: np.ndarray, box: Box, factor: float, out_size: int) -> tuple[np.ndarray, float]:
    """枠の中心から、一辺 sqrt(w*h)*factor の正方形を切り出して out_size に縮める（外は黒で埋める）。

    公式実装は「切り出し → 余白を足す → cv2.resize」だが、大きな枠では巨大な中間画像ができるので、
    同じ写像を warpAffine 1 回で行う（画素の中心の合わせ方も cv2.resize と同じにしてある）。
    戻り値の 2 つ目は縮小率（out_size / 切り出しの一辺）。
    """
    x, y, w, h = box
    crop = math.ceil(math.sqrt(max(w * h, 1e-6)) * factor)
    if crop < 1:
        raise VisionError("枠が小さすぎます")
    x1 = round(x + 0.5 * w - crop * 0.5)
    y1 = round(y + 0.5 * h - crop * 0.5)
    s = out_size / crop
    matrix = np.array([[s, 0.0, s * (0.5 - x1) - 0.5], [0.0, s, s * (0.5 - y1) - 0.5]], np.float32)
    patch = cv2.warpAffine(image, matrix, (out_size, out_size), flags=cv2.INTER_LINEAR,
                           borderMode=cv2.BORDER_CONSTANT, borderValue=(0, 0, 0))
    return patch, s


def clip_box(box: Box, width: int, height: int, margin: int = 10) -> Box:
    """枠を画面の中に収める（margin は公式実装と同じ 10 px の最小の大きさ）。"""
    x1, y1, w, h = box
    x2, y2 = x1 + w, y1 + h
    x1 = min(max(0.0, x1), width - margin)
    x2 = min(max(float(margin), x2), width)
    y1 = min(max(0.0, y1), height - margin)
    y2 = min(max(float(margin), y2), height)
    return x1, y1, max(float(margin), x2 - x1), max(float(margin), y2 - y1)


@dataclass(frozen=True, slots=True)
class TrackResult:
    box: Box
    score: float


class MixFormerTracker:
    """MixFormerV2-S（入力: img_t / img_ot 112x112, img_search 224x224 → pred_boxes (cx,cy,w,h), pred_scores）。

    セッション（重い）は使い回し、追尾の状態だけを接近 1 回ごとに作り直す。ORT のセッションはスレッドセーフ。
    """

    def __init__(self, session: ort.InferenceSession) -> None:
        self._session = session
        names = [i.name for i in self._session.get_inputs()]
        if len(names) != 3:
            raise VisionError(f"追尾モデルの入力が想定と違います: {names}")
        # 公式の ONNX 書き出しは (template, online_template, search) の順
        self._in_template, self._in_online, self._in_search = names
        self._template: np.ndarray | None = None
        self._online: np.ndarray | None = None
        self._online_best: np.ndarray | None = None
        self._best_score = -1.0
        self._state: Box = (0.0, 0.0, 1.0, 1.0)
        self._frame_id = 0

    def init(self, frame_bgr: np.ndarray, box: Box) -> None:
        rgb = cv2.cvtColor(frame_bgr, cv2.COLOR_BGR2RGB)
        patch, _ = sample_target(rgb, box, TEMPLATE_FACTOR, TEMPLATE_SIZE)
        self._template = _to_tensor(patch)
        self._online = self._template
        self._online_best = self._template
        self._best_score = -1.0
        self._state = box
        self._frame_id = 0

    def update(self, frame_bgr: np.ndarray) -> TrackResult:
        if self._template is None:
            raise VisionError("追尾が初期化されていません")
        height, width = frame_bgr.shape[:2]
        rgb = cv2.cvtColor(frame_bgr, cv2.COLOR_BGR2RGB)
        self._frame_id += 1
        patch, resize = sample_target(rgb, self._state, SEARCH_FACTOR, SEARCH_SIZE)
        boxes, scores = self._session.run(None, {
            self._in_template: self._template,
            self._in_online: self._online,
            self._in_search: _to_tensor(patch),
        })
        # 公式の追尾器はロジットに sigmoid を掛けるが、この ONNX は書き出し時に sigmoid を含んでいる
        # （参照動画で 0.0016〜0.99995、対象を消すと 0.02 を確認）。もう一度掛けると 0.02 が 0.5 になり見失いを検知できない
        score = float(np.clip(np.asarray(scores, np.float32).ravel()[0], 0.0, 1.0))
        cx, cy, w, h = (np.asarray(boxes, np.float32).reshape(-1, 4).mean(axis=0) * SEARCH_SIZE / resize).tolist()
        px, py, pw, ph = self._state
        half = 0.5 * SEARCH_SIZE / resize
        real_cx = cx + (px + 0.5 * pw - half)
        real_cy = cy + (py + 0.5 * ph - half)
        self._state = clip_box((real_cx - 0.5 * w, real_cy - 0.5 * h, w, h), width, height)

        # オンラインテンプレート: 区間の中でいちばん確かなフレームを、次の区間のテンプレートにする
        if score > C.TRACKER_UPDATE_MIN_SCORE and score > self._best_score:
            z_patch, _ = sample_target(rgb, self._state, TEMPLATE_FACTOR, TEMPLATE_SIZE)
            self._online_best = _to_tensor(z_patch)
            self._best_score = score
        if self._frame_id % C.TRACKER_UPDATE_INTERVAL == 0:
            self._online = self._online_best
            self._online_best = self._template
            self._best_score = -1.0
        return TrackResult(self._state, score)


class DepthEstimator:
    """Depth Anything V2 Small（入力 1x3xHxW、出力 1xHxW の相対逆深度。大きいほど近い）。"""

    def __init__(self, session: ort.InferenceSession, default_size: int = 518) -> None:
        self._session = session
        inp = self._session.get_inputs()[0]
        self._input = inp.name
        shape = list(inp.shape)
        # 固定サイズのモデルはその大きさで、可変のモデルは 14 の倍数で入れる
        # （518 は Depth Anything V2 の学習時の大きさ。いまのモデルは 518x518 固定なので使われない）
        self._h = shape[2] if isinstance(shape[2], int) else default_size
        self._w = shape[3] if isinstance(shape[3], int) else default_size

    @property
    def input_size(self) -> tuple[int, int]:
        return self._w, self._h

    def infer(self, frame_bgr: np.ndarray) -> np.ndarray:
        rgb = cv2.cvtColor(frame_bgr, cv2.COLOR_BGR2RGB)
        rgb = cv2.resize(rgb, (self._w, self._h), interpolation=cv2.INTER_CUBIC)
        out = self._session.run(None, {self._input: _to_tensor(rgb)})[0]
        return np.asarray(out, np.float32).reshape(self._h, self._w)


def _region(depth: np.ndarray, x1: float, y1: float, x2: float, y2: float) -> np.ndarray:
    h, w = depth.shape
    c1, c2 = max(0, int(x1 * w)), min(w, max(int(x1 * w) + 1, int(math.ceil(x2 * w))))
    r1, r2 = max(0, int(y1 * h)), min(h, max(int(y1 * h) + 1, int(math.ceil(y2 * h))))
    return depth[r1:r2, c1:c2]


def depth_readings(depth: np.ndarray, box_norm: Box) -> tuple[float | None, float | None]:
    """(目標の枠の中央 50% の中央値, 画面中央付近の近い側の値 = 90 パーセンタイル)。値は相対逆深度。

    中央 50% と 90 パーセンタイルは測り方そのもの（アルゴリズムの中身）なので設定にしない。範囲は DEPTH_CENTER_REGION。

    box_norm は (x, y, w, h) を 0〜1 に正規化した枠（深度マップは入力に合わせて縦横比が変わっているため）。
    """
    x, y, w, h = box_norm
    target = _region(depth, x + 0.25 * w, y + 0.25 * h, x + 0.75 * w, y + 0.75 * h)
    center = _region(depth, *C.DEPTH_CENTER_REGION)
    target_value = float(np.median(target)) if target.size else None
    center_value = float(np.percentile(center, 90)) if center.size else None
    return target_value, center_value
