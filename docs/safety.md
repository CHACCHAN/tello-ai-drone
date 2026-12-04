# 安全の仕組み

AI.dro の安全のための仕組みと制限値を 1 か所にまとめる。各行に、何を防ぐか・どこにあるか・値を書く。
値は `config/` で、検証された範囲の中で変えられる（[config.md](config.md#安全に関わる値)）。ここでは Python の定数名と、いまの値を書く。定数ごとの `config/` のキーは、最後の「[設定のキー](#設定のキー)」にある。

考え方は次の 3 つ。

- **LLM の出力は信用しない。** LLM への依頼（プロンプトの安全ルール）とは別に、コードで必ず検証・クランプする。
- **止める操作は、ほかの何も待たない。** 停止・緊急着陸・モーター停止は、LLM の呼び出し・指示の列・コマンドのロックを通らない。
- **迷ったら止まる側に倒す。** 確かでない時は動かず、止まる条件は信頼度に関係なく効かせる。

## LLM の出力に対する制限

| 仕組み | 防ぐ物 | 場所 | 値 |
| --- | --- | --- | --- |
| 形式の検証と、不正な件より後ろの破棄 | 壊れた JSON・知らないツール・途中を抜かした計画 | `llm_agent.parse_plan()` | — |
| 許されたツールだけ | 想定外の SDK コマンド | `llm_agent.Action`・`drone.ALL_ACTIONS`・`sanitize_command()` | — |
| 移動量のクランプ | 大きすぎる・小さすぎる移動 | `sanitize_command()` | `MOVE_MIN_CM` = 20 〜 `MOVE_MAX_CM` = 80 cm |
| 回転量のクランプ | 同上 | `sanitize_command()` | `ROTATE_MIN_DEG` = 15 〜 `ROTATE_MAX_DEG` = 180 度 |
| 量が無い時の既定値 | 「少し」などのあいまいな量 | `sanitize_command()` | `MANUAL_DEFAULT_DEG` = 20 度、`MANUAL_DEFAULT_CM` = 30 cm（古い形式の `up`・`cw` なども同じ） |
| 負の量・0 を断る | 負の量を絶対値にして、頼まれたのと同じ向きに動く | `sanitize_command()` | 0 以下は `rejected`（向きは `direction` で決める） |
| 宙返りの向き | 不正な向き | `sanitize_command()` | `FLIP_DIRECTIONS` = {l, r, f, b}（SDK の決まりなので設定にない） |
| ステップ数の上限 | 1 指示で動きすぎる | `DroneController.execute()` | `MAX_STEPS_PER_INSTRUCTION` = 3（1 指示の合計移動は最大 `MOVE_MAX_CM` × `MAX_STEPS_PER_INSTRUCTION` = 80 × 3 = 240 cm） |
| 失敗の後は実行しない | 前提が崩れたまま次へ進む | `execute()` | `error`・`rejected`・`aborted` の後ろは `skipped` |
| 接近の後は実行しない | 接近と手動の操作が同時に走る | `execute()` | — |
| 接近の枠の検証 | 小さすぎて追えない目標 | `sanitize_command()`・`_start_approach()` | 0〜1000 で幅・高さ 5 以上、ピクセルで短い辺 `TRACK_MIN_BOX_PX` = 16 以上 |
| 指示の長さ | 長すぎる入力 | `routes.instruct()` | `MAX_INSTRUCTION_CHARS` = 300 字 |
| 指示を 1 件ずつ | 計画の混線 | `routes.instruct()` の `instruct_lock` | 処理中は 409 |
| プロンプトの安全ルール | 人に近づく・見えない方向へ進む など | `SYSTEM_PROMPT` | LLM への依頼で、強制ではない（[llm.md](llm.md#システムプロンプトの意図)）。きびしさは `[guard] people`・`obstacles` |

## 機体の様子による制限

| 仕組み | 防ぐ物 | 場所 | 値 |
| --- | --- | --- | --- |
| 高度の上限（`up`） | 高く上がりすぎる | `_run_step()` | `MAX_HEIGHT_CM` = 200 cm（離陸地点から）。残りが `MOVE_MIN_CM` = 20 cm 未満ならスキップ、超える分は削る。高さが分からない時は `up` をスキップ |
| 離陸の電池 | 電池が少ないまま飛ぶ | `_run_step()` | `MIN_BATTERY_TAKEOFF` = 15% 未満で離陸しない |
| 宙返りの電池 | Tello が拒否する・不安定 | `_run_step()` | `MIN_BATTERY_FLIP` = 50% 未満でスキップ |
| 接近を始める電池 | 電池が少ないまま接近する | `_start_approach()` | `TRACK_MIN_BATTERY` = 15% 未満で始めない |
| 接近中の電池 | 接近中に電池が尽きる | `VisualServo._track()` | `TRACK_ABORT_BATTERY` = 10% 未満で止める |
| 地上では動かさない | 地上で移動・回転・宙返り・接近を送る | `_run_step()` | 飛行フラグが無ければスキップ |
| 通信の途絶中は送らない | 届かないコマンドを送り続ける | `_run_step()` | `link` が `lost` なら `error`。`land` だけは応答を待たずに送り、着地を高さで確かめる |
| 離着陸の途中で止めた時の飛行フラグ | `ok` が `stop` への応答で、飛行中かどうかを取り違える | `_check_flight()` | `LAND_CONFIRM_S` = 6.0 秒待ってから、高さで合わせる |
| 接続し直しの失敗で送信を止めない | 飛んでいる機体に Keep-Alive と着陸の指示が届かなくなる | `_connect_worker()` | 一度接続できていれば `connected` に戻す |
| 未接続はシミュレーション | 機体の無い所で送る | `_run_step()` | 機体を動かすステップはスキップ |

## 通信

詳しくは [drone.md](drone.md)。

| 仕組み | 防ぐ物 | 場所 | 値 |
| --- | --- | --- | --- |
| 送信 → 応答待ちの直列化 | 応答の入れ違い（遅れた `87` を `takeoff` の応答と取り違える） | `_cmd_lock`・`_await_reply()` | 制御コマンドは `ok`・`error` 系だけ、問い合わせはそれ以外だけを応答とみなす |
| Keep-Alive | 15 秒無通信の自動着陸。「映像は見えるのに命令が届かない」状態に気付かない | `_keepalive_tick()` | `KEEPALIVE_INTERVAL_S` = 8.0 秒無送信で `battery?`。地上でも送る |
| 動かす前の通信確認 | 届かない状態で動かそうとする | `_handshake()` | `HANDSHAKE_IDLE_S` = 3.0 秒応答が無ければ `command` を `HANDSHAKE_TIMEOUT_S` = 1.5 秒 × `HANDSHAKE_ATTEMPTS` = 3 回 |
| 移動を再送しない | 応答だけ欠けた時に 2 回動く | `_run_step()` → `_send(attempts=1)` | 待ちは `MOVE_TIMEOUT_S` = 12.0 秒 |
| 離陸の再送と高さでの確認 | 離陸コマンドの取りこぼし・応答の取りこぼしで状態を取り違える | `_do_takeoff()` | `TAKEOFF_RESEND_AFTER_S` = 4.0 秒で 1 回だけ再送、`AIRBORNE_HEIGHT_CM` = 15 cm を超えたら浮いた、上昇の後は `TAKEOFF_SETTLE_S` = 6.0 秒で次へ、全体 `TAKEOFF_TIMEOUT_S` = 20.0 秒 |
| 着陸の再送と着地の確認 | 着陸コマンドの取りこぼし | `_do_land()` | `LAND_TIMEOUT_S` ÷ `LAND_ATTEMPTS`（15.0 ÷ 3 = 5.0 秒）× `LAND_ATTEMPTS` = 3 回。応答が無くても、高さ `GROUNDED_HEIGHT_CM` = 5 cm 以下（ToF `GROUNDED_TOF_CM` = 30 cm 以下）なら着地 |
| 状態パケットの途絶の検知 | Wi-Fi が切れたのに気付かない | `_track_link()`・`status()` | `LINK_LOST_AFTER_S` = 3.0 秒 |
| 応答の途絶の検知 | 命令が届いていないのに気付かない | `_note_no_reply()`・`status()` | `NO_REPLY_LIMIT` = 2 回続けて欠けたら `responding` が `false` |
| 受信スレッドを止めない | 一時的なエラーで応答が一切届かなくなる | `_rx_loop()` | — |
| Tello 側 NIC へのバインド | 2 つの経路で違う NIC から送受信する | `_init_udp_transport()` | `[tello] local_ip`（いまは `""` = 全 NIC） |

## 映像の古さ

| 仕組み | 防ぐ物 | 場所 | 値 |
| --- | --- | --- | --- |
| 古い映像を LLM に渡さない | 止まった映像で判断させる | `llm_snapshot()` | `VIDEO_STALE_AFTER_S` = 2.0 秒より古いフレームは渡さない（画像なしで判断させる） |
| 見ていない映像で接近しない | LLM が映像を見ずに当て推量の枠を返す | `LLMAgent.plan()`・`needs_image()` | 映像を見ずに `approach_target`・`follow_target`・`flip` を返したら、その答えを捨てて映像を付けて聞き直す。見なかった計画には画像を渡さない（接近は探し直す） |
| 考えている間に古くなった画像で接近しない | 枠が今の映像と合わない | `_start_approach()` | `APPROACH_SNAPSHOT_MAX_AGE_S` = 10.0 秒を超えたら探し直す |
| 動いた後は探し直す | 離陸・移動の後に古い枠でロックする | `execute()`・`_start_approach()` | 揺れが収まるまで `RELOCATE_SETTLE_S` = 1.0 秒待つ |
| 映像が止まったら接近をやめる | 止まった映像のまま動き続ける | `VisualServo._track()` | `TRACK_FRAME_TIMEOUT_S` = 0.5 秒 |

## 接近

詳しくは [tracking.md](tracking.md)。

| 仕組み | 防ぐ物 | 場所 | 値 |
| --- | --- | --- | --- |
| 停止ライン | 目標にぶつかる | `_track()` | `STOP_WIDTH_RATIO` = 0.6、`STOP_AREA_RATIO` = 0.35 |
| 拡大率の上限 | 細い物に、停止ラインに届く前にぶつかる | `_track()` | `STOP_GROWTH_RATIO` = 5.0 倍（基準は `TRACK_BASELINE_FRAMES` = 5 フレームの中央値と LLM の枠の小さい方） |
| 深度の上限 | 目標や、手前の物に近づきすぎる | `_track()`・`_depth_loop()` | `DEPTH_DANGER_RATIO` = 3.0 倍、画面中央の範囲 `DEPTH_CENTER_REGION` = (0.35, 0.30, 0.65, 0.70) |
| 深度が無い・古い間は前進しない | 前を見ずに進む | `approach_command()` | `DEPTH_STALE_S` = 3.5 秒 |
| 確かでない間は動かない | 違う物を追って動く | `_track()` | `TRACK_SCORE_MIN` = 0.35 未満は rc 0 |
| 見失いで止める | 目標を失ったまま浮き続ける | `_track()` | `TRACK_LOST_FRAMES` = 15 フレーム |
| 基準が決まるまで動かない | 拡大率の安全網が無いまま進む | `_track()` | 確かなフレーム `TRACK_BASELINE_FRAMES` = 5 つ |
| 止まる判定は信頼度に関係なく効かせる | 確かでない間に停止ラインを越える | `_track()` | — |
| 向きが合うまで前進を絞る | 横にずれたまま進む | `approach_command()` | `FB_ALIGN_START` = 0.3 から絞り、`FB_ALIGN_STOP` = 0.6 で 0 |
| 速さの上限と減速 | 速く突っ込む | `approach_command()` | `FB_MAX` = 35、到達率 `FB_SLOW_START` = 0.4 から `FB_MIN` = 12 へ減速、加速は毎秒 `FB_ACCEL_PER_S` = 40.0 まで（減速はすぐ） |
| 上下・旋回の上限 | 急な動き | `approach_command()` | `UD_MAX` = 20、`YAW_MAX` = 50 |
| 高さの床と天井 | 接近中に低く・高くなりすぎる | `approach_command()` | `TRACK_MIN_HEIGHT_CM` = 20 cm 以下では下がらない、`MAX_HEIGHT_CM` − `UD_CEILING_MARGIN_CM` = 200 − 10 = 190 cm 以上では上がらない。高さが分からない間は上下に動かない |
| 時間の上限 | 終わらない接近 | `_track()` | `TRACK_MAX_DURATION_S` = 60.0 秒 |
| 通信・着地・例外で止める | 機体の様子が変わったのに動き続ける | `_track()`・`_loop()`・`_depth_loop()` | — |
| rc の送信と取り消しを同じロックで守る | 取り消した後に古い rc が出る | `VisualServo._rc_lock` | — |
| 止まる時は rc 0 を複数回 | UDP の取りこぼし | `_zero_burst()` | `RC_ZERO_REPEATS` = 3 回、`RC_ZERO_INTERVAL_S` = 0.04 秒おき |
| rc の値を収める | 範囲外の rc | `DroneController._send_rc()` | -100〜100 |
| rc の頻度の上限 | 送りすぎ | `_track()` | 最短 0.8 / `TRACK_RC_MAX_HZ`（30.0）≒ 26.7 ms 間隔 |
| 接近の前の通信確認 | 届かない状態で接近を始める | `_start_approach()` | `_handshake()` |
| 始める直前に止められたら始めない | モデルの読み込み・テンプレート作りの間の停止・緊急操作を見落とす | `VisualServo.start()` の `should_start` | 取り消しと同じロックの中で、エポックと画面を見る |

## 止める手段

| 手段 | 入口 | すること | 場所 |
| --- | --- | --- | --- |
| その場で停止 | 画面のボタン、`POST /api/stop`、WebSocket の `{"type": "stop"}` | 追尾を解除（rc 0 を `RC_ZERO_REPEATS` = 3 回）、手動の移動中なら `stop`、エポック +1 で実行待ち・考え中の計画を破棄。着陸しない | `stop_motion()` |
| 止めてほしい発話 | 「止まって」「ちょっと待った」「危ない」など、言い方は問わない | 決まった言葉ではなく LLM が発話の意味で決める。ふつうは計画の `stop_action`。前の指示を処理中なら、止めるかだけを LLM に聞き、「その場で停止」と同じことをする。LLM の応答を待つので数秒かかる（すぐ止めるなら、ボタンか Esc） | `routes.interrupt()`・`LLMAgent.judge_stop()` |
| `stop_action` | LLM のツール | 追尾を解除してホバリング。計画は破棄しない | `_hover()` |
| 手動の操作 | 移動・回転・離着陸の指示 | 先に追尾を解除して rc 0 を送り、`MANUAL_AFTER_CANCEL_S` = 0.2 秒待ってから送る | `_run_step()` |
| 緊急着陸 | 画面のボタン、Esc キー（字を入れている間も効く）、`POST /api/land` | 追尾の rc を止め、エポック +1、ロックを通さず `stop` → `EMERGENCY_LAND_GAP_S` = 0.1 秒 → `land`。着地を `LAND_CONFIRM_S` = 6.0 秒待ち、だめならロックを取って `land` を送り直す | `emergency_land()`・`_confirm_landed()` |
| モーターの緊急停止 | 画面のボタン（確かめのダイアログつき）、`POST /api/emergency_stop`（`{"confirm": true}` が必須） | 追尾の rc を止め、エポック +1、`emergency` を `EMERGENCY_REPEATS` = 3 回（`EMERGENCY_INTERVAL_S` = 0.03 秒おき）。機体は落ちる | `emergency_stop()` |

## 画面との接続

| 仕組み | 防ぐ物 | 場所 | 値 |
| --- | --- | --- | --- |
| 画面がすべて切れたら接近をやめる | 誰も見ていない所で接近が続く | `routes.telemetry()` の `finally` → `stop_tracking()` | `/ws/telemetry` の数が 0 になった時。エポックも進め、実行待ち・考え中の計画を破棄する |
| 画面が無ければ接近を始めない | 誰も見ていない所で接近が始まる | `_start_approach()`（`watched`） | `/ws/telemetry` の数が 0 なら `error` |
| 読めない文で接続を切らない | 画面の WebSocket が切れて、接近が止まる | `routes._is_stop_message()` | JSON でない・オブジェクトでない文は無視 |
| 応答の無い画面を切る | スリープや回線断の画面を「見ている」と数え続ける | `create_app()` の `SOCK_SERVER_OPTIONS` | ping を `WS_PING_INTERVAL_S` = 5.0 秒ごと。次の ping までに pong が無ければ切る |
| 既定では PC の中だけで待ち受ける | 同じネットワークの他人が操作する | `[web] host` | `127.0.0.1`。Web API に認証は無い |

## 終了時

| 仕組み | 防ぐ物 | 場所 | 値 |
| --- | --- | --- | --- |
| 着陸してから終わる | Ctrl+C で飛んだまま放置する | `main()` → `shutdown()` | 飛行中なら緊急着陸を送り、着地の確認を最大 `LAND_TIMEOUT_S` × 3 = 45.0 秒待つ |
| 2 重起動を避ける | UDP ポートのぶつかり | `app.run(use_reloader=False)` | — |

## 守っていない物

次の物はコードでは防いでいない。飛ばす場所と見張りで補う。

| 物 | 説明 |
| --- | --- |
| 手動の移動の障害物 | `manual_move` の前方の確認は LLM の画像判断だけ。深度で止まるのは接近の間だけ |
| `down` の下限 | 手動の `down` には高さの下限が無い（接近中の `TRACK_MIN_HEIGHT_CM` は rc の上下だけに効く） |
| 水平の範囲 | 場所の範囲（ジオフェンス）は無い。1 指示で最大 240 cm 動く。狭い部屋では `[safety] move_max_cm` を下げる |
| クッション前提の値 | 接近の見失いの判定・電池・高さの下限・向きのずれの許し方は、機体のクッションを前提に「おすすめ」よりゆるめてある（`config/approach.toml` の冒頭）。止まる位置と速さは、ドアへの衝突でおすすめの範囲に戻した。クッションを外すなら残りも戻す |
| 人 | 人を目標にしない・人に近づかないことは LLM への依頼だけ。`[guard] people = "allow"` ではその依頼も無い |
| 深度の正しさ | 単眼の相対深度で、メートルの距離ではない。照明・床・目標の色で倍率の伸び方が変わる |
| 電池切れの着陸 | 電池が減っても、アプリは自分から着陸させない（離陸・接近・宙返りを断るだけ） |
| 通信が切れた時の着陸 | アプリは着陸させない。Tello が 15 秒コマンドを受けないと自分で着陸することに頼る |
| Web API の認証 | 無い。`[web] host` を `0.0.0.0` などにすると、同じネットワークの誰でも操作できる |

## 設定のキー

この文書の値を変える時の `config/` のキー。許す範囲と「安全」の印は [config.md](config.md#項目の一覧) にある。範囲の外の値では起動しない。変えたら、まず広い場所で、低く、人や物から離して確かめる。

| 定数 | キー | いまの値 |
| --- | --- | --- |
| `MOVE_MIN_CM`・`MOVE_MAX_CM` | `[safety] move_min_cm`・`move_max_cm` | 20・80 |
| `ROTATE_MIN_DEG`・`ROTATE_MAX_DEG` | `[safety] rotate_min_deg`・`rotate_max_deg` | 15・180 |
| `MANUAL_DEFAULT_DEG`・`MANUAL_DEFAULT_CM` | `[safety] manual_default_deg`・`manual_default_cm` | 20・30 |
| `MAX_STEPS_PER_INSTRUCTION` | `[safety] max_steps_per_instruction` | 3 |
| `MAX_HEIGHT_CM` | `[safety] max_height_cm` | 200 |
| `MIN_BATTERY_TAKEOFF`・`MIN_BATTERY_FLIP` | `[safety] min_battery_takeoff`・`min_battery_flip` | 15・50 |
| `EMERGENCY_REPEATS`・`EMERGENCY_INTERVAL_S` | `[safety] emergency_repeats`・`emergency_interval_s` | 3・0.03 |
| `EMERGENCY_LAND_GAP_S` | `[safety] emergency_land_gap_s` | 0.1 |
| `RC_ZERO_REPEATS`・`RC_ZERO_INTERVAL_S` | `[safety] rc_zero_repeats`・`rc_zero_interval_s` | 3・0.04 |
| `MAX_INSTRUCTION_CHARS` | `[instruction] max_chars` | 300 |
| `AIRBORNE_HEIGHT_CM` | `[tello] airborne_height_cm` | 15 |
| `GROUNDED_HEIGHT_CM`・`GROUNDED_TOF_CM` | `[tello] grounded_height_cm`・`grounded_tof_cm` | 5・30 |
| `NO_REPLY_LIMIT` | `[tello] no_reply_limit` | 2 |
| `KEEPALIVE_INTERVAL_S` | `[timeouts] keepalive_interval_s` | 8.0（14 まで） |
| `HANDSHAKE_IDLE_S`・`HANDSHAKE_TIMEOUT_S`・`HANDSHAKE_ATTEMPTS` | `[timeouts] handshake_idle_s`・`handshake_timeout_s`・`handshake_attempts` | 3.0・1.5・3 |
| `MOVE_TIMEOUT_S` | `[timeouts] move_timeout_s` | 12.0 |
| `TAKEOFF_TIMEOUT_S`・`TAKEOFF_RESEND_AFTER_S`・`TAKEOFF_SETTLE_S` | `[timeouts] takeoff_timeout_s`・`takeoff_resend_after_s`・`takeoff_settle_s` | 20.0・4.0・6.0 |
| `LAND_TIMEOUT_S`・`LAND_ATTEMPTS`・`LAND_CONFIRM_S` | `[timeouts] land_timeout_s`・`land_attempts`・`land_confirm_s` | 15.0・3・6.0 |
| `LINK_LOST_AFTER_S` | `[timeouts] link_lost_after_s` | 3.0 |
| `MANUAL_AFTER_CANCEL_S` | `[timeouts] manual_after_cancel_s` | 0.2 |
| `VIDEO_STALE_AFTER_S` | `[video] stale_after_s` | 2.0 |
| `TRACK_MIN_BOX_PX` | `[tracking] min_box_px` | 16 |
| `TRACK_MIN_BATTERY`・`TRACK_ABORT_BATTERY` | `[tracking] min_battery`・`abort_battery` | 20・15 |
| `TRACK_MIN_HEIGHT_CM` | `[tracking] min_height_cm` | 40 |
| `TRACK_SCORE_MIN`・`TRACK_LOST_FRAMES` | `[tracking] score_min`・`lost_frames` | 0.5・5 |
| `TRACK_MAX_DURATION_S`・`TRACK_FRAME_TIMEOUT_S` | `[tracking] max_duration_s`・`frame_timeout_s` | 30.0・0.5 |
| `TRACK_RC_MAX_HZ` | `[tracking] rc_max_hz` | 30.0 |
| `TRACK_BASELINE_FRAMES` | `[tracking] baseline_frames` | 5 |
| `APPROACH_SNAPSHOT_MAX_AGE_S`・`RELOCATE_SETTLE_S` | `[tracking] snapshot_max_age_s`・`relocate_settle_s` | 10.0・1.0 |
| `FB_MAX`・`FB_MIN`・`FB_SLOW_START`・`FB_ACCEL_PER_S` | `[tracking.control] fb_max`・`fb_min`・`fb_slow_start`・`fb_accel_per_s` | 35・12・0.4・40.0 |
| `FB_ALIGN_START`・`FB_ALIGN_STOP` | `[tracking.control] fb_align_start`・`fb_align_stop` | 0.3・0.6 |
| `UD_MAX`・`YAW_MAX` | `[tracking.control] ud_max`・`yaw_max` | 20・40 |
| `UD_CEILING_MARGIN_CM` | `[tracking.control] ceiling_margin_cm` | 10 |
| `STOP_WIDTH_RATIO`・`STOP_AREA_RATIO`・`STOP_GROWTH_RATIO` | `[tracking.stop] width_ratio`・`area_ratio`・`growth_ratio` | 0.5・0.25・4.0 |
| `DEPTH_DANGER_RATIO`・`DEPTH_STALE_S`・`DEPTH_CENTER_REGION` | `[depth] danger_ratio`・`stale_s`・`center_region` | 3.0・3.5・[0.35, 0.3, 0.65, 0.7] |
| `WS_PING_INTERVAL_S` | `[web] ws_ping_interval_s` | 5.0 |
| —（`Settings.web_host`） | `[web] host`（環境変数 `WEB_HOST`） | `"127.0.0.1"` |
