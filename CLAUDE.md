# AI.dro（tello-ai-drone）

Python 版を Rust（`crates/aidro/`）に書き直している。目指す姿・起動の流れ・まだ決めていない事は docs/rust-port.md、フォルダーごとの役目は docs/structure.md、引き継ぐ動きの決まり（安全・実機で決めた値・API の形）は docs/behavior.md。決めたら・変えたら、そこを直す。

## 画面
- 見た目は `.claude/skills/aidro-ui`（hairline-ui をこのアプリ用に絞ったスキル。元: https://github.com/CHACCHAN/hairline-ui）。画面を作る・直す時は、先にスキルを読む。Rust 版の画面は、スキルの見た目に似せる程度でよい（決まりを無理に全部なぞらない）。
- 画面は crates/aidro/ui/（templates/ と static/。実行ファイルに埋め込む）。
- PC の横画面だけ（レスポンシブにしない）。1 画面に全部を入れ、面は送らない（送るのは AI の返事と記録の中だけ）。
- 部品の見た目は static/ui.css。app.css には並べ方だけを書く（色・枠・字の大きさを書かない）。足りない型は ui.css に足し、docs/ui.md の表に書く。
- 色は theme.css の役目の色だけ。主役（btn-primary）は 1 つの面に 1 つ（いまは「送る」）。様子の言葉は app.js の WORDS から取る。
- Esc はいつでも緊急着陸。Esc で閉じる物（設定のダイアログ・ポップオーバー）を作らない。
- ロゴは `cargo xtask brand`（形の定義は xtask/src/brand.rs）で書き出す（static/brand/ と index.html・login.html の .brand-logo を手で描き直さない）。
- 画面を変えたら、スキルの「撮って、測る」（shoot.mjs）で崩れ 0 件と写真を確かめる。

## 設定と実行
- 設定は、人が変える値だけにする（要らない設定・ふだん使わない切り替えを作らない）。いまは config.toml の [llm] backend・[llm] model・[tello] host・[web] port・[web] lan・[gpu] name だけ。既定の内容と説明は crates/aidro/defaults/config.toml、読むのは crates/aidro/src/config.rs（serde の型）。
- それ以外の値（安全の上限・間隔・モデルの取得元・GPU の条件など）は、使う所のコードの定数にし、理由をコメントに書く。画面に出す値はサーバーから渡す（app.js・index.html に数を書かない）。
- .env に書けるのは LLM_BASE_URL と LLM_API_KEY だけ（ほかのキーは誤りにする）。.env と config.toml を書き換えるのは、使う人が答える対話（はじめての起動と `aidro --setup`。src/setup.rs）だけ。開発の .aidro/ の .env は書き換えない（対話を試す時は、release 版を一時フォルダーに置いて動かす）。試験で LLM の値を変える時は、同じ名前の環境変数で渡す。
- 置き場（config.toml・.env・models/・logs/）は実行ファイルの隣。debug ビルド（`cargo run`）ではリポジトリの .aidro/。
- ほかのライブラリで済む所は、自前で作らない（実績のあるクレートを使い、コードを減らす。例: 対話は dialoguer、config.toml の書き換えは toml_edit、ほかのプログラムの文字コードは encoding_rs・codepage、Windows の manifest は embed-manifest、ONNX のモデルの読み書きは prost（型は公式の onnx.proto から protox で作る））。
- ログは tracing（画面と logs/ の日ごとのファイル）。Python 版の形や仕組みに合わせない。
- 配る物は zip（Windows は aidro.exe と Windows ML の DLL、Mac は aidro）。作るのは `cargo xtask dist`、確かめるのは `cargo xtask check-dist`。外から取る物の版と SHA-256 は xtask/src/main.rs に固定する。
- 推論のモデル（YOLO-World・CLIP・SAM 2.1・Depth Anything V2）は zip に入れず、初めての起動で取る。取得元（コミットで固定した URL）と SHA-256 は crates/aidro/src/models.rs。モデルを替えたら dist/README.txt のライセンスも直す。

## Rust の書き方と確かめ
- Rust は開発用コンテナ（`.devcontainer/`。中身は .devcontainer/README.md）の中で書く。Windows の .exe は `cargo xwin build --target x86_64-pc-windows-msvc`（zip は `cargo xtask dist --target x86_64-pc-windows-msvc`）。Mac の実行ファイルはコンテナでは作れない（Mac の実機か CI）。
- 直したら、`cargo fmt --all`・`cargo clippy --workspace --all-targets`（`cargo xwin clippy --target x86_64-pc-windows-msvc` と `--target aarch64-apple-darwin` も）・`cargo nextest run` を通す。依存を足したら `cargo deny check`（決まりは deny.toml）も。CI（.github/workflows/ci.yml）は clippy の警告をエラーにする。
- 推論は GPU だけ（Windows は Windows ML、Mac は CoreML）。Linux は開発用で、推論なしで動く。

## Python 版
- リポジトリから外した。コードはコミット c9191e6 の src/tello_llm/・config/・docs/ にある（`git show c9191e6:<場所>` で読む）。
- Rust 版は Python 版の作り（設定の分け方・ログの形・モジュールの分け方）をなぞらない。Rust でふつうの作り（実績のあるクレート）にし、Python 版から持ってくるのは、実機で決めた値と安全の決まりだけ（docs/behavior.md）。
- Python・uv は使わない（開発の道具も Rust で書く。cargo xtask・試験・aidro 自身。モデルの確かめは ort と onnx.rs（prost）で）。
