# AI.dro

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="crates/aidro/ui/static/brand/logo-dark.svg">
  <img src="crates/aidro/ui/static/brand/logo.svg" alt="AI.dro" height="64">
</picture>

DJI Tello を、声と字と AI で操縦する PC のアプリです。ブラウザで話しかける（または字で指示する）と、マルチモーダルの LLM（OpenAI 互換の API か、ログインした Claude Code・Codex CLI・Antigravity CLI）が映像と機体の様子を見て操縦します。目標に近づく時は、PC の GPU で、ことばで指した物を映像から見つけて（YOLO-World）形ごと追い（SAM 2.1）、距離を測りながら近づきます。

> [!NOTE]
> いま、Python 版を Rust に書き直しています。Rust 版は、起動の流れ（設定・PC と GPU の確かめ・モデルの取得・GPU に載せる）・画面・Tello の操縦と映像・LLM（API とログインした CLI）・AI の指示の流れ（考える・実行する・動いた後に確かめる）・接近と追従（YOLO-World・SAM 2.1・深度）までをつなぎました。残りは実機での確かめと値の測り直しです。計画と様子は [docs/rust-port.md](docs/rust-port.md)。
> Python 版はリポジトリから外しました（コードはコミット `c9191e6` に残る）。実機で決めた値と安全の決まりは [docs/behavior.md](docs/behavior.md) に引き継いでいます。

## 使う

[Releases](https://github.com/CHACCHAN/tello-ai-drone/releases) から、使う PC の zip を取って展開し、中の実行ファイルを開きます。手順は zip の中の `README.txt`（[crates/aidro/dist/README.txt](crates/aidro/dist/README.txt)）にあります。

| PC | zip | 推論 |
| --- | --- | --- |
| Windows 11（x64）・DirectX 12 の GPU | `aidro-<版>-windows-x64.zip` | Windows ML（24H2 以降は GPU の会社の部品、ほかは DirectML） |
| Mac（Apple Silicon）・macOS 13.4 以降 | `aidro-<版>-macos-arm64.zip` | CoreML |

GPU が無い・足りない PC では、理由を出して起動しません（`aidro --check` で、起動せずに確かめられます）。

## 作る

開発は `.devcontainer/` の開発用コンテナで行います（中身と、作れる物は [.devcontainer/README.md](.devcontainer/README.md)）。

```sh
cargo run                                                # 開発の起動（Linux では推論なし。置き場は .aidro/）
cargo nextest run                                        # 試験
cargo clippy --workspace --all-targets                   # 型と書き方の確かめ
cargo xtask dist --target x86_64-pc-windows-msvc         # Windows の zip（target/dist/）
cargo xtask help                                         # 開発の道具の使い方
```

Mac の zip は、Mac か GitHub Actions で作ります。push ごとに CI（[ci.yml](.github/workflows/ci.yml)）が Windows と Mac の zip を作って動かし、7 日の間 Artifacts に残します。Release を公開すると、[release.yml](.github/workflows/release.yml) が zip を Release に添付します（タグは `v<版>`）。

| 場所 | 中身 |
| --- | --- |
| [crates/aidro/](crates/aidro/) | アプリの本体（`src/`・既定の `config.toml`（`defaults/`）・画面 `ui/`・zip に添える物 `dist/`） |
| [xtask/](xtask/) | 開発の道具（zip を作る・Windows ML の DLL を置く・zip を動かして確かめる） |
| [docs/](docs/README.md) | 文書（フォルダーごとの役目・計画・動きの決まり・画面の型・研究紹介のパネル） |
| [.devcontainer/](.devcontainer/README.md) | 開発用コンテナ |
| [.github/workflows/](.github/workflows/) | CI と Release |

フォルダー・ファイルごとの詳しい役目と、何をどこに足すかは [docs/structure.md](docs/structure.md)。

## ライセンス

AI.dro のコードは、[MIT](LICENSE-MIT) か [Apache-2.0](LICENSE-APACHE) の、好きな方で使えます。
初めての起動でダウンロードするモデルは、それぞれの取得元のライセンスに従います（YOLO-World の重みは AGPL-3.0。一覧は [crates/aidro/dist/README.txt](crates/aidro/dist/README.txt)）。
