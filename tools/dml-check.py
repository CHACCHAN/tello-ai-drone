# /// script
# requires-python = ">=3.10"
# dependencies = [
#   "onnx>=1.17",
#   "onnxruntime-directml>=1.20; sys_platform == 'win32'",
#   "onnxruntime>=1.20; sys_platform != 'win32'",
# ]
# ///
"""推論のモデルを DirectML に 1 つずつ載せてみて、載らない物は、止まるノードを二分探索で探す（Windows で動かす）。

AI.dro が「… を GPU に載せられません: … MLOperatorAuthorImpl.cpp … 80070057」で止まる時に使う。DirectML の
誤りの文はノードの名前を言わないので、グラフを前から k 個のノードまでに切って載せ、載らなくなる最初のノードを探す。

使い方（uv が要る。引数は AI.dro の置き場の models/）:
    uv run --no-project tools/dml-check.py <置き場>/models
    例: uv run --no-project tools/dml-check.py C:/aidro/models

- 形の決め方（次元の上書き）は crates/aidro/src/inference.rs の Graph と同じにする（変えたら両方を直す）。
- 使う ONNX Runtime は PyPI の onnxruntime-directml（AI.dro が使う Windows ML の物と版が違うことがある）。
- Windows 以外では CPU で動かす（このスクリプトの確かめ用）。
"""

from __future__ import annotations

import argparse
import sys
from pathlib import Path

import onnx
import onnxruntime as ort

# inference.rs の Graph と同じ（名前・ファイル・次元の上書き）
GRAPHS = [
    ("見つける（YOLO-World v2-L）", "yolo-world/yolov8l-worldv2.onnx",
     {"batch": 1, "height": 640, "width": 640, "num_classes": 1}),
    ("言葉の特徴（CLIP）", "clip-vit-base-patch32/text_model_fp16.onnx", {"batch_size": 1, "sequence_length": 77}),
    ("追う・画像（SAM 2.1）", "sam2.1-hiera-small/vision_encoder.onnx", {}),
    ("追う・箱で指す（SAM 2.1）", "sam2.1-hiera-small/mask_decoder.onnx", {"num_points": 2}),
    ("追う・マスク（SAM 2.1）", "sam2.1-hiera-small/mask_decoder.onnx", {"num_points": 1}),
    ("追う・覚える（SAM 2.1）", "sam2.1-hiera-small/memory_encoder.onnx", {}),
    ("追う・思い出す（SAM 2.1）", "sam2.1-hiera-small/memory_attention.onnx", {}),
    ("追う・時の埋め込み（SAM 2.1）", "sam2.1-hiera-small/pointer_tpos.onnx", {}),
    ("近さ（Depth Anything V2 Small）", "depth_anything_v2_vits.onnx", {}),
]


def options(dims: dict[str, int]) -> ort.SessionOptions:
    """AI.dro と同じセッションの決まり（メモリの先読みなし・順に動かす・次元の上書き）。"""
    so = ort.SessionOptions()
    so.enable_mem_pattern = False
    so.execution_mode = ort.ExecutionMode.ORT_SEQUENTIAL
    so.log_severity_level = 3
    for name, size in dims.items():
        so.add_free_dimension_override_by_name(name, size)
    return so


def load(data: bytes, dims: dict[str, int], provider: str) -> str | None:
    """載せられれば None、だめなら誤りの文。"""
    try:
        ort.InferenceSession(data, options(dims), providers=[provider])
        return None
    except Exception as e:  # noqa: BLE001 ONNX Runtime の誤りは型が決まっていない
        return str(e).strip()


def concrete(model: onnx.ModelProto, dims: dict[str, int]) -> onnx.ModelProto:
    """入力の次元を決めて、途中の値の型を求めたモデル（ノードを切る時の出力の型に使う）。"""
    m = onnx.ModelProto()
    m.CopyFrom(model)
    for vi in m.graph.input:
        for d in vi.type.tensor_type.shape.dim:
            if d.dim_param in dims:
                d.dim_value = dims[d.dim_param]
    # 書き出しの時の形（「2*floor(height/32 - 1/32) + 2」などの式）を消して、決めた次元から求め直す
    del m.graph.value_info[:]
    return onnx.shape_inference.infer_shapes(m, data_prop=True)


def prefix(model: onnx.ModelProto, types: dict[str, onnx.ValueInfoProto], k: int) -> bytes:
    """前から k 個のノードだけのグラフ。出力は、その k 個のノードが作る値の全部（型の分かる物）。
    出力には型だけを書き、形は ONNX Runtime に求めさせる（ここで形を書くと、DirectML と関係ない食い違いで止まりうる）。"""
    sub = onnx.ModelProto()
    sub.CopyFrom(model)
    del sub.graph.node[k:]
    del sub.graph.output[:]
    produced = [o for n in sub.graph.node for o in n.output if o in types]
    elem = lambda o: types[o].type.tensor_type.elem_type  # noqa: E731
    sub.graph.output.extend(onnx.helper.make_tensor_value_info(o, elem(o), None) for o in produced)
    return sub.SerializeToString()


def first_failing(model, types, dims, provider) -> int:
    """載らなくなる最初のノードの番号（0 から）。前から k 個で載らないなら、k 個より多くても載らない、とみなす。"""
    lo, hi = 1, len(model.graph.node)  # 前から hi 個では載らない（全体で載らないのを確かめてある）
    while lo < hi:
        mid = (lo + hi) // 2
        if load(prefix(model, types, mid), dims, provider) is None:
            lo = mid + 1
        else:
            hi = mid
        print(f"    前から {mid} 個のノード: {'載る' if lo > mid else '載らない'}", flush=True)
    return lo - 1


def real_shapes(model, types, dims, index: int) -> dict[str, str]:
    """前から index+1 個のノードを CPU で 0 の入力で動かし、途中の値の本当の形と型を取る（形の推論では求まらない所がある）。"""
    import numpy as np

    session = ort.InferenceSession(prefix(model, types, index + 1), options(dims), providers=["CPUExecutionProvider"])
    feeds = {}
    for i in session.get_inputs():
        size = [d if isinstance(d, int) else dims.get(d, 1) for d in i.shape]
        dtype = onnx.helper.tensor_dtype_to_np_dtype(types[i.name].type.tensor_type.elem_type)
        feeds[i.name] = np.zeros(size, dtype=dtype)
    names = [o.name for o in session.get_outputs()]
    values = session.run(names, feeds)
    shown = {name: f"{v.dtype}[{','.join(map(str, v.shape))}]" for name, v in zip(names, values)}
    shown.update({name: f"{v.dtype}[{','.join(map(str, v.shape))}]（入力）" for name, v in feeds.items()})
    for t in model.graph.initializer:
        shown[t.name] = f"{onnx.helper.tensor_dtype_to_np_dtype(t.data_type)}[{','.join(map(str, t.dims))}]（定数）"
    return shown


def describe(node: onnx.NodeProto, shapes: dict[str, str]) -> str:
    attrs = ", ".join(f"{a.name}={onnx.helper.get_attribute_value(a)!r}"[:120] for a in node.attribute)
    lines = [f"    ノード: {node.op_type}（{node.domain or 'ai.onnx'}）名前 {node.name!r}"]
    if attrs:
        lines.append(f"    属性: {attrs}")
    lines += [f"    入力: {i} {shapes.get(i, '?')}" for i in node.input]
    lines += [f"    出力: {o} {shapes.get(o, '?')}" for o in node.output]
    return "\n".join(lines)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("models", type=Path, help="AI.dro の置き場の models/")
    parser.add_argument("--provider", default="DmlExecutionProvider" if sys.platform == "win32" else "CPUExecutionProvider")
    args = parser.parse_args()
    print(f"ONNX Runtime {ort.__version__}・部品 {args.provider}（使える物: {', '.join(ort.get_available_providers())}）")
    failed = 0
    for name, path, dims in GRAPHS:
        file = args.models / path
        if not file.is_file():
            print(f"- {name}: {file} がありません（AI.dro を一度起動して、モデルを取ってから動かす）")
            failed += 1
            continue
        model = onnx.load(str(file))
        error = load(model.SerializeToString(), dims, args.provider)
        if error is None:
            print(f"- {name}: 載る")
            continue
        failed += 1
        print(f"- {name}: 載らない: {error.splitlines()[-1][:300]}")
        print(f"    ノード {len(model.graph.node)} 個を二分探索します", flush=True)
        inferred = concrete(model, dims)
        types = {vi.name: vi for vi in [*inferred.graph.value_info, *inferred.graph.output, *inferred.graph.input]}
        index = first_failing(model, types, dims, args.provider)
        print(f"  止まる最初のノード（{index} 番目）:")
        print(describe(model.graph.node[index], real_shapes(model, types, dims, index)))
    print("終わり。上の結果を、そのまま貼ってください。" if failed else "終わり。全部載りました。")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
