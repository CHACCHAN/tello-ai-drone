# 機体との通信（drone.py）

[drone.py](../src/tello_llm/drone.py) の `DroneController` が、Tello とのやり取りをすべて受け持つ。ここでは、UDP の通信、接続、Keep-Alive、離着陸の確かめ、コマンドの直列化と計画の取り消し、緊急操作、途絶の検知を書く。
LLM の出力の検証とクランプは [llm.md](llm.md#クランプsanitize_command)、接近は [tracking.md](tracking.md) にある。値は `config/` で設定する（[config.md](config.md)）。ここでは Python の定数名といまの値を書く。待ち時間と回数の `config/` のキーは「[タイムアウトと待ち時間の一覧](#タイムアウトと待ち時間の一覧)」に、安全の値のキーは [safety.md](safety.md) に並べた。

`DroneController` は機体が未接続でも全部のメソッドを安全に呼べる。未接続の時、機体を動かすステップは「シミュレーション」としてスキップする。

## Tello SDK の通信

### ポート

ポートの番号は djitellopy の定数を使う。

| ポート | 向き | 中身 | 受け取る所 |
| --- | --- | --- | --- |
| 8889（`Tello.CONTROL_UDP_PORT`） | PC → Tello | SDK コマンドと rc 指令 | — |
| 8889 | Tello → PC | コマンドへの応答（`ok`・`error …`・`87` など） | `tello-cmd-rx` スレッド → `drones[ip]["responses"]` |
| 8890（`Tello.STATE_UDP_PORT`） | Tello → PC | 状態パケット | `tello-state-rx` スレッド → `drones[ip]["state"]` |
| 11111（`Tello.VS_UDP_PORT`） | Tello → PC | H.264 の映像 | `tello-video` スレッド（PyAV） |

### UDP ソケットの差し替え

djitellopy は最初の `Tello()` で `0.0.0.0:8889` にソケットを作り、自分の受信スレッドを始める。`_init_udp_transport()` はその前に次をする。

1. `_bind_udp()` で 8889 と 8890 のソケットを作る。`[tello] local_ip` に IP があればその IP に、空なら全インターフェースにバインドする（[overview.md](overview.md#tello-側の-nic-にバインドする)）。
2. djitellopy のモジュール変数 `client_socket` を 8889 のソケットに差し替える。
3. 受信スレッド `_rx_loop()` を 2 本始め、`threads_initialized` を立てる（djitellopy は自分のスレッドを作らない）。

`_rx_loop()` は djitellopy の受信ループと同じ役目だが、一時的なエラーで止まらない。

- `ConnectionResetError`（直前の送り先が ICMP port unreachable を返しただけ）は無視して続ける。
- ほかの `OSError` は、ソケットが閉じられていれば終わり、そうでなければ記録して 0.05 秒待って続ける（警告のログは最初の 5 回と 100 回ごと）。
- 受信バッファは 4096 バイト。送り元が `[tello] host` 以外のパケットは捨てる。

### コマンドと応答

送信 → 応答待ちは、すべて `_cmd_lock` を持って行う（rc 指令と緊急用の送信を除く）。

| 関数 | すること |
| --- | --- |
| `_transmit(command, clear=True)` | 応答の列を空にしてから（前のコマンドへの遅れた応答を捨てる）送る。`_last_tx` を今にする |
| `_await_reply(command, deadline, control)` | 期限まで 0.02 秒ごとに応答の列を見る。`_is_control_reply()` の結果が `control` と合う物だけを応答として受け取り、合わない物は「別コマンドへの遅れた応答」としてログに残して捨てる |
| `_send(command, timeout, attempts=1)` | 制御コマンドを送り `ok` を待つ。応答が無い時だけ再送する。`ok` 以外の応答（`error` など）は機体に届いた証拠なので再送せず `DroneError`（「Tello が '…' を拒否しました（…）」） |
| `_query(command)` | 問い合わせ（`battery?`）。`QUERY_TIMEOUT_S` = 3.0 秒待つ。再送しない |
| `_send_raw(command)` | 応答を待たずに送る。ロックを取らない（緊急用）。`_last_tx` を今にする |
| `_send_rc(lr, fb, ud, yaw)` | `rc a b c d` を送る。各値を整数にして -100〜100 に収める。ロックを取らず、`_last_tx` も進めない（追尾中も Keep-Alive の問い合わせを続けるため）。ログは値が変わった時だけ |

制御コマンドへの応答とみなすのは、`ok`・`error…`・`unknown command…`・`out of range…`・`forced stop…`（大文字小文字を区別しない）。それ以外（`87` など）は問い合わせの応答とみなす。

こう分けるのは、djitellopy の `send_command_with_return` が「最初に届いた物」を応答とみなすため。例えば前の `battery?` への遅れた `87` を、`takeoff` の応答と取り違える。

応答を受けると `_note_reply()` が `_last_reply_at` を今にし、応答の欠けた回数を 0 に戻す（`NO_REPLY_LIMIT` = 2 回以上欠けた後なら記録に「Tello のコマンド応答が戻りました」）。応答が無いと `_note_no_reply()` が回数を 1 増やす。この回数が `NO_REPLY_LIMIT` = 2 以上の間、`status()` の `responding` は `false` になる。

### 状態パケット

Tello は UDP 8890 に `h:…;tof:…;bat:…;` の形の文字列を送り続ける。`Tello.parse_state()` が dict にし、パケットごとに新しい dict を `drones[ip]["state"]` に置く。使う項目は次の通り。

| 項目 | 意味 | 使う所 |
| --- | --- | --- |
| `h` | 離陸地点からの高さ（cm） | `height_cm`、離陸の確認、着地の確認、`up` の高度上限、接近中の上下の制限 |
| `tof` | ToF センサーの距離（cm） | `tof_cm`、着地の確認 |
| `bat` | 電池（%） | `battery`（無ければ最後の `battery?` の値） |
| `templ`・`temph` | 温度の下限・上限 | 平均を `temperature_c` |
| `time` | 飛行時間（秒） | `flight_time_s` |

新しさは監視スレッドの `_track_link()`（0.25 秒ごと）が見る。dict が前と別の物になっていたら、新しいパケットが来たとして `_state_at` を今にする。`_state_fresh()` は、`_state_at` があり、`LINK_LOST_AFTER_S` = 3.0 秒以内なら真。

### 映像の受信とデコード

`_VideoReceiver`（`tello-video` スレッド）は、`udp://@{[tello] local_ip または 0.0.0.0}:11111` を PyAV（`av.open`）で開く。

- 開く待ちは `CONNECT_TIMEOUT_S` = 5.0 秒、受信が途切れてから諦めるまでは `VIDEO_READ_TIMEOUT_S` = 2.0 秒。
- `container.demux(video=0)` のパケットを `decode()` する。デコードできないパケット（`FFmpegError`）は捨て、次のキーフレームを待つ。
- フレームを BGR の配列にして `_on_frame()` に渡す。
- どんな例外でも、閉じて `VIDEO_REOPEN_WAIT_S` = 0.5 秒待って開き直す。`stop()` されるまで続ける。

`_on_frame()` は `_frame_cond` の中で、最新フレーム・通し番号 `_frame_seq`・受信時刻 `_frame_at` を置き換え、`notify_all()` する。フレームの列は持たず、最新の 1 枚だけを持つ。

最新フレームは 3 か所で使う。

| 使う所 | 関数 | 内容 |
| --- | --- | --- |
| 画面の映像（MJPEG） | `next_stream_jpeg(last_seq, timeout=0.5)` | 新しいフレームを最大 0.5 秒待つ。`VIDEO_STALE_AFTER_S` = 2.0 秒以内のフレームなら、品質 `STREAM_JPEG_QUALITY` = 80 の JPEG にする。同じフレームは見る人が何人でも 1 回だけ JPEG にする。古ければ待機画面 |
| LLM | `llm_snapshot()` | `VIDEO_STALE_AFTER_S` = 2.0 秒以内のフレームを、幅 `LLM_IMAGE_WIDTH` = 640 に縮め（縦横比はそのまま、`INTER_AREA`）、品質 `LLM_IMAGE_JPEG_QUALITY` = 75 の JPEG にする。元の大きさのフレームも一緒に返す（追尾の初期化に使う）。古ければ画像なし |
| 追尾ループ | `_wait_frame(last_seq, timeout)` | 新しいフレームを待ち、番号・フレーム・受信時刻を返す |

待機画面は `_render_placeholder()` が作る 960×720 の画像（品質 70 の JPEG）。`cv2.putText` は日本語を描けないので英字だけ。同じ見出しなら 1 秒に 1 回だけ作り直す（右下の時刻のため）。

| 接続の状態 | 見出し |
| --- | --- |
| `connecting` | CONNECTING... |
| `connected`（一度はフレームが来た） | VIDEO SIGNAL LOST |
| `connected`（まだフレームが来ていない） | WAITING FOR VIDEO |
| `error` | CONNECTION FAILED |
| `disconnected` | NO SIGNAL |

## 接続

`connect()` は、すでに接続処理中なら `False` を返す。そうでなければ状態を `connecting` にし、`tello-connect` スレッドで `_connect_steps()` を始めて `True` を返す（`POST /api/connect` は 202 で即座に返る）。

```mermaid
sequenceDiagram
    participant C as tello-connect
    participant T as Tello
    C->>C: 記録「Tello に接続しています…」
    opt 最初の 1 回
        C->>C: _init_udp_transport()・Tello(host)
    end
    C->>T: command（CONNECT_TIMEOUT_S 5.0 秒 × CONNECT_ATTEMPTS 2 回）
    T-->>C: ok
    C->>C: 状態パケットを最大 STATE_WAIT_S 3.0 秒待つ（来なければ警告）
    C->>T: streamon（5.0 秒 × 2 回、失敗は警告だけ）
    C->>T: battery?（QUERY_TIMEOUT_S 3.0 秒、失敗は無視）
    C->>C: 映像の受信を始める・状態を connected に
    C->>C: 記録「Tello に接続しました（バッテリー N%）」
```

- `command` は Tello を SDK モードにする。`CONNECT_ATTEMPTS` = 2 回とも応答が無ければ失敗。
- 状態パケットが `STATE_WAIT_S` = 3.0 秒来なければ「機体の状態パケット (UDP 8890) が届きません。Windows ファイアウォールで Python の受信が許可されているか確認してください。」を警告で出し、そのまま続ける。
- djitellopy 自身の警告は `Tello.LOGGER` を ERROR にして抑える（このクラスが日本語で知らせるため、二重に出さない）。
- どこかで例外が出たら、状態を `error` にし、記録に「接続に失敗しました: …  PC が Tello の Wi-Fi に接続されているか確認してください。」を出す。ただし接続し直し（下）の失敗では `connected` に戻す。想定外の例外はトレースバックをログに残し、文に「（内部エラー）」を付ける。

接続済みでもう一度 `connect()` を呼ぶと、ソケットは作り直さず、`command` から先をやり直す。その間の状態は `connecting` で、接近は「通信が途絶えた」で止まる。一度でも接続できていれば（`_linked`）、その間も Keep-Alive と指示のステップは機体へ送る（飛行中に 15 秒途切れると Tello は自動で着陸するため）。接続し直しに失敗した時は、状態を `error` にせず `connected` に戻し、記録に「接続し直せませんでした: …  機体との通信は引き続き確かめます。」を出す（`error` にすると Keep-Alive と指示が止まり、飛んでいる機体に着陸の指示も送れなくなる。通信の様子は `link`・`responding` で分かる）。

## Keep-Alive

Tello は 15 秒間コマンドが届かないと自動で着陸する（`config/drone.toml` の `[timeouts] keepalive_interval_s` の注記。このため `keepalive_interval_s` は 14 秒までしか書けない。[config.md](config.md#timeouts)）。監視スレッドの `_keepalive_tick()` が 0.25 秒ごとに次を見る。

1. 接続済みで、最後の送信（`_last_tx`）から `KEEPALIVE_INTERVAL_S` = 8.0 秒以上経っている。
2. `_cmd_lock` を待たずに取れる（取れなければ、別のコマンドを実行中 = 通信が続いているので何もしない）。
3. `battery?` を送り、値を `_battery_query` に置く。

地上でも送る。飛行中は自動着陸を防ぎ、地上では「映像は見えるのに命令が届かない」状態を、指示を出す前に見つけるため。

`battery?` に応答が無かった時、応答の欠けた回数がちょうど 1（飛行中）または `NO_REPLY_LIMIT` = 2（地上）になった所で 1 度だけ警告を出す。

| 機体 | 警告の文 |
| --- | --- |
| 飛行中 | 「Tello がコマンドに応答していません。飛行中の場合、Tello は 15 秒間コマンドが届かないと自動で着陸します。」 |
| 地上 | 「Tello がコマンドに応答していません。Wi-Fi の電波状況と、機体の電源（地上で放置すると自動で切れます）を確認してください。」 |

`_send_rc()` は `_last_tx` を進めないので、接近中も `KEEPALIVE_INTERVAL_S` = 8.0 秒ごとに `battery?` が出て、応答の有無を確かめ続ける。

## 動かす前の通信確認（ハンドシェイク）

`_handshake()` は、手動の操作と接近の開始の前に、`_cmd_lock` の中で呼ぶ。

- 最後に応答を受けてから `HANDSHAKE_IDLE_S` = 3.0 秒以内なら何もしない。
- それより長ければ `command` を送る（`HANDSHAKE_TIMEOUT_S` = 1.5 秒 × `HANDSHAKE_ATTEMPTS` = 3 回）。`command` は何度送っても無害。
- `HANDSHAKE_ATTEMPTS` = 3 回とも応答が無ければ「Tello がコマンドに応答しないため送信を中止しました。Wi-Fi の電波状況と機体の電源を確認してください」で、そのステップは失敗になる。

Keep-Alive の応答は約 `KEEPALIVE_INTERVAL_S` = 8.0 秒ごとなので、新しい指示の最初のステップでは、たいていハンドシェイクが 1 往復入る。

## 送信と再送の決まり

| コマンド | 関数 | 1 回の待ち | 送る回数 | 理由 |
| --- | --- | --- | --- | --- |
| `command`（接続） | `_connect_steps()` | `CONNECT_TIMEOUT_S` = 5.0 秒 | `CONNECT_ATTEMPTS` = 2 | 何度送っても無害 |
| `streamon` | `_connect_steps()` | `CONNECT_TIMEOUT_S` = 5.0 秒 | `CONNECT_ATTEMPTS` = 2 | 何度送っても無害 |
| `command`（ハンドシェイク） | `_handshake()` | `HANDSHAKE_TIMEOUT_S` = 1.5 秒 | `HANDSHAKE_ATTEMPTS` = 3 | 何度送っても無害 |
| `battery?` | `_query()` | `QUERY_TIMEOUT_S` = 3.0 秒 | 1 | 次の Keep-Alive で送り直す |
| `takeoff` | `_do_takeoff()` | 全体で `TAKEOFF_TIMEOUT_S` = 20.0 秒 | 1、条件つきでもう 1 | 離陸中の再送は機体に無視されるだけ |
| `land`（指示） | `_do_land()` | `LAND_TIMEOUT_S` ÷ `LAND_ATTEMPTS`（15.0 ÷ 3 = 5.0 秒） | `LAND_ATTEMPTS` = 3 | 着陸は繰り返しても安全 |
| `land`（緊急着陸の後） | `_confirm_landed()` | 1 回 `LAND_TIMEOUT_S` ÷ `LAND_ATTEMPTS` = 5.0 秒 | 飛行中なら `LAND_ATTEMPTS` = 3、そうでなければ 1 | 同上 |
| 移動・回転・宙返り | `_run_step()` → `_send()` | `MOVE_TIMEOUT_S` = 12.0 秒 | 1 | 応答だけ欠けた時に再送すると 2 回動く |
| `stop`（停止） | `stop_motion()` | 待たない | 1 | — |
| `stop` → `land`（緊急着陸） | `emergency_land()` | 待たない | 各 1（間に `EMERGENCY_LAND_GAP_S` = 0.1 秒） | 確認は `_confirm_landed()` |
| `emergency` | `emergency_stop()` | 待たない | `EMERGENCY_REPEATS` = 3（間に `EMERGENCY_INTERVAL_S` = 0.03 秒） | UDP の取りこぼし |
| `rc 0 0 0 0` | `VisualServo._zero_burst()` | 待たない | `RC_ZERO_REPEATS` = 3（間に `RC_ZERO_INTERVAL_S` = 0.04 秒） | UDP の取りこぼし |

## 離陸の確かめと再送

`_do_takeoff()` は、`ok` の応答に加えて、状態パケットの高さでも離陸を判定する。応答だけが欠けても状態を取り違えないため。

```mermaid
flowchart TD
    Start["takeoff を送る"] --> Wait["応答を 0.2 秒待つ"]
    Wait --> Air{"高さ h が AIRBORNE_HEIGHT_CM = 15 を超えた？<br/>（初めて）"}
    Air -->|はい| Settle["期限を 今 + TAKEOFF_SETTLE_S = 6.0 秒 に縮める"]
    Air -->|いいえ| Reply
    Settle --> Reply{"応答は？"}
    Reply -->|ok| Ok["成功（再送していたら TAKEOFF_SECOND_REPLY_S = 1.0 秒待って 2 つ目の応答を捨てる）"]
    Reply -->|ok 以外・まだ浮いていない| Refuse["失敗: 離陸を拒否しました"]
    Reply -->|ok 以外・浮いている| Wait
    Reply -->|無し| Deadline{"期限を過ぎた？"}
    Deadline -->|はい・浮いている| OkHeight["成功: 高度から離陸を確認"]
    Deadline -->|はい・浮いていない| Timeout["失敗: TAKEOFF_TIMEOUT_S = 20 秒以内に応答がありません"]
    Deadline -->|いいえ| Resend{"まだ再送していない・浮いていない・<br/>TAKEOFF_RESEND_AFTER_S = 4.0 秒経った・状態パケットが新しい？"}
    Resend -->|はい| Again["警告を出して takeoff をもう一度送る"] --> Wait
    Resend -->|いいえ| Wait
```

- 再送は `TAKEOFF_RESEND_AFTER_S` = 4.0 秒経っても応答も上昇も無い時の 1 回だけ。状態パケットが新しい（`_state_fresh()`）ことを条件にする。状態パケットが来ていなければ「上がっていない」と言えないので、再送しない。
- 再送の時は記録に「離陸コマンドが届いていない可能性があるため、もう一度送ります」を出す。再送では応答の列を空にしない（1 回目への応答も受け取る）。
- 浮いた後の `ok` 以外の応答は、再送した分への応答として無視する。
- 浮いたのに `ok` が来ない時は、上昇を確かめてから最大 `TAKEOFF_SETTLE_S` = 6.0 秒で次へ進む。15 秒の自動着陸より前に、次のコマンドを送れるようにするため。

離陸が成功すると、`_run_step()` が飛行フラグ `_flying` を立て、切り替えた時刻 `_flight_changed_at` を記録する。

`_run_step()` は、飛行フラグが立っていれば `takeoff` を「すでに飛行中です」でスキップする。状態パケットは応答より少し遅れ、着陸の直後はまだ高さが残るので、ここでは高さを見ない。

## 着陸

`_do_land()` は `land` を `LAND_TIMEOUT_S` ÷ `LAND_ATTEMPTS`（15.0 ÷ 3 = 5.0 秒）ずつ、`LAND_ATTEMPTS` = 3 回まで送る。全部応答が無い時、`_is_grounded()` が真なら「応答は届きませんでしたが、着地を確認しました」で成功にする。

`_is_grounded()` は、状態パケットが新しく、`h` が `GROUNDED_HEIGHT_CM` = 5 cm 以下で、`tof` が無いか `GROUNDED_TOF_CM` = 30 cm 以下の時に真。`_is_airborne()` は、状態パケットが新しく、`h` が `AIRBORNE_HEIGHT_CM` = 15 cm を超えている時に真。

`_run_step()` は、次の 3 つがそろった時だけ `land` を「すでに着陸しています」でスキップする。飛行フラグだけでは決めない（離陸の応答が欠けていても機体は浮いているかもしれないため）。

- 飛行フラグが立っていない。
- 飛行フラグを最後に切り替えてから `STATE_CATCHUP_S` = 2.0 秒を超えている（離着陸の直後は状態パケットが追いついていない）。
- `_is_grounded()` が真。

## タイムアウトと待ち時間の一覧

値は `config/` で変える（[config.md](config.md#timeouts)）。「キー」の列が `config/` の場所。

| 定数 | キー | 値 | 使う所 |
| --- | --- | --- | --- |
| `CONNECT_TIMEOUT_S` | `[timeouts] connect_timeout_s` | 5.0 秒 | 接続の `command`・`streamon`、映像を開く待ち |
| `CONNECT_ATTEMPTS` | `[timeouts] connect_attempts` | 2 | 接続の `command`・`streamon` を送る回数 |
| `STATE_WAIT_S` | `[timeouts] state_wait_s` | 3.0 秒 | 接続の時に状態パケットを待つ |
| `QUERY_TIMEOUT_S` | `[timeouts] query_timeout_s` | 3.0 秒 | `battery?` |
| `MOVE_TIMEOUT_S` | `[timeouts] move_timeout_s` | 12.0 秒 | 移動・回転・宙返りの応答 |
| `TAKEOFF_TIMEOUT_S` | `[timeouts] takeoff_timeout_s` | 20.0 秒 | 離陸の全体 |
| `TAKEOFF_RESEND_AFTER_S` | `[timeouts] takeoff_resend_after_s` | 4.0 秒 | 離陸の再送までの待ち |
| `TAKEOFF_SETTLE_S` | `[timeouts] takeoff_settle_s` | 6.0 秒 | 上昇を確かめた後に `ok` を待つ上限 |
| `TAKEOFF_SECOND_REPLY_S` | `[timeouts] takeoff_second_reply_s` | 1.0 秒 | 再送した時、2 つ目の応答を待って捨てる |
| `LAND_TIMEOUT_S` | `[timeouts] land_timeout_s` | 15.0 秒 | 着陸。`_do_land()` は ÷ `LAND_ATTEMPTS` ずつ。`_cmd_lock` を待つ上限は × 2 = 30.0 秒、終了時に着地の確認を待つ上限は × 3 = 45.0 秒 |
| `LAND_ATTEMPTS` | `[timeouts] land_attempts` | 3 | `land` を送る回数 |
| `LAND_CONFIRM_S` | `[timeouts] land_confirm_s` | 6.0 秒 | 緊急着陸の後、`land` を送り直す前に着地を待つ |
| `LAND_RETRY_WAIT_S` | `[timeouts] land_retry_wait_s` | 0.5 秒 | 着地の確認で `land` を送り直す間 |
| `STATE_CATCHUP_S` | `[timeouts] state_catchup_s` | 2.0 秒 | 離着陸の直後、`land` をスキップしない間 |
| `MANUAL_AFTER_CANCEL_S` | `[timeouts] manual_after_cancel_s` | 0.2 秒 | 接近を解除してから手動の操作を送るまで |
| `HANDSHAKE_IDLE_S` | `[timeouts] handshake_idle_s` | 3.0 秒 | これより長く応答が無ければハンドシェイク |
| `HANDSHAKE_TIMEOUT_S` | `[timeouts] handshake_timeout_s` | 1.5 秒 | ハンドシェイク 1 回の待ち |
| `HANDSHAKE_ATTEMPTS` | `[timeouts] handshake_attempts` | 3 | ハンドシェイクの回数 |
| `KEEPALIVE_INTERVAL_S` | `[timeouts] keepalive_interval_s` | 8.0 秒 | 無送信がこれを超えたら `battery?` |
| `LINK_LOST_AFTER_S` | `[timeouts] link_lost_after_s` | 3.0 秒 | 状態パケットがこれだけ来なければ途絶 |
| `VIDEO_STALE_AFTER_S` | `[video] stale_after_s` | 2.0 秒 | フレームがこれより古ければ映像なし |
| `VIDEO_READ_TIMEOUT_S` | `[video] read_timeout_s` | 2.0 秒 | 映像の受信が途切れてから諦めるまで |
| `VIDEO_REOPEN_WAIT_S` | `[video] reopen_wait_s` | 0.5 秒 | 映像を開き直すまでの待ち |
| `NO_REPLY_LIMIT` | `[tello] no_reply_limit` | 2 | 応答の欠けがこの回数で「応答なし」 |

設定にしていない待ちもある。監視スレッド `_monitor_loop()` の周期 0.25 秒、応答を見に行く間隔 0.02 秒、着地の確認で高さを見る間隔 0.2 秒など。これらは判定の秒数（上の設定）を測る刻みなので、コードに置いてある。

## コマンドの直列化と計画の取り消し

### `execute()`

`execute(commands, epoch, snapshot=…, relocate=…, watched=…)` は、LLM の計画のステップを順に処理する。処理中は `_executing` を立てる（`status()` の `executing`）。`watched` は、いま操作画面（WebSocket）が開いているか。Web 画面から呼ぶ時だけ渡し、開いていなければ接近を始めない（[tracking.md](tracking.md#接近の始め方)）。

| 条件（上から順に見る） | 結果 | 文 |
| --- | --- | --- |
| `MAX_STEPS_PER_INSTRUCTION` = 3 を超えた分（4 つ目以降） | `skipped` | 「1 回の指示で実行できるのは 3 ステップまでです」 |
| `sanitize_command()` が `ValueError` | `rejected` | 例外の文 |
| エポックが変わった | `aborted` | 「{止めた理由}によりキャンセルされました」（理由は下の「エポック」の表） |
| 前のステップが `error`・`rejected`・`aborted` | `skipped` | 「前のステップが失敗したため実行しません」 |
| 前のステップで接近を始めた（追尾ループが動き出した。「すでに目標の手前にいます」で始めなかった時は当たらない） | `skipped` | 「目標への接近を始めたため実行しません（次の指示を待ちます）」 |
| ほか | `_run_step()` の結果 | — |

- `skipped` は後ろを止めない（例: すでに飛行中の `takeoff` を飛ばして、次の移動へ進む）。
- 成功したステップが `MOTION_ACTIONS`（離着陸・移動・回転・宙返り）なら「動いた」と覚え、後ろの `approach_target` には LLM が見た画像を渡さない（視点が変わったので探し直す）。
- ステップごとに記録へ「command」を出す（`data` は `StepResult.to_dict()`）。

### `_run_step()`

| 順 | 見る物 | 結果 |
| --- | --- | --- |
| 1 | `none` | `ok`「移動なし」 |
| 2 | `stop_action` | `ok`。`_hover()`（後述）の結果 |
| 3 | 一度も接続できていない | `skipped`「未接続のため実行しません（シミュレーション）」 |
| 4 | `status()` の `link` が `lost` | `land` なら `_land_blind()`: 応答を待たずに `land` を生で送り、着地は `_confirm_landed()` で確かめて `ok`「通信が途絶えているため、応答を待たずに着陸命令を送りました（着地は機体の高さで確かめます）」。ほかは `error`「機体との通信が途絶しているため中止しました」 |
| 5 | `approach_target` | 飛行中でなければ `skipped`、そうでなければ `_start_approach()`（[tracking.md](tracking.md#接近の始め方)） |
| 6 | `takeoff` | 飛行中なら `skipped`、電池が `MIN_BATTERY_TAKEOFF` = 15% 未満なら `error` |
| 6 | `land` | 前節の 3 条件がそろえば `skipped` |
| 6 | 移動・回転・宙返り | 飛行中でなければ `skipped`。宙返りは電池 `MIN_BATTERY_FLIP` = 50% 未満で `skipped`。`up` は高さが分からなければ `skipped`「高さが分からないため上昇しません（機体の状態パケットが届いていません）」、分かれば高度上限で削る（[safety.md](safety.md)） |
| 7 | 接近中なら | `VisualServo.cancel("手動の操作のため接近をやめました")`（rc 0 を `RC_ZERO_REPEATS` = 3 回）して `MANUAL_AFTER_CANCEL_S` = 0.2 秒待つ |
| 8 | `_cmd_lock` を取る | `LAND_TIMEOUT_S` × 2 = 30.0 秒で取れなければ `error`「機体がビジー状態のため実行できませんでした」（着地を確かめている間なら「着陸を確かめている間は実行できません。…」） |
| 9 | エポック → `_handshake()` → エポック | 変わっていれば `aborted` |
| 10 | `_manual` を立てて送る | `takeoff` は `_do_takeoff()`、`land` は `_do_land()`、ほかは `_send(step.sdk_command, MOVE_TIMEOUT_S)` |
| 11 | `_manual` を下ろし、ロックを放す | — |
| 12 | エポックが変わっていた（送っている間に止められた） | `aborted`「{止めた理由}により中断されました」。飛行フラグはここでは変えない。離着陸なら `_check_flight()` を始める |
| 13 | 成功 | `takeoff`・`land` なら飛行フラグと切り替えた時刻を更新して `ok` |

12 で飛行フラグを変えないのは、送っている間に止められると、受け取った `ok` が `stop` や `land` への応答かもしれないため。離着陸の途中で止めた時は、`tello-flight-check` スレッド（`_check_flight()`）が `LAND_CONFIRM_S` = 6.0 秒待ってから（離陸・着陸を終えるか、止まるのを待つ）、状態パケットの高さで飛行フラグを合わせる（浮いていれば立て、地上なら下ろす。どちらとも分からなければ「離着陸の途中で止めた後の高さが分かりません。機体の様子を確かめてください。」と警告）。緊急着陸の確認が動いている時と、その間にほかの離着陸で飛行フラグが変わった時は、何もしない。緊急着陸の後の飛行フラグは、着地を確かめるスレッド（`_confirm_landed()`）が決める。

### エポック

`_epoch` は次の 4 つで 1 増える（`_bump_epoch(理由)`）。理由は、取り消したステップの文「{理由}によりキャンセルされました」「{理由}により中断されました」に出る。

| 操作 | 関数 | 理由 |
| --- | --- | --- |
| その場で停止（ボタン・WebSocket の `stop`・処理中に届いた止めてほしい発話） | `stop_motion()` | 停止の指示 |
| 緊急着陸 | `emergency_land()` | 緊急着陸 |
| モーターの緊急停止 | `emergency_stop()` | モーターの緊急停止 |
| 操作画面（WebSocket）がすべて閉じた | `stop_tracking()` | 操作画面との接続切れ |

どの操作も、追尾を止める（`cancel()`・`halt_now()`）より先にエポックを進める。始まりかけの接近（モデルの読み込み・テンプレート作りの途中）は、これで始まらない（[tracking.md](tracking.md#接近の始め方)）。

`routes.instruct()` は LLM を呼ぶ前にエポックを読み、`execute()` に渡す。LLM が考えている間にエポックが変わったら、返ってきた計画のステップはすべて `aborted` になる。実行中なら、`_run_step()` はロックを取った後・ハンドシェイクの後・送った後でエポックを見直す。

## 停止と緊急操作

| 操作 | 関数 | 追尾 | 計画 | 送る物 | 着陸 |
| --- | --- | --- | --- | --- | --- |
| その場で停止 | `stop_motion()` | `cancel()`（rc 0 を `RC_ZERO_REPEATS` = 3 回） | 破棄（エポック +1） | 手動の操作中なら `stop`、そうでなく飛行中なら rc 0 を 1 回 | しない |
| `stop_action`（LLM のツール） | `_hover()` | `cancel()` | 破棄しない | 飛行中なら rc 0 を 1 回 | しない |
| 緊急着陸 | `emergency_land()` | `halt_now()`（rc を止めるだけ） | 破棄（エポック +1） | `stop` → `EMERGENCY_LAND_GAP_S` = 0.1 秒 → `land`（ロックを通さない） | する。着地を確かめる |
| モーターの緊急停止 | `emergency_stop()` | `halt_now()` | 破棄（エポック +1） | `emergency` を `EMERGENCY_REPEATS` = 3 回 | 落下する |

### その場で停止（`stop_motion()`）

1. エポックを 1 増やす（実行待ちの計画と、考え中の計画を破棄する）。
2. 機体のオブジェクトが無ければ（一度も接続していない）、記録に「停止: 機体は未接続です（実行予定のコマンドはキャンセルしました）」を出して `{"ok": false}` を返す。
3. 手動の操作中なら、`stop` を生で送る（SDK 2.0 では移動中でもその場でホバリングする）。追尾も解除する。文は「移動を止めてホバリングします」。
4. そうでなければ `_hover(reason)`。追尾中なら解除して「接近をやめてホバリングします」、飛行中なら rc 0 を 1 回送って「ホバリングしています」、どちらでもなければ「動いている操作はありません」。
5. 追尾の解除でなければ、記録に「停止: {文}」を出す（解除は `cancel()` が記録に出す）。

着陸はしない。

### 緊急着陸（`emergency_land()`）

LLM・指示の列・`_cmd_lock` をすべて通さずに着陸させる。画面の「緊急着陸」ボタンと Esc キー、`POST /api/land`、終了時の `shutdown()` から呼ぶ。

1. エポックを 1 増やす。
2. `VisualServo.halt_now()` で追尾の rc を先に止める。rc 0 も送らず、スレッドの終わりも待たない（この後の `stop` / `land` を rc で上書きさせないため）。
3. 機体のオブジェクトが無ければ、記録に「緊急着陸: 機体は未接続です（実行予定のコマンドはキャンセルしました）」を出して返す。
4. `stop` を送り、`EMERGENCY_LAND_GAP_S` = 0.1 秒待って `land` を送る（`_send_raw()`）。`stop` は SDK 2.0 で移動を止める。非対応の機体では無視される。
5. 記録に「緊急着陸: 実行待ちのコマンドを破棄し、着陸命令を送信しました」を出す。
6. 着地を確かめるスレッド（`_start_landing_guard()`）を始める。すでに動いていれば新しく作らない。

`_confirm_landed()` の流れ:

1. 最大 `LAND_CONFIRM_S` = 6.0 秒、0.2 秒ごとに `_is_grounded()` を見る。着地していれば `_mark_landed()` で終わり。
2. 着地していなければ `_cmd_lock` を取る（`LAND_TIMEOUT_S` × 2 = 30.0 秒で取れなければ「着陸を確認できません（機体がビジー）。必要ならモーター緊急停止を使ってください。」で終わり）。
3. 飛行フラグが立っていれば `LAND_ATTEMPTS` = 3 回、そうでなければ 1 回まで、着地していないか見て `land` を送る（ふつうの着陸と同じく、1 回 `LAND_TIMEOUT_S` ÷ `LAND_ATTEMPTS` = 5.0 秒待つ。失敗したら `LAND_RETRY_WAIT_S` = 0.5 秒待つ）。`ok` が来れば抜ける。ロックを持つのは全部で約 16 秒なので、その間に来た指示はロックの待ち（30.0 秒）の中で順番を待てる。
4. 全部失敗して着地もしていなければ「着陸を確認できませんでした。機体の様子を確認し、必要ならモーター緊急停止を使ってください。」を出して終わる（飛行フラグはそのまま）。
5. それ以外は `_mark_landed()`。飛行フラグを下ろし、記録に「着陸を確認しました」（飛行中だった時）または「機体は地上にいます」を出す。

### モーターの緊急停止（`emergency_stop()`）

モーターを即時に止める最後の手段。機体は落ちる。`POST /api/emergency_stop` は本文に `{"confirm": true}` が無いと 400 を返す。

1. エポックを 1 増やす。
2. `halt_now()` で追尾の rc を止める。
3. `emergency` を `EMERGENCY_INTERVAL_S` = 0.03 秒おきに `EMERGENCY_REPEATS` = 3 回送る（UDP の取りこぼし対策）。
4. 飛行フラグを下ろし、記録に「モーター緊急停止を送信しました」を出す。

### 終了時（`shutdown()`）

1. 追尾を `cancel(None)` で止める。
2. 飛行中なら `emergency_land()` を送り、着地を確かめるスレッドを最大 `LAND_TIMEOUT_S` × 3 = 45.0 秒待つ。
3. 監視スレッドを止め、映像の受信を止める。着地の確認は状態パケットの新しさ（監視スレッドが更新する）を使うので、監視スレッドは最後に止める。

## 通信途絶と映像の古さの検知

`status()` は次の 3 つの項目で、通信と映像の様子を出す。

| 項目 | 値 | 決め方 |
| --- | --- | --- |
| `link` | `offline` | 接続済みでない |
| | `unknown` | 接続済みだが、状態パケットを一度も受けていない |
| | `lost` | 最後の状態パケットから `LINK_LOST_AFTER_S` = 3.0 秒を超えた |
| | `ok` | それ以外 |
| `responding` | `null` | 接続済みでない |
| | `false` | コマンドの応答が `NO_REPLY_LIMIT` = 2 回以上続けて欠けた |
| | `true` | それ以外 |
| `video` | `off` | フレームが一度も来ていない |
| | `stale` | 最後のフレームから `VIDEO_STALE_AFTER_S` = 2.0 秒を超えた |
| | `live` | それ以外 |

状態パケット・コマンドの応答・映像は別の通信なので、それぞれ別に見る。例えば映像が見えていても、コマンドの応答だけが届かないことがある（`responding` が `false`）。

監視スレッドの `_track_link()` は、接続済みで状態パケットが `LINK_LOST_AFTER_S` = 3.0 秒を超えて来ない時に 1 度だけ警告「機体からの状態パケットが途絶えました（Wi-Fi 切断の可能性）」を出し、次のパケットが来たら「機体との通信が回復しました」を出す。

| 検知 | 影響 |
| --- | --- |
| `link` が `lost` | 指示のステップは `error`。`land` だけは応答を待たずに送り、着地を高さで確かめる（緊急着陸も効く）。接近は「通信が途絶えた」で止まる。画面は「通信が途絶」と知らせ |
| `link` が `unknown` | 離陸の再送をしない。着地・離陸の高さの確認が偽になる。高さが分からないので `up` はスキップし、接近中は上下に動かない |
| `responding` が `false` | 画面は「応答なし」と知らせ。Keep-Alive の警告。動かす前のハンドシェイクで失敗しやすい |
| `video` が `stale` / `off` | LLM に画像を渡さない。目標の探し直しができない。接近は新しいフレームが `TRACK_FRAME_TIMEOUT_S` = 0.5 秒来なければ止まる。画面の映像は待機画面になる |

`status()` のほかの項目は [web-api.md](web-api.md#機体の様子drone) にある。
