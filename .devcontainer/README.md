# 開発用コンテナ

AI.dro を Rust で書き直すための開発用コンテナ（Dev Containers）。書き直しの計画は [docs/rust-port.md](../docs/rust-port.md) にある。

## 開く

- VS Code: Dev Containers の拡張機能を入れ、コマンドパレットの「Dev Containers: Reopen in Container」。
- CLI: `devcontainer up --workspace-folder .` → `devcontainer exec --workspace-folder . bash`。

プロジェクトはコンテナの `/tello-ai-drone` に入る。初回は feature を入れるので数分かかる。

## 中身

公式・コミュニティの feature がある物は feature で入れる。無い物（cargo の道具・playwright-core）は、コンテナを作った後に [post-create.sh](post-create.sh) が入れる。

| 入れ方 | 入る物 | 使い道 |
| --- | --- | --- |
| `ghcr.io/chacchan/devcontainer-features/my-assets` | AI エージェントの CLI（Claude Code など）・`~/.ssh` `~/.gitconfig` `~/.claude` などのマウント・日本語のロケール・docker-outside-of-docker | 個人の設定 |
| `ghcr.io/devcontainers/features/rust` | Rust（stable）・clippy・rustfmt・rust-analyzer。target に `x86_64-pc-windows-msvc`・`aarch64-apple-darwin` | Rust 版 |
| `ghcr.io/devcontainers-extra/features/apt-packages` | clang（clang-cl）・lld（lld-link）・llvm（llvm-lib）・nasm・pkg-config・libssl-dev・Chromium・日本語のフォント（Noto CJK） | Windows の `.exe` をコンテナで作る（clang・lld・llvm）・映像のデコーダー（openh264）の x86 のアセンブリ（nasm。無くても作れるが、デコードが遅くなる）・Linux の開発の起動（reqwest が OpenSSL を使う）・画面を撮る |
| `ghcr.io/devcontainers/features/node` | Node.js（LTS） | 画面を撮る道具（shoot.mjs） |
| `ghcr.io/devcontainers-extra/features/uv` | uv | ロゴの書き出し（make_brand.py）・使い捨ての Python（モデルの入出力の確かめなど。`uv run --no-project`） |
| `ghcr.io/devcontainers/features/github-cli` | gh | GitHub（CI の結果・Release を見る時など） |
| `post-create.sh` | cargo-binstall と、それで入れる cargo-xwin・cargo-nextest・cargo-deny | Windows の `.exe` を作る・試験・依存のライセンスと脆弱性の確かめ（`cargo deny check`。決まりは根の `deny.toml`。CI でも走る） |
| `post-create.sh` | playwright-core（`~/.aidro-shoot`。`NODE_PATH`・`SHOOT_BROWSER` は `devcontainer.json` で決めてある） | aidro-ui スキルの「撮って、測る」 |

cargo の道具を足す・外す時は、`post-create.sh` の `CARGO_TOOLS` を直す（cargo-xwin は外さない）。`bash .devcontainer/post-create.sh` は何度走らせてもよい。

ポート 5000（Web の画面）は、ホストの `localhost:5000` に転送される（音声入力は `localhost` の時だけ使える）。

## ビルド

| 作る物 | コマンド | 出る所 |
| --- | --- | --- |
| 開発の起動（推論なし） | `cargo run` | 設定・モデル・ログは `.aidro/` |
| Windows（x86_64）の zip | `cargo xtask dist --target x86_64-pc-windows-msvc`（中で `cargo xwin build --release` を使う） | `target/dist/` |
| Windows の `.exe` だけ | `cargo xwin build --release --target x86_64-pc-windows-msvc` | `target/x86_64-pc-windows-msvc/release/` |
| Mac（Apple Silicon）向けの型の確かめ | `cargo clippy --target aarch64-apple-darwin --workspace --all-targets` | （実行ファイルは作らない） |
| コンテナ（Linux）での試験 | `cargo nextest run`（または `cargo test --workspace`） | |

- **Windows**: cargo-xwin は、初回に Microsoft の MSVC の CRT と Windows SDK を取得する（約 1.1 GB。`.devcontainer/data/cargo-xwin` に残すので、コンテナを作り直しても取り直さない）。使うと、Microsoft のライセンスの条項に同意したことになる。CRT は静的リンクする（`+crt-static`。[docs/rust-port.md](../docs/rust-port.md#確かめた事)）。zip に入れる Windows ML の DLL は、`cargo xtask` が NuGet から取る（`target/xtask/` に残す）。
- **Mac**: Mac の実行ファイルは、コンテナでは作れない（リンクに macOS の SDK が要り、Apple の規約で Mac 以外では使えない）。Mac の実機の `cargo xtask dist` か、GitHub Actions の macOS のランナーで作る。コンテナでは `cargo clippy --target aarch64-apple-darwin` で、Mac 向けのコードが通るかまでを確かめる。映像のデコーダー（openh264）の C++ は Mac 向けにコンパイルできないので、`devcontainer.json` の `CC_aarch64_apple_darwin`・`CXX_aarch64_apple_darwin` が [mac-check-cc.sh](mac-check-cc.sh)（空の `.o` を作るだけ。clippy はリンクしないので足りる）を指す。コンテナを作り直す前は、この 2 つを手で渡す。
- **Linux**: Rust 版の実行の対象外（GPU の推論は Windows ML と CoreML だけ）。コンテナで動かすのは試験と、開発の時の画面の確かめだけ。Tello にはコンテナからつながない。

## 残る物（`.devcontainer/data/`）

コンテナを作り直しても残す物は、`.devcontainer/data/` に置く（名前付きの volume は使わない。`.gitignore` で Git から外してある）。消すと、次のビルドで取り直す。

| 置き場 | 中身 | つなぎ方 |
| --- | --- | --- |
| `data/cargo/registry` | crates.io から取ったクレート | `/usr/local/cargo/registry` にバインドマウント |
| `data/cargo/git` | Git から取ったクレート | `/usr/local/cargo/git` にバインドマウント |
| `data/cargo-xwin` | cargo-xwin が取る MSVC の CRT と Windows SDK（約 1.1 GB） | 環境変数 `XWIN_CACHE_DIR` |
| `data/ort` | Mac 向けの clippy の時に `ort` が取る、ビルド済みの ONNX Runtime（約 440 MB） | 環境変数 `ORT_CACHE_DIR` |

- バインドマウントの元のフォルダは、コンテナを作る前にホストで作る（`devcontainer.json` の `initializeCommand` の `mkdir -p`）。ホストが Windows の時は、このコマンドが動かないので、先に手で作る。
- `target/`（ビルドの出力）と `.aidro/`（`cargo run` の置き場。モデル約 530 MB）は、プロジェクトの根にある（`.gitignore` で外してある）。どちらも VS Code の見張りと検索から外してある。

## 画面の道具・Python

- 画面を撮る: アプリ（`cargo run`）を起動してから、プロジェクトの根で `node .claude/skills/aidro-ui/scripts/shoot.mjs --config .claude/skills/aidro-ui/scripts/shoot.config.json`（Chromium と playwright-core は入っている）。
- ロゴの書き出し: `uv run --no-project python .claude/skills/aidro-ui/scripts/make_brand.py`（`crates/aidro/ui/` に書く）。
- Python は uv の物だけを使う（グローバルの python・pip を使わない）。使い捨ての確かめは `uv run --no-project --with onnxruntime python -I …` のように、プロジェクトに Python の設定を作らずに走らせる。
- Python 版（Rust に書き直す前の物）は、リポジトリから外した。動きの決まりは [docs/behavior.md](../docs/behavior.md)、コードは Git の履歴（コミット `c9191e6`）にある。
