# AI.dro

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="src/tello_llm/static/brand/logo-dark.svg">
  <img src="src/tello_llm/static/brand/logo.svg" alt="AI.dro" height="64">
</picture>

DJI Tello を **カメラ映像 × 音声指示** でマルチモーダル LLM に操縦させる Web アプリです（リポジトリ名は `tello-ai-drone`、Python のパッケージ名は `tello_llm`）。

ブラウザで話しかける（または字で指示する）と、音声認識した指示と機体状態を LLM に送ります。カメラの映像を見るかは LLM が決め、見たいと答えた時だけ Tello の最新カメラフレームを付けて聞き直します。LLM が返した構造化コマンドは、Python 側で安全範囲に制限してから実行します。

「赤い箱に近づいて」のような接近の指示では、LLM は**最初の 1 回だけ**目標の枠を決めます。その後は ONNX Runtime の追尾ループが映像を 20〜30Hz で追い、rc 指令で連続的に近づいて、停止ラインの手前で止まります（LLM は待ちません）。

```
ブラウザ (Web Speech API, ja-JP)
   │  POST /api/instruct  {"text": "赤い箱に近づいて"}
   ▼
Flask ── llm_snapshot() ──▶ 機体状態（+ LLM が見たい時だけ最新フレーム (JPEG)）
   │
   ├─▶ LLM (OpenAI 互換 API)  →  {"look", "thought", "reply", "commands": [...]}
   │      look: true なら、最新フレームを付けて聞き直す
   │
   └─▶ DroneController.execute()  …  検証・クランプ・最大 3 ステップ → Tello (UDP)
          │
          └─ approach_target（目標の枠）→ VisualServo（別スレッド）
                ├ 追尾: MixFormerV2-S（新しいフレームごと）→ P 制御 → rc lr fb ud yaw
                └ 深度: Depth Anything V2 Small（3〜5Hz）→ 近すぎたら停止
   ▲
   └── /ws/telemetry（WebSocket）: 枠・信頼度・到達率・深度 → 画面の映像に重ねて表示
```

仕組みの詳しい説明（モジュール・スレッド・機体との通信・LLM・接近の制御則・安全機構・API・全設定の一覧）は [docs/](docs/README.md) にあります。

## 必要なもの

- Windows（`uv.exe` 同梱）／ Python は uv が用意します（3.14）
- DJI Tello（Tello EDU 含む）
- Chrome または Edge（音声入力に Web Speech API を使用）
- **2 系統のネットワーク**: Tello の Wi-Fi と、LLM API 用のインターネット接続（有線 LAN、2 枚目の Wi-Fi アダプタ、USB テザリングなど）
- 目標への接近を使う場合: 追尾・深度推定の ONNX モデル 2 つ（合わせて約 165 MB。下の手順で取得）。CPU だけで動きます

## セットアップ

```powershell
.\setup-win.bat                 # または: .\uv.exe sync
.\uv.exe run tello-llm-models   # 追尾・深度のモデルを models/ に取得（SHA-256 を確認してから置きます）
```

| ファイル | モデル | 取得元・ライセンス |
| --- | --- | --- |
| `models/mixformerv2_small.onnx` | MixFormerV2-S（単一物体追尾） | [AXERA-TECH/MixFormerV2](https://huggingface.co/AXERA-TECH/MixFormerV2) の ONNX 書き出し（元: [MCG-NJU/MixFormerV2](https://github.com/MCG-NJU/MixFormerV2)、MIT） |
| `models/depth_anything_v2_vits.onnx` | Depth Anything V2 Small（単眼の相対深度） | [fabio-sim/Depth-Anything-ONNX](https://github.com/fabio-sim/Depth-Anything-ONNX) v2.0.0（Apache-2.0） |

モデルが無くてもアプリは起動します（接近だけが使えず、画面にその旨が出ます）。

### 設定（`.env` と `config/`）

秘密の値は `.env`、それ以外の設定はすべて `config/` に書きます（項目ごとの説明・許す範囲は [docs/config.md](docs/config.md)）。

**`.env`（秘密の値だけ）**: `.env.example` を `.env` に写して、次の 2 つを書きます。`config/` には書けません（書くと起動しません）。

| 変数 | 内容 |
| --- | --- |
| `LLM_BASE_URL` | OpenAI 互換 API のエンドポイント |
| `LLM_API_KEY` | API キー |

**`config/`（それ以外のすべて）**: プロジェクトルートにあります。使うモデル（`[llm] model`、いまは `deepseek-v4.1-flash-eco`）、Tello の IP（`[tello] host`）、Web のポート（`[web] port`）、安全の上限（`[safety]`）、追尾・接近の値（`[tracking]` `[depth]`）などです。値を変えたら起動し直してください。項目が無い・型が違う・範囲の外・知らない項目（書き間違い）があると、起動時にすべて並べて止まります。

- 別のファイルを使う時は、環境変数 `TELLO_LLM_CONFIG` にその場所を入れます（相対パスはプロジェクトルートから）。
- 次の 11 個の環境変数は、`config/` の値を一時的に上書きできます（**環境変数 > `.env` > `config/`**）。上書きしている間は、起動時のログに「`WEB_PORT` は環境変数の値を使います（config/app.toml の [web] port より優先）」のように出ます（値は出しません）。ずっと使う値は `config/` に書いてください。

| 環境変数 | 上書きする項目 |
| --- | --- |
| `LLM_MODEL` / `LLM_REASONING_EFFORT` / `LLM_TIMEOUT_S` | `[llm] model` / `reasoning_effort` / `timeout_s` |
| `TELLO_HOST` / `TELLO_LOCAL_IP` | `[tello] host` / `local_ip`（Tello 側 NIC の IP。指定すると UDP をこの IP にバインドします） |
| `WEB_HOST` / `WEB_PORT` | `[web] host` / `port` |
| `TRACKER_MODEL_PATH` / `DEPTH_MODEL_PATH` | `[models] tracker_path` / `depth_path` |
| `ONNX_TRACKER_THREADS` / `ONNX_DEPTH_THREADS` | `[models] tracker_threads` / `depth_threads`（0 = 自動） |

## 起動

```powershell
.\uv.exe run tello-llm
```

ブラウザで <http://localhost:5000> を開きます。Tello が未接続でもサーバーは起動し、映像の欄には「映像なし」と出ます。

1. PC を Tello の Wi-Fi（`TELLO-XXXXXX`）に接続し、右上の **「接続する」** を押す
2. **Space を長押し**して話す（離すと送信）か、**マイクのボタン**で開始・停止する。字の欄が空なら、欄の中でも Space で話せます。字の欄からも送れます
3. AI の返事（読み上げあり）と、実行した操作が「AI の返事」の段に、すべての出来事が「記録」に出ます

指示の例: 「離陸して」「何が見える？」「赤い箱に近づいて」「あの人についてきて」「止まって」「右に 90 度回って」「前に少し進んで」「着陸して」

> 未接続のまま指示を送ると、LLM の判断までを実行し、機体コマンドは「シミュレーション」としてスキップします。LLM の動作確認に使えます。

### 画面

PC の横画面（1280×650 〜 1920×1080）向けの 1 画面です。面は送らず、全部が 1 画面に入ります（送るのは AI の返事と記録の中だけ。スマホの形はありません）。

| 場所 | 内容 |
| --- | --- |
| 上の帯の右 | **接続する**（未接続・通信の途絶・応答なしの時だけ出ます）・**モーターを止める**（モーターの即時停止。確かめてから実行。機体は落ちます） |
| 映像（左の大きな升） | ライブ映像。左上に制御の状態（**待機 / 接近中 / 手動操作中**）。映像が止まった・無い時だけ右上に出ます。接近中は目標の枠と信頼度を重ねて描きます（確かでない間は黄色） |
| その場で停止 / 緊急着陸（映像のすぐ下） | **その場で停止**: 接近・手動の移動・実行待ちの計画を止めてホバリング（着陸しない）。**緊急着陸**（Esc）: 下の「安全機構」。どの画面の大きさでも映像のすぐ下の同じ所にあります |
| 接近の帯（止めるボタンの右） | 接近中の目標・止める所までの到達率（棒と %）・前の様子（前は空いています / 前の物に近づいています / 前の物に近すぎます）。止まった後は、止まった理由 |
| 指示（いちばん下） | マイク・字の欄・送る |
| 機体（右の柱） | 接続・飛行・電池・高さ・温度・飛行時間 |
| AI の返事（右の柱） | 最後の指示・返事・AI の考え・実行した操作。見出しの横の **読み上げ** で、返事の読み上げを入れる・切る |
| 記録（右の柱） | すべての出来事（新しい順）。すべて / 会話 / 操作 / 機体 で絞り込み |
| 表示と安全の決まり（右の柱の下。畳める） | 文字サイズ（標準 / 大）・画面の色（自動 / 明 / 暗）・色合いと、安全の上限の値。表示の設定はブラウザに覚えます |

画面の見た目は [hairline-ui](https://github.com/CHACCHAN/hairline-ui) をこのアプリ用に絞った決まり（プロジェクトのスキル `.claude/skills/aidro-ui`）に従っています（型の表は [docs/ui.md](docs/ui.md)）。

## 目標への接近（視覚追尾）

LLM が使える道具は次の 3 つです（ほかに離陸・着陸・宙返りなど）。

| 道具 | 引数 | 動き |
| --- | --- | --- |
| `approach_target` | `label`、`ymin` `xmin` `ymax` `xmax`（画像の 0〜1000 の座標） | 今の動きを止めてから、その枠を目標にロックし、追尾を**非同期**に始めます（LLM の返事はすぐ返ります）。同じ計画の後ろのステップは実行しません |
| `follow_target` | `approach_target` と同じ | 「ついてきて」に使います。着いても止まらず、目標との距離を保ってついていきます（離れたら進み、近すぎたら下がる）。止まるのは止めてほしいという指示（言い方は問わない）・見失い・上限時間（`[tracking.follow]`） |
| `manual_move` | `direction`（`rotate_cw` `rotate_ccw` `forward` `back` `left` `right` `up` `down`）、`amount`（既定 20° / 30 cm） | 接近中なら接近を解除して rc 0 を送ってから、1 回だけ動きます |
| `stop_action` | なし | その場でホバリング（追尾・手動の移動を止める） |

状態は **待機**（IDLE。rc 0 0 0 0）・**接近中**（TRACKING。rc の P 制御だけで動く。離散の移動コマンドは使わない）・**手動操作中**（MANUAL。終わると待機に戻る）の 3 つです。止めるかどうかは、決まった言葉ではなく AI が発話の意味で決めます（「止まって」「ちょっと待った」「危ない」など）。AI の返事を待つので、すぐに止める時は画面の「その場で停止」か Esc（緊急着陸）を使います。

### 制御（画面 960×720）

- **旋回**: `yaw = 60 × e_x`（上限 50）。`|e_x| < 0.05` は動かない
- **上下**: `|e_y| < 0.15` は動かない（前進中の機首下げで目標が上にずれて見えるため）。外れたら緩やかに直す（上限 20）。20 cm より下・高度上限の 10 cm 手前より上へは動かない
- **前後**: 到達率 40% までは 35、そこから停止ラインまで 12 へ連続的に落とす。加速は毎秒 40 まで、減速はすぐ。目標が横に 0.6 以上ずれている間は、向きを合わせるまで前進しない。深度の結果がまだ無い・古い間も前進しない

### 止まる条件（どれか 1 つで rc 0 を 3 回送り、待機に戻る）

| 条件 | 既定値 | 画面・記録の言葉 |
| --- | --- | --- |
| 枠が停止ラインに達した（幅 または 面積） | 幅 60% / 面積 35% | 「『赤い箱』の手前に着きました」 |
| 枠が接近を始めた時の大きさの何倍かになった（距離が開始時の約 1/5。細い物で停止ラインに届く前にぶつからないため） | 5 倍 | 「…に十分近づいたため止まりました（始めの距離の約 1/5）」 |
| 深度（目標の枠の中央 50% の中央値、または画面中央の近い側）が開始時の何倍かになった | 3.0 倍 | 「前の物に近づきすぎたため止まりました」など（札: 近すぎ） |
| 信頼度 0.35 未満が 15 フレーム続いた | — | 「ターゲット見失いにより停止しました」（札: 見失い） |
| 新しいフレームが 0.5 秒来ない・通信の途絶・着地・電池 10% 未満・60 秒経過・例外 | — | 「映像が途切れたため接近をやめ、ホバリングします」など |
| Web 画面の WebSocket がすべて切れた | — | 「Web 画面との接続が切れたため、接近をやめてホバリングします」 |
| 手動の操作・停止ボタン・「止まって」・緊急着陸 | — | 「…により接近をやめ、ホバリングします」など |

値はすべて `config/approach.toml` の `[tracking]`・`[tracking.stop]`・`[depth]` で変えられます（[docs/config.md](docs/config.md)）。**この機体はクッション付きなので、見失いの判定・電池・高さの下限は「おすすめ」よりゆるめてあります。止まる位置と速さは、深度推定が飛行中に 1 回約 2.3 秒かかるため、おすすめの範囲にしています**（各値の「おすすめ」は設定ファイルのコメントにあります）。実機ではまず広い場所で、`logs/tello-llm.log` の `depth #…: target=… (x1.55)` の行と、止まった距離を見比べて調整してください。単眼深度は相対値なので、照明・床の模様・目標の色で倍率の伸び方が変わります。

## 安全機構

| 機構 | 内容 |
| --- | --- |
| **緊急着陸** | 赤いボタン、または **Esc** キー（入力中でも有効）。追尾を止め、LLM・実行キュー・コマンドロックを通さず、`stop` → `land` を直接送ります。続けて実行予定のコマンドと推論中の計画をすべて破棄し、着陸を確認できるまで `land` を送り直します |
| **その場で停止** | 接近・手動の移動（SDK の `stop`）・実行待ちの計画を止めてホバリングします。着陸はしません |
| **モーター緊急停止** | `emergency` を送ってモーターを即時停止します（**機体は落下します**）。確認ダイアログがあります |
| **追尾のフェイルセーフ** | 見失い・映像の停止・通信の途絶・Web 画面の切断・例外のどれでも rc 0 を送って待機に戻ります。取り消しと rc の送信は同じロックで守り、取り消した後に古い rc が出ることはありません |
| **値のクランプ** | 移動 20〜80 cm、回転 15〜180°。範囲外の値は Python 側で必ず制限します（LLM の出力は信用しません） |
| **ステップ数の制限** | 1 回の指示で実行するのは最大 3 ステップまで。形式が不正なコマンドがあれば、それ以降は実行しません |
| **高度の上限** | `up` は離陸地点から 200 cm を超えないように削ります |
| **バッテリー** | 15% 未満では離陸せず、15% 未満では接近を始めず、50% 未満では宙返りしません |
| **Keep-Alive** | 接続中は無通信が 8 秒続くと `battery?` を送ります。飛行中は Tello の 15 秒自動着陸を防ぎ、地上ではコマンドへの応答が届いているかを確かめます。応答が途絶えると、映像が見えていても接続表示が「応答なし」になります |
| **通信確認・再送** | しばらく応答が無かったときは、機体を動かす前に `command` で通信を確かめます（最大 3 回）。離陸は応答も上昇も無ければ 1 回だけ再送し、応答が欠けても状態パケットの高度で成否を判定します |
| **古い映像の破棄** | 2 秒以上前のフレームは LLM に渡しません（映像なしとして判断させます）。考えている間に 10 秒以上たった時は、いまの映像で目標を探し直してからロックします |
| **二重移動の防止** | 移動コマンド（前進・回転など）は、応答が欠けても再送しません（届いていた場合に 2 回動くため） |
| **終了時** | Ctrl+C でサーバーを止めたとき、飛行中であれば着陸させてから終了します |

これらの値（上は既定値）は `config/drone.toml` の `[safety]` などで決め、環境変数では上書きできません（一覧は [docs/safety.md](docs/safety.md)）。1 指示あたりの合計移動量は最大 240 cm（80 cm × 3）になるので、狭い室内では `[safety] move_max_cm` を下げることを検討してください。

## ネットワークの注意点

- **Windows ファイアウォール**: Tello からの UDP（8889 応答、8890 状態、11111 映像）を受け取れないと、接続できない、またはバッテリー・映像が表示されません。初回起動時の許可ダイアログで「プライベート」「パブリック」両方を許可するか、管理者 PowerShell で次を実行してください。
  ```powershell
  New-NetFirewallRule -DisplayName "Tello UDP" -Direction Inbound -Protocol UDP -LocalPort 8889,8890,11111 -Action Allow
  ```
- **2 系統接続**: Tello 宛て（192.168.10.0/24）は自動的に Tello 側の NIC から送られます。うまくいかない場合は `ipconfig` で Tello 側アダプタの IP（例: `192.168.10.2`）を確認し、`config/drone.toml` の `[tello] local_ip`（一時的なら環境変数 `TELLO_LOCAL_IP`）に設定してください。
- **音声入力**: Web Speech API は `http://localhost` か HTTPS でのみ使えます。また Chrome / Edge の音声認識はクラウドで処理されるため、インターネット接続が必要です。

## 構成

```text
config/             秘密の値以外のすべての設定（llm / drone / approach / models / app の .toml。一覧は docs/config.md）
.env.example            .env（LLM_API_KEY・LLM_BASE_URL）の見本
docs/                   仕組みの説明（入口は docs/README.md）
.claude/skills/aidro-ui/ 画面の見た目と作り方のスキル（撮って測る道具・ロゴの書き出し）
src/tello_llm/
├── main.py         エントリーポイント（create_app / main）・ログ（Loguru）の出し先
├── config.py       .env と config/ を読み、定数名（C.MOVE_MAX_CM など）で渡す
├── config_schema.py config/ の項目・型・範囲・環境変数での上書き・誤りの一覧
├── drone.py        DroneController: 接続・映像受信・Keep-Alive・クランプ・緊急着陸・制御の状態
├── tracking.py     VisualServo: 追尾ループ・深度ワーカー・P 制御・止まる条件
├── vision.py       ONNX Runtime: MixFormerV2-S の追尾、Depth Anything V2 の深度
├── model_fetch.py  モデルの取得（tello-llm-models）
├── llm_agent.py    LLMAgent: プロンプト構築、LLM 呼び出し、JSON + Pydantic 検証、目標の探し直し
├── routes.py       Flask Blueprint（画面・API・MJPEG・WebSocket）とイベントログ
├── templates/index.html
└── static/
    ├── theme.css   hairline-ui のテーマ（色・字・大きさの変数、明暗・色合い）
    ├── ui.css      部品（ボタン・一覧・知らせ・切り替え・映像の升など）
    ├── app.css     画面の並べ方だけ
    ├── app.js      音声認識・API 通信・WebSocket・映像に重ねる枠（間隔・件数は config/app.toml の [ui]）
    ├── brand/      ロゴ（.claude/skills/aidro-ui/scripts/make_brand.py で書き出す）
    └── fonts/      M PLUS 1p（400・500・700。SIL OFL 1.1）
```

### API

| メソッド | パス | 内容 |
| --- | --- | --- |
| GET | `/` | 操作画面 |
| GET | `/video_feed` | MJPEG ライブ映像（`multipart/x-mixed-replace`） |
| GET | `/api/status?after=<id>` | 機体ステータス（`control`・`tracking` を含む）と、`id` より新しいログイベント |
| WS | `/ws/telemetry` | 追尾のテレメトリー（追尾中 15Hz・待機中 2Hz）。`{"type": "stop"}` を送るとその場で停止。すべての接続が切れると、追尾と実行待ちの計画を止めます（1 つも無い間は接近を始めません） |
| POST | `/api/connect` | Tello への接続を開始（非同期） |
| POST | `/api/instruct` | `{"text": "...", "source": "voice"\|"text"}` → LLM で判断して実行 |
| POST | `/api/stop` | その場で停止（追尾の解除・ホバリング） |
| POST | `/api/land` | 緊急着陸 |
| POST | `/api/emergency_stop` | `{"confirm": true}` が必須。モーター即時停止 |

## トラブルシューティング

動作の記録は `logs/tello-llm.log` に残ります（Loguru。場所・大きさの上限・残す数は `config/app.toml` の `[logging]`。中身は指示、LLM の計画と所要時間、機体へ送ったコマンドと応答、実行結果、接近の開始・終了と深度の倍率）。うまくいかなかったときはまずここを確認してください。

| 症状 | 対処 |
| --- | --- |
| 映像は見えるのに、コマンドが機体に届かない（接続表示が「応答なし」、または「応答がありません」で失敗） | 映像とコマンドは別の通信です。① PC と Tello を近づける（USB 接続の Wi-Fi アダプタは電波が弱いことがあります）② Tello の電源が自動で切れていないか確認する（地上で放置すると切れます）③ スマホなど、ほかの端末を Tello の Wi-Fi から外す。それでも直らなければ `logs/tello-llm.log` の `tx` / `->` の行で、どのコマンドに応答が無かったかを確認してください |
| 「接続できない」 | PC が Tello の Wi-Fi に接続されているか、Tello の電源が入っているかを確認します。公式アプリなど、ほかに Tello を使っているアプリは終了してください（UDP 8889 が競合します） |
| 接続できるが電池が `—` / 映像が出ない | ファイアウォールで UDP 8890 / 11111 の受信がブロックされています（上記参照） |
| 「アプリケーション制御ポリシーによってこのファイルがブロックされました」（os error 4551） | Windows のスマート アプリ コントロールが、署名の無い exe を止めています。`.\setup-win.bat` を使ってください（python.org の署名付き Python を `.python\` に置いて使います）。`tello-llm.exe` も止められるので、起動は `.\uv.exe run python -m tello_llm.main`、モデルの取得は `.\uv.exe run python -m tello_llm.model_fetch` にします。前に別の Python で作った `.venv` が残っていたら、消してから `.\setup-win.bat` をやり直します |
| 起動すると「ポート 5000 で、もう AI.dro が動いています」と出て終わる | 別のウィンドウで AI.dro が動いています。そちらを Ctrl+C で止めてから起動します（2 つ同時に動くと、画面の操作がどちらに届くか定まらないため、2 つ目は起動しません） |
| `.env`・`config/` を変えたのに効かない | 設定は起動した時に 1 度だけ読みます。アプリを起動し直してください |
| 「目標への接近は使えません: モデルファイルがありません」 | `.\uv.exe run tello-llm-models` を実行してから、サーバーを起動し直してください |
| 接近がすぐ「見失い」で止まる | 目標が小さすぎる・速く動く・画面の端にある時に起きます。目標が画面の中ほどに大きく映る位置から指示してください。記録の「信頼度」が 50% を下回り続けると止まります |
| 接近が目標のかなり手前で止まる（「近すぎ」） | 深度の倍率が先に伸びています。床の模様や手前の物が画面中央にあると起きます。`config/approach.toml` の `[depth] danger_ratio` を少し上げるか、目標を正面にしてから指示してください |
| 接近中に画面を閉じたら止まった | 仕様です。Web 画面との接続がすべて切れると、接近をやめてホバリングします。画面を開いていない間は、接近を始めません |
| 「LLM API に接続できません」 | インターネット側の接続を確認します。Tello の Wi-Fi だけにつながっているとこの表示になります |
| 音声入力のボタンが押せない | Chrome / Edge を使い、`http://localhost:5000` で開いてください |
