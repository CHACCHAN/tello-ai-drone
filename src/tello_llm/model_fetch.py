"""追尾・深度推定の ONNX モデルを取得する。

    .\\uv.exe run tello-llm-models

置き場・取得元・SHA-256 は config/models.toml の [models]（置き場は環境変数 TRACKER_MODEL_PATH / DEPTH_MODEL_PATH でも
上書きできる。アプリが読む場所と同じ所に置く）。ダウンロード後に SHA-256 を確かめ、違っていれば置かない
（途中で切れたファイルを使わない）。
"""

from __future__ import annotations

import hashlib
import sys
import urllib.request
from dataclasses import dataclass
from pathlib import Path

from .config_schema import ConfigError


@dataclass(frozen=True, slots=True)
class ModelFile:
    path: Path
    url: str
    sha256: str
    source: str

    @property
    def name(self) -> str:
        return self.path.name


def _models() -> tuple[ModelFile, ...]:
    from . import config as C

    settings = C.load_settings()
    # source は取得元とライセンスの説明（表示だけ）。モデルの形式はコード（vision.py）がこのモデルに合わせている
    return (
        ModelFile(settings.tracker_model_path, C.TRACKER_MODEL_URL, C.TRACKER_MODEL_SHA256,
                  "MixFormerV2-S（MIT）: AXERA-TECH/MixFormerV2 の ONNX 書き出し（元: MCG-NJU/MixFormerV2）"),
        ModelFile(settings.depth_model_path, C.DEPTH_MODEL_URL, C.DEPTH_MODEL_SHA256,
                  "Depth Anything V2 Small（Apache-2.0）: fabio-sim/Depth-Anything-ONNX v2.0.0"),
    )


def _sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):  # 1 MB ずつ（内部の作り）
            digest.update(chunk)
    return digest.hexdigest()


def _download(model: ModelFile, timeout_s: float) -> None:
    dest = model.path
    part = dest.with_suffix(dest.suffix + ".part")
    request = urllib.request.Request(model.url, headers={"User-Agent": "tello-llm-models"})
    with urllib.request.urlopen(request, timeout=timeout_s) as response, part.open("wb") as out:
        total = int(response.headers.get("Content-Length") or 0)
        done, shown = 0, -1
        while chunk := response.read(1 << 20):
            out.write(chunk)
            done += len(chunk)
            if total:
                percent = done * 100 // total
                if percent // 10 != shown:  # 10% ごとに表示する
                    shown = percent // 10
                    print(f"  {percent:3d}%  {done / 1e6:6.1f} / {total / 1e6:.1f} MB", flush=True)
    actual = _sha256(part)
    if actual != model.sha256:
        part.unlink(missing_ok=True)
        raise RuntimeError(f"{model.name} の SHA-256 が一致しません（{actual}）。もう一度実行してください")
    part.replace(dest)


def main() -> None:
    try:
        from . import config as C

        models = _models()
    except ConfigError as exc:
        print(exc.report(), file=sys.stderr, flush=True)
        sys.exit(2)
    failed = 0
    for model in models:
        dest = model.path
        dest.parent.mkdir(parents=True, exist_ok=True)
        print(f"{model.name}\n  {model.source}")
        if dest.is_file() and _sha256(dest) == model.sha256:
            print("  取得済み（SHA-256 一致）")
            continue
        try:
            _download(model, C.MODEL_DOWNLOAD_TIMEOUT_S)
            print("  保存しました")
        except Exception as exc:  # noqa: BLE001 - 1 つ失敗しても残りは試す
            failed += 1
            print(f"  失敗: {exc}", file=sys.stderr)
    places = sorted({str(m.path.parent) for m in models})
    print(f"\nモデルの置き場: {', '.join(places)}")
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
