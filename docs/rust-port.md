# Rust への書き直し

Python 版を、Rust の実行ファイルに書き直している。
決まった事と、まだ決めていない事（相談して決める）を分けて書く。決めたらこのファイルを直す。
フォルダーごとの役目は [structure.md](structure.md)、Python 版から引き継ぐ動きの決まり（安全・実機で決めた値・止まる条件・API の形）は [behavior.md](behavior.md)。

## 目指す姿（決まった事）

- **1 つの zip で配る**。展開して、中の実行ファイルを開くだけで動く。Python・uv・PC に入れる物（インストーラー・再頒布パッケージ）を要らなくする。
  - Windows: `aidro.exe` と、Windows ML の DLL 3 つ（`onnxruntime.dll`・`DirectML.dll`・`Microsoft.Windows.AI.MachineLearning.dll`）を同じフォルダーに置く。
  - Mac: 実行ファイル `aidro` 1 つ（ONNX Runtime を静的リンク）。
  - どちらも `README.txt`・`.env.example`・`licenses/` を添える。モデルは zip に入れない（初めての起動で取る）。
- **OS の標準の機能を使い、ほかの依存先を作らない**。LLM への HTTPS は OS の物（Windows は SChannel、Mac は Security.framework）。ほかの PC からの HTTPS の待ち受け（`[web] lan`）だけは、OS の TLS が待ち受けに向かないので rustls（ring）。
- **対応する OS**: Windows 11（x64）と macOS 13.4 以降（Apple Silicon）だけ。Windows 10 は動かさない（2026 年 10 月で延長サポートも終わった）。Linux は対象外（開発用のコンテナの中では、ビルドと試験だけをする）。
- **推論は GPU だけ**（CPU の推論はしない）。ONNX Runtime（`ort` クレート）を使う。
  - Windows: **Windows ML**（NuGet の `Microsoft.Windows.AI.MachineLearning`。ONNX Runtime 1.30 と DirectML が入っている）。Windows 11 24H2 以降では、Windows ML の目録（`WinMLEpCatalog`）から、GPU の会社の実行の部品（NVIDIA の TensorRT RTX・Intel の OpenVINO・AMD など）を Windows に用意してもらって使う。部品が無い・用意できない・モデルが載らない時と、24H2 より前の Windows 11 では DirectML を使う。
  - Mac: CoreML（MLProgram 形式・CPU と GPU）。変換したモデルは `models/coreml-cache/` にグラフごとのフォルダーで残し（CoreML はモデルのファイルで見分け、次元の上書きを見ないので、同じファイルから作る SAM 2.1 の 2 つのグラフが取り違えた。2026-12-05 の Mac の実機）、2 回目から速くする（Windows の AMD の部品も同じく `models/amdgpu-cache/` に残す）。
  - GPU で速くなる分、モデルを精度の高い物に替えた: 見つける YOLO-World v2-L（と CLIP の文の側）・追う SAM 2.1 Hiera-Small（動画版）・近さ Depth Anything V2 Small（下の「[推論のモデル](#推論のモデル)」）。
- **Web は Tokio + Axum**。画面の HTML・CSS・JS・フォントは実行ファイルに埋め込む。
- **設定は、人が変える値だけ**。`config.toml`（LLM の呼び方とモデル・Tello の IP・画面のポート・使う GPU）と、`.env`（LLM の接続先と API キーだけ。呼び方が API の時）。どちらも、はじめての起動と `aidro --setup` の対話で決められる（手で書いてもよい）。ふだん使わない切り替え（環境変数での上書きなど）は作らない。ほかの値は、使う所のコードの定数にする。
- **ライブラリで済む所は、自前で作らない**。対話は dialoguer、`config.toml` をコメントごと書き換えるのは toml_edit、ほかのプログラムが出す CP932 などの文は encoding_rs・codepage、Windows の manifest（プロセスの文字コードを UTF-8 にする）は embed-manifest。
- **Python 版の作りをなぞらない**。設定・ログ・モジュールは Rust でふつうの作り（実績のあるクレート）にする。Python 版から持ってくるのは、実機で決めた値と安全の決まりだけ。
- **画面の見た目は、aidro-ui スキル（hairline-ui）に似せる程度でよい**。スキルの決まりを無理に全部なぞらなくてよい。
- **コード署名はしない**。Windows（SmartScreen・スマート アプリ コントロール）や Mac（Gatekeeper）の警告は、使う人が許可して動かす。
- **配り方**: GitHub Actions で作る。push では CI（試験と、zip を作って動かす確かめ）だけを動かす。GitHub の Release を公開した時に、Windows と Mac の zip を作って Release に添付する。
- **開発の時だけ、推論なしで起動してよい**（コンテナの Linux で画面・LLM・設定を試すため）。Windows と Mac の版は、必ず GPU を確かめて、使えなければ止まる。

## 起動の流れ

1. 実行ファイルを開く（ダブルクリック）。
2. ログを始める（`logs/` に 1 日 1 つのファイル。名前の日付は UTC。7 日分を残す）。
3. 設定（`config.toml` と `.env`）を読む。`config.toml` が無ければ、端末で開いた時は対話で決める（AI の呼び方・モデル（CLI は、CLI が言う一覧から選ぶ。codex は `codex debug models` の画像を読める物、agy は `agy models`、claude は一覧のコマンドが無いので `--help` にある別名 fable・opus・sonnet・haiku）・API の接続先とキー・GPU（2 つ以上ある時）・Tello の IP・画面のポート。`src/setup.rs`）。端末でない時（CI など）は、既定の内容（コメント付き）を書き出す。`aidro --setup` は、いつも対話で決め直してから起動する。誤りがあれば、直す所を全部並べて止まる。
4. この PC を確かめる（OS の版・PC のメモリ・GPU とそのメモリ）。GPU は `[gpu] name` の物（空なら、いちばん速い物）を使い、推論の部品にはその GPU の機器 1 つだけを渡す（AMD の部品は、内蔵と外付けの 2 つを渡すと載せられない）。足りなければ、理由を出して止まる。
5. 同じポートで、もう動いていないかを確かめる。
6. `models/` に推論のモデルが無ければ、ダウンロードして置く（SHA-256 を確かめてから置く）。
7. GPU にモデルを載せ、0 の入力で 2 回ずつ動かす（1 回目で GPU 向けの変換を済ませ、2 回目の時間をログに出す）。部品は上の「推論は GPU だけ」の順で選び、GPU の会社の部品で載らない・動かなければ DirectML に替え、それでも駄目なら止まる。
8. Web サーバー（Tokio + Axum）を起動する。

`config.toml`・`.env`・`models/`・`logs/` の場所は、実行ファイルの隣にする（作業フォルダではなく、実行ファイルの場所から求める。Mac でダブルクリックすると、作業フォルダはホームになるため）。debug ビルド（`cargo run`）では、リポジトリの `.aidro/`。
エラーで終わる時は、Windows でダブルクリックして開いた窓がすぐ閉じないよう、Enter を押すまで待つ。

`aidro --check` は、2〜4 と推論の実行環境の読み込み（Windows では目録の一覧も）だけをして終わる（ダウンロードもモデルの読み込みもしない）。

| 終わりの番号 | 意味 |
| --- | --- |
| 0 | ふつうに終わった |
| 1 | そのほかのエラー |
| 2 | 設定の誤り |
| 3 | もう動いている（ポートが使われている） |
| 4 | この PC では動かせない（OS・GPU・メモリ・推論の実行環境） |
| 5 | モデルをダウンロードできない |

## 推論のモデル

一覧（取得元の URL・SHA-256）は `crates/aidro/src/models.rs`、GPU への載せ方は `crates/aidro/src/inference.rs`。URL は取得元のコミットで固定する（`resolve/main` を使わない）。合わせて約 530 MB を、初めての起動で `models/` に取る。

| 役目 | モデル | 取得元（ONNX） | ライセンス | 入力（決めた形） |
| --- | --- | --- | --- | --- |
| 見つける | YOLO-World v2-L（`yolov8l-worldv2`） | Instemic/yolo-world-onnx | **AGPL-3.0**（重みは Ultralytics） | 画像 1×3×640×640（RGB・0〜1）と、言葉の特徴 1×1×512 |
| 言葉の特徴 | CLIP ViT-B/32 の文の側（fp16）と tokenizer.json | Xenova/clip-vit-base-patch32 | MIT（重みは OpenAI） | 番号の列 1×77（足りない所は終わりの印 49407 で埋める） |
| 追う | SAM 2.1 Hiera-Small の動画版（fp16。5 つのグラフと constants.json） | diffusionstudio/sam2.1-small-video-onnx-fp16 | Apache-2.0（重みは Meta） | 画像 1×3×1024×1024。覚えるのは 7 フレームと物の手がかり 16 個（形は固定） |
| 近さ | Depth Anything V2 Small | fabio-sim/Depth-Anything-ONNX v2.0.0 | Apache-2.0 | 画像 1×3×518×518 |

段 4 での使い方（`crates/aidro/src/vision/` の部品を、`src/pilot/approach.rs` が接近・追従の制御につなぐ）:

1. LLM が、近づく物を英語の短い名前（`query`。例: `"red backpack"`）と、画面に出す日本語の名前（`label`）にして返す。映像を見た時は、だいたいの箱（0〜1000）も返す（同じ物が 2 つの時に選ぶため）。読み方は `src/llm/plan.rs`。
2. CLIP の文の側で、名前を特徴にし、長さを 1 にそろえる（CLIP の出力はそろっていない）。名前ごとに 1 回でよい（`vision::text`。覚えておく）。
3. YOLO-World で、映像（長い辺を 640 に縮め、上下を灰色で埋める）から箱を見つける。出力の点数はシグモイドの後（0〜1）。箱は中心と幅・高さ（640 の画像の上の px）。点数 0.25 未満を捨て、重なり 0.7 を超える箱を NMS で外す（Ultralytics の既定）。LLM の箱があれば一番重なる物、無い・どれとも重ならなければ点数の一番高い物を選ぶ（`vision::detect`）。
4. 見つけた箱の 2 つの角（ラベル 2・3）を SAM 2.1 に渡し、マスクを出す。次のフレームからは、覚えた物（指したフレーム・直近のフレーム・物の手がかり）で追う。物が見えない（`object_score_logits` が負）フレームが 15 続いたら止まる（`approach/servo.rs` `LOST_FRAMES`。探し直しは、操作の後の確かめで LLM が決める。`vision::track`。覚え方は `vision/memory.rs`）。追従中は 6 秒ごとに 3 で見直す（[behavior.md](behavior.md) の「追従中の見直し」）。
5. マスクの所の深度と、マスクの大きさ（幅・高さ・面積）から、止まる条件と前後の速さを決める（制御則は [behavior.md](behavior.md) の「止まる条件と、接近・追従の制御則」。枠の代わりにマスクの外接の箱を使う。深度の読みと基準は `vision::depth`）。

SAM 2.1 の追い方は、ONNX の取得元の README と、その書き出し元の参照の実装（Diffusion Studio の `packages/sam2/src/tracker.ts`・`memory.ts`。github.com/diffusionstudio/editor のコミット `af570c1`）のとおり:

- 指す: 画像の特徴 → `feats2_no_mem` と箱の 2 つの角でマスク → 覚える（`binarize` 1）。指したフレームは、追う間ずっと覚えている。
- 追う: 画像の特徴 → 覚えた物を並べる → `pointer_tpos` → `memory_attention` → 埋めの点 1 つ（ラベル −1）でマスク → 確か（`object_score_logits` > 0 で IoU の見込み 0.25 以上）なら覚える（`binarize` 0）。IoU の見込みが 0.15 未満なら見えないとする。
- 並べ方: 枠 0 が指したフレーム（時の埋め込みは表の行 6）、枠 1〜6 が覚えた新しい順（k 個前は行 k − 1）。足りない枠は一番新しい覚えを繰り返す。物の手がかりは、指したフレームと覚えた新しい順の 15 個（足りなければ最後の物を繰り返す）。256 を 64 ずつ 4 行に割り、時の隔たり（フレームの差 ÷ 15）の埋め込みを 4 行に繰り返す。
- 公式の SAM 2 との違い（参照の実装と同じ）: 確かでないフレームは覚えない。「k 個前」は覚えた順で数える。

2026-12-05 に確かめた事（開発用コンテナの CPU）:

- 入出力と前処理（Python の onnxruntime）: 写真（バスと人）で、YOLO-World が person 0.93・bus 0.95 を見つけ、その箱の 2 つの角で SAM 2.1 が iou 0.97 のマスクを出した。CLIP の出力は長さが 1 でない（約 8〜11）。埋めた 77 の列と、埋めない列で、特徴は同じ。
- `inference.rs` の載せ方と試しの実行（同じコードを、ort の CPU 版で動かした）: 8 つのグラフが載り、決めた形（`with_dimension_override`）が効き、0 の入力で動く。2 回目の時間は YOLO-World 251 ms・CLIP 24 ms・SAM 2.1 の画像 1631 ms・思い出す 1677 ms・マスク 33 ms・覚える 65 ms・深度 261 ms（CPU では追う 1 フレームが約 3.4 秒。GPU での速さは、実機の起動のログで測る。下の「まだ確かめていない事」）。
- `vision/` を Linux の ort（CPU）で、本物のモデルと `docs/panel/panel-assets/concept.png`（右寄せで 4:3 に切って 960×720 にした物）で動かした（`vision/tests.rs`。`cargo nextest run --run-ignored all`）:
  - CLIP の番号の列（tokenizers の純 Rust の形）は Python と同じ（"person" → 49406・2533・49407）。特徴の長さは 1 にそろう。
  - YOLO-World は、右の段ボール箱の場所を一番に出すが、点数は約 0.006 と低い（線画は学習の写真と見た目が違う。Python の onnxruntime でも同じ値。写真では person・bus が 0.92）。そのため試験では点数の下限を下げて探す。
  - SAM 2.1: 箱で指すと iou 0.99。絵を右へ 6 px・下へ 3 px ずつずらすと、マスクの箱が同じだけついてくる（iou 0.98 前後）。箱を地の色で塗って隠すと「見えない」（`object_score_logits` −1.6）になって覚えず、戻すとまた見える。追ったフレームの `object_score_logits` は 7.7 → 4.4 → 2.2 と下がる。同じ手順を numpy で書いた物（参照の実装の写し）でも同じ値なので、Rust の並べ方は参照と合っている。
  - 深度: 目標（マスクの上の中央値）・画面中央・99 パーセンタイルが数で出る。
  - CPU の時間（release・前処理を含む）: CLIP 27 ms・YOLO-World 約 280 ms・SAM 2.1 で指す 1.7 秒（画像 1.6 秒・マスク 32 ms・覚える 70 ms）・追う 1 フレーム 約 3.5 秒（画像 1.6 秒・思い出す 1.7〜1.8 秒・マスク 30 ms・覚える 70 ms）・深度 約 260 ms。

## LLM の呼び方

`config.toml` の `[llm] backend` で選ぶ（既定は `"api"`）。どれでも、プロンプト・返事の確かめ・映像を見るか・記憶は同じ（`crates/aidro/src/llm/`。決まりは [behavior.md](behavior.md) の「LLM とのやり取り」）。`[llm] model` が空なら CLI の既定のモデル（API では誤り）。

| `backend` | 呼ぶ物 | 認証 | 1 回の上限 |
| --- | --- | --- | --- |
| `api` | OpenAI 互換の `chat.completions`（reqwest） | `.env` の `LLM_BASE_URL`・`LLM_API_KEY` | 45 秒・1 回やり直す |
| `claude` | Claude Code（`claude -p`） | 使う人の Claude のログイン（一度 `claude auth login`） | 60 秒・やり直さない |
| `codex` | OpenAI Codex CLI（`codex exec`） | 使う人の ChatGPT のログイン（一度 `codex login`） | 60 秒・やり直さない |
| `antigravity` | Google Antigravity CLI（`agy -p`） | 使う人の Google のログイン（一度 `agy` を引数なしで起動） | 90 秒・やり直さない |

CLI の共通の決まり（`src/llm/cli/`）:

- 1 回ごとに空の作業フォルダー（OS の一時フォルダーの `aidro-llm-…`）で 1 回動かし、終わったら消す。会話は持たせず、記憶（4 往復）は文に書いて渡す。
- 道具（シェル・ファイルの書き込み・ウェブ・MCP）は使わせない。確かめを飛ばす旗（`--yolo` など）は使わない。
- 返事の形は JSON スキーマ（`src/llm/schema.rs`。strict なので、キーは全部書かせ、使わない物は `null`）で頼み、コードで確かめる（API と同じ）。
- 子に渡さない環境変数: `LLM_BASE_URL`・`LLM_API_KEY`（どれにも）、`ANTHROPIC_API_KEY`（claude）、`OPENAI_API_KEY`・`CODEX_API_KEY`（codex）。あると、ログインではなく API キーの料金で動くため（あれば起動の時に注意を出す）。claude には `CLAUDECODE`（Claude Code の中から起こした印）も渡さない。
- 時間切れなら、子と、子が起こしたプロセスをまとめて止める（Unix はプロセスグループ、Windows はジョブ）。Windows では窓を出さない（`CREATE_NO_WINDOW`）。
- 実行ファイルは、まず PATH、次に入れ方ごとの決まった場所で探す（Mac で Finder から開くと、シェルの PATH が無い）。Windows は `.exe`（claude と codex は npm の `.cmd` も）、Mac は `~/.local/bin`・`/opt/homebrew/bin`・`/usr/local/bin` など（`cli/mod.rs` の `known_places()`）。呼ぶたびに探すので、起動の後に入れても使える。
- 起動の時に、見つかるか・ログインしているかを確かめてログに出す（モデルは呼ばない。claude は `auth status`、codex は `login status`、agy はログインを確かめるコマンドが無いので `usage --output-format json`）。使えなくても止まらない（`llm::check()` の `Status`）。画面の知らせ（`/api/status` の `agent.reason`）と記録に出し、`/api/instruct` は 503。CLI の時は、使えない間 15 秒ごとに確かめ直す（ログインし直せば、起動し直さずに使える。`src/pilot/instruct.rs` `LLM_RECHECK`）。使っている途中で「ログインしていない」が返ったら、使えない様子に戻す。

| CLI | 文と system の文 | 画像 | 返事 |
| --- | --- | --- | --- |
| claude | 文は stdin。system は `--system-prompt-file` | `--input-format stream-json`（stdin に 1 行の JSON で文と画像。出力も `--output-format stream-json --verbose` にする決まり） | `--json-schema` の `structured_output`（道具として作られ 2 ターンかかるので `--max-turns 3`）。`--tools ""`・`--safe-mode`・`--strict-mcp-config`・`--permission-mode dontAsk`・`--no-session-persistence` |
| codex | 文は stdin。system は `-c model_instructions_file=…`（Codex の決まりの長い指示と入れ替え、約 5 千トークン減る） | `-i frame.jpg`（後ろに必ず別の旗を置く。v0.174 の不具合） | `--output-schema` と `-o last.json`。`-s read-only`・`--ephemeral`・道具を切る `-c features.…=false`・推論の深さ `low` |
| agy | system を文の頭に付け、`-p` の引数で渡す（Windows のコマンドラインの上限に収まるよう、長ければ古い記憶から外す）。stdin は空 | 旗が無い。作業フォルダーに `frame.jpg` を置き、開いて見るよう文で頼む | `--json-schema` の `structured_output`。`--sandbox`・`--disable-slash-commands`・`--effort low`・`--print-timeout`（こちらの時間切れより 10 秒短く） |

引数の全部は、各ファイル（`cli/claude.rs`・`cli/codex.rs`・`cli/agy.rs`）の頭のコメントにある。

### 確かめた事（2026-12-05・開発用コンテナの Linux）

- 版: Claude Code 2.1.336・Codex CLI 0.174.0・Antigravity CLI 1.5.24。
- 実の CLI での試験（`AIDRO_TEST_CLI=claude,codex,agy cargo nextest run --run-ignored only real_`。ログインした CLI が要り、少し枠を使う）: ログインの確かめ → 「離陸して」（文だけ）が `takeoff` → 合成した 480×320 の絵の段ボール箱（右下。0〜1000 で x 800〜950・y 500〜700）を `locate` で探す。どれも通った。

| CLI（モデル） | ログインの確かめ | 文だけ | 画像 1 枚 | 返った枠（ymin, xmin, ymax, xmax） |
| --- | --- | --- | --- | --- |
| claude（`haiku`） | 0.2 秒 | 3.9 秒 | 2.8 秒 | 500, 800, 700, 950 |
| codex（`gpt-6-luna`） | 0.0 秒 | 5.9 秒 | 3.6 秒 | 533, 800, 700, 950 |
| agy（`gemini-4-hydrogen-low`） | 4.2 秒 | 19.1 秒 | 16.3 秒 | 500, 800, 700, 950 |

- ログインしていない時（空の HOME で）: `claude auth status` は `"loggedIn": false` で 1。`codex login status` は stderr に「Not logged in」で 1。`agy usage` は「Please sign in to view account usage.」で 1。`agy -p` はターミナルに OAuth の URL を出して待ち、`"status": "ERROR"`・`"authentication failed or timed out"` を返した。
- codex の `model_instructions_file` は ChatGPT のログインでも効く。agy は置いた `frame.jpg` を開いて見る（上の表の枠）。claude の `--input-format stream-json` は、出力も `stream-json` でないと断られる。
- 偽の CLI（シェルのスクリプト）で、引数・stdin・消す環境変数・作業フォルダーのファイル・返事と終わりの番号の読み方・時間切れで孫まで止まる事を試験にした（`src/llm/cli/tests.rs`・`cli/process.rs`）。API は手元の偽のサーバー（axum）で、送る形・画像・JSON モードを断られた時・やり直し・時間切れ・失敗の文を試験にした（`src/llm/tests.rs`）。

### まだ確かめていない事

- Windows と Mac の実機で CLI を呼ぶ事: 決まった場所での見つけ方・窓を出さない・ジョブで止める・npm の `.cmd` を Rust の `Command` で呼ぶ時の引数（claude は `--json-schema` に JSON を、codex は `-c` に Windows のパスを渡す）。Mac で Finder から開いた時に見つかるか。
- API（`backend = "api"`）の実の呼び出し（偽のサーバーでだけ試した。送る形は Python 版と同じ）。
- 実機の Tello の映像（幅 640・品質 75）での、各 CLI の枠の正しさと時間。agy は 1 回に 15〜20 秒かかり、返事が遅い。

## リポジトリの並び

フォルダー・ファイルごとの役目は [structure.md](structure.md)。

## 開発の環境

`.devcontainer/` の開発用コンテナで書く（中身は [.devcontainer/README.md](../.devcontainer/README.md)）。

| 作る物 | どこで | コマンド |
| --- | --- | --- |
| 開発の起動（推論なし） | コンテナ | `cargo run`（`.aidro/` に設定・モデル・ログを置く） |
| Windows の zip | コンテナ（cargo-xwin でクロスビルド）・CI | `cargo xtask dist --target x86_64-pc-windows-msvc` |
| Mac の zip | Mac・CI（GitHub Actions の macOS）。コンテナではリンクできない | `cargo xtask dist --target aarch64-apple-darwin` |
| zip を動かす確かめ | Windows・Mac・CI | `cargo xtask check-dist` |
| Windows で `cargo run` する時の DLL | Windows | `cargo xtask winml`（`target/debug/` に置く） |
| 型の確かめ | コンテナ | `cargo clippy --workspace --all-targets`（`cargo xwin clippy --target x86_64-pc-windows-msvc`・`--target aarch64-apple-darwin` も。Mac 向けは `CC_aarch64_apple_darwin`・`CXX_aarch64_apple_darwin` に `.devcontainer/mac-check-cc.sh` が要る。コンテナの環境変数で渡してある） |
| 試験 | コンテナ・CI | `cargo nextest run`（CI も。試験ごとに別のプロセス） |
| 本物のモデルの試験（遅い。`#[ignore]`） | コンテナ | `cargo nextest run --run-ignored all`（モデルは `$AIDRO_TEST_MODELS`。無ければ `/tello-ai-drone/.aidro/models`。無ければ何もしない） |
| 依存のライセンス・脆弱性 | コンテナ・CI | `cargo deny check`（決まりは `deny.toml`） |

`cargo xtask` が外から取る物（Windows ML の NuGet パッケージ 2.6.93、Mac の ONNX Runtime のライセンスの文書）は、版と SHA-256 を `xtask/src/main.rs` に固定している。版を上げる時は、そこを直す。

### 確かめた事

- Windows の `.exe` は CRT を静的リンクする（`.cargo/config.toml` の `+crt-static`）。頼る DLL は OS の物（KERNEL32・d3d12・dxgi・crypt32 など）だけ。Windows ML の DLL 3 つも Visual C++ の再頒布パッケージに頼らない。
- 静的リンクの時に lld-link が出す LNK4099（libcmt.lib のデバッグ情報が無い）の警告は、害が無い。
- `ort` 2.0.0-rc.15 は、Windows では `load-dynamic`（実行の時に、隣の `onnxruntime.dll` を読み込む）。`api-24` にしているので、ONNX Runtime 1.24 以降なら動く（Windows ML 2.6.93 は 1.30.1）。Mac では pyke が配るビルド済みの ONNX Runtime 1.31（CoreML 入り・静的ライブラリ）をリンクする。
- Windows ML の目録の C の API（`WinMLEpCatalog.h`）は、`Microsoft.Windows.AI.MachineLearning.dll` を実行の時に読み込んで呼ぶ（`crates/aidro/src/winml.rs`）。
- Mac 向けの `cargo clippy` はコンテナで通る。リンクと実行は Mac でだけできる。openh264 の C++ は Mac 向けにコンパイルできないので、clippy の時だけ空の `.o` を作る代わりのコンパイラ（`.devcontainer/mac-check-cc.sh`）を使う。
- Linux では、pyke のビルド済みの ONNX Runtime（CPU だけ）を、試験の実行ファイルにだけ静的リンクする（ビルドの時に取る。コンテナでは `ORT_CACHE_DIR` の `.devcontainer/data/ort/` に残る）。アプリの実行ファイルは使わないのでリンクされない（推論なしで起動する）。
- 映像（段 2）: openh264 は Linux（コンテナ）と Windows（cargo-xwin の clang-cl）でソースからビルドでき、Windows の release の `.exe` もリンクできる。コンテナの試験で、openh264 のエンコーダーで作った 960×720 の映像を 1460 バイトずつの UDP に分けて送り、組み立て・デコード・色まで確かめた。今のコンテナには nasm が無いので、x86 のアセンブリ無しで作られている（`devcontainer.json` に足した。作り直すと入る）。
- 機体（段 2）: 偽の Tello（ループバックの UDP。時間は 1/10）を相手に、接続（送り直し・失敗）・Keep-Alive・状態パケット・途絶と回復・離陸の高さでの確かめと送り直し・遅れた応答の取り違え・停止とモーター停止が実行中のコマンドを待たない事・緊急着陸（stop → land → 着地の確かめ）・rc の持ち主・終わる時の着陸を試験した。
- Windows ML のライセンスは、パッケージの `license.txt`（再頒布してよい。使う人は Microsoft を守る条件に同意する）。zip の `licenses/` に入れ、`README.txt` に書いた。

### まだ確かめていない事（実機で）

- Windows ML の目録が、パッケージに入っていない（MSIX でない）exe から使えるか。Microsoft の説明は、パッケージの ID の要らない使い方を明記していない。使えない時は DirectML に落ちる。Windows 11 24H2 以降の実機で `aidro --check`（目録の一覧が出る）と、ふつうの起動（部品を用意して載せる）を試す。
- GPU の会社ごとの部品・DirectML・CoreML で、9 つのセッション（YOLO-World・CLIP・SAM 2.1 の 5 つのグラフ（マスクのグラフは、箱で指す点 2 つと、追う点 1 つの 2 つ）・深度）が載って動くか。fp16 の計算（SAM 2.1・CLIP）と、形を決めた次元（`with_dimension_override`）が効くか。
- 2026-12-05、AMD の GPU（内蔵と外付け）の Windows で、DirectML が YOLO-World を載せられなかった（`MLOperatorAuthorImpl.cpp(2936)` の 80070057。ONNX Runtime 1.30 以降のこの行は、DirectML が求めた出力の大きさと、グラフの大きさが合わない時の確かめ。DirectML は Einsum の 2 つの式（`bmchw,bnmc->bmhwn`・`bchw,bkc->bkhw`）には対応している）。止まるノードは、載らない時に aidro が自分で探してログに出す（「…: 載らない・動かない最初のノード: N 番目 …」。載っても 1 回目に動かない時も探す。`gpu::load_explained()`）。分かったら、そのノードだけを、DirectML が載せられる同じ計算に書き換える（onnx.rs で、モデルを取った後に 1 回）か、AMD の部品で載るかを見て決める。
- 同じ日、AMD の部品（`AMDGPUExecutionProvider`。中は MIGraphX）では、YOLO-World・CLIP・SAM 2.1 の画像のグラフが載って動いた（2 回目は 27 ms・1 ms・18 ms）。初回の変換が長く、YOLO-World だけで約 5 分（載せるのに約 4 分・1 回目 61 秒）、CLIP 28 秒、SAM 2.1 の画像約 2 分。その間、MIGraphX の警告「output buffer doesn't match output for gpu::precompile_op[…]」と、ONNX Runtime の「Could not find a CPU kernel and hence can't constant fold …」（fp16 のノードを CPU で前もって計算できないだけ）が出る。MIGraphX の警告が害になるかは、MIGraphX の説明に書かれていないので、実機の映像で、見つける・追う結果が正しいかを見る。変換した物は `models/amdgpu-cache/` に残す（部品の設定 `cache_dir`。[onnxruntime-ep-amdgpu の mxr_cache](https://github.com/onnxruntime/onnxruntime-ep-amdgpu/tree/main/examples/mxr_cache)）。2 回目の起動が速くなるか、落ちないか（Linux の夜間版で、`cache_dir` を渡すと最初の `run()` で落ちる、という未解決の issue #117 がある）を実機で見る。残りのグラフ（SAM 2.1 のマスク・覚える・思い出す・時の埋め込み、深度）が載るかも。載せる間は、何番目のどのモデルを何のために載せているかと、30 秒ごとの「GPU 向けに変換しています（N 秒）」をログに出す（`gpu::load`）。
- 実機の映像での点数。YOLO-World の点数の下限 0.25（`vision/detect.rs` の `SCORE_MIN`）と、SAM 2.1 の「見えない」の境目（`object_score_logits` ≦ 0・IoU の見込み 0.15 未満）・覚える境目（0.25）。追ったフレームの `object_score_logits` が下がっていく（上の concept.png で 7.7 → 2.2）のが、実機の映像でも起きるか。
- Tello の実機と（段 2）: 映像（Tello の H.264 を openh264 でデコードできるか・1 枚の終わりを 1460 バイトより短いパケットで決める見方が合うか・遅れ）、手元の IP の自動の選び方（Windows・Mac。Wi-Fi と有線の両方がある PC）、Windows のファイアウォールの許可の窓（UDP 8889・8890・11111 を受ける）、Ctrl+C で着陸してから終わるか、Keep-Alive で自動着陸しないか、緊急着陸・モーター停止が飛行中にすぐ効くか。
- 映像のデコードが 30 fps に追いつくか（実機の PC で）。CI と Release の Windows の機械には nasm を入れて（`ilammy/setup-nasm`）、配る `.exe` はアセンブリ入りで作る。
- GPU での速さ。起動のログの「[n/9] …: 載った（載せる … 秒・試し 1 回目 … ms・2 回目 … ms）」の 2 回目を見る。追う 1 フレームは「追う・画像」「追う・思い出す」「追う・マスク」「追う・覚える」の 2 回目の和。Tello の映像（30 fps）に追いつかなければ、SAM 2.1 を Tiny（512。`diffusionstudio/sam2.1-tiny-video-onnx-fp16`）にする・数フレームおきに追う、のどちらかを決める。

## 決めた事（2026-12-05）

| 事柄 | 決めた事 | 訳 |
| --- | --- | --- |
| この作品のライセンス | MIT か Apache-2.0 の、好きな方（根の `LICENSE-MIT`・`LICENSE-APACHE`。zip の `licenses/` にも入れる） | Rust のふつうの形。モデルは zip に入れず、取得元のライセンスのまま使う人の PC に取る |
| 見つけるモデル | YOLO-World v2-L（AGPL-3.0 の重み）を使う | 言葉で何でも指せる。重みは zip に入れず、初めての起動で取得元から取る（`dist/README.txt` にライセンスを書く） |
| LLM が目標を渡す形 | `approach_target`・`follow_target` に、日本語の名前（`label`。画面に出す）・英語の名前（`query`。要る。ASCII で 60 字まで）・映像を見た時はだいたいの箱（`ymin`〜`xmax`。0〜1000。無くてよい） | 名前で YOLO-World が見つける。同じ物がいくつも見つかった時は、LLM の箱と一番重なる物を選ぶ |
| LLM の呼び方 | `[llm] backend` で `api`（既定）・`claude`・`codex`・`antigravity` を選ぶ。`model` が空なら CLI の既定のモデル（上の「[LLM の呼び方](#llm-の呼び方)」） | 使う人が持っているサブスクリプションのログインで、API キー無しでも動かせる。API キーで使う人は今のまま |
| CLI に渡す物 | 1 回ごとの空の作業フォルダー・文・画像だけ。API キーの環境変数・会話の続き・道具は渡さない。やり直さない | ログインの料金で動かす。機体を動かすのはコードだけで、LLM の CLI には何もさせない。CLI は起動が遅く（数秒〜20 秒）、やり直すと機体を長く待たせる |
| CLI の使い方の約束 | CLI の 3 つは、使う人自身のアカウントで動く個人で使うための呼び方。ほかの人にも使わせる（展示で来た人が話しかける・共有の PC に置く）時は `api`（API キーの契約）にする。`dist/README.txt` にも書いた | サブスクリプションのログインは、その人が使うための物 |
| Antigravity の規約 | Google Antigravity の追加の規約 §6(b) は、Antigravity のハーネスを、外のエージェントのループや推論の裏方のための「生のモデルの代理」に作り替える事を禁じている。一方で、CLI をヘッドレスで使う事と、別のハーネスから道具・サブエージェントとして呼ぶ事は、はっきり許している。AI.dro の使い方がどちらに当たるかは、使う人のアカウントの事なので、使う人が決める（`dist/README.txt` にも書いた） | 使う人が頼んだ呼び方なので作った。判断の材料を、使う人が読む所に置く |
| CLI は同梱しない | Claude Code・Codex CLI・Antigravity CLI は、使う人が自分で入れてログインする。見つからない時は、起動の時と設定の対話で公式の入れ方を出す | Claude Code と Antigravity CLI は配り直してよいと書かれていない（Codex CLI だけ Apache-2.0）。同梱してもログインは各自で要り、CLI は自分で更新されるので、zip に入れた版はすぐ古くなる |
| 映像（H.264）のデコード | openh264（Cisco の OpenH264 をソースからビルドして静的リンク。BSD-2-Clause） | 両 OS で 1 つの書き方で済み、コンテナでも試験できる（試験では openh264 のエンコーダーで作った映像を流す）。nasm があれば速い形で作る（無くても作れる）。H.264 の特許の扱いは、Cisco が配るビルド済みの物だけに Cisco のライセンスが付く点に注意（研究の展示での使い方を前提にする） |
| 画像の前処理 | 自前（純 Rust）。縮めるのは fast_image_resize、JPEG は jpeg-encoder | GPU の部品ごとの違いを持ち込まない。前処理は試験で確かめられる |
| 秘密の値の置き場 | `.env`（今のまま） | 使う人が 1 つのファイルで済む。OS の資格情報は、作る手間に比べて得が小さい |
| Tello につながる口 | 設定にしない。Tello の IP に向けた UDP のソケットの、OS が選んだ手元の IP を使う（自動） | Python 版は `local_ip` を設定で決めていた（2 つのネットワークで、違う口から送受信しないため）。OS の経路表で Tello 側の口が選ばれるので、人が決めなくてよい |
| SAM 2.1 のマスクのグラフ | 点の数を決めて 2 つ載せる（箱で指す点 2 つ・追う点 1 つ） | GPU の部品の変換を 1 回で済ませるため形を決める。追うフレームは、SAM 2 と同じ埋めの点 1 つにする（埋めの点を 2 つにすると、注意の重みが変わる） |
| Linux の推論 | ort（pyke のビルド済み・CPU だけ）を入れるが、起動では使わない（推論なしのまま。`Inference` にモデルを持たないので、ONNX Runtime は実行ファイルにリンクされない） | 推論のコード（`inference::gpu`・`vision`）を Linux でも型の確かめにかけ、試験で本物のモデルを CPU で動かすため |
| 同時に 2 つ起動 | 置き場の `aidro.lock` を OS のロックで持つ。持てなければ「もう動いている」（3）で終わる | 同時に起動すると、両方がポートの確かめを通り、同じモデルを取り合っていた |
| ほかの PC から使う | `[web] lan = true` の時だけ、HTTPS（ポート + 1・自己署名の証明書を置き場の `tls/` に残す）と起動ごとのパスワード（ターミナルにだけ出す）。この PC の画面は今のまま http://localhost | 声の入力（Web Speech API）は localhost か HTTPS でだけ使える。ドローンを操作できる画面なので、LAN に出す時はパスワードを要る物にする。証明書を残すので、起動のたびに別の証明書の警告が出る事は無い。暗号は ring（aws-lc-rs は C の組み立てが重い） |

## まだ決めていない事（相談して決める）

| 事柄 | 選べる物 | 考え・注意 |
| --- | --- | --- |
| スペックの条件 | 何を測り、いくつ以上とするか | 今は Windows が「Windows 11・DirectX 12（機能レベル 11_0 以上）の GPU」、Mac が「macOS 13.4 以降・Metal の GPU」を必ず確かめる。数の条件は `crates/aidro/src/system/mod.rs` の定数（GPU のメモリ 2048 MB・PC のメモリ 4096 MB。仮の値） |
| SAM 2.1 の大きさ | Small（1024）/ Tiny（512） | GPU での速さを測ってから（上の「まだ確かめていない事」）。Tiny にすると、入力が 512 になり速いが、細い物・遠い物で形が粗くなる |

## 進め方

| 段 | 中身 | 様子 |
| --- | --- | --- |
| 1 | 起動の流れ（実行ファイルの隣の置き場・設定の書き出しと検査・PC と GPU の確かめ・モデルの取得・推論の用意）、Web の土台（画面の配信・API の形だけ）、zip・CI・Release | ほぼ済み（Windows ML の実機の確かめが残る） |
| 2 | Tello との通信（UDP のコマンド・状態・Keep-Alive・緊急操作）と映像（デコード・MJPEG） | コードと試験（偽の Tello・作った映像）は済み。画面の接続・停止・緊急着陸・モーター停止・様子・映像をつないだ。Tello の実機での確かめが残る（上の「まだ確かめていない事」） |
| 3 | LLM（プロンプト・JSON の検証・映像を見るか・止めてほしい発話・操作後の確かめ） | 済み（`src/llm/`。API と 3 つの CLI）。`/api/instruct` の流れ（指示は 1 件ずつ・処理中の発話・実行・操作の後の確かめ・探し直し）は `src/pilot/instruct.rs`。偽の Tello と偽の LLM で試験した。実の LLM と実機での確かめが残る |
| 4 | 見つける・追う・近さ（CLIP の番号の列・YOLO-World の前処理と NMS・SAM 2.1 の覚え方・深度・制御則・止まる条件・テレメトリー） | 済み: `vision/`（部品と CPU での試験）・`approach/`（制御則・止まる条件。作った機体で試験）・`pilot/`（見つけて指す・追うループ・深度・rc・画面の様子と最後の結果）。GPU での速さ・YOLO-World の点数の境目・実機での止まる距離の確かめが残る |
| 5 | 仕上げ（README・docs・実機での値の測り直し） | Python 版は外した |

Python 版はリポジトリから外した（コードはコミット `c9191e6` に残る。`git show c9191e6:src/tello_llm/drone.py` のように読む）。引き継ぐ動きの決まりは [behavior.md](behavior.md)。画面は `crates/aidro/ui/`（Python 版から写した物を直していく）。API の形は Python 版と同じにする（behavior.md の「Web API の形」）。

## Python 版から移す物

| Python 版 | 役目 | Rust |
| --- | --- | --- |
| Flask・flask-sock | 画面・API・MJPEG・WebSocket | Axum（WebSocket も）・Tokio |
| Jinja のテンプレート（`templates/index.html`） | 画面の HTML に値を入れる | minijinja（`url_for` も用意して、同じテンプレートを使う） |
| `static/` | CSS・JS・フォント・ロゴ | rust-embed で実行ファイルに埋め込む |
| djitellopy | Tello との UDP（コマンド・状態・映像） | Tokio の UDP で自前に書く（SDK の文字列のやり取りだけ） |
| PyAV | H.264 のデコード | openh264（上の「決めた事」） |
| OpenCV・numpy | 前処理・JPEG | 自前（純 Rust）。縮めるのは fast_image_resize、JPEG は jpeg-encoder |
| onnxruntime（CPU）・MixFormerV2-S | 追尾・深度の推論 | ort（Windows ML・CoreML）。モデルは YOLO-World・CLIP・SAM 2.1・Depth Anything V2（上の「推論のモデル」） |
| openai | OpenAI 互換 API | reqwest・serde（`src/llm/api.rs`） |
| （無し） | 使う人がログインした CLI で LLM を呼ぶ | tokio::process（`src/llm/cli/`。上の「LLM の呼び方」） |
| Pydantic | LLM の返事の JSON の検証 | serde_json（ゆるく読み、コードで確かめて範囲に収める。`src/llm/plan.rs`） |
| `config_schema.py`・`config/`（約 150 項目） | 設定 | 人が変える値だけを `config.toml`（serde の型）に置く。ほかは使う所のコードの定数（値は Python 版で実機に合わせて決めた物を使う） |
| python-dotenv | `.env` | dotenvy |
| Loguru | ログ | tracing・tracing-subscriber・tracing-appender（形は Rust の標準のまま） |

安全の機構・止まる条件・制御則は [behavior.md](behavior.md) に引き継いだ。書き直しても同じにする。仕組みの詳しい説明（スレッド・ロック）は Python 版の docs（`git show c9191e6:docs/architecture.md`・`docs/safety.md`・`docs/tracking.md`）。

## 調べた所

- Windows ML: [概要](https://learn.microsoft.com/windows/ai/new-windows-ml/overview)・[実行の部品の用意](https://learn.microsoft.com/windows/ai/new-windows-ml/initialize-execution-providers)・[使える部品](https://learn.microsoft.com/windows/ai/new-windows-ml/supported-execution-providers)・[アプリの配り方](https://learn.microsoft.com/windows/ai/new-windows-ml/distributing-your-app)・[部品の登録](https://learn.microsoft.com/windows/ai/new-windows-ml/register-execution-providers)
- NuGet: [Microsoft.Windows.AI.MachineLearning](https://www.nuget.org/packages/Microsoft.Windows.AI.MachineLearning)
- モデル: [Instemic/yolo-world-onnx](https://huggingface.co/Instemic/yolo-world-onnx)・[Xenova/clip-vit-base-patch32](https://huggingface.co/Xenova/clip-vit-base-patch32)・[diffusionstudio/sam2.1-small-video-onnx-fp16](https://huggingface.co/diffusionstudio/sam2.1-small-video-onnx-fp16)（グラフの入出力と、覚え方の手順は README）・[fabio-sim/Depth-Anything-ONNX](https://github.com/fabio-sim/Depth-Anything-ONNX)
