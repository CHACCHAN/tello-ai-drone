# 動きの決まり（Python 版から引き継ぐ物）

Python 版（コミット c9191e6 まで。リポジトリからは外した）から、Rust 版が引き継ぐ物をここにまとめる。安全の決まり・実機で決めた値・止まる条件と制御則・Tello と LLM とのやり取り・Web API の形。
Rust 版は、ここに書いた点では Python 版と同じに動く。Python 版の作り（スレッド・ロック・設定の分け方・ログ）は引き継がない。
値を変えたら、このファイルと、値を持つ Rust のコードを一緒に直す。

出典の `c9191e6:src/tello_llm/drone.py` は git の履歴の場所で、`git show c9191e6:src/tello_llm/drone.py` で読める。
値は `c9191e6:config/*.toml`（Python 版のコードが読んでいた値）から取った。docs の値と違う所は、最後の「[docs とコードの食い違い](#docs-とコードの食い違い)」に書いた。

- **測り直す**: 追尾のモデル（Python 版は MixFormerV2-S）に合わせた値。Rust 版は追尾を YOLO-World（見つける）と SAM 2.1（マスクで追う）に替えるので、実機で測り直す。
- **GPU で測り直す**: CPU の推論の遅さ（深度 1 回 約 2.3 秒）に合わせた値。GPU で速くなったら測り直す。
- **クッション**: 機体のクッションを前提に、設定ファイルの「おすすめ」よりゆるめた値。クッションを外すなら「おすすめ」に戻す。
- 表の「Rust」の列: もう Rust 版にある値の置き場（`crates/aidro/` から）。空なら、まだ無い（使う所のコードの定数にする）。

## 考え方

- **LLM の出力は信用しない。** プロンプトで頼むのとは別に、コードで必ず確かめ、範囲に収める。
- **止める操作は、ほかの何も待たない。** 停止・緊急着陸・モーター停止は、LLM の返事・指示の列・コマンドのロックを通らない。
- **迷ったら止まる側に倒す。** 確かでない時は動かない。止まる条件は、追尾の確かさに関係なく効かせる。

## 安全の決まり

### LLM の出力を確かめる

出典: `c9191e6:src/tello_llm/drone.py`（`sanitize_command()`・`execute()`）、`c9191e6:src/tello_llm/llm_agent.py`（`parse_plan()`・`needs_image()`）

| 決まり | 中身 |
| --- | --- |
| 知らない操作は断る | `action` は前後の空白を除いて小文字にし、許した名前（[ツール](#返事の形とツール)）だけを通す |
| 不正な件から後ろは捨てる | 1 件の形が不正なら、その件と後ろのすべてを捨てる（途中を抜かすと、意図と違う動きになる） |
| 移動・回転の量を収める | 丸めて 20〜80 cm・15〜180 度に収める。収めたら注記「安全制限: 500cm → 80cm」（元が `"10cm"` でも数だけを書く） |
| 量が無い時 | 移動 30 cm・回転 20 度。注記「量の指定が無いため既定値」 |
| 量の読み方 | 数か、文字列の最初の数（`"30cm"` → 30）。真偽値と `null` は「数値の指定がありません」 |
| 0 以下の量は断る | 絶対値にすると、頼まれたのと同じ向きに動くため。向きは `direction` で決める |
| 1 つの指示は 3 つまで | 4 つ目からは `skipped`。1 つの指示で動くのは最大 80 × 3 = 240 cm |
| 失敗の後は動かない | `error`・`rejected`・`aborted` の後ろは `skipped`（`skipped` は後ろを止めない） |
| 接近を始めたら後ろは動かない | 接近・追従と手動の操作を同時に走らせない |
| 目標の枠 | 0〜1000 に丸めて収め、幅と高さが 5 以上。画素で短い辺が 16 px 以上（**測り直す**）。名前は 40 字まで（無ければ「目標」）。Rust 版は枠が無くてもよい（4 つとも `null`）。1 つでも欠ける・小さすぎる枠は断る |
| 目標の英語の名前（Rust 版で足した） | `query` は要る。前後の空白を除き、空白を 1 つにまとめ、ASCII の字だけ（日本語なら断る）。60 字を超えたら語の切れ目で切る。物体検出（YOLO-World）に渡す |
| 宙返りの向き | 1 文字目（小文字）が `l`・`r`・`f`・`b` のどれか（SDK の決まり。`"left"` → `l`） |
| 指示の長さ | 前後の空白を除き、300 字で切る。空なら 400 |
| 指示は 1 件ずつ | 処理中に来た指示は、止めてほしい発話かだけを聞く（[止めてほしい発話](#止めてほしい発話)）。違えば 409 |
| 見ていない映像で動かない | 映像を見ずに接近・追従・宙返りを返したら、その答えを捨てて、映像を付けて聞き直す |
| 映像が無い時の映像の要る操作（安全ルール 7） | 映像が届いていないのに宙返り・接近・追従を返したら（形が不正で断った物も含む）、同じ計画の操作を全部断る（離陸だけをして浮かない）。`src/llm/mod.rs` `refuse_without_video` |
| 確かめで断った操作だけ | 確かめ（安全ルール 11）で断る操作だけが返ったら、「できました」にせず、断った結果を失敗の説明に回す |

### 機体の様子で断る

出典: `c9191e6:src/tello_llm/drone.py`（`_run_step()`・`_start_approach()`・`_check_flight()`）

| 決まり | 中身 |
| --- | --- |
| 一度もつないでいない | 機体を動かすステップは `skipped`「未接続のため実行しません（シミュレーション）」 |
| 地上では動かさない | 飛行フラグが無ければ、移動・回転・宙返り・接近・追従は `skipped` |
| 離陸 | 飛行中なら `skipped`。電池 15% 未満なら `error` |
| 宙返りの電池 | 50% 未満なら `skipped`（Tello が 50% 未満の flip を断る） |
| 接近・追従の電池 | 始めるのは 15% 以上。途中で 10% 未満になったら止まる |
| 高さの上限（`up`） | 離陸地点から 200 cm。残りが 20 cm 未満なら `skipped`、超える分は削る。高さが分からなければ `skipped` |
| 着陸を省く | 3 つがそろった時だけ「すでに着陸しています」: 飛行フラグが無い・フラグを変えてから 2.0 秒より後・状態パケットで着地（飛行フラグだけでは決めない） |
| 動かす前の通信確認 | 最後の応答から 3.0 秒を超えていたら `command` を送る（[使うコマンド](#使うコマンド)）。だめなら `error`。移動は送り直さない |
| 前のコマンドの終わりを待つ | 最大 30.0 秒（着陸の待ち 15.0 × 2）。過ぎたら `error`「機体がビジー状態のため実行できませんでした」 |
| 接近中の手動の操作 | 先に接近を解いて rc 0 を 3 回送り、0.2 秒待ってから送る |
| 送る途中で止められた | `aborted`。受けた `ok` は `stop` への応答かもしれないので、飛行フラグは変えない。離着陸なら 6.0 秒待ってから高さで合わせる |
| 画面が無ければ始めない | `/ws/telemetry` が 0 本なら、接近・追従は `error` |
| すでに手前（接近だけ） | 枠が停止ライン（幅 0.6 か面積 0.35）以上なら、接近せずに `ok`（後ろのステップは続ける）。追従は始める（下がって距離を取る） |

### 止める手段

出典: `c9191e6:src/tello_llm/drone.py`（`stop_motion()`・`_hover()`・`emergency_land()`・`_confirm_landed()`・`emergency_stop()`）

| 手段 | 入口 | すること | 着陸 |
| --- | --- | --- | --- |
| その場で停止 | 画面のボタン・`POST /api/stop`・WebSocket の `{"type": "stop"}` | 計画を捨てる（エポック +1）。手動の操作中なら `stop` を生で送る。接近中なら解いて rc 0 を 3 回。どちらでもなく飛行中なら rc 0 を 1 回 | しない |
| `stop_action` | LLM のツール | 接近・追従を解いてホバリング。計画は捨てない | しない |
| 止めてほしい発話 | 指示（言い方は問わない） | 処理中なら「その場で停止」と同じ（[止めてほしい発話](#止めてほしい発話)） | しない |
| 緊急着陸 | 画面のボタン・**Esc**（字を入れている間も効く。声の認識と読み上げも止める）・`POST /api/land`・終わる時 | エポック +1、追尾の rc を止める（rc 0 は送らない・待たない。すぐ後の `stop`・`land` を rc で上書きしないため）、ロックを通さず `stop` → 0.1 秒 → `land`、着地を確かめる | する |
| モーターの緊急停止 | 画面のボタン（確かめのダイアログの後）・`POST /api/emergency_stop`（`{"confirm": true}` が要る） | エポック +1、追尾の rc を止める、`emergency` を 0.03 秒おきに 3 回、飛行フラグを下ろす | 落ちる |

- エポックは、考え中・実行待ちの計画を捨てる番号。停止・緊急着陸・モーター停止・画面の切断で 1 増える。追尾を止めるより**先に**増やす（始まりかけの接近も、これで始まらない）。取り消したステップの注記は「{理由}によりキャンセルされました」（理由: 停止の指示・緊急着陸・モーターの緊急停止・操作画面との接続切れ）。
- 着地の確かめ（緊急着陸と、途絶中の `land` の後。同時に 1 本だけ）: 6.0 秒の間、0.2 秒ごとに着地を見る。着地しなければロックを取り（最大 30.0 秒）、飛行中なら `land` を 5.0 秒 × 3 回（地上なら 1 回）、失敗の間は 0.5 秒待つ。だめなら「着陸を確認できませんでした。機体の様子を確認し、必要ならモーター緊急停止を使ってください。」。
- rc の送信と取り消しは同じロックで守る。取り消した後に、古い rc が 1 つも出ない。

### 通信・画面が切れた時と、起動・終わる時

出典: `c9191e6:src/tello_llm/drone.py`（`_track_link()`・`_keepalive_tick()`・`_connect_worker()`・`_land_blind()`・`shutdown()`）、`c9191e6:src/tello_llm/routes.py`（`telemetry()`）、`c9191e6:src/tello_llm/main.py`

| 決まり | 中身 |
| --- | --- |
| 状態パケットが 3.0 秒来ない（`link` = `lost`） | 1 度だけ注意を出し、接続の番号（`session`）を 1 増やす（LLM の会話の記憶を空にする）。ステップは `error`。ただし `land` は応答を待たずに生で送り、着地を高さで確かめる。接近・追従は止まる |
| 応答が 2 回続けて欠けた | `responding` = `false`。Keep-Alive の注意は、飛行中は 1 回目・地上は 2 回目に 1 度だけ |
| つなぎ直しに失敗した | `error` にせず `connected` に戻す（`error` にすると Keep-Alive と指示が止まり、飛んでいる機体に着陸の指示も届かない） |
| 自動で接続し直す（Rust 版で足した） | 「接続する」を押した後は、つながらない（`error`）・状態パケットが 3.0 秒途絶えた時に、前の試しが終わってから 3 秒ごと（`src/tello/mod.rs` `RECONNECT_EVERY`）に接続をやり直す。口（UDP）は手元の IP が変わっていれば開き直す。知らせは、途絶えた 1 回につき始めの 1 度だけ。途絶えた後につながった時は「通信が回復しました」だけ（接続の番号は途絶えた時に進めてある）。自動の試しの失敗は記録に出さない（ログの debug） |
| 通信が切れても着陸させない | Tello が 15 秒コマンドを受けないと自分で着陸するのに頼る |
| 画面がすべて切れたら止まる | `/ws/telemetry` が 0 本になったら、エポック +1 で計画を捨て、接近・追従を解いて rc 0 を 3 回（注意を出す）。着陸はしない。つながり直しても再開しない |
| 応えない画面を切る | ping を 5.0 秒ごと。次の ping までに pong が無ければ切る（スリープ・回線断に最長約 10 秒で気付く） |
| 読めない文で切らない | JSON でない・オブジェクトでない・`type` が `stop` でない文は無視する |
| この PC は http、ほかの PC は HTTPS とパスワード（Rust 版で足した） | この PC の画面は 127.0.0.1 の http（認証なし。Host が localhost・127.0.0.1・[::1] の時だけ答える）。`[web] lan = true` の時だけ、0.0.0.0 のポート + 1 で HTTPS（自己署名の証明書）も待ち受け、起動ごとのパスワード（ターミナルにだけ出す）でログインした画面（cookie `__Host-aidro_session`。12 時間で切れる）だけを通す。入力ミスは IP ごとに 5 回で 60 秒受けない。ログインの POST は 1 KiB・パスワードは 64 字まで。どちらも、Origin がほかのサイトの要求・ほかのサイトからの埋め込み（`Sec-Fetch-Site`）を断る（CSRF・ほかのサイトからの WebSocket・DNS リバインディング）。見るヘッダーが 2 つある・読めない字がある要求も断る |
| 2 重に起動しない | 同じポートで動いていたら止まる（2026-12-04、2 つ同時に動いて、両方が機体に問い合わせを送った） |
| 着陸してから終わる | 飛行中なら緊急着陸を送り、着地の確かめを最大 45.0 秒（着陸の待ち 15.0 × 3）待つ。状態パケットを見る部分は最後に止める |

### コードで守っていない物

出典: `c9191e6:docs/safety.md`（守っていない物）。飛ばす場所と見張りで補う。

- 手動の移動の前の障害物（LLM の画像の判断だけ。深度で止まるのは接近・追従の間だけ）。手動の `down` の下限。場所の範囲（ジオフェンス）。
- 人を目標にしない・人に近づかない（LLM への依頼だけ。いまの `people = "allow"` ではその依頼も無い）。
- 深度の正しさ（単眼の相対深度で、メートルではない。照明・床・目標の色で伸び方が変わる）。電池切れの着陸（離陸・接近・宙返りを断るだけ）。

## 実機で決めた値

### 動きの上限と、止める時の送り方

出典: `c9191e6:config/drone.toml`（[safety]）・`c9191e6:config/llm.toml`（[instruction]）

| 名前 | 値 | 何か・理由 | Rust |
| --- | --- | --- | --- |
| `MOVE_MIN_CM`〜`MOVE_MAX_CM` | 20〜80 cm | 1 回の移動。20 は SDK の下限。80 は室内向け | `src/limits.rs` `MOVE_CM` |
| `ROTATE_MIN_DEG`〜`ROTATE_MAX_DEG` | 15〜180 度 | 1 回の回転 | `src/limits.rs` `ROTATE_DEG` |
| `MAX_STEPS_PER_INSTRUCTION` | 3 | 1 つの指示で実行する数 | `src/limits.rs` `MAX_STEPS` |
| `MAX_HEIGHT_CM` | 200 cm | `up` で超えない高さ（離陸地点から）。接近中の上昇もこの手前で止める | `src/limits.rs` `MAX_HEIGHT_CM` |
| `MIN_BATTERY_TAKEOFF` | 15 % | これ未満で離陸しない | `src/tello/mod.rs` `MIN_BATTERY_TAKEOFF` |
| `MIN_BATTERY_FLIP` | 50 % | これ未満で宙返りしない（Tello が断る） | `src/tello/mod.rs` `MIN_BATTERY_FLIP`・プロンプトの文: `src/llm/prompt.rs` `MIN_BATTERY_FLIP` |
| `MANUAL_DEFAULT_CM`・`MANUAL_DEFAULT_DEG` | 30 cm・20 度 | 「少し」など量が無い時 | `src/llm/plan.rs` `DEFAULT_MOVE_CM`・`DEFAULT_ROTATE_DEG` |
| `EMERGENCY_REPEATS`・`EMERGENCY_INTERVAL_S` | 3 回・0.03 秒おき | `emergency` を続けて送る（UDP の取りこぼし） | `src/tello/mod.rs` `EMERGENCY_REPEATS`・`EMERGENCY_INTERVAL` |
| `EMERGENCY_LAND_GAP_S` | 0.1 秒 | 緊急着陸の `stop` から `land` まで | `src/tello/mod.rs` `EMERGENCY_LAND_GAP` |
| `RC_ZERO_REPEATS`・`RC_ZERO_INTERVAL_S` | 3 回・0.04 秒おき | 止まる時の rc 0（UDP の取りこぼし） | `src/tello/mod.rs` `RC_ZERO_REPEATS`・`RC_ZERO_INTERVAL` |
| `MAX_INSTRUCTION_CHARS` | 300 字 | 指示の長さ | `src/limits.rs` `INSTRUCTION_MAX_CHARS` |
| rc の範囲 | −100〜100 の整数 | SDK の決まり。送る前に収める | `src/tello/protocol.rs` `RC_LIMIT` |

### Tello との待ち時間・回数・判定

出典: `c9191e6:config/drone.toml`（[tello]・[timeouts]）。刻みの値は `c9191e6:src/tello_llm/drone.py`。コマンドごとの待ちと回数（`CONNECT_*`・`QUERY_TIMEOUT_S`・`MOVE_TIMEOUT_S`・`HANDSHAKE_*`）は「[使うコマンド](#使うコマンド)」の表。

| 名前 | 値 | 何か・理由 | Rust（`src/tello/mod.rs`） |
| --- | --- | --- | --- |
| `AIRBORNE_HEIGHT_CM` | 15 cm | 高さ `h` がこれを超えたら浮いている | `AIRBORNE_HEIGHT_CM` |
| `GROUNDED_HEIGHT_CM`・`GROUNDED_TOF_CM` | 5 cm・30 cm | `h` ≦ 5 で、`tof` が無いか ≦ 30 なら着地 | `GROUNDED_HEIGHT_CM`・`GROUNDED_TOF_CM` |
| `NO_REPLY_LIMIT` | 2 回 | 応答がこの回数続けて欠けたら「応答なし」 | `NO_REPLY_LIMIT` |
| `STATE_WAIT_S` | 3.0 秒 | 接続の後、状態パケットを待つ。来なければファイアウォールの注意 | `STATE_WAIT` |
| `TAKEOFF_RESEND_AFTER_S` | 4.0 秒 | 応答も上昇も無いまま過ぎたら、1 回だけ送り直す | `TAKEOFF_RESEND_AFTER` |
| `TAKEOFF_SETTLE_S` | 6.0 秒 | 上昇を確かめてから `ok` を待つ上限。15 秒の自動着陸より前に次へ進む | `TAKEOFF_SETTLE` |
| `TAKEOFF_SECOND_REPLY_S` | 1.0 秒 | 送り直した時、2 つ目の `ok` を待って捨てる | `TAKEOFF_SECOND_REPLY` |
| `LAND_TIMEOUT_S`・`LAND_ATTEMPTS` | 15.0 秒・3 回 | 着陸は 1 回 5.0 秒 × 3 回。ロックを待つ上限（× 2 = 30.0 秒）と終わる時の待ち（× 3 = 45.0 秒）もここから決める | `LAND_TIMEOUT`・`LAND_ATTEMPTS`（`BUSY_WAIT`・`SHUTDOWN_LAND_WAIT`） |
| `LAND_CONFIRM_S` | 6.0 秒 | 緊急着陸の後に着地を待つ。離着陸の途中で止めた後、高さで合わせるまでの待ちも同じ | `LAND_CONFIRM` |
| `LAND_RETRY_WAIT_S` | 0.5 秒 | 着地の確かめで `land` を送り直す間 | `LAND_RETRY_WAIT` |
| `STATE_CATCHUP_S` | 2.0 秒 | 離着陸の直後、状態パケットが追いつくまで `land` を省かない | `STATE_CATCHUP` |
| `KEEPALIVE_INTERVAL_S` | 8.0 秒 | 何も送らない時間がこれを超えたら `battery?`。Tello は 15 秒で自動着陸する（14 秒より短く） | `KEEPALIVE_INTERVAL` |
| `LINK_LOST_AFTER_S` | 3.0 秒 | 状態パケットがこれだけ来なければ途絶。状態パケットの「新しさ」もこれで見る | `LINK_LOST_AFTER` |
| `MANUAL_AFTER_CANCEL_S` | 0.2 秒 | 接近を解いてから手動の操作を送るまで（rc 0 が効くのを待つ） | `MANUAL_AFTER_CANCEL` |
| 見回りの刻み | 0.25 秒 | 途絶と Keep-Alive を見る間隔 | `WATCH_EVERY` |
| 応答・高さを見る刻み | 0.02 秒・0.2 秒 | 応答の列を見る間隔・離陸と着地の高さを見る間隔 | 応答は列に届いた時に受ける（刻みは無い）・`HEIGHT_POLL` |

### 映像

出典: `c9191e6:config/drone.toml`（[video]）・`c9191e6:config/llm.toml`（[llm]）

| 名前 | 値 | 何か・理由 | Rust |
| --- | --- | --- | --- |
| `VIDEO_STALE_AFTER_S` | 2.0 秒 | これより古いフレームは「映像なし」。LLM に渡さない。MJPEG は待機画面 | `src/video/mod.rs` `STALE_AFTER` |
| `VIDEO_READ_TIMEOUT_S`・`VIDEO_REOPEN_WAIT_S` | 2.0 秒・0.5 秒 | 受信が途切れてから諦めるまで・開き直す前の待ち | `src/video/receiver.rs` `READ_TIMEOUT`・`REOPEN_WAIT`（途切れたら組み立てとデコーダーを空にして、次の 1 枚から受け直す） |
| `STREAM_JPEG_QUALITY` | 80 | 画面の MJPEG の品質 | `src/video/mod.rs` `STREAM_JPEG_QUALITY`（1 枚を JPEG にするのは、見る人が何人でも 1 回） |
| `LLM_IMAGE_WIDTH`・`LLM_IMAGE_JPEG_QUALITY` | 640 px・75 | LLM に送る画像（広い時だけ縮める。縦横比は保つ） | `src/video/mod.rs` `LLM_IMAGE_WIDTH`・`LLM_IMAGE_JPEG_QUALITY`（`VideoHub::llm_snapshot()`） |
| 待機画面 | 960×720・品質 70・約 0.5 秒ごと | 映像が無い時の絵 | `src/web/standby.rs`（`W`・`H`・`QUALITY`）。送る間隔は `src/web/mod.rs` `STANDBY_EVERY` = 1 秒（見出しが変わった時はすぐ。様子は `FEED_CHECK_EVERY` = 0.5 秒ごとに見る） |

### 接近と追従

出典: `c9191e6:config/approach.toml`（[tracking]・[tracking.control]・[tracking.follow]・[tracking.stop]・[depth]）。ドアへの衝突（2026-12-04）の後、止まる位置と速さは「おすすめ」の範囲に戻した。

| 名前 | 値 | 何か・理由 | Rust |
| --- | --- | --- | --- |
| `TRACK_SCORE_MIN` | 0.35 | 確かさがこれ未満のフレームでは動かない。**測り直す**。クッション（おすすめ 0.4〜0.6） | `src/approach/servo.rs` `SCORE_MIN` |
| `TRACK_LOST_FRAMES` | 15 フレーム | 確かでないフレームがこれだけ続いたら見失い（30 fps で約 0.5 秒）。**測り直す**。クッション（おすすめ 3〜10） | `src/approach/servo.rs` `LOST_FRAMES` |
| `TRACK_BASELINE_FRAMES` | 5 フレーム | 確かなフレームの枠の中央値を「始めの大きさ」にする。決まるまで動かない | `src/approach/servo.rs` `BASELINE_FRAMES` |
| `STOP_CONFIRM_FRAMES` | 2 フレーム | 着いたと測れた値が続けて何フレームで止まるか（2026-12-04、小さな椅子で、枠が 1 フレーム跳ねて動く前に止まった）。**測り直す** | `src/approach/servo.rs` `CONFIRM_FRAMES` |
| `TRACK_MIN_BOX_PX` | 16 px | 目標の枠の短い辺の下限。**測り直す** | `src/approach/servo.rs` `MIN_BOX_PX` |
| `TRACK_MAX_DURATION_S`・`FOLLOW_MAX_DURATION_S` | 60.0 秒・180.0 秒 | 接近 1 回・追従 1 回の上限 | `src/approach/servo.rs` `APPROACH_MAX`・`FOLLOW_MAX` |
| `TRACK_FRAME_TIMEOUT_S` | 0.5 秒 | 新しいフレームがこれだけ来なければ止まる | `src/approach/servo.rs` `FRAME_TIMEOUT` |
| `TRACK_RC_MAX_HZ` | 30.0 Hz | rc の頻度の上限。間隔は 0.8 / 30 ≒ 26.7 ms 以上（0.8 はフレームの間隔の揺らぎの余裕） | `src/approach/servo.rs` `RC_MIN_GAP`（間隔で持つ） |
| `TRACK_MIN_BATTERY`・`TRACK_ABORT_BATTERY` | 15 %・10 % | 始める下限・途中で止まる下限。クッション（おすすめ 20〜30・15〜20） | `src/limits.rs` `MIN_BATTERY_APPROACH`（始める方。画面の電池の札「少ない」も同じ）・`src/approach/servo.rs` `ABORT_BATTERY` |
| `TRACK_MIN_HEIGHT_CM` | 20 cm | 接近中、これ以下では下がらない。クッション（おすすめ 30〜60） | `src/approach/law.rs` `MIN_HEIGHT_CM` |
| `UD_CEILING_MARGIN_CM` | 10 cm | 接近中、200 − 10 = 190 cm 以上では上がらない | `src/approach/law.rs` `CEILING_MARGIN_CM` |
| `APPROACH_SNAPSHOT_MAX_AGE_S` | 10.0 秒 | LLM が見た画像がこれより古ければ、いまの映像で探し直す | |
| `RELOCATE_SETTLE_S` | 1.0 秒 | 探し直す前・操作の後の確かめの前に、揺れが収まるのを待つ | |
| `YAW_GAIN`・`YAW_MAX`・`YAW_DEADZONE` | 60.0・50・0.05 | 旋回 | `src/approach/law.rs` 同じ名前 |
| `UD_GAIN`・`UD_MAX`・`UD_DEADZONE` | 30.0・20・0.15 | 上下。前進中は機首が下がって目標が上へずれて見えるので、不感帯を狭めすぎない | `src/approach/law.rs` 同じ名前 |
| `FB_MAX`・`FB_MIN` | 35・12 | 接近の前の速さの上限・止まる手前の這う速さ。深度が遅く（1 回 約 2.3 秒）、速いと近さに気づく前に進みすぎる | `src/approach/law.rs` 同じ名前 |
| `FB_ACCEL_PER_S` | 40.0 / 秒 | 前の速さを上げる速さの上限。0 から 35 まで約 0.9 秒。減速と停止はすぐ | `src/approach/law.rs` 同じ名前 |
| `FB_ALIGN_START`・`FB_ALIGN_STOP` | 0.3・0.6 | 横のずれがこれを超えたら前進を絞る・止める。クッション（おすすめ 0.1〜0.2・0.3〜0.4） | `src/approach/law.rs` 同じ名前 |
| `CONTROL_MODE` | `"distance"` | 前後の速さの決め方（追従はいつも `"distance"`） | 持ってこない（いつも `"distance"`） |
| `DISTANCE_GAIN` | 50.0 | 残りの距離の比の対数 1 あたりの rc。残りが停止ラインの距離の 2 倍で約 35、1.4 倍で約 17 | `src/approach/law.rs` 同じ名前 |
| `TTC_S` | 1.5 秒 | いまの近づき方で止まる所に着くまでが、これより短くならないよう絞る（慣性で行き過ぎない） | `src/approach/law.rs` 同じ名前 |
| `RATE_WINDOW_S` | 0.6 秒 | 近づく速さを測る幅（短いと速く気づくが揺れる） | `src/approach/servo.rs` `RATE_WINDOW` |
| `FB_SLOW_START` | 0.4 | `"progress"`（前の作り）だけで使う減速の始まり | 持ってこない（`"progress"` の作りごと） |
| `FOLLOW_HOLD`・`FOLLOW_DEADBAND` | 0.7・0.1 | 追従で保つ近さ（停止ラインの距離の約 1.4 倍）・その前後 約 ±10% は動かない | `src/approach/law.rs` 同じ名前 |
| `FOLLOW_FB_MAX`・`FOLLOW_BACK_MAX` | 50・15 | 追従の前・後ろの速さの上限。前は歩く人に追いつくため速く、後ろは見えないので遅く | `src/approach/law.rs` 同じ名前 |
| `FOLLOW_RECHECK_S`・`FOLLOW_RECHECK_IOU`・`FOLLOW_RECHECK_MISSES` | 6.0 秒・0.3・2 回 | 追従中の LLM の見直し（2026-12-04、人の追従が 40 秒ほど別の物を追っていた） | `src/pilot/approach.rs` `FOLLOW_RECHECK`・`FOLLOW_RECHECK_IOU`・`FOLLOW_RECHECK_MISSES`（LLM ではなく YOLO-World で見る。下の「追従中の見直し」） |
| `STOP_WIDTH_RATIO`・`STOP_AREA_RATIO` | 0.6・0.35 | 停止ライン（枠の幅が画面の 60%・面積が 35%） | `src/limits.rs` 同じ名前 |
| `STOP_GROWTH_RATIO` | 5.0 倍 | 枠（幅か高さ）が始めの 5 倍で止まる。細い物（柱・脚）のための安全網。シミュレーターで決めた値 | `src/limits.rs` `STOP_GROWTH_RATIO` |
| `DEPTH_DANGER_RATIO` | 3.0 倍 | 逆深度が始めの 3.0 倍（距離が始めの約 3 割）で止まる。シミュレーターで決めた値 | `src/approach/depth.rs` `DANGER_RATIO` |
| `DEPTH_STALE_S` | 3.5 秒 | 最後の深度の結果からこれを超えたら前進しない。深度 1 回 約 2.3 秒の 1.5 倍。**GPU で測り直す** | `src/approach/depth.rs` `STALE` |
| `DEPTH_MAX_HZ` | 5.0 Hz | 深度の頻度の上限。**GPU で測り直す** | |
| `DEPTH_CENTER_REGION` | x 0.35〜0.65・y 0.30〜0.70 | 前の物を見る、画面中央の範囲 | `src/vision/depth.rs` `CENTER_REGION` |
| `DEPTH_NEAR_PROGRESS` | 0.6 | 画面に「前の物に近づいています」を出す境目（止まる判定には使わない） | `src/approach/depth.rs` `NEAR_PROGRESS` |
| `TRACKER_UPDATE_INTERVAL`・`TRACKER_UPDATE_MIN_SCORE` | 25 フレーム・0.5 | MixFormerV2-S の見本の入れ替え。モデルを替えたら要らない | |

### LLM と画面

出典: `c9191e6:config/llm.toml`（[llm]・[guard]）・`c9191e6:config/app.toml`（[web]・[ui]）・`c9191e6:src/tello_llm/llm_agent.py`（`CAMERA_HFOV_DEG`）

| 名前 | 値 | 何か・理由 | Rust |
| --- | --- | --- | --- |
| `[llm] model` | `"gpt-6-luna"` | 画像を入力できるモデル。Rust 版の CLI では空（`""`）なら CLI の既定 | `defaults/config.toml` `[llm] model` |
| `[llm] backend`（Rust 版で足した） | `"api"` | LLM の呼び方: `api`（OpenAI 互換・`.env`）・`claude`・`codex`・`antigravity`（使う人がログインした CLI）。[rust-port.md](rust-port.md#llm-の呼び方) | `defaults/config.toml` `[llm] backend`・`src/config.rs` `Backend` |
| `temperature` | 0.3 | 返事のばらつき | `src/llm/api.rs` `TEMPERATURE`（API だけ） |
| `max_tokens`・`max_tokens_reasoning` | 1500・6000 | 推論の深さを渡す時は 6000（推論のトークンも含む。high で 800 超を確かめた） | `src/llm/api.rs` `MAX_TOKENS`・`MAX_TOKENS_REASONING` |
| `reasoning_effort` | `"none"` | 空でないので API に渡り、上限は 6000 になる | `src/llm/api.rs` `REASONING_EFFORT`。CLI は `low`（codex・agy。claude は渡さない） |
| `timeout_s`・`max_retries` | 45.0 秒・1 回 | 最悪でタイムアウトの約 2 倍待つ | `src/llm/api.rs` `TIMEOUT`・`MAX_RETRIES`。CLI は 60 秒（agy 90 秒）・やり直さない（`src/llm/cli/mod.rs` `Tool::timeout()`） |
| `history_turns`・`verify_rounds` | 4 往復・2 回 | 会話の記憶・操作の後の確かめの上限 | `src/llm/memory.rs` `HISTORY_TURNS`・`src/llm/mod.rs` `VERIFY_ROUNDS` |
| `[guard] people`・`obstacles`・`cushion` | `"allow"`・`"loose"`・`true` | プロンプトの安全ルールのきびしさ。クッション付きの機体に合わせた | `src/llm/prompt.rs` `SYSTEM`（この 3 つの文に固定。設定にしない） |
| `CAMERA_HFOV_DEG` | 70 度 | 水平の画角。DJI の 82.6° は対角なので、4:3 の水平は 2·atan(tan(41.3°) × 4/5) ≒ 70° | `src/llm/prompt.rs` `CAMERA_HFOV_DEG` |
| `[tello] host`・`[web] port` | 192.168.10.1・5000 | 機体の IP・画面のポート | `defaults/config.toml` |
| `[gpu] name`（Rust 版で足した） | `""` | 推論に使う GPU の名前。空なら、いちばん速い GPU（DXGI の速さ優先の順）。内蔵と外付けの GPU がある PC で選ぶ（`aidro --setup`）。名前の GPU が無ければ、いちばん速い物にしてログで知らせる | `defaults/config.toml` `[gpu]`・`src/system/mod.rs` `Machine::choose()` |
| `[web] host` | 127.0.0.1 | 待ち受け。Rust 版は設定にしない（この PC は 127.0.0.1、ほかの PC からは `[web] lan` で HTTPS） | `src/web/mod.rs` `HOST` |
| `[web] lan`（Rust 版で足した） | `false` | ほかの PC（同じ LAN）からも開く。HTTPS のポートは `[web] port` + 1。証明書は置き場の `tls/`（IP が変わった時だけ作り直す） | `defaults/config.toml`・`src/web/lan.rs` |
| `WS_PING_INTERVAL_S` | 5.0 秒 | 応えない画面を切る | `src/web/mod.rs` `WS_PING_EVERY` |
| `TELEMETRY_HZ_ACTIVE`・`TELEMETRY_HZ_IDLE` | 15.0 Hz・2.0 Hz | `/ws/telemetry` を送る頻度（`idle` 以外・`idle`） | `src/web/mod.rs` `TELEMETRY_ACTIVE_EVERY`・`TELEMETRY_IDLE_EVERY` |
| `EVENT_LOG_SIZE` | 400 件 | サーバーが覚える記録 | `src/web/mod.rs` `EVENT_LOG_SIZE` |
| `[ui]` | `poll_ms` 700・`max_events` 400・`log_page` 40・`last_result_shown_s` 180・`caption_s` 7・`reconnect_s` 1.5・`video_retry_s` 2 | 画面の間隔・件数・表示の時間 | `src/web/mod.rs` `ui_config()` |

## 止まる条件と、接近・追従の制御則

出典: `c9191e6:src/tello_llm/tracking.py`（`approach_command()`・`distance_command()`・`closeness_of()`・`_track()`・`_depth_loop()`）、`c9191e6:src/tello_llm/vision.py`（`depth_readings()`）、`c9191e6:docs/tracking.md`

### 測る物

追尾は 1 フレームごとに、目標の枠 `(x, y, w, h)`（画素。マスクなら、それを囲む枠）と確かさ `score`（0〜1）を出す。`score ≧ 0.35` を「確か」とする（**測り直す**）。画面は `W`×`H`（Tello は 960×720）。

```text
e_x      = (x + w/2 − W/2) / (W/2)                 横のずれ。−1（左端）〜 1（右端）
e_y      = (y + h/2 − H/2) / (H/2)                 縦のずれ。−1（上端）〜 1（下端）
size     = max((w/W) / 0.6, (w·h)/(W·H) / 0.35)    大きさの到達率（1 で停止ライン）
growth   = max(w / base_w, h / base_h)             始めの大きさに対する倍率（片方が画面の端で切れても、もう片方で測れる）
growth_p = max(0, (growth − 1) / (5.0 − 1))        拡大率の到達率
near     = max((w/W) / 0.6, sqrt((w·h)/(W·H) / 0.35), growth / 5.0)
                                                   近さ ≒ 停止ラインの距離 ÷ いまの距離（1 で停止ライン）
```

- `base_w`・`base_h` は、始めてから確かなフレーム 5 つの枠の幅・高さの中央値。追尾の枠どうしで比べる。LLM の枠は混ぜない（2026-12-04、紫の椅子で LLM の枠が追尾の枠よりずっと小さく、動く前に「5 倍」になって 0.4 秒で止まった）。決まるまで rc は 0。
- 追従では `growth` を使わない（目標が動くので、始めとの比に意味が無い）。

### 1 フレームの流れ

1. 新しいフレームを最大 0.1 秒待つ。受けてから 0.5 秒を超えたフレームは使わない。最後の新しいフレームから 0.5 秒を超えたら止まる（`video`）。
2. 枠と確かさを出す。
3. 機体を見る: 未接続か `link` = `lost`（`link`）・飛行中でない（`landed`）・電池 10% 未満（`battery`）・接近 60 秒か追従 180 秒を超えた（`timeout`）なら止まる。
4. 確かでなければ見失いの回数を 1 増やし、確かなら 0 に戻す。
5. rc を計算する。確かでない・`base` がまだ、なら送る rc は `0 0 0 0`（前の速さも 0 にし、次はまた 0 から加速する）。
6. 止まる条件を見る（確かさに関係なく、毎フレーム）。
7. 前の rc から 26.7 ms 以上経っていれば `rc lr fb ud yaw` を送る。止まったフレームの rc は送らず、rc 0 を 0.04 秒おきに 3 回送る。止まった後は rc を送り続けない（Tello は自分でその場にとどまる）。

### 左右・旋回・上下

```text
lr  = 0（いつも）
yaw = |e_x| < 0.05 なら 0。そうでなければ round(clamp(60 × e_x, ±50))       目標が右なら右回り
ud  = |e_y| < 0.15 か、高さが分からないなら 0。そうでなければ round(clamp(−30 × e_y, ±20))  目標が下なら下がる
      高さ ≧ 190 cm（200 − 10）なら上がらない。高さ ≦ 20 cm なら下がらない
```

### 前後（`"distance"`）

```text
target = 接近 1.0 / 追従 0.7
e      = ln(target / near)           ≒ ln(いまの距離 / 目指す距離)
rate   = ln(near) の時間の傾き        直近 0.6 秒の確かなフレームの最小二乗。点が 3 つ以上・幅 0.2 秒以上の時だけ。正 = 近づいている
ttc    = ln(1 / near) / rate         いまの近づき方で停止ラインに着くまでの秒数（rate > 0 の時。画面に出す）
```

1. 接近では、`near` を「確かめた近さ」のそれまでの最大より下げない（目標が画面の端からはみ出すと枠が小さく見え、遠いと見なして速くなる。2026-12-04、机の天板に近づく最後に 35 まで上がった）。
2. `e > 0`（遠い）: `fb = clamp(50 × e, 下限, 上限)`。上限は接近 35・追従 50。下限は接近 12（止まる所まで這って進み切る）・追従 0。
   - 深度が無い・古い間、深度の到達率が 1 以上の間、`|e_x| ≧ 0.6` の間は 0。`|e_x|` が 0.3〜0.6 の間は `(0.6 − |e_x|) / (0.6 − 0.3)` 倍に絞る。
   - 近づき方の上限: 前の `fb` が正で `rate > ln(1/near) / 1.5` なら、`fb = min(fb, max(下限, 前の fb × (ln(1/near) / 1.5) / rate))`。止まる所に近いほど許す近づき方が小さくなり、手前で自然に遅くなる。
3. 追従で `|e| < 0.1`: 0。
4. `e ≦ 0`: 接近は 0（下がらない）。追従は `max(−15, 50 × e)`（下がる）。
5. 前への加速だけをなめらかにする: `fb = min(fb, max(前の fb, 0) + 40 × dt)`。減速・停止・後退はすぐ効かせる。
6. 送る前に、各値を整数にして −100〜100 に収める。

`"progress"`（前の作り。いまは使っていない）は、到達率 `max(size, growth_p, 深度の到達率)` が 0.4 を超えたら、35 から 12 へ直線で減らす。Rust には持ってこない（実機で使っていなかった。2026-12-05 に決めた）。

### 深度

Depth Anything V2 Small の相対の逆深度（大きいほど近い。メートルではない）を使う。追尾の最新のフレームと枠（0〜1 の座標）で、最大 5 Hz で測る。

- 目標の読み = 枠の中央 50%（左右・上下を 25% ずつ削る）の中央値（Rust はマスクがあれば、枠の中のマスクの上の画素の中央値。マスクの上が 16 画素より少なければ、枠の中央 50%。`src/vision/depth.rs`）。画面中央の読み = `DEPTH_CENTER_REGION` の 90 パーセンタイル（近い側。進む先の障害物を見る）。範囲は最低 1 画素。
- 最初の結果で基準を決める。下限 = 最初の深度マップの 99 パーセンタイル × 0.05（遠くの物の逆深度は 0 に近く、倍率が跳ねるため）。目標の基準 = max(目標, 下限)。中央の基準 = max(中央, 目標, 下限)（後から目標が中央に入っただけで「急に近づいた」としない）。
- 倍率 = max(読み, 下限) / 基準。直近 2 回の平均。到達率 = max(0, (倍率 − 1) / (3.0 − 1))。目標と中央の大きい方（追従は中央だけ）。
- 最後の結果が**届いてから** 3.5 秒を超えたら「無い」（前進しない。向きと高さは合わせ続ける）。撮った時刻から測ると、遅い PC では届いた時にもう古い。
- 画面の言葉: 倍率の大きい方から `d = (r − 1) / (3.0 − 1)`。1 以上 `danger`・0.6 以上 `near`・ほか `clear`。結果がまだ無い `measuring`・古い `stale`。

### 止まる条件

どれかで止まり、rc 0 を 3 回送り、最後の結果（`last`）に理由（`kind`）を残して記録に出す。機体はその場でホバリングする。上から順に見る。

| `kind` | 条件 | 接近 | 追従 | 記録 |
| --- | --- | --- | --- | --- |
| `video` | 新しいフレームが 0.5 秒来ない | 止まる | 止まる | 注意「映像が途切れたため接近をやめ、ホバリングします」 |
| `link` | 未接続か、状態パケットが 3.0 秒来ない | 止まる | 止まる | 注意「機体との通信が途絶えたため接近をやめました」 |
| `landed` | 飛行中でなくなった | 止まる | 止まる | 注意「機体が飛行中ではなくなったため接近をやめました」 |
| `battery` | 電池 10% 未満 | 止まる | 止まる | 注意「バッテリーが N% に下がったため接近をやめ、ホバリングします」 |
| `timeout` | 接近 60 秒・追従 180 秒 | 止まる | 止まる | 注意「60 秒以内に到達できなかったため停止しました」・「180 秒ついていったので止まりました」 |
| `lost` | 確かでないフレームが 15 続いた | 止まる | 止まる | 注意「ターゲット見失いにより停止しました」 |
| `arrived` | 確かめた `size` が 1 以上 | 止まる | 止まらない | 機体「「{label}」の手前に着きました」 |
| `arrived` | 確かめた `growth_p` が 1 以上 | 止まる | 止まらない | 機体「「{label}」に十分近づいたため止まりました（始めの距離の約 1/5）」 |
| `depth` | 深度の到達率が 1 以上（目標） | 止まる | 見ない | 注意「「{label}」に十分近づいたため止まりました（奥行きの推定）」 |
| `depth` | 深度の到達率が 1 以上（画面中央） | 止まる | 前に進まないだけ | 注意「前の物に近づきすぎたため止まりました」 |
| `error` | 追尾・深度の失敗、ループが思わず終わった | 止まる | 止まる | 失敗「接近中にエラーが発生したため止まり、ホバリングします」など |
| `cancelled` | 手動の操作・停止・止める発話・`stop_action`・画面の切断・新しい接近 | 止まる | 止まる | 機体（画面の切断は注意） |
| `emergency` | 緊急着陸・モーター停止 | rc を止めるだけ | 同じ | 緊急の記録は機体の側が出す |

- 「確かめた値」: 確かなフレームごとに（近さ, `size`, `growth_p`, 到達率）を直近 2 フレーム持ち、その最小をとる。それまでの最大が 1 に達したら止まる。追尾の枠が 1 フレームだけ跳ねても止まらない。
- 拡大率で止まる距離は、始めた距離で変わる（4 m から始めれば約 80 cm、1 m からなら約 20 cm）。

### 追従中の見直し

（出典: `c9191e6:src/tello_llm/routes.py` の `follow_check()`）6.0 秒ごとに、いまの映像で LLM に目標を探させる（`locate`）。見つかって追尾の枠との重なり（IoU）が 0.3 以上なら何もしない。0.3 未満なら LLM の枠で掛け直す（その画像で追尾を始め直してから、いまのフレームを追う。記録「「{label}」の枠を、いまの映像で掛け直しました」）。見つからない回が 2 回続いたら、追従をやめてホバリングする（Python 版は画面の切断と同じ関数で止めるので、エポックも進む）。LLM の失敗は数えない。

Rust 版は LLM ではなく、目標の英語の名前で YOLO-World に探させる（`src/pilot/approach.rs`。速く、CLI の LLM の答えを待たない）。6.0 秒ごとに、いまのフレームで探し、追っている枠と重なり 0.3 以上の物があれば何もしない。無い回が 2 回続いたら止まる（掛け直しはしない。続きは操作の後の確かめで LLM が決める）。

## Tello との通信

出典: `c9191e6:src/tello_llm/drone.py`、`c9191e6:docs/drone.md`

### ポート

| ポート | 向き | 中身 |
| --- | --- | --- |
| 8889 | PC → Tello | SDK のコマンドと rc（ASCII の文字列 1 つで 1 パケット） |
| 8889 | Tello → PC | 応答（`ok`・`error …`・`87` など） |
| 8890 | Tello → PC | 状態パケット `h:…;tof:…;bat:…;`（続けて届く） |
| 11111 | Tello → PC | H.264 の映像 |

- 送り元が Tello の IP（192.168.10.1）でないパケットは捨てる。受けるバッファは 4096 バイト（応答・状態は 1 KB 未満）。
- Python 版は 8889・8890 を Tello 側の NIC の IP（`[tello] local_ip` = `"192.168.10.2"`）にバインドしていた（2 つの経路で、違う NIC から送受信しないため）。Rust 版は設定にせず、Tello の IP に向けた UDP のソケットで OS が選んだ手元の IP に、8889・8890・11111 をバインドする（`src/tello/link.rs` `local_ip_for()`。選べなければ 0.0.0.0）。
- 受ける所は止めない。Windows で直前の送り先が ICMP port unreachable を返すと `recvfrom` が ConnectionResetError を出すが、無視して続ける（止まると、映像は届くのに応答だけが届かなくなる）。

### 使うコマンド

| コマンド | 使う所 | 1 回の待ち | 回数 | 理由 |
| --- | --- | --- | --- | --- |
| `command` | 接続 | 5.0 秒（`CONNECT_TIMEOUT_S`。映像を開く待ちも） | 2（`CONNECT_ATTEMPTS`） | SDK モードにする。何度送っても無害 |
| `command` | 動かす前の通信確認（最後の応答から 3.0 秒（`HANDSHAKE_IDLE_S`）を超えた時） | 1.5 秒（`HANDSHAKE_TIMEOUT_S`） | 3（`HANDSHAKE_ATTEMPTS`） | 同上 |
| `streamon` | 接続 | 5.0 秒 | 2 | 失敗は注意だけ |
| `battery?` | 接続・Keep-Alive | 3.0 秒（`QUERY_TIMEOUT_S`） | 1 | 次の Keep-Alive で送り直す |
| `takeoff` | 離陸 | 全体 20.0 秒（`TAKEOFF_TIMEOUT_S`） | 1（条件つきでもう 1） | 離陸中の送り直しは機体に無視されるだけ |
| `land` | 着陸 | 5.0 秒 | 3 | 繰り返しても安全 |
| `up`・`down`・`left`・`right`・`forward`・`back` N（cm）、`cw`・`ccw` N（度）、`flip` l/r/f/b | 手動の操作 | 12.0 秒（`MOVE_TIMEOUT_S`） | 1 | 応答だけ欠けた時に送り直すと 2 回動く |
| `stop` | 停止（手動の操作中）・緊急着陸 | 待たない | 1 | SDK 2.0 では移動中でもその場でホバリング。非対応の機体は無視する |
| `land`（生） | 緊急着陸・途絶中の着陸 | 待たない | 1 | 着地は高さで確かめる |
| `emergency` | モーター停止 | 待たない | 3（0.03 秒おき） | UDP の取りこぼし |
| `rc lr fb ud yaw` | 接近・追従・ホバリング | 応答なし | — | 各値は −100〜100 の整数 |

### 送り方と応答の見分け方

- 送る→応答待ちは 1 本ずつ（応答の列が 1 本なので、並べて送ると入れ違う）。rc と緊急の生の送信（`stop`・`land`・`emergency`）はこの順番を待たない。
- 送る前に応答の列を空にする（前のコマンドへの遅れた応答を捨てる）。離陸の送り直しだけは空にしない。
- 制御コマンドの応答とみなすのは `ok`・`error…`・`unknown command…`・`out of range…`・`forced stop…`（大文字小文字は問わない）。それ以外（`87` など）は問い合わせの応答。合わない物は捨てる（前の `battery?` の `87` を `takeoff` の応答と取り違えない）。
- `ok` 以外の応答は届いた証拠なので、送り直さずに失敗にする（「Tello が '…' を拒否しました（…）」）。応答が無い時だけ送り直す。訳の読める断りには、何をすればよいかを添える（`src/tello/commands.rs` `refusal_hint`。いまは `error No valid imu`: 機体が姿勢・位置をつかめていない。IMU のキャリブレーション・床の明るさと模様。2026-12-05 の実機で、離陸の後に前へ流れ続けた時に返った）。
- rc は Keep-Alive の時計を進めない（接近中も `battery?` で応答を確かめ続けるため）。生の送信は進める。

### 接続・Keep-Alive・離着陸の確かめ

- 接続: `command`（5.0 秒 × 2）→ 状態パケットを最大 3.0 秒待つ（来なければ注意。Windows ファイアウォールを確かめる）→ `streamon`（5.0 秒 × 2）→ `battery?`（失敗は無視）→ 映像を受け始める → `connected`・接続の番号 +1。`POST /api/connect` はすぐ 202 を返し、裏で進む。接続の途中にもう一度頼まれたら何もしない。一度つながった後は、つなぎ直しの途中も Keep-Alive と指示を機体へ送る（飛行中に 15 秒途切れると自動で着陸する）。
- Keep-Alive: 0.25 秒ごとに見る。一度つながっていて、最後に送ってから 8.0 秒以上なら、順番が空いている時だけ `battery?` を送る（空いていなければ、別のコマンドで通信が続いている）。地上でも送る（「映像は見えるのに命令が届かない」を、指示の前に見つけるため）。答えたバッテリーと機体の温度を debug のログに出す（離陸を断られた時に、後から追えるように）。離陸を断られた時は、温度とバッテリー（状態パケットが古ければ `battery?` の値）と、考えられる訳（平らな所・プロペラ・電池・熱）を注記に書く。Tello は訳を言わず、何度で断るかの公式の値も無いので、どれが訳かは決めない（AI の説明も決めつけない: 安全ルール 12）。
- 離陸: `takeoff` を送り、0.2 秒ごとに応答と高さを見る。`h` が初めて 15 cm を超えたら、期限を「いま + 6.0 秒」に縮める。`ok` で成功（送り直していたら 1.0 秒待って 2 つ目を捨てる）。浮く前の `ok` 以外は失敗、浮いた後は無視。期限に浮いていれば成功（「応答は届きませんでしたが、高度から離陸を確認しました」）。4.0 秒たっても応答も上昇も無く、状態パケットが新しい時だけ 1 回送り直す（状態パケットが来ていなければ「上がっていない」と言えない）。
- 着陸: `land` を 5.0 秒 × 3 回。全部応答が無くても、着地していれば成功。
- 着地 = 状態パケットが新しく（3.0 秒以内）、`h` ≦ 5 cm で、`tof` が無いか ≦ 30 cm。浮いている = 新しく、`h` > 15 cm。
- 着地の確かめ（緊急着陸・途絶中の `land` の後）では、`land` を送った後に届いた状態パケットだけを見る（Rust 版で足した。送る前の古い高さで「着地」としない）。
- 離陸を省くかは飛行フラグだけで決める（状態パケットは応答より遅れ、着陸の直後はまだ高さが残る）。

### 状態パケットと様子

使う項目: `h`（高さ cm、離陸地点から。離着陸の確かめ・`up` の上限・接近中の上下）・`tof`（床までの距離 cm。着地の確かめ）・`bat`（電池 %。無ければ最後の `battery?` の値）・`templ` と `temph`（温度の下限・上限。平均を出す）・`time`（飛行時間 秒）。

| 様子 | 値 |
| --- | --- |
| `link` | `offline`（未接続）・`unknown`（状態パケットを一度も受けていない）・`lost`（3.0 秒来ない）・`ok` |
| `responding` | `null`（未接続）・`false`（応答が 2 回続けて欠けた）・`true` |
| `video` | `off`（フレームが一度も来ない）・`stale`（2.0 秒より古い）・`live` |
| `control` | `tracking`（接近・追従中）・`manual`（手動のコマンドの応答待ち）・`idle` |

状態パケット・応答・映像は別の通信なので、別々に見る（映像が見えていても、応答だけ届かないことがある）。

### 映像

- H.264 を受けてデコードする。デコードできないパケットは捨て、次のキーフレームを待つ。どんな失敗でも閉じて、0.5 秒待って開き直す。フレームの列は持たず、最新の 1 枚と、通し番号と、受けた時刻だけを持つ。
- 画面の MJPEG: 新しいフレームごとに 1 枚（品質 80）。同じフレームは、見る人が何人でも 1 回だけ JPEG にする。古い・無い時は待機画面（英字の見出し: `CONNECTING...`・`VIDEO SIGNAL LOST`・`WAITING FOR VIDEO`・`CONNECTION FAILED`・`NO SIGNAL`）。
- LLM へ: 2.0 秒以内のフレームを幅 640 に縮めて品質 75 の JPEG にする。元の大きさのフレームも残し、LLM の枠で追尾を始める時に使う（0〜1000 の座標は縦横比に関係しない）。

## LLM とのやり取り

出典: `c9191e6:src/tello_llm/llm_agent.py`・`c9191e6:src/tello_llm/routes.py`（`think()`・`verify_loop()`・`relocate()`・`interrupt()`）、`c9191e6:docs/llm.md`

### プロンプトの置き場

文はここに写さない。`c9191e6:src/tello_llm/llm_agent.py` の次を読む。数（上限・電池・秒）はコードの値から埋め込む。
Rust 版は `crates/aidro/src/llm/prompt.rs`。`[guard]` は `people = "allow"`・`obstacles = "loose"`・`cushion = true` の文に固定した（切り替えない）。

| 名前 | 中身 | Rust |
| --- | --- | --- |
| `SYSTEM_PROMPT` | 役・出力の形・映像を見るか・ツール・カメラの見方・機体（クッション）・安全ルール 1〜12（12 は Rust 版で足した失敗の説明） | `SYSTEM`（目標の `query` と、枠を書かなくてよい時の説明を足した） |
| `_PERSONA`・`_DISTANCE_RULE`・`_OBSTACLE_RULE`・`_PEOPLE_RULE`・`_LOOK_MOVE`・`_BODY_SECTION` | `[guard]` で切り替える文 | 上の 3 つの文だけを `SYSTEM` に入れた |
| `LOCATE_PROMPT` | 目標を探し直す。`{"found": true, "ymin", "xmin", "ymax", "xmax"}` か `{"found": false}` | `locate(label, query)`（英語の名前も渡す。見つからない時は 4 つとも `null`） |
| `VERIFY_PROMPT` | 操作の後の確かめ（「［確認 n/N］直前の指示「…」の操作が終わりました。実行の結果: …」） | `verify()` |
| 失敗の説明（Rust 版で足した） | 操作が失敗した・断られた時、または 1 つも動かせなかった時（止めるボタンで取り消した時・動いた後の見送りを除く）に「［失敗］直前の指示「…」の操作が、うまくいきませんでした。実行の結果: …」と聞き、返事だけを画面の返事にする（読み上げる）。返ってきた操作は使わない。映像は見せない。記憶には残さない。実行の結果は制御文字を除き 400 字で切る。待つ間に止める・新しい指示が来たら説明をやめる。LLM が答えなければ先の返事のまま | `trouble()`・`Agent::explain()` |
| `STOP_JUDGE_PROMPT` | 処理中に来た発話が、止めてほしい発話か。`{"stop": true / false, "reply": "…"}` | `STOP_JUDGE` |
| `_format_state()` | 「[機体の状態]」の文（接続・飛行中・電池・高度・カメラ画像・制御状態・直前の接近の結果・接近が使えない理由・前回の実行結果） | `state()` |

### 返事の形とツール

```json
{"look": false, "thought": "...", "reply": "...", "commands": [{"action": "...", ...}]}
```

- `look`: 映像を見てから決めたい時だけ true（その時 `commands` は空）。文字列の `"true"`・`"yes"`・`"1"` も true。
- `thought` は 2〜4 文、`reply` は 1〜2 文（読み上げるので絵文字・記号なし）。`null` は空の文にする。
- `commands`: 0〜3 個。`null` は空、オブジェクト 1 つなら配列に包む。知らないキーは捨てる。
- JSON の取り出し: 前後の空白を除き、```` ```json ```` の囲みがあれば中を使う。読めなければ最初の `{` から最後の `}` まで。だめなら「LLM の応答を JSON として解釈できませんでした」。
- 呼び出し: OpenAI 互換の `chat.completions`。`temperature` 0.3、`max_tokens` 1500（推論の深さを渡す時は 6000）、`response_format` = `{"type": "json_object"}`。API が `response_format` を断ったら（400 で、文に `response_format` がある）、外してすぐやり直し、以後は使わない。失敗の文は `c9191e6:docs/llm.md` の「失敗の文」。どれも `/api/instruct` は 502 で記録に `error` を出し、記憶には入れない（未設定だけ 503）。
- Rust 版は、ほかに使う人がログインした CLI でも呼べる（`[llm] backend`。[rust-port.md](rust-port.md#llm-の呼び方)）。CLI には返事の JSON スキーマ（`src/llm/schema.rs`。strict なので、各ツールのキーは全部書き、使わない物は `null`）を渡す。どの呼び方でも、返事は上と同じにコードで確かめる。

| `action` | 引数 | 動き |
| --- | --- | --- |
| `approach_target` | `label`（画面に出す日本語の名前）、`query`（物体検出に渡す英語の名前。要る。60 字まで）、`ymin`・`xmin`・`ymax`・`xmax`（0〜1000 の整数。左上が 0, 0。映像を見ていない時は 4 つとも `null`） | 追尾を始めてすぐ戻る。停止ラインで止まる。後ろのステップは実行しない |
| `follow_target` | 同上 | 距離を保ってついていく。着いても止まらない |
| `manual_move` | `direction`（`rotate_cw`・`rotate_ccw`・`forward`・`back`・`left`・`right`・`up`・`down`）、`amount`（cm か度） | SDK の `cw`・`forward` などに直して 1 回送る |
| `stop_action` | なし | 接近・追従を止めてホバリング |
| `takeoff`・`land` | なし | 離陸・着陸 |
| `flip` | `value`（`l`・`r`・`f`・`b`） | 宙返り |
| `none` | なし | 動かない（接近・追従は続く） |
| 古い形 `up`・`down`・`left`・`right`・`forward`・`back`・`cw`・`ccw` | `value` | `manual_move` と同じに扱う（捨てない） |

### 映像を見るか（look）

1. まず画像なしで聞く。状態の文の「カメラ画像」は、2.0 秒以内のフレームがあれば「見られる（添付していない。映像が要るなら look: true）」、無ければ「なし（映像が届いていない）」。
2. `look: true` が返る、または映像を見ずに `approach_target`・`follow_target`・`flip` が返ったら（`[guard] obstacles` が `"strict"` なら前後左右の移動も）、その答えを捨て、いちばん新しい映像を付けて同じ指示で聞き直す。
3. 画像を付けた後の `look` は無視する（聞くのは 2 回まで）。映像が無い時の `look` も無視し、操作も返事も無ければ、返事を「映像が届いていないので、いまは見られません。」にする。
4. 映像が無い時に `approach_target`・`follow_target`・`flip` が返ったら、計画の操作を全部、実行せずに断る（離陸だけして浮かない。安全ルール 7 をコードでも守る。Rust 版で足した。`src/llm/mod.rs` `refuse_without_video()`）。
5. 見なかった計画には画像を渡さない（接近は、いまの映像で探し直す）。画面には「映像を見ずに判断」を添える（`used_image`）。

### 会話の記憶

- 直近 4 往復。user は指示の文だけ、assistant は確かめた後の `{"thought", "reply", "commands"}`。画像は入れない。接続の番号（`session`。接続した時と途絶えた時に増える）が変わったら、記憶と前回の結果を空にする。
- 入れない物: `look` の答え・操作の後の確かめ・探し直し・止めるかの判断。確かめのやり取りを入れると、ふつうの指示にも空の `commands` で答える癖がうつった（2026-12-04、「1 メートル前に進んで」に空で答えた）。
- 前回の実行結果（「離陸=成功、目標へ接近（赤い箱）=成功」。成功以外と、始めなかった接近は注記を括弧で付ける）を、次の状態の文に入れる。

### 操作の後の確かめ

- 移動（上下を含む）・回転・接近・追従のどれかが `ok` の時、指示の返事を返した後に裏で確かめる（最大 2 回）。離陸・着陸・停止・宙返り・会話だけの時はしない。
- 機体が止まる（`control` が `idle` で、実行中でない）まで 0.2 秒ごとに見て、1.0 秒待ってから聞く。待つ上限は max(60, 180) + 12 = 192 秒。
- 記録に「結果を確かめています（n/N）」を出し、ふつうの指示と同じ流れ（映像を見るかは LLM が決める）で聞く。考えと返事は記録に `check: true` を付けて出す（画面は読み上げる）。
- 操作が無ければ終わる（「前回の実行結果」に「確かめた結果: …」と書く）。あれば実行し、確かめる操作が成功していれば次の回へ。
- 新しい指示（処理中に来た発話も）・停止・緊急操作が来たら捨てる。確かめの答えを待つ間に来た指示は、最大 45.0 秒（LLM のタイムアウト）待ってから、ふつうに処理する（その間、機体は止まっている）。
- Rust 版は、確かめの答えを待たない: 新しい指示・停止・緊急操作が来たら、確かめの問い合わせをその場で捨て（CLI は止める）、新しい指示をすぐ処理する。
- Rust 版は、1 つの指示を別のタスクで回す（画面が閉じて HTTP の待ちが捨てられても、送りかけの操作を途中で放らない）。

### 目標の探し直し

次の時、接近・追従の枠を、いまの映像で LLM に出し直させる（`locate`）: 同じ計画で前に機体が動いた（離陸・着陸・移動・回転・宙返りが成功）・見せた画像が無い・見せた画像が 10.0 秒より古い。
1.0 秒待つ → いまのフレームを取る（無ければ見つからない）→ 記録「いまの映像で「{label}」を探し直しています…」→ `locate`。座標を丸めて 0〜1000 に収め、幅と高さが 5 以上なら使い、注記「視点が変わったため、いまの映像で目標を探し直しました」。見つからなければ `error`「いまの映像で「{label}」を見つけられませんでした」。

Rust 版（`src/pilot/instruct.rs`・`src/pilot/approach.rs` `lock_on()`）は、まず YOLO-World で探し、見つからない時だけ LLM に聞く:

1. LLM が見た画像が 10.0 秒以内で、この計画で前に機体が動いていなければ、その画像で探し、LLM の箱と一番重なる物を選ぶ（どれとも重ならなければ LLM の箱で指す）。
2. 画像が古ければ、いまのフレームで探す。LLM の箱は、重なる物を選ぶ手がかりにだけ使う（考えている間、機体はその場で止まっている。CLI の LLM は、見て答えるまで 10 秒を超えることがある）。
3. 前に機体が動いていたら、1.0 秒待ってから、いまのフレームで探す（注記「視点が変わったため、いまの映像で目標を探し直しました」）。
4. 見つからなければ、記録「いまの映像で「{label}」を探し直しています…」→ `locate`。見つかれば、その画像（答えを待った分だけ古くてもよい）と箱で指す（注記「物体検出で見つからないため、AI がいまの映像で目標を探し直しました」）。

### 止めてほしい発話

- 決まった言葉では決めない。LLM が発話の意味で決める（「止まって」「ちょっと待った」「危ない」「もういいよ」は止める。「始まった」「待ち合わせ」は止めない）。
- 指示を受けられる時（接近・追従中も）: ふつうに聞き、LLM が `stop_action` を返す。映像は見ない。
- 前の指示を処理中（考え中・実行中）: 止めるかだけを短く聞く（`STOP_JUDGE_PROMPT`。画像・記憶なし。考え中の LLM を待たず、並んで聞く）。迷ったら止めるよう頼む。
  - 止める: 「その場で停止」と同じ（エポック +1 で前の計画も取り消す）。200 で、`reply` は LLM の返事（無ければ「止まります。」）、`stopped` に停止の結果。
  - 止めない: 409「前の指示を処理中です。少し待ってからもう一度どうぞ」。
  - LLM に届かない: 止まらない。502「止めるかどうかを判断できませんでした: …」。
- LLM を待つので数秒かかる。すぐ止めるのは画面のボタンか Esc。

## Web API の形

出典: `c9191e6:src/tello_llm/routes.py`、`c9191e6:docs/web-api.md`。画面（`crates/aidro/ui/static/app.js`）が使う物は全部ある。

| メソッド | パス | 中身 | 応答 |
| --- | --- | --- | --- |
| GET | `/` | 画面。`model`・`llm_available`・`limits`（`move`・`rotate`・`steps`・`height`・`stop_width`・`stop_growth`・`instruction_chars`）・`ui_config` を埋める | HTML |
| GET | `/static/…` | CSS・JS・フォント・ロゴ | ファイル |
| GET | `/video_feed` | MJPEG（`multipart/x-mixed-replace; boundary=frame`。各部分に `Content-Type: image/jpeg` と `Content-Length`。キャッシュを止める見出し）。見る人が切れても接近は止まらない | 流し続ける |
| GET | `/api/status?after=<id>` | `drone`・`agent`（`model`・`available`・`busy`。Rust 版は使えない訳の `reason` も。`model` は呼び方とモデル「Claude Code（haiku）」など）・`events`（`id` より新しい記録）・`last_id` | 200 |
| POST | `/api/connect` | 接続を始める。`{ok, started, drone}` | 202 |
| POST | `/api/instruct` | `{text, source}`（`source` は `"voice"` の時だけ声）→ `{ok, thought, reply, used_image, results, rejected}`（止めた時は `stopped` も）。実行が終わるまで返らない | 200・400・409・502・503 |
| POST | `/api/stop` | その場で停止。`{ok, message}` | 200 |
| POST | `/api/land` | 緊急着陸。`{ok, message}` | 200 |
| POST | `/api/emergency_stop` | `{"confirm": true}`（JSON の true だけ）→ `{ok, message}` | 200・400 |
| WebSocket | `/ws/telemetry` | サーバー → `{control, flying, servo, ts}`。画面 → `{"type": "stop"}` | — |

- `/api/` の下の思わぬ失敗は 500 `{"ok": false, "error": "サーバー内部エラーが発生しました"}`。JSON は日本語をそのまま出す。
- `drone`: `connection`（`disconnected`・`connecting`・`connected`・`error`）・`error`・`link`・`responding`・`flying`・`executing`・`session`・`battery`・`height_cm`・`tof_cm`・`temperature_c`・`flight_time_s`・`video`・`host`・`control`・`tracking`（`active`・`mode`・`label`・`progress`・`last`）・`tracking_available`・`tracking_unavailable_reason`。
- 記録 1 件: `id`（1 から。起動し直すと 1 に戻る。画面は `last_id` が手元より小さければ取り直す）・`ts`（UNIX 秒）・`kind`（`user`・`thought`・`reply`・`command`・`system`・`warn`・`error`・`emergency`）・`message`・`data`（`source`・`image`・`check`。ステップは `results` の 1 件と同じ。接近は `reason`・`label`・`progress`）。
- `results` の 1 件: `action`・`value`（収めた後）・`requested`（LLM の値。接近は `[ymin, xmin, ymax, xmax]`）・`status`（`ok`・`skipped`・`rejected`・`aborted`・`error`）・`note`・`label`（「前進 50cm」など）。`rejected` は `{command, reason}` の配列。
- `servo`（接近・追従中）: `active`・`mode`（`approach`・`follow`）・`label`・`box`（`[x, y, w, h]`、0〜1）・`score`・`confident`・`progress`・`size_progress`・`growth_progress`・`closeness`・`ttc_s`・`rc`・`fps`（直近 1 秒）・`elapsed_s`・`depth`（`status`・`target_ratio`・`center_ratio`・`danger_ratio`・`age_s`・`infer_ms`）・`stop_line`（`width`・`area`・`growth`）・`last`。待機中は `{active: false, last}`。`last` は `label`・`kind`・`message`・`progress`・`elapsed_s`・`ago_s`。
- `/ws/telemetry` は、`control` が `idle` 以外なら 15 Hz、`idle` なら 2 Hz で送る。画面から何か届くと待ちが早く終わる。
- 画面は `{"type": "stop"}` を送らない（結果を知らせに出せる `POST /api/stop` を使う）。Esc は `POST /api/land`。

## docs とコードの食い違い

Python 版の docs の一部は、`config/*.toml` の値を変えた時に直していなかった。コードが使うのは `config/*.toml` の値（この文書の値）。

| 場所 | docs | コードが使う値 |
| --- | --- | --- |
| `c9191e6:docs/safety.md` の「設定のキー」の表 | `TRACK_MIN_BATTERY` 20・`TRACK_ABORT_BATTERY` 15・`TRACK_MIN_HEIGHT_CM` 40・`TRACK_SCORE_MIN` 0.5・`TRACK_LOST_FRAMES` 5・`TRACK_MAX_DURATION_S` 30.0・`YAW_MAX` 40・`STOP_WIDTH_RATIO` 0.5・`STOP_AREA_RATIO` 0.25・`STOP_GROWTH_RATIO` 4.0 | 15・10・20・0.35・15・60.0・50・0.6・0.35・5.0（同じ文書の上の表は、いまの値） |
| `c9191e6:docs/safety.md` の拡大率の基準 | 5 フレームの中央値と LLM の枠の小さい方 | 追尾の枠の中央値だけ |
| `c9191e6:docs/safety.md`・`overview.md` の `[tello] local_ip` | `""`（全 NIC） | `"192.168.10.2"` |
| `c9191e6:docs/tracking.md` | 旋回が上限 40 に張り付くのは横のずれ 0.67 以上。停止ラインは幅 50%・面積 25%。「4 倍は距離が約 1/4」。すでに手前の時の文「すでに目標の手前にいます」 | 上限 50（横のずれ 約 0.83 以上）。幅 60%・面積 35%。5 倍。文「目標の枠が停止ラインより大きいため、接近しませんでした（…）」 |
| `c9191e6:docs/llm.md` | 安全ルール 6 の「20%」は文に直接書いた値。操作の後の確かめの待ちは `TRACK_MAX_DURATION_S` + `MOVE_TIMEOUT_S` | `TRACK_MIN_BATTERY`（15%）を埋め込む。max(60, 180) + 12 = 192 秒 |
| `c9191e6:docs/web-api.md` | `battery_low_pct` = 20、`stop_width` = 「画面の 50%」、`drone.tracking` は `active`・`label`・`progress`・`last` | 15（同じ文書の「画面の機能」は 15%）・「画面の 60%」・`mode` もある（画面が使う） |
| `crates/aidro/src/limits.rs` の `STOP_GROWTH_RATIO` の説明 | 「目標の枠の面積が、始めのこの倍」 | 面積ではなく、幅か高さの倍率 `max(w / base_w, h / base_h)` |
