# 概要

AI.dro が何をするか、何をしないか、機体とネットワークのつなぎ方、部品のつながり、用語をまとめる。
使い方の手順はルートの [README.md](../README.md)、設定の一覧は [config.md](config.md) にある。

## 何をするアプリか

AI.dro は、DJI Tello を声または字の指示で飛ばす Flask アプリ。指示ごとに、カメラの最新フレーム・機体の状態・指示の文を OpenAI 互換 API のマルチモーダル LLM に送り、LLM が返した JSON の「ツール」（離陸・移動・接近など）を、Python 側で検証・クランプしてから機体に送る。

「赤い箱に近づいて」のような接近の指示では、LLM は目標の枠を **1 回だけ** 決める。その後は PC 上の ONNX Runtime が、MixFormerV2-S で目標を新しいフレームごとに追い、Depth Anything V2 Small で前方の近さを見張り、比例制御（P 制御）の `rc` 指令で機体を連続的に動かす。止まる条件のどれかが成り立つと `rc 0 0 0 0` を送ってホバリングに戻る。

制御の状態は 3 つある（`DroneController.status()` の `control`）。

| 状態 | `control` の値 | 意味 |
| --- | --- | --- |
| IDLE（待機） | `idle` | 新しい指令を送っていない。飛行中ならホバリングしている |
| TRACKING（接近中・追従中） | `tracking` | `VisualServo` が rc 指令で目標へ近づいている（追従は距離を保ってついていっている。`tracking.mode`） |
| MANUAL（手動操作中） | `manual` | 離着陸・移動・回転・宙返りの SDK コマンドを送り、応答を待っている |

状態の移り方は [tracking.md の状態図](tracking.md#制御の状態) にある。

画面はブラウザで開く。ライブ映像（MJPEG）の上に canvas で目標の枠を重ね、WebSocket で追尾の値を受け、「その場で停止」「緊急着陸」「モーターの緊急停止」を持つ。機能の一覧は [web-api.md](web-api.md#画面の機能)、見た目の決まりは [ui.md](ui.md)。

## すること

- 声（ブラウザの Web Speech API、`ja-JP`）または字の指示を受ける。音声認識はブラウザの中で行い、サーバーが受け取るのは文字だけ。
- 1 指示につき LLM を 1 回（LLM が映像を見ると決めた時は、画像を付けてもう 1 回）呼び、最大 `MAX_STEPS_PER_INSTRUCTION` = 3 ステップを順に実行する。映像を見るかは LLM が決める（[llm.md](llm.md#映像を見るかlook)）。
- 移動量・回転量・高度・バッテリーの条件を、LLM の出力に関係なくコードで制限する（[safety.md](safety.md)）。
- 画面に見えている物へ、視覚追尾で近づき、手前で止まる（[tracking.md](tracking.md)）。
- 機体が未接続でも LLM の判断までを動かし、機体へのコマンドは「シミュレーション」としてスキップする。
- 状態パケット・コマンド応答・映像の途絶を検知し、画面と記録に出す（[drone.md](drone.md#通信途絶と映像の古さの検知)）。
- 止めるかどうかも、決まった言葉ではなく LLM が発話の意味で決める。前の指示の処理中に届いた発話は、止めてほしい発話かだけを LLM に聞いて止める（[llm.md](llm.md#止めてほしい発話)）。すぐ止める時は、画面の停止ボタンか Esc。

## しないこと

| しないこと | 説明 |
| --- | --- |
| 手動の移動での障害物回避 | `manual_move` の前方の確認は、LLM が判断するだけ（プロンプトの安全ルール。映像を見るかも LLM が決める。`[guard] obstacles` が `"strict"` なら前後左右の移動の前に必ず映像を見させる）。深度による停止は接近（`approach_target`）の間だけ働く |
| 自己位置の推定・地図・帰還 | どこまで動いたかは覚えない。高さは状態パケットの `h` を使う |
| 人を追う | プロンプトで人を目標にしないよう頼んでいる。コードでは人かどうかを判定しない |
| 接近中の横移動 | 接近中の rc の左右（`lr`）は常に 0。向き（`yaw`）・高さ（`ud`）・前後（`fb`）だけを使う |
| GPU での推論 | ONNX Runtime は `CPUExecutionProvider` だけを使う |
| 電池が減った時の自動着陸 | 離陸しない・接近を始めない・接近をやめる・宙返りしない、まで。着陸は指示か操作を待つ（LLM には着陸を勧めるよう頼んでいる） |
| 複数の機体 | `config/drone.toml` の `[tello] host` の 1 台だけを相手にする |
| Web API の認証 | 認証は無い。既定では `127.0.0.1` だけで待ち受ける |
| 映像の録画 | 映像は保存しない。文字の記録は `logs/` の下のログファイルに残る |
| LLM に連続で画像を見せる | 1 指示につき多くて 1 枚（LLM が見ると決めた時だけ。目標の探し直し・追従中の見直しの時はもう 1 枚）。会話の履歴に画像は含めない |

## 機体とネットワーク

### 必要な物

| 物 | 使い道 |
| --- | --- |
| Windows の PC | アプリを動かす。Python と依存は `.\uv.exe` が用意する（[development.md](development.md)） |
| DJI Tello（Tello EDU 含む） | 機体 |
| Chrome または Edge | 画面と音声入力（Web Speech API） |
| Tello の Wi-Fi に入る NIC | Tello との UDP |
| インターネットに出る NIC | LLM API と、ブラウザの音声認識 |
| ONNX モデル 2 つ | 接近に使う。無くても起動し、接近だけが使えない（[tracking.md](tracking.md#モデル)） |

設定は、秘密の値（`LLM_API_KEY`・`LLM_BASE_URL`）を `.env` に、ほかのすべてを `config/` に書く（[config.md](config.md)）。

### 2 つの経路

Tello は自分で Wi-Fi のアクセスポイントになり、インターネットにはつながらない。そのため PC は、Tello の Wi-Fi と、インターネットへ出る別の経路（有線 LAN・2 枚目の Wi-Fi アダプタ・USB テザリングなど）の 2 つに同時につなぐ。

```mermaid
flowchart LR
    subgraph PC["PC"]
        App["AI.dro（Flask）"]
        Browser["ブラウザ"]
        NIC1["Tello 側の NIC<br/>例 192.168.10.2"]
        NIC2["インターネット側の NIC"]
    end
    Tello["Tello<br/>[tello] host（既定 192.168.10.1）"]
    Net["インターネット<br/>LLM API・音声認識"]
    Browser <-->|HTTP・MJPEG・WebSocket| App
    App --- NIC1
    App --- NIC2
    Browser --- NIC2
    NIC1 <-->|Tello の Wi-Fi・UDP| Tello
    NIC2 <-->|HTTPS| Net
```

| 経路 | 相手 | 中身 |
| --- | --- | --- |
| Tello 側 | Tello（`[tello] host`、既定 `192.168.10.1`） | UDP。コマンドと応答（8889）、状態パケット（8890）、映像（11111） |
| インターネット側 | `LLM_BASE_URL` | HTTPS。OpenAI 互換の chat completions |
| インターネット側 | ブラウザの音声認識 | Chrome / Edge の音声認識はクラウドで処理される（[README.md](../README.md) のネットワークの注意点） |
| PC の中 | ブラウザ ↔ Flask | HTTP・MJPEG・WebSocket。`[web] host`:`port`（既定 `127.0.0.1:5000`） |

アプリは送り出す NIC を自分では選ばない。Tello 宛て（192.168.10.x）は OS の経路表で Tello 側の NIC から、LLM API 宛ては既定の経路から出る。

ポートの番号は djitellopy の `Tello.CONTROL_UDP_PORT`（8889）・`Tello.STATE_UDP_PORT`（8890）・`Tello.VS_UDP_PORT`（11111）をそのまま使う。Windows ファイアウォールでこの 3 つの UDP の受信を許す必要がある（コマンドは [README.md](../README.md) にある）。

### Tello 側の NIC にバインドする

djitellopy は最初の `Tello()` で、自分で `0.0.0.0:8889` にソケットを作る。AI.dro は [drone.py](../src/tello_llm/drone.py) の `_init_udp_transport()` で、その前に自前のソケットを作って差し込む。

| `[tello] local_ip` | コマンド（8889）・状態（8890）のソケット | 映像の受信 URL |
| --- | --- | --- |
| `""`（既定） | 全インターフェース（`""`）にバインド | `udp://@0.0.0.0:11111` |
| IP を書く（例 `"192.168.10.2"`） | その IP にバインド | `udp://@192.168.10.2:11111` |

- IP を書くと、受信がその NIC に限られ、送信元のアドレスもその IP になる。2 つの経路で Tello にうまく届かない時に、`ipconfig` で調べた Tello 側アダプタの IP を書く。環境変数 `TELLO_LOCAL_IP` でも上書きできる（[config.md](config.md#優先順位)）。
- その IP がこの PC に無い、またはポートを他のアプリ（公式アプリなど）が使っていると、接続の時に「UDP {IP}:{ポート} を開けません（他の Tello アプリが使用中、または IP がこの PC のものではありません）」で失敗する（`_bind_udp()`）。
- バインドはプロセスで 1 回だけ（djitellopy の `threads_initialized`）。値を変えたらアプリを起動し直す。

自前のソケットにするもう 1 つの理由は、受信スレッド（`_rx_loop()`）を Windows で止めないこと。直前の送り先が ICMP port unreachable を返すと `recvfrom` が `ConnectionResetError` を出すが、これを無視して受信を続ける。受信スレッドが止まると、映像は届くのにコマンドの応答だけが届かなくなる。

## 部品とつながり

```mermaid
flowchart LR
    subgraph Browser["ブラウザ"]
        UI["index.html / app.js<br/>音声認識・読み上げ・枠の描画"]
    end
    subgraph Server["AI.dro（Python）"]
        Routes["routes.py<br/>Blueprint・EventLog"]
        Agent["llm_agent.py<br/>LLMAgent"]
        Drone["drone.py<br/>DroneController"]
        Servo["tracking.py<br/>VisualServo"]
        Vision["vision.py<br/>MixFormerTracker・DepthEstimator"]
    end
    LLM["LLM API（OpenAI 互換）"]
    Tello["Tello"]

    UI -->|POST /api/instruct ほか| Routes
    Routes -->|/api/status・/video_feed・/ws/telemetry| UI
    Routes -->|plan・locate| Agent
    Agent -->|HTTPS| LLM
    Routes -->|execute・stop_motion・emergency_land ほか| Drone
    Drone -->|start・cancel・halt_now| Servo
    Servo -->|新しいフレームを待つ・rc を送る・飛行の様子を聞く| Drone
    Servo --> Vision
    Drone -->|UDP 8889 コマンド・rc| Tello
    Tello -->|UDP 8889 応答・8890 状態・11111 映像| Drone
```

| 部品 | 役目 |
| --- | --- |
| 画面（`app.js`） | 指示を送る、`/api/status` を `UI_POLL_MS` = 700 ms ごとに読む、`/ws/telemetry` で追尾の値を受けて映像に枠を描く、止めるボタン |
| `routes.py` | HTTP API・MJPEG・WebSocket。指示を 1 件ずつ処理し、LLM と機体をつなぐ。画面に出す記録（`EventLog`）を持つ |
| `LLMAgent` | プロンプトを組み、LLM を呼び、返事の JSON を形式だけ検証する |
| `DroneController` | Tello との通信のすべて。LLM の出力を安全範囲に収め、順に実行する。緊急操作 |
| `VisualServo` | 接近の状態機械。追尾ループと深度ワーカーのスレッドを持ち、rc を計算して送り、止まる条件を見る |
| `vision.py` | ONNX Runtime のセッションと、モデルの前処理・後処理 |

モジュールの中身とスレッドは [architecture.md](architecture.md) にある。

## 用語集

| 用語 | 意味 |
| --- | --- |
| SDK コマンド | Tello SDK の文字列のコマンド（`takeoff`・`forward 50`・`cw 90`・`battery?` など）。UDP 8889 に送ると `ok` などの応答が返る |
| 制御コマンド / 問い合わせ | 制御コマンドは `ok`・`error …` で応答する物、問い合わせは `battery?` のように値（`87` など）で応答する物。`_is_control_reply()` で見分ける |
| rc 指令 | `rc lr fb ud yaw`（各 -100〜100）。左右・前後・上下・旋回の速さを連続的に指定する。応答は返らない |
| 状態パケット | Tello が UDP 8890 に送り続ける `h:…;tof:…;bat:…` の文字列。高さ・電池・温度などを読む |
| ステップ | LLM が返した `commands` の 1 件。ツール 1 回分 |
| 計画（plan） | 1 つの指示に対する LLM の返事（`thought`・`reply`・`commands`）。`AgentPlan` |
| エポック（epoch） | `DroneController._epoch`。停止・緊急着陸・モーター停止・操作画面がすべて閉じた時に 1 増える。計画は立て始めた時の値を持ち、値が変わっていたら残りのステップを実行しない |
| スナップショット | `llm_snapshot()` が作る、LLM に見せた 1 枚の JPEG と、その元のフレーム・機体の状態（`Snapshot`） |
| 枠（box） | 目標を囲む四角。LLM は 0〜1000 の正規化座標 `(ymin, xmin, ymax, xmax)`、追尾はピクセルの `(x, y, w, h)`、画面への送信は 0〜1 の `[x, y, w, h]` |
| 探し直し（relocate） | 離陸・移動の後や、考えている間に時間が経った時、いまの映像で LLM に目標の枠をもう一度出してもらうこと |
| テンプレート | 追尾器が覚える目標の見た目（[vision.py](../src/tello_llm/vision.py) の `TEMPLATE_SIZE` = 112 の 112×112）。最初の 1 枚と、確かなフレームから作り直すオンラインテンプレートの 2 つ |
| 探索領域 | 前の枠の周りを切り出した 224×224（`SEARCH_SIZE` = 224）の画像。追尾器はこの中から目標を探す |
| 信頼度（score） | 追尾器が出す 0〜1 の値。`TRACK_SCORE_MIN` = 0.35 未満は「確かでない」 |
| 到達率（progress） | 止まる所までどれだけ来たか。1 以上で止まる。枠の大きさ・拡大率・深度の 3 つの大きい方 |
| 停止ライン | 枠が画面の幅の `STOP_WIDTH_RATIO` = 0.6、または面積の `STOP_AREA_RATIO` = 0.35 に達した所 |
| 拡大率 | 枠の大きさが接近を始めた時の何倍になったか。`STOP_GROWTH_RATIO` = 5.0 倍で止まる |
| 逆深度 | Depth Anything V2 が出す相対値。大きいほど近い。おおよそ 1/距離 に比例する |
| 基準（baseline） | 接近を始めた直後の枠の大きさ（拡大率用）と深度の値（深度の倍率用） |
| Keep-Alive | 接続中、`KEEPALIVE_INTERVAL_S` = 8.0 秒無送信が続くと `battery?` を送ること |
| ハンドシェイク | 機体を動かす前、しばらく応答が無かった時に `command` を送って通信を確かめること |
| 見張り（watcher） | `/ws/telemetry` につながっている画面。数が 0 になると接近をやめる |
| ホバリング | その場で浮いて止まっている状態 |
| 緊急着陸 | ロックも LLM も通さず `stop` → `land` を送る操作。着地を確かめるまで送り直す |
| モーターの緊急停止 | `emergency` を送り、モーターを即時に止める操作。機体は落ちる |
