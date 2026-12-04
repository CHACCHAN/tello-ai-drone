#!/usr/bin/env bash
# 開発用コンテナを作った後に 1 回走る（devcontainer.json の postCreateCommand）。
# 公式・コミュニティの feature が無い物を入れる: cargo の道具（cargo-binstall で）と playwright-core。
# 何度走らせてもよい（入っている物は飛ばす）。
set -euo pipefail

# cargo-binstall で入れる道具。cargo-xwin は外さない（Windows の .exe を作るのに要る）
CARGO_TOOLS=(cargo-xwin cargo-nextest cargo-deny)
# aidro-ui スキルの「撮って、測る」が playwright-core を借りる所（プロジェクトに node_modules を作らない）
SHOOT_DIR="${HOME}/.aidro-shoot"

CARGO_HOME="${CARGO_HOME:-/usr/local/cargo}"
XWIN_CACHE="${XWIN_CACHE_DIR:-$(pwd)/.devcontainer/data/cargo-xwin}"
ORT_CACHE="${ORT_CACHE_DIR:-$(pwd)/.devcontainer/data/ort}"

echo "[1/4] 残す物の置き場（.devcontainer/data/）を確かめる"
mkdir -p "${XWIN_CACHE}" "${ORT_CACHE}"
for dir in "${CARGO_HOME}/registry" "${CARGO_HOME}/git" "${XWIN_CACHE}" "${ORT_CACHE}"; do
    if [ ! -w "${dir}" ]; then
        echo "  ${dir} に書けません（ホストの .devcontainer/data/ の持ち主を確かめてください）" >&2
        exit 1
    fi
done

echo "[2/4] clang-cl・lld-link・llvm-lib を確かめる"
# Debian の clang には clang-cl が無い。clang は呼ばれた名前で動き方を変えるので、clang-cl という名前のリンクを張れば足りる
if ! command -v clang-cl >/dev/null 2>&1; then
    sudo ln -sf "$(command -v clang)" /usr/local/bin/clang-cl
fi
for tool in clang-cl lld-link llvm-lib; do
    if ! command -v "${tool}" >/dev/null 2>&1; then
        echo "  ${tool} がありません（devcontainer.json の apt-packages を確かめてください）" >&2
        exit 1
    fi
done

echo "[3/4] cargo の道具: ${CARGO_TOOLS[*]}"
if ! command -v cargo-binstall >/dev/null 2>&1; then
    case "$(uname -m)" in
        x86_64 | amd64) arch="x86_64" ;;
        aarch64 | arm64) arch="aarch64" ;;
        *) echo "この CPU（$(uname -m)）には対応していません" >&2; exit 1 ;;
    esac
    curl -fsSL --retry 3 \
        "https://github.com/cargo-bins/cargo-binstall/releases/latest/download/cargo-binstall-${arch}-unknown-linux-musl.tgz" \
        | tar -xz -C "${CARGO_HOME}/bin" cargo-binstall
fi
cargo binstall --no-confirm --locked --disable-telemetry "${CARGO_TOOLS[@]}"

echo "[4/4] playwright-core（${SHOOT_DIR}）"
mkdir -p "${SHOOT_DIR}"
# npm init -y は、フォルダの名前が . で始まるとパッケージの名前にできず失敗するので、package.json を自分で書く
[ -f "${SHOOT_DIR}/package.json" ] || echo '{ "name": "aidro-shoot", "private": true }' > "${SHOOT_DIR}/package.json"
if [ ! -d "${SHOOT_DIR}/node_modules/playwright-core" ]; then
    (cd "${SHOOT_DIR}" && npm install --no-fund --no-audit playwright-core)
fi

echo "できました。Windows の .exe: cargo xwin build --release --target x86_64-pc-windows-msvc"
