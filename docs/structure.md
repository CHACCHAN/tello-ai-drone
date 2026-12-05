# リポジトリの並び（フォルダーごとの役目）

どのフォルダー・ファイルが何をする所か、どこに何を足すかを書く。動きの決まりは [behavior.md](behavior.md)、書き直しの計画と決めた事は [rust-port.md](rust-port.md)。
フォルダーやファイルを足す・消す・役目を変えたら、このファイルも直す。

## 根

| 場所 | 役目 |
| --- | --- |
| `crates/aidro/` | アプリの本体（Rust）。配る実行ファイル `aidro` になる。[下](#cratesaidro-アプリの本体) |
| `xtask/` | 開発の道具（`cargo xtask …`）。zip を作る・Windows ML の DLL を置く・zip を動かして確かめる。[下](#xtask-開発の道具) |
| `docs/` | 文書（このファイル・動きの決まり・計画・画面の型の表・研究紹介のパネル）。[下](#docs-文書) |
| `.github/workflows/` | GitHub Actions（push ごとの CI と、Release への添付）。[下](#githubworkflows-ci-と-release) |
| `.devcontainer/` | 開発用コンテナ（Rust・Windows 向けのクロスビルド・画面を撮る道具）。[下](#devcontainer-開発用コンテナ) |
| `.claude/skills/aidro-ui/` | 画面の見た目の決まりと道具（Claude Code のスキル）。[下](#claudeskillsaidro-ui-画面の決まりと道具) |
| `Cargo.toml` | ワークスペース（`crates/aidro` と `xtask`）。`cargo run`・`cargo build` は `aidro` だけ（`default-members`）。版（`workspace.package.version`）は zip の名前と Release のタグ（`v<版>`）にも使う。release のビルドは LTO（thin）・シンボルを外す。debug でも映像のデコード・JPEG・縮小のクレートは最適化する（30 fps に追いつくため） |
| `Cargo.lock` | 依存のクレートの版の固定（CI は `--locked` で、これと違えば落ちる） |
| `.cargo/config.toml` | Windows 向けのリンクの指定（CRT を静的リンクし、Visual C++ の再頒布パッケージを要らなくする）と、`cargo xtask` の別名 |
| `rustfmt.toml` | `cargo fmt` の決まり（日本語のコメントが多いので 1 行を 120 字に） |
| `deny.toml` | `cargo deny check` の決まり（依存のライセンスの許す一覧・脆弱性・取得元）。CI の `deny` でも走る |
| `.gitignore` | Git に入れない物（下の「[作られる物](#作られる物git-に入れない)」と `.env`） |
| `README.md` | リポジトリの入り口（使い方・作り方の短い説明） |
| `LICENSE-MIT`・`LICENSE-APACHE` | AI.dro のコードのライセンス（どちらか好きな方）。zip の `licenses/` にも入る |
| `CLAUDE.md` | Claude Code への決まり（設定・画面・確かめの手順）。人が読んでもよい |

## `crates/aidro/`（アプリの本体）

| 場所 | 役目 |
| --- | --- |
| `Cargo.toml` | 依存。OS ごとに分けてある: Windows は `ort`（`load-dynamic`。隣の `onnxruntime.dll` を読む）・`windows`（ジョブで CLI の子をまとめて止める物も）・`libloading`、Mac は `ort`（ビルド済みの ONNX Runtime と CoreML を静的リンク）・`objc2`、Linux は `ort`（ビルド済みの CPU だけの ONNX Runtime。起動では使わず（推論なし）、型の確かめと試験だけ）。推論の前処理と映像の縮小は `fast_image_resize`、CLIP の番号の列は `tokenizers`（純 Rust の形）。映像は全部の OS で `openh264`（OpenH264 をソースからビルドして静的リンク）・`jpeg-encoder`。Unix は `libc`（CLI の子のプロセスグループを止める） |
| `src/` | コード。[下の表](#src-のモジュール) |
| `build.rs` | ビルドの前: `proto/onnx.proto` から ONNX の型を作る（prost-build。読むのは protox で、protoc は要らない）。Windows の実行ファイルに manifest を入れる（embed-manifest。プロセスの文字コードを UTF-8 にし、onnxruntime.dll・DirectML の誤りの文を化けさせない） |
| `proto/` | `onnx.proto`（ONNX v1.23.0・コミット `ee3ccbd` の物をそのまま）と、その `LICENSE`（Apache-2.0。zip の `licenses/` に入れる） |
| `defaults/config.toml` | 既定の `config.toml`（コメント付き）。実行ファイルに埋め込み、置き場に無い時に書き出す（端末では対話の既定の答えにする）。人が変える値（LLM の呼び方とモデル・Tello の IP・画面のポート・使う GPU）だけ |
| `ui/` | 画面（HTML・CSS・JS・フォント・ロゴ）。release では実行ファイルに埋め込む。debug では埋め込まず、その場で読む（直したら再読み込みで反映。テンプレートは再起動）。[下](#ui-画面) |
| `dist/` | zip に添える物: `README.txt`（使う人向けの説明。始め方・LLM の選び方とログイン・終わる時の番号・ライセンス）と `.env.example`（`LLM_BASE_URL`・`LLM_API_KEY` の 2 つだけ） |

### `src/` のモジュール

起動の時に、上から順に使う。

| ファイル | 役目 | 中にある主な物 |
| --- | --- | --- |
| `main.rs` | 入り口。引数（`--setup`・`--check`・`--version`・`--help`）と起動の流れ。誤りを終わりの番号（0〜5）にして、Windows では Enter まで窓を閉じない | `run()`・`start()`・`lock_home()`（置き場で 2 つ動かさない）・`already_running()`（同じポートで動いていないか） |
| `paths.rs` | 置き場（`config.toml`・`.env`・`models/`・`logs/` の基準）を決める。release は実行ファイルの隣、debug はリポジトリの `.aidro/` | `init()`・`show()`（ログに出す時の短い書き方） |
| `logging.rs` | ログ（tracing）。窓（stderr）と `logs/` の日ごとのファイル（7 日分）。aidro の物は窓に INFO から・ファイルに DEBUG から、ほかのクレートは WARN から | `init()`・`LocalTime`（この PC の時刻。jiff） |
| `config.rs` | `config.toml` と `.env` を読む（serde・dotenvy）。知らない項目・型の誤り・`.env` のほかのキーを、値を出さずに全部並べる | `Config`・`Config::load()`・`ConfigError`・`Backend`（`[llm] backend`）・`GpuChoice`（`[gpu] name`） |
| `setup.rs` | 対話で設定を決める（はじめての起動を端末で開いた時と `--setup`。dialoguer）。AI の呼び方（CLI が見つかるか）・モデル・API の接続先とキー（字は出さない）・GPU（2 つ以上ある時）・Tello の IP・画面のポート。`config.toml` はコメントを残して値だけ書き換え（toml_edit）、`.env` は 2 つのキーだけを書く（Unix では本人だけが読める） | `run()`・`interactive()` |
| `system/` | この PC で動かせるか（OS・GPU・メモリ）と、使う GPU（`[gpu] name`。空ならいちばん速い物）。ほかのプログラムの文を読む（UTF-8 でなければ、Windows ではコンソールの文字コードで。encoding_rs・codepage）。`mod.rs` が共通の判定と数の条件、`win.rs`（Windows 11・DirectX 12 の GPU・窓の色）、`mac.rs`（macOS 13.4 以降・Metal）、`other.rs`（Linux。確かめない） | `check()`・`gpus()`・`decode()`・`Machine`・`Gpu`・`MIN_GPU_MEMORY_MB`・`MIN_SYSTEM_MEMORY_MB` |
| `models.rs` | 推論のモデルの一覧（取得元の URL をコミットで固定・SHA-256・ライセンス・役目） | `DETECTOR`（YOLO-World）・`TEXT_ENCODER`・`TOKENIZER`（CLIP）・`TRACKER`（SAM 2.1 の 6 ファイル）・`DEPTH`・`all()` |
| `prepare.rs` | `models.rs` のファイルを `models/` に揃える。無い・SHA-256 が合わない物だけを取り、`.part` に受けてから置く | `items()`・`ensure()` |
| `inference.rs` | 推論の用意。GPU に全部のモデルを載せ、0 の入力で 2 回動かして速さをログに出す。Windows は GPU の会社の部品 → DirectML の順（どちらにも、使う GPU の機器 1 つだけを渡す）、Mac は CoreML、Linux は無し（`gpu` の載せ方は、試験が CPU で使う）。SAM 2.1 のマスクのグラフは、点の数を決めて 2 つ載せる（箱で指す 2・追う 1） | `init()`・`probe()`（`--check` 用）・`gpu::Models`・`gpu::load_explained()`（載らない時に、止まる最初のノードをログに出す） |
| `onnx.rs` | ONNX のモデルを読み書きする（prost。型は `build.rs` が作る）。部品（DirectML・CoreML）が載せられない時に、グラフを前から k 個のノードに切って載せ、載らなくなる最初のノードを二分探索で探す（部品の誤りの文はノードの名前を言わないため） | `read()`・`prefix()`・`first_failing()`・`describe()` |
| `vision/mod.rs` | 見つける・追う・近さ（段 4）の部品の一式。映像の 1 フレーム（RGB）と箱 | `Vision::new()`（`gpu::Models` から作る）・`Image`・`Rect` |
| `vision/text.rs` | LLM の英語の名前を、CLIP の文の側で特徴にし、長さを 1 にそろえる。名前ごとに覚える | `TextEncoder::encode()` |
| `vision/detect.rs` | YOLO-World で箱を見つける（長い辺 640 に縮めて埋める・点数で絞る・NMS・元の px に戻す）。LLM の箱と一番重なる物を選ぶ | `Detector::detect()`・`pick()`・`SCORE_MIN`・`NMS_IOU` |
| `vision/track.rs` | SAM 2.1 で、箱で指した物の形（マスク）を毎フレーム追う。確かなフレームだけ覚える | `Tracker::start()`・`step()`・`reset()`・`Track`・`Mask` |
| `vision/memory.rs` | SAM 2.1 の覚え方（指したフレーム・直近の 6 フレーム・物の手がかり 16 個を、思い出すグラフの入力に並べる） | `MemoryBank` |
| `vision/depth.rs` | Depth Anything V2 で近さを測る（マスクの上の中央値・画面中央の 90 パーセンタイル・マップ全体の 99 パーセンタイル）。基準・倍率・止まる判定は `approach/depth.rs` | `Depth::measure()`・`Readings`・`CENTER_REGION` |
| `vision/prep.rs` | 前処理（fast_image_resize で縮める・色ごとの平面・LetterBox）。縮めた画像と入力の配列は使い回す | `Resize`・`Letterbox`・`to_planes()` |
| `vision/tests.rs` | 本物のモデルを CPU で動かす試験（`#[ignore]`。`$AIDRO_TEST_MODELS`、無ければ `/tello-ai-drone/.aidro/models`）。絵は `docs/panel/panel-assets/concept.png` | |
| `winml.rs` | Windows だけ。Windows ML の目録（GPU の会社の部品の一覧と用意）の C の API を、DLL から読んで呼ぶ | `Catalog`・`Provider` |
| `limits.rs` | 安全と接近の決まり（設定にしない定数）。LLM の答えをこの範囲に収める。画面の「表示と安全の決まり」にも出す | `MOVE_CM`・`MAX_HEIGHT_CM`・`STOP_WIDTH_RATIO`・`STOP_AREA_RATIO` など |
| `approach/` | 接近・追従の制御（視覚サーボ）。追尾の枠と深度の読みから、1 フレームごとに rc と止まる時を決める。時刻と値だけで動き（映像・機体につながない）、試験で近づいて止まるまでを確かめる。`law.rs`（制御則）・`depth.rs`（深度の倍率と到達率）・`servo.rs`（1 回分の状態と止まる条件） | `Servo`・`Step`・`Stop`・`law::command()`・`depth::Gauge` |
| `pilot/mod.rs` | 接近・追従の様子（いまの 1 回と最後に止まった訳）。始める前に機体の様子・画面の有無・電池で断り、見つけて指してから、ループを裏で回す。画面の様子（`/ws/telemetry` の `servo`・`/api/status` の `tracking`）と LLM の状態の文を出す | `Tracking`（`start()`・`telemetry()`・`summary()`・`for_llm()`）・`Start` |
| `pilot/approach.rs` | 接近・追従の 1 回: YOLO-World で見つけ、SAM 2.1 で形を指し（`lock_on()`）、新しいフレームごとに追って `Servo` の rc を送る。深度は別のタスクで最大 5 Hz。追従は 6 秒ごとに YOLO-World で見直す。`Eyes`（追う・測る）と `Body`（機体）を通すので、試験は作り物で近づいて止まるまでを確かめる | `Parts`・`lock_on()`・`run()`・`Eyes`・`Body`・`Target`・`Hint`・`Missed` |
| `pilot/instruct.rs` | AI の指示（`/api/instruct`）: 指示は 1 件ずつ。処理中の発話は止めるかだけを聞く。LLM に聞き（映像を見るかは LLM）、1 つずつ実行し（エポックで取り消す）、動いた後に裏で確かめる。目標は YOLO-World で探し、見つからなければ LLM に探し直してもらう。CLI の LLM が使えない間は確かめ直す | `Pilot`（`instruct()`・`agent_json()`・`unavailable()`）・`Done`・`Refused`・`StepResult` |
| `pilot/instruct/tests.rs` | 偽の Tello と偽の LLM を相手にした、指示の流れの試験（実行・確かめ・映像を見る・処理中の発話・誤り・確かめを打ち切る・接近を断る） | |
| `tello/mod.rs` | 機体（Tello）とのやり取りの入り口。接続の流れ・様子（`Status`）・途絶の見張り・Keep-Alive・終わる時の着陸。時間の定数（応答待ち・送り直し・離着陸の確かめ）と電池の下限 | `Drone`（`new`・`connect`・`status`・`epoch`・`shutdown`）・`Status`・`Connection`・`LinkState`・`Control`・`Outcome`・`StepStatus`・`Reply` |
| `tello/link.rs` | UDP のソケット（コマンド 8889・状態 8890）。Tello へ届くこの PC の IP を OS に選ばせ、そこにバインドする。受けた応答は列に、状態パケットは `Drone` に渡す | `Link`・`Endpoints`・`local_ip_for()` |
| `tello/commands.rs` | 送る → 応答待ち（コマンドのロックの中で 1 本ずつ）。制御の応答と問い合わせの応答を分ける。離陸（高さで確かめ・1 回だけ送り直し）と着陸（送り直し・高さで確かめ） | `send`・`query`・`handshake`・`do_takeoff`・`do_land`・`send_raw`（ロックを通らない） |
| `tello/flight.rs` | 操作: 手動のステップ（`run`。安全の上限で収め、機体の様子で断る）・止める操作（停止・緊急着陸・モーター停止。エポックを進めて、待っている操作を取り消す）・rc（持ち主のある 1 本だけが送れる）・着地の確かめ | `run`・`ready_to_move`・`refuse_tracking`・`stop_motion`・`hover`・`stop_tracking`・`emergency_land`・`emergency_stop`・`start_rc`・`send_rc`・`finish_rc`・`RcRun` |
| `tello/protocol.rs` | SDK の言葉: 応答の種類・状態パケット（`key:value;`）の読み方・rc・手動のステップと、その SDK のコマンドと記録の言葉 | `State`・`parse_state()`・`Rc`・`Manual`・`Move`・`Turn`・`Flip` |
| `tello/fake.rs` | 試験だけ。偽の Tello（ループバックの UDP。答え方を決められる）と、それにつないだ機体（`Rig`。時間は 1/10 に縮める）。`pilot` の試験も使う | `Fake`・`Answer`・`Rig` |
| `tello/tests.rs` | 偽の Tello を相手にした試験 | |
| `video/mod.rs` | 映像の最新の 1 枚を配る所（tokio の `watch`）。MJPEG 用の JPEG（1 枚 1 回だけ作る）と、LLM に渡す 640 px の JPEG | `VideoHub`（`publish`・`latest`・`fresh`・`subscribe`・`next_after`・`stream_jpeg`・`llm_snapshot`）・`Frame`・`Snapshot`・`VideoState` |
| `video/receiver.rs` | UDP 11111 で H.264 を受け、デコードして `VideoHub` に出すスレッド（async の外） | `Receiver`（`start`・`stop`） |
| `video/h264.rs` | 受けたパケットから 1 枚分（Annex B）を組み立てる・openh264 でデコードして RGB にする | `Assembler`・`Decoder`・`Picture` |
| `llm/mod.rs` | LLM。指示から操作を決める・映像を見るかを決める（2 度見）・操作の後に確かめる・目標を探し直す・止めてほしい発話かを決める。呼び方（`[llm] backend`）を選び、起動の時に使えるかを確かめる | `Agent`（`think()`・`verify()`・`locate()`・`judge_stop()`・`record_outcome()`）・`check()`・`Status`・`Image`・`Camera`・`Error` |
| `llm/prompt.rs` | プロンプト（system・探し直し・確かめ・止める判定）と、機体の状態の文。数は `limits.rs` と定数から埋める | `SYSTEM`・`locate()`・`verify()`・`STOP_JUDGE`・`State`・`Control`・`state()` |
| `llm/plan.rs` | 返事の読み方と確かめ（ゆるく読み、範囲に収め、使えない物は理由付きで外す） | `Plan`・`Step`・`Command`・`Target`・`Box1000`・`Rejected`・`extract_json()` |
| `llm/schema.rs` | 返事の JSON スキーマ（strict。CLI に渡す） | `PLAN`・`LOCATE`・`STOP` |
| `llm/memory.rs` | 会話の記憶（4 往復。接続が変わったら消す）と前回の実行結果の文 | `Memory`・`Turn`・`Outcome`・`summarize()` |
| `llm/api.rs` | OpenAI 互換の API（`backend = "api"`。`.env` の `LLM_BASE_URL`・`LLM_API_KEY`）。45 秒で時間切れ・1 回やり直し・JSON モードを断られたら外す | `Api` |
| `llm/cli/` | 使う人がログインした CLI（`claude`・`codex`・`antigravity`）。1 回ごとに空の作業フォルダーで動かす。`claude.rs`・`codex.rs`・`agy.rs`（CLI ごとの引数と返事の読み方）・`process.rs`（時間切れで子と孫を止める・API キーの環境変数を渡さない・窓を出さない） | `Cli`・`Tool`・`check()`・`find()` |
| `llm/fake.rs` | 試験だけ。偽の OpenAI 互換サーバー（axum。返す物を順に並べ、受けた物を後から見る）。`pilot` の試験も使う | `Server`・`Reply`・`agent()` |
| `web/mod.rs` | Web サーバー（Tokio・Axum）。画面・API・映像（MJPEG）・WebSocket。AI の指示は `pilot::instruct`、接近・追従の様子は `pilot::Tracking` に渡す。画面に出す数は `ui_config()` から渡す。終わる時（Ctrl+C）は、飛んでいれば着陸させてから閉じる | 道（`/`・`/static/…`・`/video_feed`・`/api/…`・`/ws/telemetry`） |
| `web/assets.rs` | 画面のファイルを返す（rust-embed）。テンプレートの `url_for` | `static_file()` |
| `web/guard.rs` | ほかのサイトからの要求を断る（Host・Origin・`Sec-Fetch-Site`）。答えに `X-Frame-Options` などを付ける | `same_origin()`・`Entry` |
| `web/lan.rs` | ほかの PC から使う（`[web] lan`）。HTTPS の証明書（rcgen で作り、置き場の `tls/` に置く）・起動ごとのパスワード・ログイン画面（`templates/login.html`）と cookie・入力ミスの制限 | `Gate`・`tls()`・`addresses()`・`login()`・`require_login()` |
| `web/events.rs` | 画面の「記録」に流す出来事（決まった数だけ覚える）。機体の出来事もここに書く | `EventLog` |
| `web/standby.rs` | 映像が無い時の待機画面（960×720 の JPEG）を描く。見出しは接続の様子で変える（起動の時に全部作っておく） | `Screen`・`render()` |

コードの値の決まり: 人が変える値は `config.toml`（`config.rs`）。それ以外（安全の上限・間隔・取得元・GPU の条件）は、使う所のファイルの定数にし、理由をコメントに書く。画面に出す数はサーバーから渡す（`app.js`・`index.html` に数を書かない）。

### `ui/`（画面）

| 場所 | 役目 |
| --- | --- |
| `templates/index.html` | 画面の HTML（minijinja のテンプレート）。操縦の 1 面。サーバーから渡す値（安全の決まり・画面の数）を埋める |
| `templates/login.html` | ほかの PC から開いた時のログイン画面（パスワードの欄 1 つ。`[web] lan` の時だけ） |
| `static/theme.css` | 色・字・線の役目の値（明るい地と暗い地）。色はここの役目の色だけを使う |
| `static/ui.css` | 部品の見た目（ボタン・帯・欄・表など）。足りない型はここに足し、[ui.md](ui.md) の表に書く |
| `static/app.css` | 並べ方だけ（どこに何を置くか）。色・枠・字の大きさは書かない |
| `static/app.js` | 画面の動き（様子の取得・WebSocket・声の入力・送る・止める・Esc の緊急着陸）。様子の言葉は `WORDS` の 1 か所 |
| `static/brand/` | ロゴ（`symbol.svg`・`logo.svg`・`logo-dark.svg`・`favicon.svg`）。手で直さず、`cargo xtask brand` で書き出す |
| `static/fonts/m-plus-1p/` | 字（M PLUS 1p。使う字ごとに分けた woff2・`fonts.css`・`LICENSE`（OFL）） |

## `xtask/`（開発の道具）

`cargo xtask <仕事>`（`cargo xtask help` で使い方）。外から取る物（Windows ML の NuGet パッケージ・ONNX Runtime のライセンスの文書）の版と SHA-256 は `src/main.rs` に固定し、合わなければ使わない。取った物は `target/xtask/` に残す。

| 仕事 | すること |
| --- | --- |
| `winml` | Windows ML の DLL 3 つを、開発で作った `aidro.exe` の隣に置く（Windows で `cargo run` する時） |
| `dist --target <ターゲット>` | release で作り、配る zip（実行ファイル・Windows ML の DLL・`README.txt`・`.env.example`・`licenses/`）と SHA-256 を `target/dist/` に書く。`licenses/rust-crates.txt` は依存のクレートの一覧（文書を根に置かないクレートは `NESTED_LICENSES`。OpenH264 の文書など） |
| `check-dist --target <ターゲット>` | zip を `target/xtask/check-dist/` に展開して、`--version` と `--check` を動かす（推論の実行環境が読めたかをログで見る。GPU の無い機械では 4 で終わってよい） |
| `brand` | ロゴの SVG（`ui/static/brand/`）と、`index.html`・`login.html` の上の帯の `.brand-logo` を、`xtask/src/brand.rs` の形の定義から書き出す |

## `docs/`（文書）

| 場所 | 中身 |
| --- | --- |
| [README.md](README.md) | 文書の一覧 |
| [structure.md](structure.md) | このファイル（フォルダーごとの役目） |
| [rust-port.md](rust-port.md) | 書き直しの計画: 目指す姿・起動の流れ・確かめた事・まだ決めていない事・段の様子 |
| [behavior.md](behavior.md) | 動きの決まり: 安全の決まり・実機で決めた値・止まる条件と制御則・Tello と LLM とのやり取り・Web API の形（Python 版から引き継ぐ物） |
| [ui.md](ui.md) | 画面の型と言葉の表（`ui.css` の型・`WORDS` の言葉） |
| [panel/](panel/README.md) | 研究紹介のパネル（A3 横の HTML と PDF・イメージ画像の置き場と、ChatGPT に渡すプロンプト） |

## `.github/workflows/`（CI と Release）

| ファイル | いつ | すること |
| --- | --- | --- |
| `ci.yml` | push のたび | `linux`: 書式・clippy（警告はエラー）・試験。`deny`: `cargo deny check`。`dist`: Windows と Mac で clippy・試験・zip を作る・zip を動かす確かめ。zip は 7 日の間 Artifacts に残す |
| `release.yml` | GitHub の Release を公開した時 | Windows と Mac の zip を作って確かめ、その Release に添付する（タグは `v<版>`） |

## `.devcontainer/`（開発用コンテナ）

中身と使い方は [.devcontainer/README.md](../.devcontainer/README.md)。

| ファイル | 役目 |
| --- | --- |
| `devcontainer.json` | 土台のイメージと feature（Rust・clang/lld/llvm・nasm・Chromium・Node.js・gh）、残す物のマウントと環境変数、VS Code の拡張と設定 |
| `mac-check-cc.sh` | Mac 向けの clippy の時だけの C・C++ のコンパイラの代わり（空の `.o` を作る。macOS の SDK が無く、openh264 をコンパイルできないため） |
| `devcontainer-lock.json` | feature の版の固定 |
| `post-create.sh` | コンテナを作った後に 1 回: 置き場の確かめ・`clang-cl` のリンク・cargo の道具（cargo-xwin・cargo-nextest・cargo-deny）・playwright-core |
| `data/`（Git に入れない） | 作り直しても残す物: cargo のクレート・cargo-xwin の MSVC の CRT と Windows SDK・ort の ONNX Runtime |

## `.claude/skills/aidro-ui/`（画面の決まりと道具）

画面を作る・直す前に読む（`CLAUDE.md` の決まり）。

| 場所 | 役目 |
| --- | --- |
| `SKILL.md` | このアプリの画面の決まり（PC の横画面だけ・1 画面に全部・止める操作が先・Esc は緊急着陸・言葉・ロゴ・数はサーバーから） |
| `references/look.md`・`references/slop.md` | 元にした hairline-ui の決まり（見た目の訳・「AI が作った感じ」の見分け方）の写し |
| `scripts/shoot.mjs`・`scripts/shoot.config.json` | 「撮って、測る」: 動いている画面を大きさ・明暗ごとに撮り、崩れ（はみ出し・重なり・見えない部品）を数える。写真は `shots/` |

## 作られる物（Git に入れない）

| 場所 | 中身 | 作る物 |
| --- | --- | --- |
| `target/` | ビルドの出力。`target/dist/`（配る zip と SHA-256）・`target/xtask/`（xtask が取った物の控え・check-dist の展開先） | cargo・xtask |
| `.aidro/` | debug ビルド（`cargo run`）の置き場。`config.toml`・`.env`（自分で作る）・`models/`（約 530 MB）・`logs/`・`aidro.lock` | `cargo run` |
| `shots/` | 画面の写真 | `shoot.mjs` |
| `.devcontainer/data/` | 開発用コンテナが残す物（上） | コンテナ・cargo-xwin・ort |

## 配った後の置き場（zip を展開したフォルダー）

| 場所 | 中身 |
| --- | --- |
| `aidro.exe`（Mac は `aidro`） | アプリ |
| `onnxruntime.dll`・`DirectML.dll`・`Microsoft.Windows.AI.MachineLearning.dll` | Windows だけ。Windows ML（推論の実行環境） |
| `README.txt`・`.env.example`・`licenses/` | 説明・`.env` の見本・ライセンス |
| `config.toml` | 初めての起動で、対話で決めて（端末でなければ既定の内容で）書き出す設定（LLM の呼び方とモデル・Tello の IP・画面のポート・使う GPU）。`aidro --setup` で決め直せる |
| `.env` | 対話（初めての起動・`aidro --setup`）で "api" を選ぶと書く。`.env.example` を写して手で書いてもよい（`LLM_BASE_URL`・`LLM_API_KEY`。`[llm] backend = "api"` の時だけ要る） |
| `models/` | 初めての起動で取るモデル（約 530 MB）。`yolo-world/`・`clip-vit-base-patch32/`・`sam2.1-hiera-small/`・`depth_anything_v2_vits.onnx`。Mac は `coreml-cache/`（CoreML が変換した物。グラフ・SHA-256 の頭・次元ごとのフォルダー。止まるノードを探す時は残さない）、Windows の AMD の部品は `amdgpu-cache/`（MIGraphX が変換した物） |
| `logs/` | ログ（1 日 1 つ。名前の日付は UTC。7 日分） |
| `tls/` | `[web] lan = true` の時だけ。ほかの PC から開く HTTPS の証明書と鍵（`aidro.pem` の 1 つのファイル・600。自己署名・期限 1 年・serverAuth。IP が変わった時・300 日たった時・読めない時に作り直す） |
| `aidro.lock` | 動いている間の印（同じフォルダーで 2 つ起動しないため。OS のロックで見分けるので、残っていても害は無い） |

## 何かを足す時の置き場

| 足す物 | 置き場 |
| --- | --- |
| 機能（機体・LLM・追尾など） | `crates/aidro/src/` にモジュールを足し、`main.rs` の `mod` に並べる。このファイルの表も直す |
| 人が変える設定 | 本当に人が変える値だけ。`config.rs` の型と `defaults/config.toml`（説明のコメントも） |
| 安全の上限・間隔などの値 | 使う所の定数（理由をコメントに）。安全の決まりは `limits.rs`。実機で決めた値は [behavior.md](behavior.md) にも |
| 推論のモデル | `models.rs`（コミットで固定した URL と SHA-256）・`inference.rs`（載せ方と形）・`dist/README.txt`（ライセンス） |
| 画面の部品 | 見た目は `ui/static/ui.css`、並べ方は `app.css`、言葉は `app.js` の `WORDS`。[ui.md](ui.md) の表も直し、`shoot.mjs` で崩れ 0 件を確かめる |
| 画面に出す数 | `web/mod.rs` の `ui_config()` か、テンプレートに渡す値 |
| zip に入れる物 | `xtask/src/main.rs` の `dist`（外から取る物は版と SHA-256 を固定）と `dist/README.txt` |
| 開発の道具 | cargo の道具は `post-create.sh` の `CARGO_TOOLS`、apt の物は `devcontainer.json`。`.devcontainer/README.md` の表も直す |
