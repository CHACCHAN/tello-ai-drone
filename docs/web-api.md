# Web API（routes.py）

[routes.py](../src/tello_llm/routes.py) の Blueprint が持つ HTTP の口と WebSocket、画面が使う JSON の項目、画面との接続が切れた時の動き、画面の機能を書く。
JSON の例の値は例。項目の名前と形はコードのまま。

## 一覧

| メソッド | パス | 内容 | 応答 |
| --- | --- | --- | --- |
| GET | `/` | 操作画面（`index.html`） | HTML |
| GET | `/video_feed` | ライブ映像 | MJPEG |
| GET | `/api/status?after=<id>` | 機体と AI の様子、`id` より新しい記録 | 200 |
| POST | `/api/connect` | Tello への接続を始める（裏で進む） | 202 |
| POST | `/api/instruct` | 指示を LLM で判断して実行する | 200 / 400 / 409 / 502 / 503 |
| POST | `/api/stop` | その場で停止（着陸しない） | 200 |
| POST | `/api/land` | 緊急着陸 | 200 |
| POST | `/api/emergency_stop` | モーターの緊急停止（`{"confirm": true}` が必須） | 200 / 400 |
| WebSocket | `/ws/telemetry` | 追尾のテレメトリー。`{"type": "stop"}` で停止 | — |

`/api/` の下で想定外の例外が出ると、500 で `{"ok": false, "error": "サーバー内部エラーが発生しました"}` を返す（`internal_error()`）。JSON は日本語をそのまま出す（`ensure_ascii` を切ってある）。認証は無い。

## GET /

`index.html` を返す。サーバーは次の値を埋める。

| 値 | 中身 |
| --- | --- |
| `model` | 使っているモデル名（`[llm] model`） |
| `llm_available` | LLM が設定済みか |
| `limits.move` | 「20〜80 cm」（`MOVE_MIN_CM`〜`MOVE_MAX_CM`） |
| `limits.rotate` | 「15〜180°」（`ROTATE_MIN_DEG`〜`ROTATE_MAX_DEG`） |
| `limits.steps` | 3（`MAX_STEPS_PER_INSTRUCTION`） |
| `limits.height` | 200（`MAX_HEIGHT_CM`） |
| `limits.stop_width` | 「画面の 50%」（`STOP_WIDTH_RATIO`） |
| `limits.stop_growth` | 「始めの 5 倍」（`STOP_GROWTH_RATIO`） |
| `limits.instruction_chars` | 300（`MAX_INSTRUCTION_CHARS`、`[instruction] max_chars`）。字の欄の `maxlength` になる。`/api/instruct` も同じ長さで切る |
| `ui_config` | `config/app.toml` の `[ui]` の値と、電池の境目（`config.ui_config()`）。`index.html` が `<script type="application/json" id="ui-config">` に JSON で埋め、`app.js` が起動時に読む |

`ui_config` の中身:

| キー | 定数 | いまの値 | `app.js` での使い道 |
| --- | --- | --- | --- |
| `poll_ms` | `UI_POLL_MS` | 700 | `GET /api/status` を読む間隔（ms） |
| `max_events` | `UI_MAX_EVENTS` | 400 | 手元に残す記録の数 |
| `log_page` | `UI_LOG_PAGE` | 40 | 記録の欄に 1 度に出す数 |
| `last_result_shown_s` | `UI_LAST_RESULT_SHOWN_S` | 180 | 最後の返事を出しておく秒数 |
| `caption_s` | `UI_CAPTION_S` | 7 | 映像に重ねる字幕を出しておく秒数 |
| `reconnect_s` | `UI_RECONNECT_S` | 1.5 | `/ws/telemetry` が切れた時、つなぎ直すまでの秒数 |
| `video_retry_s` | `UI_VIDEO_RETRY_S` | 2 | 映像（`/video_feed`）が読めなくなった時、読み直すまでの秒数 |
| `battery_low_pct` | `TRACK_MIN_BATTERY`（`[tracking] min_battery`） | 20 | 電池がこれ未満で「残り少ない」の札と黄の棒（接近を始められない境目と同じ） |

```json
{"poll_ms": 700, "max_events": 400, "log_page": 40, "last_result_shown_s": 180.0, "caption_s": 7.0, "reconnect_s": 1.5, "video_retry_s": 2.0, "battery_low_pct": 20}
```

値は `config/app.toml` の `[ui]` で変える（[config.md](config.md#ui)）。`log_page` は `max_events` 以下にする決まりがある。

## GET /video_feed

`multipart/x-mixed-replace; boundary=frame` の MJPEG。各部分は `Content-Type: image/jpeg` と `Content-Length` を持つ。キャッシュを止める見出し（`Cache-Control: no-store, no-cache, must-revalidate`、`Pragma: no-cache`）を付ける。

- 新しいフレームごとに 1 枚送る（品質 `STREAM_JPEG_QUALITY` = 80）。同じフレームの JPEG は、見る人が何人でも 1 回だけ作る。
- 映像が無い・`VIDEO_STALE_AFTER_S` = 2.0 秒より古い時は、約 0.5 秒ごとに待機画面（英字の 960×720）を送る（[drone.md](drone.md#映像の受信とデコード)）。
- 見る人が切れても、ほかには何も起きない（接近は止まらない）。

## GET /api/status

画面は `UI_POLL_MS` = 700 ms（`[ui] poll_ms`）ごとに読む。`after` に、手元にある最後の記録の `id` を渡すと、それより新しい記録だけが返る。

```json
{
  "drone": {
    "connection": "connected",
    "error": null,
    "link": "ok",
    "responding": true,
    "flying": true,
    "executing": false,
    "session": 1,
    "battery": 76,
    "height_cm": 110,
    "tof_cm": 118,
    "temperature_c": 64.5,
    "flight_time_s": 42,
    "video": "live",
    "host": "192.168.10.1",
    "control": "tracking",
    "tracking": {
      "active": true,
      "label": "赤い箱",
      "progress": 0.46,
      "last": null
    },
    "tracking_available": true,
    "tracking_unavailable_reason": null
  },
  "agent": {"model": "deepseek-v4.1-flash-eco", "available": true, "busy": false},
  "events": [
    {
      "id": 12,
      "ts": 1764800000.12,
      "kind": "command",
      "message": "目標へ接近（赤い箱）",
      "data": {
        "action": "approach_target",
        "value": "赤い箱",
        "requested": [420, 510, 700, 680],
        "status": "ok",
        "note": "接近を始めました",
        "label": "目標へ接近（赤い箱）"
      }
    }
  ],
  "last_id": 12
}
```

### 機体の様子（drone）

`DroneController.status()` の項目。

| 項目 | 値 | 中身 | 画面で使う |
| --- | --- | --- | --- |
| `connection` | `disconnected` / `connecting` / `connected` / `error` | 接続の状態 | 接続の言葉・接続のボタン・知らせ |
| `error` | 文字列 / `null` | 接続に失敗した時の文 | — |
| `link` | `offline` / `unknown` / `lost` / `ok` | 状態パケットの様子（[drone.md](drone.md#通信途絶と映像の古さの検知)） | 「通信が途絶」と知らせ |
| `responding` | `true` / `false` / `null` | コマンドの応答が届いているか。未接続なら `null` | 「応答なし」と知らせ |
| `flying` | 真偽値 | アプリの飛行フラグ | 飛行の言葉 |
| `executing` | 真偽値 | 計画を実行中 | 飛行の言葉（「実行中」） |
| `session` | 整数 | 接続の番号。接続に成功した時と通信が途絶えた時に増える。変わると LLM の会話の履歴を空にする | — |
| `battery` | 整数 / `null` | 状態パケットの `bat`、無ければ最後の `battery?` | 電池の数と棒 |
| `height_cm` | 整数 / `null` | 状態パケットの `h` | 高さ |
| `tof_cm` | 整数 / `null` | 状態パケットの `tof` | — |
| `temperature_c` | 数 / `null` | `templ` と `temph` の平均 | 温度 |
| `flight_time_s` | 整数 / `null` | 状態パケットの `time` | 飛行時間 |
| `video` | `off` / `stale` / `live` | 映像の様子 | 映像の札・映像を隠す |
| `host` | 文字列 | 機体の IP（`[tello] host`） | — |
| `control` | `idle` / `tracking` / `manual` | 制御の状態 | WebSocket が無い間の制御の札 |
| `tracking` | オブジェクト | `active`・`label`・`progress`（小数 2 桁）・`last`（`label`・`kind`・`message`・`progress`） | WebSocket が無い間の接近の帯 |
| `tracking_available` | 真偽値 | 接近が使えるか | 知らせ・接近の帯 |
| `tracking_unavailable_reason` | 文字列 / `null` | 使えない理由 | 知らせ |

### AI の様子（agent）

| 項目 | 中身 |
| --- | --- |
| `model` | 使っているモデル名（`[llm] model`） |
| `available` | LLM が設定済みか。画面は偽の時「送る」を押せなくし、知らせを出す |
| `busy` | 指示を処理中か（`instruct_lock` が取られている） |

## 記録（イベント）

`EventLog` のリングバッファ（最新 `EVENT_LOG_SIZE` = 400 件、`[web] event_log_size`）の 1 件。

| 項目 | 中身 |
| --- | --- |
| `id` | 通し番号（1 から）。サーバーを起動し直すと 1 に戻る |
| `ts` | UNIX 秒 |
| `kind` | 種類（下の表） |
| `message` | 画面に出す文 |
| `data` | 種類ごとの補足 |

| `kind` | 出す所 | `data` | 画面の言葉 |
| --- | --- | --- | --- |
| `user` | `routes.instruct()` | `source`（`voice` / `text`） | あなた（声）/（入力） |
| `thought` | `routes.instruct()`・操作の後の確認 | `image`（LLM が画像を見たか）。確認の時は `check: true` | AI の考え（見なかった時は「映像を見ずに判断」を添える） |
| `reply` | `routes.instruct()`・操作の後の確認 | 確認の時は `check: true`（画面は「AI の返事」に出して読み上げる） | AI |
| `command` | `DroneController.execute()` | `action`・`value`・`requested`・`status`・`note`・`label` | 操作（`status` が `ok` 以外なら結果の札） |
| `system` | 接続・着陸の確認・接近の到着や解除・探し直しなど | 接近の時は `reason`（止まった理由）・`label`・`progress` | 機体 |
| `warn` | 警告 | 同上 | 注意 |
| `error` | 失敗 | 同上 | 失敗 |
| `emergency` | 緊急着陸・モーター停止 | — | 緊急 |

画面の記録の絞り込みは、会話（`user`・`thought`・`reply`）・操作（`command`）・機体（`system`・`warn`・`error`・`emergency`）。

## POST /api/connect

本文は要らない。接続は `tello-connect` スレッドで進み、すぐに 202 を返す。`started` は、新しく接続を始めたか（すでに接続処理中なら `false`）。

```json
{"ok": true, "started": true, "drone": {"connection": "connecting", "...": "status() と同じ項目"}}
```

接続の結果は `/api/status` の `connection` と記録で分かる（[drone.md](drone.md#接続)）。

## POST /api/instruct

要求:

```json
{"text": "赤い箱に近づいて", "source": "voice"}
```

- `text` は前後の空白を除き、`MAX_INSTRUCTION_CHARS` = 300 字（`[instruction] max_chars`）で切る。
- `source` は `"voice"` の時だけ声、ほかは字として記録する。

成功（200）:

```json
{
  "ok": true,
  "thought": "正面の床に赤い箱が見えます。周りに人はいません。地上にいるので先に離陸します。",
  "reply": "了解、離陸してから赤い箱に近づきます。",
  "used_image": true,
  "results": [
    {"action": "takeoff", "value": null, "requested": null, "status": "ok", "note": "", "label": "離陸"},
    {
      "action": "approach_target",
      "value": "赤い箱",
      "requested": [420, 510, 700, 680],
      "status": "ok",
      "note": "視点が変わったため、いまの映像で目標を探し直しました／接近を始めました",
      "label": "目標へ接近（赤い箱）"
    }
  ],
  "rejected": []
}
```

| 項目 | 中身 |
| --- | --- |
| `thought`・`reply` | LLM の考えと返事 |
| `used_image` | LLM が画像を見たか（映像を見るかは LLM が決める。見なかった時、画面は「映像を見ずに判断」を添える） |
| `results` | ステップごとの `StepResult.to_dict()`。`value` は実行した値（クランプの後。接近は目標の名前、宙返りは向きの 1 文字）、`requested` は LLM が出した値（接近は LLM の枠 `[ymin, xmin, ymax, xmax]`）、`status` は `ok`・`skipped`・`rejected`・`aborted`・`error`、`note` は注記、`label` は画面に出す名前（「前進 50cm」「右回転 20°」など） |
| `rejected` | 形式が不正で捨てたコマンド。`{"command": 元の物, "reason": 理由}` の配列 |

前の指示を処理中に届き、LLM が止めてほしい発話だと判断した時（200。[llm.md](llm.md#止めてほしい発話)）:

```json
{
  "ok": true,
  "reply": "了解、ここで止まります。",
  "thought": "前の指示の処理中に、止めてほしいという発話だと判断したので、止めました。",
  "used_image": false,
  "results": [],
  "rejected": [],
  "stopped": {"ok": true, "message": "接近をやめてホバリングします"}
}
```

失敗:

| HTTP | 本文 | 起きる時 |
| --- | --- | --- |
| 400 | `{"ok": false, "error": "指示が空です"}` | `text` が空 |
| 503 | `{"ok": false, "error": "LLM が設定されていません（.env を確認してください）"}` | LLM が未設定 |
| 409 | `{"ok": false, "error": "前の指示を処理中です。少し待ってからもう一度どうぞ"}` | 前の指示を処理中で、LLM が止めてほしい発話ではないと判断した時 |
| 502 | `{"ok": false, "error": "LLM の応答がタイムアウトしました"}` など | LLM の失敗（[llm.md](llm.md#失敗の文)）。処理中の発話の判断に失敗した時は「止めるかどうかを判断できませんでした: …」 |

応答は計画の実行が終わるまで返らない（離陸の確認や目標の探し直しを含む）。接近は応答の後も続く。

## POST /api/stop

本文は要らない。`DroneController.stop_motion("停止ボタンにより接近をやめ、ホバリングします")` を呼ぶ（[drone.md](drone.md#その場で停止stop_motion)）。

```json
{"ok": true, "message": "接近をやめてホバリングします"}
```

| `message` | 起きる時 |
| --- | --- |
| 「接近をやめてホバリングします」 | 接近中だった |
| 「移動を止めてホバリングします」 | 手動の操作中だった（`stop` を送った） |
| 「ホバリングしています」 | 飛行中で、動いていなかった（rc 0 を送った） |
| 「動いている操作はありません」 | 地上で、動いていなかった |
| 「未接続です。実行予定のコマンドはキャンセルしました。」（`ok` は `false`） | 一度も接続していない |
| 送信の例外の文（`ok` は `false`） | UDP の送信に失敗 |

## POST /api/land

本文は要らない。`DroneController.emergency_land()` を呼ぶ。LLM・指示の処理・コマンドのロックを待たない。

```json
{"ok": true, "message": "着陸命令を送信しました"}
```

一度も接続していなければ `{"ok": false, "message": "未接続です。実行予定のコマンドはキャンセルしました。"}`。着地の確認は裏で続き、結果は記録に出る。

## POST /api/emergency_stop

モーターを即時に止める（機体は落ちる）。誤操作を防ぐため、本文に JSON の `true` の `confirm` が要る（文字列の `"true"` や `1` は通らない）。

```json
{"confirm": true}
```

| HTTP | 本文 |
| --- | --- |
| 200 | `{"ok": true, "message": "モーター停止命令を送信しました"}` |
| 200 | `{"ok": false, "message": "未接続です"}` |
| 400 | `{"ok": false, "message": "confirm: true が必要です"}` |

## WebSocket /ws/telemetry

### 追尾のテレメトリー（`/ws/telemetry`）

サーバーは `DroneController.telemetry()` を送り、画面からの受信を待つ、を繰り返す。待つ時間は、`control` が `idle` 以外なら 1 / `TELEMETRY_HZ_ACTIVE`（15.0）秒、`idle` なら 1 / `TELEMETRY_HZ_IDLE`（2.0）秒（`[web] telemetry_hz_active`・`telemetry_hz_idle`）。画面から何か届くと待ちが早く終わるので、その分だけ多く送る。

接近中:

```json
{
  "control": "tracking",
  "flying": true,
  "servo": {
    "active": true,
    "label": "赤い箱",
    "box": [0.44, 0.40, 0.18, 0.28],
    "score": 0.912,
    "confident": true,
    "progress": 0.463,
    "size_progress": 0.36,
    "growth_progress": 0.463,
    "rc": [0, 33, 0, 4],
    "fps": 28,
    "elapsed_s": 4.2,
    "depth": {
      "status": "clear",
      "target_ratio": 1.42,
      "center_ratio": 1.18,
      "danger_ratio": 2.5,
      "age_s": 0.21,
      "infer_ms": 160
    },
    "stop_line": {"width": 0.5, "area": 0.25, "growth": 4.0},
    "last": null
  },
  "ts": 1764800004.5
}
```

接近していない時:

```json
{
  "control": "idle",
  "flying": true,
  "servo": {
    "active": false,
    "last": {
      "label": "赤い箱",
      "kind": "arrived",
      "message": "「赤い箱」の手前に着きました",
      "progress": 1.004,
      "elapsed_s": 9.8,
      "ago_s": 3.1
    }
  },
  "ts": 1764800017.3
}
```

| 項目 | 中身 | 画面で使う |
| --- | --- | --- |
| `control` | `idle` / `tracking` / `manual` | 制御の札・接近の帯 |
| `flying` | 飛行フラグ | — |
| `ts` | 送った時の UNIX 秒 | — |
| `servo.active` | 接近中か | 枠を描くか |
| `servo.label` | 目標の名前 | 枠の名前・接近の帯 |
| `servo.box` | 枠 `[x, y, w, h]`（画面の幅・高さに対する 0〜1） | 枠の位置 |
| `servo.score` | 信頼度（小数 3 桁） | 枠の名前の横の % |
| `servo.confident` | 信頼度が `TRACK_SCORE_MIN` = 0.35 以上か | 枠の色・「見失いかけ」 |
| `servo.progress` | 到達率（3 つの大きい方） | 接近の帯の % と棒 |
| `servo.size_progress`・`servo.growth_progress` | 大きさ・拡大率の到達率 | — |
| `servo.mode` | `approach`（接近）/ `follow`（追従） | 制御の札（接近中・追従中）、追従の時は棒と % を出さない |
| `servo.closeness`・`servo.ttc_s` | 停止ラインに対する近さ（1 で停止ラインの距離）・いまの近づき方で停止ラインに着くまでの秒数（離れている時は `null`） | — |
| `servo.rc` | 最後に計算した rc `[lr, fb, ud, yaw]`（確かでない時は 0） | — |
| `servo.fps` | 直近 1 秒の追尾の回数（最大 60） | — |
| `servo.elapsed_s` | 始めてからの秒 | — |
| `servo.depth.status` | `measuring`（まだ結果が無い）/ `stale`（`DEPTH_STALE_S` = 3.5 秒より古い）/ `clear` / `near` / `danger` | 前の様子の言葉 |
| `servo.depth.target_ratio`・`center_ratio` | 目標・画面中央の倍率（直近 2 回の平均、小数 2 桁） | — |
| `servo.depth.danger_ratio` | `DEPTH_DANGER_RATIO` = 3.0 | — |
| `servo.depth.age_s`・`infer_ms` | 最後の深度の結果が届いてからの秒数・推論時間（ms） | — |
| `servo.stop_line` | `STOP_WIDTH_RATIO`・`STOP_AREA_RATIO`・`STOP_GROWTH_RATIO` | — |
| `servo.last` | 最後の接近の結果。`kind`（`arrived`・`depth`・`lost`・`video`・`link`・`landed`・`battery`・`timeout`・`error`・`cancelled`・`emergency`）・`message`・`progress`・`elapsed_s`・`ago_s`（何秒前） | 止まった理由（`UI_LAST_RESULT_SHOWN_S` = 180 秒まで） |

`depth.status` は、目標と画面中央の倍率の大きい方 `r` から `d = (r − 1) / (DEPTH_DANGER_RATIO − 1)` を出し、`d` が 1 以上で `danger`、`DEPTH_NEAR_PROGRESS` = 0.6（`[depth] near_progress`）以上（いまの値では倍率 1.9 以上）で `near`、それ未満で `clear`。`near_progress` は画面の表示だけに使い、止まる判定には使わない。

### 画面から送る物

```json
{"type": "stop"}
```

受け取ると `stop_motion("停止ボタンにより接近をやめ、ホバリングします")` を呼ぶ（`POST /api/stop` と同じ）。いまの `app.js` はこれを使わず、結果を一時の知らせに出せる `POST /api/stop` を使う。JSON でない文や、オブジェクトでない JSON・`type` が `stop` でない JSON は無視する（`_is_stop_message()`。接続は切らない）。

## 見張りが切れた時

`/ws/telemetry` につながっている画面を「見張り」と数える。接続した時に 1 増やし、切れた時（`finally`）に 1 減らす。

1. 数が 0 になったら、`DroneController.stop_tracking("Web 画面との接続が切れたため、接近をやめてホバリングします")` を呼ぶ。
2. エポックを進め、実行待ち・考え中の計画を破棄する（取り消したステップは「操作画面との接続切れによりキャンセルされました」）。
3. 接近中なら、`VisualServo.cancel(level="warn")` で接近をやめ、rc 0 を `RC_ZERO_REPEATS` = 3 回送り、記録に注意として出す。

| 起きること | 起きないこと |
| --- | --- |
| 接近をやめてホバリング | 送り済みの手動の移動の取り消し |
| 記録に注意 | |
| 実行待ち・考え中の計画の破棄（エポック +1） | |
| | 着陸 |
| | 画面がつながり直した時の接近の再開 |

切れたことに気付くまでの時間:

| 切れ方 | 気付くまで |
| --- | --- |
| タブを閉じた・再読み込み | すぐ（ブラウザが閉じる知らせを送る） |
| スリープ・回線断 | サーバーは `WS_PING_INTERVAL_S` = 5.0 秒（`[web] ws_ping_interval_s`）ごとに ping を送り（`SOCK_SERVER_OPTIONS` の `ping_interval`）、次の ping の時までに pong が無ければ切る。最長でおよそその 2 倍（いまは約 10 秒） |

- 画面を 2 つ以上開いていれば、1 つが切れても接近は続く。
- 画面は切れると `[ui] reconnect_s` = 1.5 秒後につなぎ直す。
- `/video_feed` と `/api/status` の読みが止まっても、接近には関係しない。
- 見張りが 0 の時は、接近を始めない（`/api/instruct` は `execute(…, watched=…)` に「見張りが 1 つ以上か」を渡す）。ステップは `error`「操作画面との接続が無いため接近を始めません（画面を開いたまま指示してください）」。画面を開かずに API だけで使う時も同じ。

## 画面の機能

PC の横画面の 1 面だけ（面は送らない）。ここでは機能だけを書く。並べ方と見た目の決まりは [ui.md](ui.md)。

| 機能 | 中身 | 使う API |
| --- | --- | --- |
| ライブ映像 | MJPEG を表示する。読めなくなったら `[ui] video_retry_s` = 2 秒後、サーバーが戻った時にも読み直す。映像が無い時は隠す | `/video_feed` |
| 目標の枠 | 接近中、canvas に枠と「名前  信頼度 %」を描く。確かでない間は色を変える | `/ws/telemetry` |
| 映像の札 | 制御の状態（待機・接近中・手動操作中）。映像が止まった・無い時だけ映像の様子 | `/ws/telemetry`・`/api/status` |
| 考え中・字幕 | 指示を送ってから返事までの表示。返事は映像の上に `[ui] caption_s` = 7 秒出す | `/api/instruct` |
| 接近の帯 | 接近中は目標の名前・到達率（% と棒）・前の様子・見失いかけ。止まった後は理由と経過秒（`[ui] last_result_shown_s` = 180 秒まで）。何も無い時は例の文、使えない時はその旨 | `/ws/telemetry`（無い間は `/api/status`） |
| 指示 | 字の欄（`limits.instruction_chars` = 300 字まで）・送る。マイクのボタンで開始と停止、Space を長押しする間だけ聞く（字の欄の外、または欄が空の時。送った後は欄から抜けるので、続けて Space で話せる）。認識の途中の文も欄に出し、聞き取れたら自動で送る（`ja-JP`）。409 は注意、ほかの失敗は失敗の一時の知らせ | `/api/instruct` |
| AI の返事 | 指示・返事・考え（映像を見ずに判断した時はその旨）・実行した操作と結果。開き直した時は記録から最後の返事を出す。見出しの横の「読み上げ」で返事の読み上げを入れる・切る（ブラウザに覚える） | `/api/instruct`・`/api/status` |
| 機体 | 接続・飛行・電池（棒。`battery_low_pct` = 15% 未満で「残り少ない」。境目は `[tracking] min_battery`）・高さ・温度・飛行時間 | `/api/status` |
| 記録 | 新しい順に `[ui] log_page` = 40 件ずつ（「前の記録を見る」で足す）。絞り込み（すべて・会話・操作・機体）。画面は最新 `[ui] max_events` = 400 件を持つ | `/api/status` |
| 知らせ | サーバーにつながらない・通信の途絶・応答なし・接続できない・AI が未設定・接近が使えない・音声入力が使えない | `/api/status` |
| 接続のボタン | 上の帯の右。未接続・通信の途絶・応答なしの時だけ出す | `/api/connect` |
| その場で停止 | 押した結果を一時の知らせに出す | `/api/stop` |
| 緊急着陸 | ボタンと Esc キー（字を入れている間も効く。音声認識と読み上げも止める） | `/api/land` |
| モーターの緊急停止 | 上の帯の右の「モーターを止める」。確かめのダイアログの後に送る | `/api/emergency_stop` |
| 表示の設定 | 文字サイズ（標準・大）・画面の色（自動・明・暗）・色合い（茶・紺・紫・灰）。右の柱の下の畳める段（表示と安全の決まり）。読み上げ・段を開いたかと一緒にブラウザに覚える | — |
| 安全の決まり | 移動・回転・ステップ数・高さの上限・接近を止める幅と大きさ・使う AI のモデル | `/`（サーバーが埋める） |

様子の言葉は `app.js` の `WORDS` にまとめてある（[ui.md](ui.md#様子の言葉appjs-の-words)）。
