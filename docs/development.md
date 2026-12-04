# 開発

AI.dro のセットアップ・起動・モデルの取得・ログ、機体なしでの確かめ方、トラブルシューティング、LLM のツールや止まる条件の足し方を書く。

## 決まり

- Python は必ず同梱の `.\uv.exe` 経由で使う（`.\uv.exe sync`・`.\uv.exe run …`）。PC に入っている python や pip は使わない。
- 設定は、秘密の値（`LLM_API_KEY`・`LLM_BASE_URL`）を `.env` に、ほかのすべてを `config/` に書く（[config.md](config.md)）。`.env` は Git に入れない（`.gitignore` で外してある）。
- 画面を直す時は [CLAUDE.md](../CLAUDE.md) と [ui.md](ui.md) の決まりに従う。

## セットアップ

```powershell
.\setup-win.bat          # uv.exe と .python\ が無ければ取得し、.\uv.exe sync する
# または
.\uv.exe sync
```

- `setup-win.bat` は、`uv.exe` が無ければ GitHub の uv のリリースから取得して展開する。`.python\` が無ければ、python.org が NuGet で配る署名付きの Python（`.python-version` の版の最新）を取得して置く。そのうえで `.\uv.exe sync --python .python\python.exe` を実行する。uv に Python を取らせないのは、スマート アプリ コントロールが uv の取る署名の無い `python.exe` を止めるため。同じ理由で `tello-llm.exe` も止められる PC では、`.\uv.exe run python -m tello_llm.main` で起動する。
- Python は `pyproject.toml` の `requires-python`（3.14 以上）に合わせる（`setup-win.bat` が `.python\` に置く）。依存は `pyproject.toml` の `dependencies` にある（PyAV・djitellopy・Flask・flask-sock・ONNX Runtime・openai・OpenCV・Pydantic・python-dotenv・Loguru など）。
- `.env.example` を写して `.env` を作り、`LLM_BASE_URL` と `LLM_API_KEY` を書く。`.env` に書くのはこの 2 つだけ。
- ほかの設定は、プロジェクトルートの `config/` に書く。接続先・ポート・モデルなど 11 項目は環境変数でも一時的に上書きできる（環境変数 > `.env` > `config/`。[config.md](config.md#優先順位)）。別の設定ファイルを使う時は、環境変数 `TELLO_LLM_CONFIG` に場所を入れる（[config.md](config.md#別の設定ファイルを使う)）。
- Windows ファイアウォールで UDP 8889・8890・11111 の受信を許す（コマンドはルートの [README.md](../README.md)）。

## 起動

```powershell
.\uv.exe run tello-llm
```

起動すると、最初に `.env` と `config/` を読んで検査する。

- 誤りがあれば、項目が無い・型が違う・範囲の外・知らない項目・項目どうしの決まりに反する、をすべて日本語で並べて標準エラーに出し、終了コード 2 で止まる（トレースバックは出さない。例は [config.md](config.md#誤りがあった時)）。直してから起動し直す。
- 誤りが無ければ、コンソールに次の中身の行が出る（行の頭の時刻・水準などは省いた）。

```text
ログファイル: …\logs\…
設定: …\config（app.toml・approach.toml・drone.toml・llm.toml・models.toml）
（環境変数で上書きしている項目があれば 1 項目 1 行。値は出さない）
Web UI: http://localhost:5000  (Ctrl+C で終了。飛行中なら着陸してから終了します)
Tello: 192.168.10.1  local bind: (全インターフェース)  LLM model: …
```

- 「設定: …」で、どのファイルを読んだかを確かめる。`config/` を変えても効かない時は、上書きの行が出ていないか見る（`.env` に `LLM_MODEL` などが残っていると、そちらが勝つ）。
- ブラウザで表示された URL を開く（音声入力は `http://localhost` か HTTPS の時だけ使える）。`[web] host` が `127.0.0.1`・`0.0.0.0`・空の時は `localhost` と表示する。
- 設定は起動時に 1 回だけ読む。値を変えたら起動し直す。
- 機体にはまだつながない。画面の「接続する」で接続を始める。
- Ctrl+C で終わる。飛行中なら緊急着陸を送り、着地を確かめてから終わる（[drone.md](drone.md#終了時shutdown)）。
- リローダーは使わない（2 重に起動すると UDP のポートがぶつかる）。同じ PC で 2 つ起動しない。

## モデルの取得

```powershell
.\uv.exe run tello-llm-models
```

[model_fetch.py](../src/tello_llm/model_fetch.py) が 2 つのモデルを取得する（モデルの中身は [tracking.md](tracking.md#モデル)）。置き場・取得元・SHA-256 は `config/models.toml` の `[models]` から読む（[config.md](config.md#models)）。

| モデル | 置き場（既定） | 取得元 | SHA-256 |
| --- | --- | --- | --- |
| 追尾 | `[models] tracker_path` = `models/mixformerv2_small.onnx` | `[models] tracker_url` | `[models] tracker_sha256` |
| 深度 | `[models] depth_path` = `models/depth_anything_v2_vits.onnx` | `[models] depth_url` | `[models] depth_sha256` |

置き場は、アプリと同じく環境変数 `TRACKER_MODEL_PATH`・`DEPTH_MODEL_PATH` でも上書きできる。アプリが読む場所と同じ所に置くため。

1. 設定を読む。誤りがあればアプリと同じく一覧を出し、終了コード 2 で止まる。
2. 置き場のフォルダが無ければ作る。
3. ファイルがあり、SHA-256 が合っていれば「取得済み（SHA-256 一致）」で飛ばす。
4. `<名前>.part` にダウンロードする（通信のタイムアウト `MODEL_DOWNLOAD_TIMEOUT_S` = 60.0 秒、`[models] download_timeout_s`。10% ごとに進み具合を出す）。
5. SHA-256 が合えば正しい名前に置き換え、合わなければ `.part` を消して失敗にする（途中で切れたファイルを使わない）。
6. 1 つ失敗しても残りは試す。最後に「モデルの置き場: …」を出す。1 つでも失敗すれば終了コード 1。

取得した後は、アプリを起動し直す（読み込みに失敗した状態は、起動し直すまで残る）。

## ログ

ログは Loguru で出す（[architecture.md](architecture.md#ログloguru)）。

| 出し先 | 中身 |
| --- | --- |
| 標準エラー（コンソール） | `[logging]` で決めた水準以上 |
| `logs/` の下のファイル | `[logging]` で決めた水準以上。`[logging]` の rotation で新しいファイルに移り、retention で古い物を消す |

水準・ファイルの場所・rotation・retention のキーと値は [config.md](config.md#logging) を見る。ほかのライブラリ（`werkzeug`・`httpx` など）の記録も、Loguru に流れて同じ出し先に出る。下の表の DEBUG の行は、水準を DEBUG にした出し先にだけ残る。行の頭（時刻・水準など）の形は `main._setup_logging()` が決める。

| 行の例（文の部分） | 水準 | 意味 |
| --- | --- | --- |
| `指示 (voice): 赤い箱に近づいて  [接続 connected, 飛行 True, link ok, 制御 idle]` | INFO | 指示を受けた時の様子 |
| `AI が映像を見ると決めました (1.4s): 赤い箱の位置を映像で確かめたい` | INFO | LLM が映像を見たいと答え、画像を付けて聞き直す |
| `LLM 計画 (4.6s, 映像 見た): [{"action": "approach_target", …}]` | INFO | LLM の所要時間（見た時は 2 回分）と、映像を見たかと、検証した後のコマンド |
| `実行結果: 離陸=成功、目標へ接近（赤い箱）=成功` | INFO | 次のプロンプトに入る 1 行 |
| `処理中の発話 (voice, 1.2s): ちょっと待って -> 止める` | INFO | 前の指示の処理中に届いた発話を、LLM が止めてほしい発話だと判断した |
| `目標の探し直し (2.1s): 赤い箱 -> (400, 380, 690, 560)` | INFO | 探し直しの結果 |
| `tx 'forward 50'` | DEBUG | 機体へ送った |
| `rx b'ok'` | DEBUG | 機体から受けた |
| `   'forward 50' -> 'ok'` | DEBUG | 応答として受け取った |
| `   'takeoff': 別コマンドへの遅れた応答 '87' を無視` | DEBUG | 前の問い合わせへの遅れた応答を捨てた |
| `'battery?' に応答がありません（連続 2 回）` | WARNING | 応答が欠けた |
| `tx 'rc 0 33 0 4'` | DEBUG | rc の値が変わった（同じ値の繰り返しは出さない） |
| `接近を開始: 赤い箱 box=(…) frame=960x720` | INFO | 接近を始めた |
| `開始時の枠の大きさ: 120x160（追尾 …/ LLM …）` | DEBUG | 拡大率の基準 |
| `depth #10: target=0.512 (x1.55) center=0.430 (x1.20) 160ms` | DEBUG | 深度の読みと倍率（1 回目と 10 回ごと） |
| `接近を終了 (arrived): 「赤い箱」の手前に着きました  到達率 100%` | INFO | 止まった理由 |
| `[warn] …`・`[system] …` | WARNING / INFO | 画面の記録に出した文 |
| `ONNX モデルを読み込みました（0.7s）: 追尾 … (6 threads)・深度 … (518, 518) (8 threads)` | INFO | モデルとスレッド数 |
| `JSON mode unsupported by …; falling back to prompt-only JSON` | WARNING | モデルが JSON モードを受け付けなかった |

## 機体なしで確かめる

機体が無くても、サーバー・LLM・クランプ・制御則・追尾のループを確かめられる。リポジトリにテストの一式は無いので、次の観点で確かめる。

### 1. 起動と画面

- `.\uv.exe run tello-llm` で起動し、画面を開く。
- `GET /api/status` の `drone` が `connection` = `disconnected`、`link` = `offline`、`responding` = `null`、`video` = `off`。
- 映像の欄は待機画面（NO SIGNAL）。
- 記録の最初が「サーバーを起動しました」。LLM が未設定なら失敗の記録と知らせが出て、「送る」が押せない。
- モデルがあれば、ログに「ONNX モデルを読み込みました」が出て、`tracking_available` が `true`。モデルを外して起動すると、知らせに「目標への接近は使えません: モデルファイルがありません…」。

### 2. LLM だけ（未接続）

未接続のまま指示を送ると、LLM の判断までが動き、機体を動かすステップは `skipped`「未接続のため実行しません（シミュレーション）」になる。

| 確かめる事 | 例 |
| --- | --- |
| 返事の形 | `thought`・`reply` が日本語。`used_image` は `false`（映像が無いので、LLM は見られない） |
| クランプ | 「右に 500 度回って」→ 注記に「安全制限: 500° → 180°（`ROTATE_MAX_DEG` = 180）／未接続のため実行しません（シミュレーション）」 |
| 既定の量 | 「少し右に回って」→ `cw 20`（`MANUAL_DEFAULT_DEG` = 20。「量の指定が無いため既定値」） |
| ステップ数 | `MAX_STEPS_PER_INSTRUCTION` = 3 を超えて頼むと、4 つ目から「1 回の指示で実行できるのは 3 ステップまでです」 |
| 映像を見ない判断 | 記録の AI の考えに「映像を見ずに判断」。未接続では映像が無いので、「何が見える？」でも聞き直さない（ログに「AI が映像を見ると決めました」が出ない）。接近の指示に `approach_target` を使わない（プロンプトのルール 7） |
| 2 つ同時 | 返事を待つ間に、止める意味でない 2 つ目を送ると 409 |
| 止めてほしい発話 | 2 つ目のタブ（または API）から、1 つ目を考えている間に「ちょっと待って」を送ると、LLM が止める発話だと判断して返事が来る（未接続なので `stopped.ok` は `false`、返事は「未接続です。…」）。1 つ目の計画のステップは「停止の指示によりキャンセルされました」。「始まったね」のような発話なら 409 |
| LLM の失敗 | `LLM_BASE_URL` を誤らせると 502「LLM API に接続できません…」、`[llm] timeout_s` をごく短くするとタイムアウト |
| 止める API | `POST /api/stop`・`/api/land` は `ok` が `false`（未接続）。`/api/emergency_stop` は `{"confirm": true}` が無いと 400 |

PowerShell から送る例:

```powershell
Invoke-RestMethod http://127.0.0.1:5000/api/status
$body = [Text.Encoding]::UTF8.GetBytes('{"text": "何が見える？"}')
Invoke-RestMethod -Method Post -Uri http://127.0.0.1:5000/api/instruct -ContentType 'application/json; charset=utf-8' -Body $body
```

### 3. 機体に触らない関数

次の関数は機体もネットワークも使わない。`.\uv.exe run python -c "…"` で呼んで確かめられる。この時は `_setup_logging()` を通らないので、本アプリのログは出ない（import すると `config/` は読むので、設定に誤りがあれば `ConfigError` になる）。

| 関数 | 確かめる事 |
| --- | --- |
| `tello_llm.drone.sanitize_command` | 移動・回転のクランプと注記、量が無い時の既定値（古い形式も）、0 以下の量の却下、単位を重ねない注記（`"10cm"` → 「安全制限: 10cm → 20cm」）、`flip` の向き、`approach_target` の枠（0〜1000 に収める・幅と高さ 5 未満は却下）、知らないツールの却下 |
| `tello_llm.llm_agent.parse_plan` | ```` ```json ```` の囲み、前後に文がある JSON、`commands` が 1 つのオブジェクト、不正な件より後ろがすべて `rejected` になる |
| `tello_llm.tracking.approach_command` | 中央の枠で `yaw` = 0、右の枠で `yaw` が正、下の枠で `ud` が負、`depth_progress=None` で `fb` = 0、到達率 `FB_SLOW_START` = 0.4 を超えると減速、`abs(e_x)` が `FB_ALIGN_STOP` = 0.6 以上で `fb` = 0、高さ `TRACK_MIN_HEIGHT_CM` = 20 cm 以下で下がらない、高さが `None` なら `ud` = 0、`prev_fb` と `dt` による加速の上限 |
| `tello_llm.vision.depth_readings`・`sample_target`・`clip_box` | 作った配列で、読みの範囲と、切り出しの大きさ・縮小率 |

例:

```powershell
.\uv.exe run python -c "from tello_llm.drone import sanitize_command as s; print(s({'action': 'manual_move', 'direction': 'forward', 'amount': 500}))"
# value が 80（MOVE_MAX_CM）、note が「安全制限: 500cm → 80cm」

.\uv.exe run python -c "from tello_llm.tracking import approach_command as a; print(a((400, 300, 160, 120), 960, 720, depth_progress=0.0, height_cm=100, prev_fb=35, dt=0.033))"
# 枠が画面の中央にあり、到達率は約 0.33 なので、rc が (0, 35, 0, 0)
```

### 4. 追尾のループ（`VisualServo`）

`VisualServo` は機体を直接知らず、4 つの関数を受け取る（[architecture.md](architecture.md#visualservo-と-dronecontroller-の間)）。録画した動画と偽の関数を渡せば、機体なしでループを動かせる。

| 引数 | 渡す物 |
| --- | --- |
| `frames(last_seq, timeout)` | 録画をおよそ実時間で読み、`(番号, BGR のフレーム, time.monotonic() の受信時刻)` を返す |
| `rc(lr, fb, ud, yaw)` | 呼ばれた値と時刻を記録する |
| `flight()` | `{"connected": True, "flying": True, "link": "ok", "battery": 100, "height": 100}` |
| `emit(kind, message, **data)` | 表示する |

`VisualServo(load_settings(), frames=…, rc=…, flight=…, emit=…)` を作り、最初のフレームと枠（ピクセルの `(x, y, w, h)`）で `start(frame, box, label, frame_seq)` する。モデルのファイルが要る（`start()` が読み込む）。

| 確かめる事 | 見方 |
| --- | --- |
| 基準が決まるまで動かない | 最初の確かなフレーム `TRACK_BASELINE_FRAMES` = 5 つの間、`rc` は `(0, 0, 0, 0)` |
| 向きと高さの符号 | 目標が右なら `yaw` が正、下なら `ud` が負 |
| 止まる時 | `(0, 0, 0, 0)` が `RC_ZERO_REPEATS` = 3 回記録され、`emit` に理由が出て、`telemetry()["last"]["kind"]` が合っている |
| 取り消しの後 | `cancel()` が戻った後に、0 でない rc が 1 つも来ない |
| 止まる条件 | `flight()` の `battery` を `TRACK_ABORT_BATTERY` = 10 未満（例 10）にすると `battery`、`link` を `"lost"` にすると `link`、`flying` を `False` にすると `landed`、フレームを止めると `TRACK_FRAME_TIMEOUT_S` = 0.5 秒で `video` |
| 停止ライン・拡大率・深度 | 手で持ったカメラで物へ歩いて近づいた録画を使うと、枠が大きくなり、`arrived` か `depth` で止まる |
| テレメトリー | `telemetry()` の項目が [web-api.md](web-api.md#追尾のテレメトリーwstelemetry) の通り |

### 5. 画面の見た目

[ui.md の「確かめ方」](ui.md#確かめ方) の通り、`shoot.mjs` で崩れ 0 件と写真を確かめる。

## トラブルシューティング

まず `logs/` の下のログファイル（場所は `[logging]`、[config.md](config.md#logging)）を見る。機体とのやり取りは `tx` / `rx` / `->` の行で、どのコマンドに応答が無かったかが分かる。

### 設定

| 症状・文 | 原因 | 対処 |
| --- | --- | --- |
| 「設定に誤りがあるため起動できません（…）: N 件」で止まる（終了コード 2） | `config/` の項目が無い・型が違う・範囲の外・書き間違い・項目どうしの決まりに反する | 並んだ行をすべて直す（[config.md](config.md#誤りがあった時)）。数を `"45"` のように引用符で囲むと文字列になり誤りになる |
| 「[llm] api_key: API キーや接続先 URL などの秘密の値は config/ に書けません…」 | API キーや接続先 URL を `config/` に書いた | `config/` から消し、`.env` に書く |
| 「設定がありません: …」 | プロジェクトルートに `config/` が無い、または `TELLO_LLM_CONFIG` の場所が違う | `config/` を置くか、`TELLO_LLM_CONFIG` を直す |
| 「[xxx] yyy が a.toml と b.toml の両方にあります」 | 同じ項目を `config/` の 2 つのファイルに書いた | どちらか 1 つにする（[config.md](config.md#config-のファイル)） |
| `config/` を変えても効かない | 同じ項目を環境変数か `.env` で上書きしている（`LLM_MODEL`・`WEB_PORT` など） | 起動時のログの上書きの行を見て、環境変数か `.env` から消す（[config.md](config.md#優先順位)） |

### 接続と通信

| 症状・文 | 原因 | 対処 |
| --- | --- | --- |
| 「接続に失敗しました: 'command' に 5 秒以内に応答がありません（2 回送信）…」（`CONNECT_TIMEOUT_S` = 5.0、`CONNECT_ATTEMPTS` = 2） | PC が Tello の Wi-Fi にいない、Tello の電源が切れている、応答が届かない | Wi-Fi と電源を確かめる。ファイアウォールで UDP 8889 の受信を許す |
| 「UDP …:8889 を開けません（他の Tello アプリが使用中、または IP がこの PC のものではありません）」 | 公式アプリなどがポートを使っている、`[tello] local_ip`（または環境変数 `TELLO_LOCAL_IP`）がこの PC の IP でない | 他のアプリを終える。`ipconfig` で Tello 側アダプタの IP を確かめる |
| 「機体の状態パケット (UDP 8890) が届きません…」、電池が `—` | ファイアウォールが 8890 を止めている | 受信を許す。状態パケットが無いと、離陸の再送・着地の確認・高度上限が効かない |
| 映像が「WAITING FOR VIDEO」のまま | 11111 が届かない、`streamon` に失敗した | ファイアウォールで 11111 を許す。記録の「映像ストリームを開始できませんでした」を見る |
| 映像は見えるのに「応答なし」、「Tello がコマンドに応答していません」 | 映像とコマンドは別の通信。コマンドの応答だけが届いていない | PC と Tello を近づける（USB の Wi-Fi アダプタは電波が弱いことがある）、他の端末を Tello の Wi-Fi から外す、地上で放置して電源が切れていないか見る |
| 「Tello がコマンドに応答しないため送信を中止しました…」 | 動かす前の `command` に `HANDSHAKE_ATTEMPTS` = 3 回とも応答が無い | 同上 |
| 「機体からの状態パケットが途絶えました（Wi-Fi 切断の可能性）」、指示が「機体との通信が途絶しているため中止しました」 | 状態パケットが `LINK_LOST_AFTER_S` = 3.0 秒来ない | Wi-Fi を確かめる。途絶の間に効くのは、緊急着陸と、LLM の `land`（応答を待たずに送る）だけ |
| 「機体がビジー状態のため実行できませんでした」・「着陸を確かめている間は実行できません…」 | 前のコマンドや着地の確認が `LAND_TIMEOUT_S` × 2 = 30.0 秒以上 `_cmd_lock` を持っている（着地の確認がロックを持つのはふつう約 16 秒まで） | 着地の確認が終わるのを待つ。ログで何を送っていたかを見る |
| 「操作画面との接続が無いため接近を始めません…」 | 指示を処理する時に、操作画面（`/ws/telemetry`）が 1 つも開いていない | 画面を開いたまま指示する |
| 「高さが分からないため上昇しません…」 | 状態パケット（UDP 8890）が届いていない | ファイアウォールで UDP 8890 の受信を許可する |
| 「Tello が 'forward 50' を拒否しました（error …）」 | 機体が受け付けなかった（電池・高さ・場所など） | Tello の応答の文を見る。移動は再送しない |
| 「離陸コマンドが届いていない可能性があるため、もう一度送ります」 | `TAKEOFF_RESEND_AFTER_S` = 4.0 秒経っても応答も上昇も無い | 1 回だけ再送する決まり。続くなら電波を確かめる |

### LLM

| 症状・文 | 原因 | 対処 |
| --- | --- | --- |
| 「LLM が未設定です…」、「送る」が押せない | `.env` に `LLM_BASE_URL` と `LLM_API_KEY` の両方が無い | `.env` に書いて起動し直す |
| 「LLM API に接続できません（インターネット側の接続を確認してください）」 | Tello の Wi-Fi だけにつながっている | インターネット側の経路を足す（[overview.md](overview.md#2-つの経路)） |
| 「LLM の応答がタイムアウトしました」 | 応答が `[llm] timeout_s` = 45.0 秒を超えた（`[llm] max_retries` = 1 の再試行を含め、最悪その約 2 倍待つ） | 軽いモデルにする（`[llm] model`）、`[llm] reasoning_effort` を下げる |
| 「LLM から空の応答が返りました（出力トークン上限）」 | 推論でトークンを使い切った | `[llm] reasoning_effort` を下げるか、`[llm] max_tokens_reasoning` を上げる |
| 「LLM の応答を JSON として解釈できませんでした」「LLM の応答形式が不正です」 | モデルが JSON を守らない | JSON モードに対応したモデルを使う。ログに `JSON mode unsupported` が出ていないか見る |
| 「前の指示を処理中です。少し待ってからもう一度どうぞ」（409） | 指示は 1 件ずつ | 返事を待つ |
| 「止まって」と言っても、止まるのに数秒かかる・止まらない | 止めるかは LLM が発話の意味で決めるので、LLM の応答 1 回分かかる。LLM が別の意味に取った | すぐ止めるなら画面の「その場で停止」か Esc（緊急着陸）。ログの「処理中の発話」「AI の考え」を見る（[llm.md](llm.md#止めてほしい発話)） |

### 接近

| 症状・文 | 原因 | 対処 |
| --- | --- | --- |
| 「目標への接近は使えません: モデルファイルがありません…」 | モデルが無い | `.\uv.exe run tello-llm-models` の後、起動し直す |
| 「目標が小さすぎて追えません…」 | 枠の短い辺が `TRACK_MIN_BOX_PX` = 16 px 未満（`[tracking] min_box_px`） | 近づいてから指示する |
| 「すでに目標の手前にいます」 | 枠がすでに停止ラインを越えている | 接近しない決まり |
| 「いまの映像で「…」を見つけられませんでした」 | 離陸・移動の後や、考えるのに `APPROACH_SNAPSHOT_MAX_AGE_S` = 10.0 秒を超えた後の探し直しで、LLM が見つけられなかった | 目標を正面に映してから、もう一度指示する |
| 前に進まず、画面に「前が測れていません」 | 深度の結果が `DEPTH_STALE_S` = 3.5 秒より長く届かない（推論が遅い） | テレメトリーの `depth.infer_ms` を見る。`[models] depth_threads` を増やすか、PC の負荷を下げる |
| すぐ「ターゲット見失いにより停止しました」 | 小さい・速い・画面の端の目標 | 目標を画面の中ほどに大きく映してから指示する |
| かなり手前で「前の物に近づきすぎたため止まりました」 | 画面中央の深度の倍率が先に伸びた | [tracking.md の調整](tracking.md#実機での調整) |
| 画面を閉じたら接近が止まった | 見張りが 0 になった（仕様） | [web-api.md](web-api.md#見張りが切れた時) |

## 足し方

### LLM のツールを足す

| 順 | ファイル | 触る所 |
| --- | --- | --- |
| 1 | [llm_agent.py](../src/tello_llm/llm_agent.py) | `Action`（許すツールの名前）に足す。新しい引数があれば `DroneCommand` に項目を足す |
| 2 | [llm_agent.py](../src/tello_llm/llm_agent.py) | `SYSTEM_PROMPT` の「ツール」に、使い所・引数・例を書く。範囲の数は `config.py` の定数を差し込む。安全ルールとの関係も書く |
| 3 | [drone.py](../src/tello_llm/drone.py) | `ALL_ACTIONS` に足す。引数が無ければ `SIMPLE_ACTIONS`、機体が動くなら `MOTION_ACTIONS`（後ろの `approach_target` が探し直すように）にも足す |
| 4 | [drone.py](../src/tello_llm/drone.py) | `sanitize_command()` で検証とクランプをする。使えない時は `ValueError`、値を変えた時は `note` |
| 5 | [drone.py](../src/tello_llm/drone.py) | `ACTION_LABELS` に画面の名前を足す。単位を付けるなら `StepResult.label` |
| 6 | [drone.py](../src/tello_llm/drone.py) | `_run_step()` に前提（飛行中か・電池・高さ）を足す。SDK のコマンド 1 つなら、共通の道（接近の解除 → `_cmd_lock` → `_handshake()` → `_manual` → `_send()` → エポックの見直し）にそのまま乗る。待ち時間が `MOVE_TIMEOUT_S` と違うなら `timeout` の表に足す。動く物は再送しない |
| 7 | [config_schema.py](../src/tello_llm/config_schema.py)・[config.py](../src/tello_llm/config.py)・`config/` | 新しい上限値を足す。`FIELDS` に区分・キー・型・許す範囲を書き、`config.py` に宣言を足し、`config/` に値とコメントを書く（[config.md](config.md#項目を足す時開発者向け)） |
| 8 | [app.js](../src/tello_llm/static/app.js) | 新しい様子の言葉が要る時だけ `WORDS` に足し、[ui.md](ui.md) の表にも書く。操作の結果は `label` で出るので、ふつうは要らない |
| 9 | docs | [llm.md](llm.md) のツールの表、[safety.md](safety.md)、[config.md](config.md) |

確かめ方: 未接続で指示を送り、`results` に新しいステップが「シミュレーション」で出ること、`sanitize_command()` のクランプと注記を見る。

### 止まる条件を足す

| 順 | ファイル | 触る所 |
| --- | --- | --- |
| 1 | [config_schema.py](../src/tello_llm/config_schema.py)・[config.py](../src/tello_llm/config.py)・`config/` | しきい値を足す。手順は上の 7 と同じ（[config.md](config.md#項目を足す時開発者向け)） |
| 2 | [tracking.py](../src/tello_llm/tracking.py) | `VisualServo._track()` に判定を足し、当たったら `self._finish(run, 文, kind, level)` して `return`。機体の様子による物は `_flight()` の後、枠による物は `approach_command()` の後・rc を送る前に置く。信頼度に関係なく判定する（止まる側は安全） |
| 3 | [tracking.py](../src/tello_llm/tracking.py) | 距離のように少しずつ近づく量なら、`ApproachCommand` と `approach_command()` の `progress` に入れる（手前で減速するように） |
| 4 | [tracking.py](../src/tello_llm/tracking.py) | 深度による物は `_depth_loop()` と `_depth_progress()` |
| 5 | [tracking.py](../src/tello_llm/tracking.py) | 画面に値を流すなら `telemetry()`、LLM に伝えるなら `summary()` |
| 6 | [app.js](../src/tello_llm/static/app.js) | `WORDS.stop` に `kind` の札の言葉を足す。注意の札にするなら `STOP_CAUTION` にも。[ui.md](ui.md) の「止まった理由の札」も直す |
| 7 | docs | [tracking.md](tracking.md) の止まる条件の表、[safety.md](safety.md)、[web-api.md](web-api.md)（`kind` の一覧）、[config.md](config.md)（足した設定） |

確かめ方: 「追尾のループ」の偽の関数で、その条件を起こし、rc 0 が `RC_ZERO_REPEATS` = 3 回、`last.kind`、記録の文を見る。
