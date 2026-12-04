# 構成

モジュールの役目、スレッドとロック、1 つの指示が機体の動きになるまでの流れ、イベントとログの流れを書く。
用語は [overview.md の用語集](overview.md#用語集) を見る。

## モジュールと役目

| モジュール | 主なクラス・関数 | 役目 |
| --- | --- | --- |
| [main.py](../src/tello_llm/main.py) | `main()`・`create_app()`・`_setup_logging()` | 設定の読み込み（誤りがあれば一覧を出して終了）、ログの設定、部品の組み立て、Flask の起動、終了時の `DroneController.shutdown()` |
| [config.py](../src/tello_llm/config.py) | `load_settings()`・`Settings`・`override_notes()`・`ui_config()`・定数 | import した時に `.env` と `config/` を 1 回だけ読む。値を、モジュールの定数名（`C.MOVE_MAX_CM` など）で各所に渡す |
| [config_schema.py](../src/tello_llm/config_schema.py) | `FIELDS`・`load_config()`・`validate()`・`ConfigError` | `config/` の項目ごとの型と許す範囲、環境変数での上書き、項目どうしの食い違いの検査（[config.md](config.md)） |
| [routes.py](../src/tello_llm/routes.py) | `create_blueprint()`（中に `think()`・`interrupt()`・`relocate()`）・`EventLog` | HTTP API・MJPEG・WebSocket。指示を 1 件ずつ処理する。画面に出す記録のリングバッファ |
| [llm_agent.py](../src/tello_llm/llm_agent.py) | `LLMAgent`（`plan()`・`locate()`・`_complete()`）・`parse_plan()`・`SYSTEM_PROMPT` | プロンプトを組んで LLM を呼び、返事の JSON を Pydantic で形式だけ検証する。値のクランプはしない |
| [drone.py](../src/tello_llm/drone.py) | `DroneController`・`sanitize_command()`・`_VideoReceiver`・`_init_udp_transport()` | Tello との通信のすべて。LLM の出力の検証とクランプ、計画の実行、Keep-Alive、映像、緊急操作。制御の状態（idle / tracking / manual）を決める |
| [tracking.py](../src/tello_llm/tracking.py) | `VisualServo`・`approach_command()` | 接近の状態機械。追尾ループと深度ワーカーを動かし、rc を計算して送り、止まる条件を見る |
| [vision.py](../src/tello_llm/vision.py) | `create_session()`・`MixFormerTracker`・`DepthEstimator`・`depth_readings()` | ONNX Runtime のセッションと、追尾・深度の前処理と後処理 |
| [model_fetch.py](../src/tello_llm/model_fetch.py) | `main()`・`_models()`・`ModelFile` | `tello-llm-models` コマンド。`config/models.toml` の `[models]` に書いた置き場・取得元に従ってモデルを取得し、SHA-256 を確かめる |
| [static/app.js](../src/tello_llm/static/app.js) | — | 画面の動き（[web-api.md](web-api.md#画面の機能)） |

依存の向きは `main` → `routes` → (`llm_agent`, `drone`) → `tracking` → `vision` → `config` → `config_schema`。`drone.py` は `VisualServo` を持ち、`VisualServo` は `DroneController` を直接知らない（コンストラクタで関数を受け取る）。

### `VisualServo` と `DroneController` の間

`VisualServo` は 4 つの関数を受け取る。機体を知らずに済むので、機体なしでも組み立てられる（[development.md](development.md#機体なしで確かめる)）。

| 引数 | `DroneController` が渡す物 | 中身 |
| --- | --- | --- |
| `frames` | `_wait_frame(last_seq, timeout)` | `last_seq` より新しいフレームを待ち、`(番号, フレーム, 受信時刻)` を返す |
| `rc` | `_send_rc(lr, fb, ud, yaw)` | rc 指令を UDP で送る。`_cmd_lock` を取らない |
| `flight` | `_flight_info()` | `connected`・`flying`・`link`・`battery`・`height` |
| `emit` | `_emit(kind, message, **data)` | ログと画面の記録に出す |

## 起動と終了

1. `main()` が `config` を import する。この時に `.env`（秘密の値）と `config/`（ほかのすべて）を読み、`config_schema.py` で検査する（[config.md](config.md)）。誤りがあれば `ConfigError` の一覧を標準エラーに出し、終了コード 2 で終わる（トレースバックは出さない）。続けて `load_settings()` が環境変数での上書きを含めた `Settings` を作る。
2. `_setup_logging()` が Loguru の出し先（標準エラーと `logs/` の下のファイル）を用意する。`main()` は続けて、ログファイルの場所、設定の場所と読んだファイル（「設定: …（llm.toml・…）」）、環境変数で上書きしている項目の名前（値は出さない）をログに出す。
3. `create_app()` が `EventLog`・`DroneController`・`LLMAgent` を作り、Blueprint を登録する。
   - `DroneController.__init__` は `VisualServo` を作って `preload()` を呼び（`onnx-load` スレッドでモデルを読む）、監視スレッド `tello-monitor` を始める。機体にはまだつながない。
   - WebSocket のサーバーに `ping_interval` として `WS_PING_INTERVAL_S` = 5.0 秒を渡す（応答の無い画面を見つけて切る）。
   - LLM が設定済みなら記録に「サーバーを起動しました」、未設定なら失敗として「LLM が未設定です。…」を出す。
4. `app.run(threaded=True, debug=False, use_reloader=False)`。リローダーを使わないのは、2 重に起動すると UDP のポートがぶつかるため。
5. 画面の「接続する」で `POST /api/connect` が来て、初めて `DroneController.connect()` が機体につなぐ（[drone.md](drone.md#接続)）。
6. Ctrl+C で `app.run` を抜けると、`finally` で `DroneController.shutdown()` を呼ぶ。追尾を止め、飛行中なら `emergency_land()` を送って着地の確認を最大 `LAND_TIMEOUT_S` × 3 = 45.0 秒待ってから、監視スレッドと映像の受信を止める。

## スレッドとループ

| スレッド名 | 作る所 | 中身 | 頻度・待ち方 | 取るロック |
| --- | --- | --- | --- | --- |
| （Flask のリクエスト） | `app.run(threaded=True)` | 1 リクエスト 1 スレッド。`/api/instruct` は LLM の呼び出しと `execute()` を同じスレッドで同期に行う（離陸の待ちも含む） | リクエストごと | `instruct_lock`・`LLMAgent._lock`・`_cmd_lock` など |
| （`/video_feed` の生成器） | `video_feed()` | 見る人ごとに `next_stream_jpeg()` を呼び続ける | 新しいフレームごと。映像が無い時は約 0.5 秒ごとに待機画面 | `_frame_cond`・`_jpeg_lock` |
| （`/ws/telemetry`） | `telemetry()` | `drone.telemetry()` を送り、受信を待つ | 制御が idle 以外は `TELEMETRY_HZ_ACTIVE` = 15.0 Hz、idle は `TELEMETRY_HZ_IDLE` = 2.0 Hz | `watchers_lock` |
| `tello-cmd-rx` | `_init_udp_transport()` | `_rx_loop(cmd_sock, "responses")`。応答を djitellopy の `drones[ip]["responses"]` に足す | 受信ごと | なし |
| `tello-state-rx` | `_init_udp_transport()` | `_rx_loop(state_sock, "state")`。`Tello.parse_state()` で dict にして `drones[ip]["state"]` に置く | 状態パケットごと | なし |
| `tello-connect` | `connect()` | `_connect_worker()` → `_connect_steps()` | 接続ごとに 1 回 | `_cmd_lock`・`_lock` |
| `tello-video` | `_start_video()` | `_VideoReceiver.run()`。PyAV で H.264 を受けてデコードし、`_on_frame()` に渡す | フレームごと。失敗したら `VIDEO_REOPEN_WAIT_S` = 0.5 秒待って開き直す | `_frame_cond` |
| `tello-monitor` | `DroneController.__init__` | `_monitor_loop()` → `_track_link()` と `_keepalive_tick()` | 0.25 秒ごと | `_lock`、`_cmd_lock`（待たずに取れた時だけ） |
| `tello-landing` | `_start_landing_guard()` | `_confirm_landed()`。緊急着陸（と、通信の途絶中の `land`）の後、着地を確かめ、だめなら `land` を送り直す | 緊急着陸ごと。同時に 1 本だけ | `_cmd_lock`（最大 `LAND_TIMEOUT_S` × 2 = 30.0 秒待つ）・`_lock` |
| `tello-flight-check` | `_start_flight_check()` | `_check_flight()`。離着陸の途中で止めた後、`LAND_CONFIRM_S` = 6.0 秒待って、高さで飛行フラグを合わせる | 止めるごと | `_lock` |
| `onnx-load` | `VisualServo.preload()` | `_ensure_models()` で 2 つのモデルを読む | 起動時に 1 回 | `_models_lock` |
| `servo-{id}` | `VisualServo.start()` | `_loop()` → `_track()`。追尾・rc の計算・止まる条件 | 新しいフレームごと（フレームを最大 0.1 秒待つ）。rc の送信は最短 0.8 / `TRACK_RC_MAX_HZ` 秒（≒ 26.7 ms）間隔 | `VisualServo._lock`・`_rc_lock` |
| `depth-{id}` | `VisualServo.start()` | `_depth_loop()`。深度を推定し、目標と画面中央の倍率を更新する | 最大 `DEPTH_MAX_HZ` = 5.0 Hz | `VisualServo._lock` |

`servo-{id}` と `depth-{id}` は接近 1 回ごとに作り、止まると終わる。`{id}` は接近の通し番号。ほかのスレッドはすべて daemon。

### ロック

| ロック | 持ち主 | 守る物 |
| --- | --- | --- |
| `_cmd_lock` | `DroneController` | 送信 → 応答待ち（`_send()`・`_query()`・`_handshake()`・`_do_takeoff()`・`_do_land()`）。djitellopy の応答の列は 1 本なので、並べて送ると応答が入れ違う。rc 指令（`_send_rc()`）と緊急用の生の送信（`_send_raw()`）はこのロックを通さない |
| `_lock` | `DroneController` | 接続状態・飛行フラグ・エポック・実行中フラグ・手動フラグ・電池の問い合わせ値・応答の欠けた回数・最後に応答を受けた時刻・着陸確認スレッド |
| `_frame_cond`（Condition） | `DroneController` | 最新フレーム・番号・受信時刻。新しいフレームで `notify_all()` |
| `_jpeg_lock` | `DroneController` | 配信用 JPEG の 1 枚の作り置きと、待機画面の作り置き。見る人が何人でも同じフレームを 1 回だけ JPEG にする |
| `_lock` | `VisualServo` | いまの接近（`_run`）・最後の結果（`_last`）・追尾と深度の値 |
| `_rc_lock` | `VisualServo` | rc の送信と取り消し。取り消しがこのロックを抜けた後は、追尾ループの rc は 1 つも出ない |
| `_start_lock` | `VisualServo` | `start()` を 1 本ずつにする |
| `_models_lock` | `VisualServo` | モデルの読み込み |
| `_lock` | `LLMAgent` | LLM の呼び出しと会話の履歴。`plan()` と `locate()` は同時に走らない |
| `instruct_lock` | `routes.py` | 指示を 1 件ずつ処理する（操作の後の確認のスレッドも取る）。取れなければ 409。確認で LLM を待っている間に来た指示は、その応答まで待つ |
| `watchers_lock` | `routes.py` | `/ws/telemetry` の見張りの数 |
| `_lock` | `EventLog` | 記録のリングバッファと通し番号 |

取る順番は、`DroneController` では `_cmd_lock` → `_lock`、`VisualServo` では `_rc_lock` → `_lock`。`DroneController` のロックを持ったまま `VisualServo` を呼ぶ所は無い（`_run_step()` は `_cmd_lock` を取る前に `cancel()` し、`_start_approach()` は `_cmd_lock` を放してから `start()` する）。

## 1 つの指示から機体の動きまで

```mermaid
sequenceDiagram
    autonumber
    participant B as 画面（app.js）
    participant R as routes.instruct
    participant D as DroneController
    participant A as LLMAgent
    participant L as LLM API
    participant S as VisualServo
    participant T as Tello

    B->>R: POST /api/instruct（text, source）
    alt instruct_lock が取れない（前の指示を処理中）
        R->>A: judge_stop(text)
        A->>L: chat.completions.create
        L-->>A: stop・reply の JSON
        R->>D: 止めるなら stop_motion()（エポック +1）。でなければ 409
    end
    R->>D: epoch を読む・llm_snapshot()
    D-->>R: status()（画像はまだ送らない）
    R->>A: plan(text, 画像なし, state, can_look)
    A->>L: chat.completions.create
    L-->>A: look・thought・reply・commands の JSON
    opt LLM が映像を見たい（look）
        R->>D: llm_snapshot()
        D-->>R: JPEG（640 幅）・元のフレーム・status()
        R->>A: plan(text, jpeg, state)
        A->>L: chat.completions.create
        L-->>A: thought・reply・commands の JSON
    end
    A-->>R: AgentPlan（形式の検証のみ）
    R->>D: execute(commands, epoch, snapshot, relocate)
    loop 各ステップ（最大 3）
        D->>D: sanitize_command()（クランプ）→ _run_step()
        alt 手動の操作（離着陸・移動・回転・宙返り）
            D->>S: cancel()（接近中なら rc 0 を 3 回）
            D->>T: command（しばらく応答が無ければ）
            D->>T: forward 50 など
            T-->>D: ok
        else approach_target
            opt 離陸・移動の後、または画像が古い
                D->>R: relocate(label)
                R->>A: locate(label, いまの JPEG)
                A->>L: chat.completions.create
                L-->>A: 枠
            end
            D->>T: command（しばらく応答が無ければ）
            D->>S: start(frame, box_px)
            S-->>D: すぐ戻る
        end
    end
    D-->>R: StepResult の一覧
    R-->>B: ok・reply・thought・results
    par 追尾ループ（servo スレッド）
        loop 新しいフレームごと
            S->>S: MixFormerV2-S で枠を更新・approach_command()
            S->>T: rc lr fb ud yaw
        end
    and 深度ワーカー（depth スレッド）
        loop 最大 5 Hz
            S->>S: Depth Anything V2 で倍率を更新
        end
    end
    S->>T: rc 0 0 0 0 を 3 回（止まる条件）
```

順に説明する。

1. **受け付け**（`routes.instruct()`）。文は前後の空白を除き、`MAX_INSTRUCTION_CHARS` = 300 字で切る。空なら 400、LLM が未設定なら 503。
2. **処理中に届いた発話**。`instruct_lock` が取れない（前の指示を考え中・実行中）時は、`interrupt()` が `LLMAgent.judge_stop()` で止めてほしい発話かを LLM に聞き、そうなら `stop_motion()` で止めて返す。でなければ 409（[llm.md](llm.md#止めてほしい発話)）。
3. **エポックとスナップショット**。`drone.epoch` を覚え、記録に「user」を出す。`llm_snapshot()` で機体の状態と最新フレームの JPEG（`VIDEO_STALE_AFTER_S` = 2.0 秒より古ければ画像なし）を取る。
4. **LLM**（`think()`）。まず画像を付けずに `LLMAgent.plan()` で状態の文と指示を送る。LLM が映像を見たいと答えたら（`look`）、映像を取り直し、画像を付けて聞き直す（[llm.md](llm.md#映像を見るかlook)）。返事は `parse_plan()` で検証する。失敗なら記録に「error」を出して 502。成功なら「thought」「reply」と、形式の不正で捨てたコマンドを「warn」で出す。
5. **実行**。`DroneController.execute()` がステップを順に `sanitize_command()` でクランプし、`_run_step()` で実行する。各ステップの結果を「command」で記録に出す。途中でエポックが変わったら残りは「キャンセル」。
6. **接近**。`approach_target` は `VisualServo.start()` で追尾スレッドを始めてすぐ戻る。同じ計画の後ろのステップは実行しない。
7. **返事**。`_summarize()` で結果を 1 行にまとめて `LLMAgent.record_outcome()` に渡し（次の指示のプロンプトに入る）、画面に JSON を返す。画面は返事を読み上げる。
8. **接近の続き**。追尾ループが止まる条件を見て、止まったら rc 0 を `RC_ZERO_REPEATS` = 3 回送り、記録に理由を出す。画面は `/ws/telemetry` で枠と到達率を受けて描く。

`/api/instruct` の応答は `execute()` が終わるまで返らない。離陸なら離陸の確認まで、探し直しなら `RELOCATE_SETTLE_S` = 1.0 秒と LLM の呼び出しまで待つ。接近そのものは応答の後も続く。

## イベントとログの流れ

```mermaid
flowchart LR
    subgraph Sources["出す所"]
        Routes["routes.py<br/>user・thought・reply・warn・error・system"]
        Drone["DroneController._emit<br/>command・system・warn・error・emergency"]
        Servo["VisualServo._announce<br/>（_emit 経由）"]
        Main["create_app<br/>起動の知らせ"]
    end
    Log["EventLog<br/>最新 EVENT_LOG_SIZE 件・通し番号"]
    PyLog["Loguru の logger<br/>標準エラー・logs/ のファイル<br/>（config/app.toml の [logging]）"]
    Status["GET /api/status?after=id"]
    UI["app.js<br/>UI_POLL_MS ごと・最新 UI_MAX_EVENTS 件"]
    Servo --> Drone
    Drone --> Log
    Drone --> PyLog
    Routes --> Log
    Main --> Log
    Log --> Status --> UI
```

- `DroneController._emit(kind, message, **data)` は、ログ（Loguru の `logger`）に出し（`warn`・`error`・`emergency` は WARNING、ほかは INFO）、`EventLog.add()` に渡す。記録に出す処理が失敗しても制御は止めない。
- `VisualServo` は `_emit` に、種類として `system`・`warn`・`error` を渡し、`data` に `reason`（止まった理由: `arrived`・`lost` など）・`label`・`progress` を入れる。
- `routes.py` は `events.add()` を直接呼ぶ（指示・考え・返事・捨てたコマンド・LLM の失敗・探し直しの知らせ）。
- `EventLog` は `deque(maxlen=EVENT_LOG_SIZE)`（`EVENT_LOG_SIZE` = 400）のリング。画面は `UI_POLL_MS` = 700 ms ごとに読み、手元には最新 `UI_MAX_EVENTS` = 400 件を残す。各記録は `id`（通し番号）・`ts`（UNIX 秒）・`kind`・`message`・`data`。
- 画面は `GET /api/status?after=<最後の id>` で新しい記録だけを受け取る。`last_id` が手元の値より小さければ、サーバーが起き直したとみなして記録を取り直す。
- 追尾の値（枠・信頼度・到達率・深度）は記録ではなく `/ws/telemetry` で流す。映像は `/video_feed`（MJPEG）。

記録の種類と JSON は [web-api.md](web-api.md#記録イベント) にある。

### ログ（Loguru）

ログは [Loguru](https://github.com/Delgan/loguru) で出す。

- 各モジュールは `from loguru import logger` で書く。本アプリ（`tello_llm`）の記録は [__init__.py](../src/tello_llm/__init__.py) で止めてあり、`_setup_logging()` が出し先を整えてから出し始める。パッケージを import しただけの試験やスクリプトには流れない。
- ほかのライブラリ（`werkzeug`・`httpx` など）が標準の `logging` に出す記録も、横取りするハンドラー（intercept handler）で Loguru に流す。出し先は 1 つにまとまる。
- 出し先（sink）は `main._setup_logging()` が作る。標準エラー（コンソール）と、`logs/` の下のファイルの 2 つ。ファイルは `[logging]` の rotation の決まりで新しいファイルに移り、retention の決まりで古い物を消す。
- 記録の重さ（水準）・ファイルの場所・回し方（rotation）・残し方（retention）は `config/app.toml` の `[logging]` で決める。キーと値は [config.md](config.md#logging) を見る。

DEBUG の水準で出る主な行は、送受信（`tx '…'`・`rx …`・`'command' -> 'ok'`）、rc の値が変わった時、深度の倍率（`depth #…`）、開始時の枠の大きさ。水準を DEBUG にした出し先にだけ残る。読み方は [development.md](development.md#ログ) にある。
