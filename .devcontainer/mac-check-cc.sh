#!/bin/sh
# Mac 向けの型の確かめ（cargo clippy --target aarch64-apple-darwin）の時だけ使う、C・C++ のコンパイラの代わり
# （devcontainer.json の CC_aarch64_apple_darwin・CXX_aarch64_apple_darwin）。
# コンテナには macOS の SDK が無いので、映像のデコーダー（openh264 の C++）を Mac 向けにコンパイルできない。
# clippy はリンクしないので、-o の所に空の .o を作るだけにする（Mac の実行ファイルは Mac の実機か CI で作る）。
out=""
while [ "$#" -gt 0 ]; do
    case "$1" in
        # cc クレートがコンパイラの種類を調べる時は、clang と答える（-E に "clang"、MSVC の形の -? は受けない）。
        # こうすると -arch・-o の形で呼ばれる
        -E)
            echo '#pragma message "clang"'
            exit 0
            ;;
        "-?")
            exit 1
            ;;
        -o)
            out="$2"
            shift
            ;;
    esac
    shift
done
if [ -n "${out}" ]; then
    : >"${out}"
fi
