# LLM（llm_agent.py）

[llm_agent.py](../src/tello_llm/llm_agent.py) の `LLMAgent` が、指示・機体の状態（と、LLM が見たいと言った時だけカメラ画像）を OpenAI 互換 API に送り、返事の JSON を検証する。値のクランプと実行は [drone.py](../src/tello_llm/drone.py) が受け持つ。ここでは、送る物、映像を見るかの判断（look）、プロンプトの意図、ツール、返事の検証・クランプ・実行、止めてほしい発話、モデルの設定を書く。

## 役目

LLM の役目は少なく、ゆっくりでよい物だけにしてある。

- 指示を解釈し、使うツール（最大 `MAX_STEPS_PER_INSTRUCTION` = 3 個）を決める。止めるかどうかも、決まった言葉ではなく発話の意味で決める。
- カメラの映像を見るかを決める（`look`。下の「[映像を見るか](#映像を見るかlook)」）。
- 接近する目標の、最初の枠を 1 回だけ決める。
- ユーザーへの短い返事（読み上げる）と、判断の理由を書く。

目標を追い続けることと、止まる判断は、ONNX Runtime の追尾ループ（[tracking.md](tracking.md)）が受け持つ。LLM が考えている間、機体に新しい操作は送らない（機体はホバリングしているか、前の接近を続けている。Keep-Alive の問い合わせは続く）。

## 送る物

`LLMAgent.plan(instruction, image_jpeg, drone_state, can_look=…)` は、次のメッセージを組む。

| 順 | role | 中身 |
| --- | --- | --- |
| 1 | `system` | `SYSTEM_PROMPT` |
| 2〜 | `user` / `assistant` | 直近の会話を最大 `LLM_HISTORY_TURNS` = 4 往復（`[llm] history_turns`）。`user` は指示の文だけ（状態と画像は含めない）、`assistant` は検証した後の `{"thought", "reply", "commands"}` の JSON |
| 最後 | `user` | 状態の文と指示の文（`text`）。LLM が見ると決めた時だけ画像の `image_url`（`data:image/jpeg;base64,…`） |

履歴に入るのは、検証まで通った計画だけ。映像を見たいという答え（`look`）、操作の後の確認（`plan(..., remember=False)`）、目標の探し直し（`locate()`）、止めるかの判断（`judge_stop()`）は履歴に入れない。確認のやり取り（「［確認］」→ 空の `commands`）を入れると、4 往復の半分がそれで埋まり、ふつうの指示にも空の `commands` で答える癖がうつった（2026-12-04 の実機で「1 メートル前に進んで」に空で答えた）。確認の結果は「前回の指示の実行結果」に「映像で確かめた結果: {返事}」として書く。

LLM の考えと返事は、計画・確認のたびにログファイルに「AI の考え: … ／ 返事: …」として残す（断った訳を後から読めるように）。

履歴は**機体との接続の間だけ**保つ。`DroneController` は接続に成功した時と、通信が途絶えた時に接続の番号（`status()` の `session`）を 1 つ増やす。`plan()` は番号が前と変わっていれば、履歴と「前回の指示の実行結果」を空にしてから組む（`_follow_session()`。ログに出す）。Web を起動したままでも、接続し直せば会話は空から始まる。

### 映像を見るか（look）

画像は毎回は送らない。[routes.py](../src/tello_llm/routes.py) の `think()` が次の順で聞く（指示と、操作の後の確認の両方）。

1. `llm_snapshot()` で機体の状態を取り、画像を付けずに `plan(text, None, state, can_look=映像が届いているか)` を呼ぶ。状態の文の「カメラ画像」は「見られる（添付していない。映像が要るなら look: true）」。
2. LLM が `"look": true` を返したら、`llm_snapshot()` でいちばん新しい映像を取り直し、画像を付けて同じ指示でもう一度 `plan()` を呼ぶ（「添付あり」）。その答えを実行する。
3. `look` でなければ、1 回目の答えをそのまま実行する。実行に渡す `Snapshot` からも画像を外す（見ていない画像の枠で接近を始めない）。

| 決まり | 中身 |
| --- | --- |
| LLM が決める | プロンプトの「カメラ画像を見るか」で頼む。見る: `approach_target`・`follow_target`・`flip` を使う時、見た物について話す時（「何が見える？」）、向きや物を映像で決める時（「あっちに進んで」）、進む方向の安全を確かめたい時（`[guard] obstacles` が `"strict"` なら前後左右の移動はいつも）。見ない: 離陸・着陸・止まる、方向と量がはっきりした移動・回転、雑談、電池や高さの質問。迷ったら見る |
| コードでも見させる | 画像を見ずに `approach_target`・`follow_target`・`flip`（`[guard] obstacles` が `"strict"` なら前後左右の `manual_move` も）を返した時は、その答えを捨てて `look` と同じにする（`llm_agent.needs_image()`） |
| 映像が無い時 | 「なし（映像が届いていない）」と書く。`look` が返っても聞き直さず、その答えで進む（操作も返事も無ければ、返事を「映像が届いていないので、いまは見られません。」にする） |
| 画像を付けた時 | `look` が返っても無視する（2 回までしか聞かない） |
| 待ち時間 | 見ない指示は LLM 1 回分で、画像を送らないぶん軽い。見る指示は 2 回分 |
| 記録 | ログに「AI が映像を見ると決めました ({秒}s): {理由}」と「LLM 計画 ({秒}s, 映像 見た / 見ていない): …」。画面の AI の考えには、見なかった時「映像を見ずに判断」を添える（記録の `thought` の `data.image`、`/api/instruct` の `used_image`） |

### 状態の文

`_format_state()` が `status()` から作る。例:

```text
[機体の状態]
- 接続: 接続済み
- 飛行中: はい
- バッテリー: 76%
- 高度: 110cm
- カメラ画像: 添付あり（前方カメラの最新フレーム）
- 制御状態: 接近中（目標「赤い箱」、停止ラインまでの到達率 46%）
- 前回の指示の実行結果: 離陸=成功、目標へ接近（赤い箱）=成功

[ユーザーの指示]
赤い箱の様子はどう？
```

| 行 | 出る時 | 中身 |
| --- | --- | --- |
| 接続 | いつも | 「接続済み」または「未接続（コマンドは実行されずシミュレーション扱い）」 |
| 飛行中 | いつも | 「はい」または「いいえ（地上）」 |
| バッテリー・高度 | いつも | 値、分からなければ「不明」 |
| カメラ画像 | いつも | 「添付あり（前方カメラの最新フレーム）」・「見られる（添付していない。映像が要るなら look: true）」・「なし（映像が届いていない）」のどれか |
| 制御状態 | いつも | 接近中なら目標の名前と到達率、ほかは「待機（ホバリング）」「手動の操作を実行中」 |
| 直前の接近の結果 | 接近中でなく、前の接近の結果がある時 | 止まった理由の文（例: 「ターゲット見失いにより停止しました」） |
| 目標への接近（approach_target） | モデルが使えない時 | 「使えない（理由）」 |
| 前回の指示の実行結果 | 前の指示がある時 | `routes._summarize()` の 1 行 |

### 画像

画像は `DroneController.llm_snapshot()` が作る（[drone.md](drone.md#映像の受信とデコード)）。

| 項目 | 値 |
| --- | --- |
| 大きさ | 幅 `LLM_IMAGE_WIDTH` = 640 に縮める（それより狭ければそのまま）。縦横比は保つ |
| 形式 | JPEG、品質 `LLM_IMAGE_JPEG_QUALITY` = 75 |
| 古さ | 受信から `VIDEO_STALE_AFTER_S` = 2.0 秒を超えたフレームは渡さない。その時は「なし（映像が届いていない）」として判断させる |
| 枚数 | LLM が見ると決めた時だけ 1 枚（見ない指示は 0 枚）。探し直し・追従中の見直しの時はもう 1 枚 |

幅と品質は `config/llm.toml` の `[llm] image_width`・`image_jpeg_quality`、古さは `[video] stale_after_s` で変える（[config.md](config.md#llm)）。縮めるのはトークンと待ち時間を抑えるため。元の大きさのフレームは `Snapshot.frame` に残し、LLM が返した枠で追尾を始める時に使う。0〜1000 の座標は縦横比に関係しないので、縮めた画像の枠をそのまま元のフレームに当てられる。

## システムプロンプトの意図

`SYSTEM_PROMPT` は、数値の一部を `config.py` の定数（`config/` の値）から差し込んで作る。ただし安全ルール 6 の「20%」は文に直接書いてあり、設定を変えても変わらない。

| 節 | 意図 |
| --- | --- |
| 役 | Tello に乗った「陽気で慎重な AI パイロット」（`[guard] obstacles` が `"loose"` なら「陽気で頼もしい」）。日本語の指示と機体の状態から（要る時は前方カメラ画像も見て）ツールを決める |
| 出力形式 | `{"look", "thought", "reply", "commands"}` の JSON だけを出す。`look` は映像を見てから決めたい時だけ `true`（その時 `commands` は空）。`thought` は状況（見た時は画像から認識した物）と選んだ理由（2〜4 文）。`reply` は 1〜2 文の親しみのある返事。読み上げるので絵文字や記号を使わない。`commands` は 0〜`MAX_STEPS_PER_INSTRUCTION` 個 |
| カメラ画像を見るか | 上の「[映像を見るか](#映像を見るかlook)」の、見る時・見ない時。迷ったら見る |
| ツール | 下の表のツールと、それぞれの使い所・例 |
| カメラの見方 | 画像の左右は機体の左右。水平の画角はおよそ 70 度（端の物はおよそ 35 度横。`CAMERA_HFOV_DEG`。DJI の仕様の 82.6° は対角なので、4:3 の映像の水平は 2·atan(tan(41.3°) × 4/5) ≒ 70°）。距離の見積もり方は `[guard] obstacles` で変わる（`"strict"` は見積もりより短めに動く、`"loose"` は頼まれた量をそのまま動く） |
| 機体 | `[guard] cushion = true` の時だけ入る。機体にクッションが付いていて軽く当たっても安全なので、ぶつかる心配だけで断らず、目標のすぐ近くまで寄ってよい。ただし人の顔の前へ進むことと、宙返りで当たることは避ける |
| 安全ルール | 下の表 |

安全ルール（プロンプトの 1〜11）:

| 番号 | 内容 |
| --- | --- |
| 1 | `commands` は最大 `MAX_STEPS_PER_INSTRUCTION` 個。範囲外の値は使わない（システム側でも制限される） |
| 2 | 地上で動くなら先頭に `takeoff`。雑談や質問には `none` |
| 3 | `[guard] obstacles` で変わる。`"strict"`: 進む方向の近くに人・壁・家具が見える、または画像が暗い・ぶれている時は、その方向へ `manual_move` しない。回転か `none` にして理由を返事に書く。`"loose"`: 動く量より近くにぶつかりそうな物がある時だけ断る |
| 4 | `[guard] people` で変わる。`"avoid"`: 人を `approach_target` の目標にしない。人に近づかない。人のいる方向へ `forward` しない。`"allow"`: 人も目標にしてよい（停止ラインで止まる）。人が写っているだけでは断らない |
| 5 | `flip` は電池 `MIN_BATTERY_FLIP` %（50%）以上で、周りに十分な空間が見える時だけ |
| 6 | 電池が 20% 未満なら新しい移動や接近をせず、着陸を勧める（20 は文に直接書いた値。`TRACK_MIN_BATTERY` とは別） |
| 7 | 画像が「なし（映像が届いていない）」の時は `approach_target`・`follow_target` と `flip` を使わない。`manual_move` は方向がはっきりしている時だけで、映像が見えていないことを返事に添える |
| 8 | 指示があいまいなら `none` にして聞き返す |
| 9 | 止めてほしい・やめてほしいと読める発話には、言い方を問わず `stop_action`。「降りて」「着陸して」には `land` |
| 10 | 接近中に別の動きを頼まれたらそのツールを使う。質問や会話だけなら `none`（接近は続く） |
| 11 | 「［確認］」で始まる文は、システムからの操作の後の確かめの依頼。機体の状態と実行の結果で（映像が要るなら `look` して最新の映像で）指示どおりか判断し、できていれば操作なしで短く伝える。足りなければ足りない分だけの操作を出す。同じ失敗を繰り返さない。映像で判断できなければ操作なしで正直に伝える |

これらは LLM への依頼で、守られる保証は無い。コードで強制している制限は [safety.md](safety.md) にある。人を避けること（4）と、手動の移動の前方確認（3）は、コードでは判定しない。

## ツール

`commands` の 1 件が、ツール 1 回分。

| ツール（`action`） | 引数 | 実際の動き |
| --- | --- | --- |
| `approach_target` | `label`（目標の短い名前）、`ymin`・`xmin`・`ymax`・`xmax`（画像の左上 (0, 0)、右下 (1000, 1000) の整数） | 枠から追尾を始め、すぐ戻る。接近は裏で続き、停止ラインで止まる。同じ計画の後ろのステップは実行しない。地上なら先に `takeoff` を置く（離陸後の映像で探し直す） |
| `follow_target` | `approach_target` と同じ | 「ついてきて」「追いかけて」に使う。着いても止まらず、目標との距離を保ってついていく（離れたら進み、近すぎたら下がる）。止まるのは停止の指示・見失い・`[tracking.follow] max_duration_s`。始め方と後ろのステップの扱いは `approach_target` と同じ（[tracking.md](tracking.md#追従follow_target)） |
| `manual_move` | `direction`（`rotate_cw`・`rotate_ccw`・`forward`・`back`・`left`・`right`・`up`・`down`）、`amount`（移動は cm、回転は度） | SDK の `cw`・`ccw`・`forward` などに直して 1 回送る。接近中なら先に接近を止める。上限（`[safety] move_max_cm` = 80 cm など）を超える量は、上限以内に分けて並べるようプロンプトで頼む（「1 m 前」→ `forward` 50 を 2 つ）。目標が画面いっぱいの大きな物（本棚・壁）へ近づく時も、`approach_target` ではなく見積もった距離の `forward` か、見分けやすい一部を枠にするよう頼む |
| `stop_action` | なし | 接近を止め、その場でホバリングする（`_hover()`）。決まった言葉ではなく、止めてほしい・やめてほしい・危ないと読める発話に使うよう頼む（「止まって」「そこまで」「ちょっと待った」など。「始まった」「待ち合わせ」には使わない）。映像は見ない |
| `takeoff` | なし | 離陸 |
| `land` | なし | 着陸 |
| `flip` | `value`（`l`・`r`・`f`・`b`） | 宙返り |
| `none` | なし | 動かない。接近中なら接近は続く |

古い形式の `up`・`down`・`left`・`right`・`forward`・`back`・`cw`・`ccw`（量は `value`）も受け付ける。LLM が古い書き方をしても捨てないため。量が無い時は `manual_move` と同じく既定値を使う。

## 返事の形式と検証

`parse_plan(text)` が、LLM の生の文を `AgentPlan` にする。

1. **JSON を取り出す**（`_extract_json()`）。前後の空白を除き、```` ```json ```` の囲みがあればその中を使う。そのまま `json.loads` できなければ、最初の `{` から最後の `}` までを試す。どれもだめなら「LLM の応答を JSON として解釈できませんでした」。
2. **外側の形**（`_RawResponse`）。`thought`・`reply` は文字列にして前後の空白を除く（`null` は空文字）。`commands` は `null` なら空の配列、オブジェクト 1 つなら配列に包む。知らないキーは捨てる。形が合わなければ「LLM の応答形式が不正です: …」。
3. **コマンド 1 件ずつ**（`DroneCommand`）。`action` は前後の空白を除いて小文字にし、許された名前のどれかであること。`value`・`amount` は数か文字列、座標は数。知らないキーは捨てる。
4. **不正なコマンドから後ろは捨てる**。1 件が不正なら、その件と、それより後ろのすべてを `rejected` に入れる（後ろの件の理由は「前のコマンドが不正だったため破棄」）。途中を抜かして実行すると、意図と違う動きになりうるため。

`AgentPlan.command_dicts()` は、値が `None` の項目を除いた dict の配列を返し、`DroneController.execute()` に渡す。捨てたコマンドは、`routes.instruct()` が記録に「形式が不正なコマンドを破棄しました: …（理由）」として出す。

ここでは形式だけを見る。範囲のクランプは次の `sanitize_command()` が行う。

## クランプ（sanitize_command）

`drone.sanitize_command(raw)` は、1 件を検証して `PlannedStep` にする。使えなければ `ValueError`（ステップは `rejected`）。

| `action` | 検証 | 変換・クランプ |
| --- | --- | --- |
| 許されていない名前 | — | 「許可されていないアクションです: …」 |
| `takeoff`・`land`・`none`・`stop_action` | — | 値なし |
| `approach_target`・`follow_target` | 4 つの座標が数であること。整数に丸めて 0〜1000 に収めた後、幅と高さが 5 以上 | `label`（無ければ `value`、それも無ければ「目標」）を 40 字までにする |
| `flip` | `value` の 1 文字目（小文字）が `FLIP_DIRECTIONS` = {`l`, `r`, `f`, `b`}（drone.py。SDK の決まりなので設定にない）のどれか | `"left"` → `l` のように 1 文字にする |
| `manual_move` | `direction` が 8 つのどれか | `rotate_cw` → `cw` のように SDK の名前にする。量は `amount`（無ければ `value`） |
| 移動（`up`・`down`・`left`・`right`・`forward`・`back`） | 量が数として読めて、0 より大きいこと | 量が無ければ `MANUAL_DEFAULT_CM` = 30 cm（注記「量の指定が無いため既定値」）。丸めて `MOVE_MIN_CM` = 20 〜 `MOVE_MAX_CM` = 80 cm に収める |
| 回転（`cw`・`ccw`） | 同上 | 量が無ければ `MANUAL_DEFAULT_DEG` = 20 度。`ROTATE_MIN_DEG` = 15 〜 `ROTATE_MAX_DEG` = 180 度に収める |

- 量の文字列は最初の数を使う（`"30cm"` → 30）。真偽値と `null` は「数値の指定がありません」、数が無い文字列は「数値として解釈できません: …」。
- 0 以下の量は「量は正の数で指定してください（向きは direction で指定）: …」で却下する（絶対値にすると、頼まれたのと同じ向きに動いてしまうため）。
- 収めた値が元の数と違えば、注記「安全制限: {元の数}{単位} → {収めた値}{単位}」を付ける（元が `"10cm"` のような文字列でも、数だけを書く）。注記は結果の `note` に入り、画面と記録に出る。

| LLM の出力 | 実行するコマンドと注記 |
| --- | --- |
| `{"action": "manual_move", "direction": "forward", "amount": 500}` | `forward 80`。「安全制限: 500cm → 80cm」 |
| `{"action": "manual_move", "direction": "rotate_cw"}` | `cw 20`。「量の指定が無いため既定値」 |
| `{"action": "manual_move", "direction": "left", "amount": 10}` | `left 20`。「安全制限: 10cm → 20cm」 |
| `{"action": "manual_move", "direction": "forward", "amount": -50}` | 却下（`rejected`）。「量は正の数で指定してください（向きは direction で指定）: -50」 |
| `{"action": "manual_move", "direction": "left", "amount": "10cm"}` | `left 20`。「安全制限: 10cm → 20cm」 |
| `{"action": "forward"}`（古い形式・量なし） | `forward 30`。「量の指定が無いため既定値」 |
| `{"action": "flip", "value": "forward"}` | `flip f` |
| `{"action": "spin"}` | `parse_plan()` で捨てる（計画の `rejected` に入り、ステップにならない） |

`up` は実行の直前にもう一度削る。`MAX_HEIGHT_CM` = 200 から今の高さを引いた分までにする。高さが分からなければ上がらない（[safety.md](safety.md)）。

## 実行

`DroneController.execute()` が、クランプした順にステップを実行する。順番の決まり（3 ステップまで、失敗の後は実行しない、接近の後は実行しない、エポックが変わったら取り消し）と、各ステップの確かめは [drone.md](drone.md#コマンドの直列化と計画の取り消し) にある。

各ステップの結果は `StepResult`（`action`・`value`・`requested`・`status`・`note`・`label`。ほかに接近を始めたかの `tracking_started` を持つが、画面と記録には出さない）。`status` は次の 5 つ。

| `status` | 意味 | `_summarize()` の言葉 |
| --- | --- | --- |
| `ok` | 実行した | 成功 |
| `skipped` | 条件が合わず送らなかった（未接続・飛行中でない・3 ステップを超えた など） | スキップ |
| `rejected` | 形式や値が使えなかった | 却下 |
| `aborted` | 停止・緊急操作で取り消した | キャンセル |
| `error` | 送ったが失敗した、または安全の条件で断った | 失敗 |

`routes._summarize()` は結果を「離陸=成功、目標へ接近（赤い箱）=成功」の形の 1 行にし（成功以外は注記を括弧で付ける。結果が無ければ「コマンドなし」）、`LLMAgent.record_outcome()` に渡す。次の指示のプロンプトの「前回の指示の実行結果」に入るので、「もう一回」のような指示に答えられる。

### 操作の後の確認

移動・回転・接近・追従（`manual_move` の移動、回転、`approach_target`、`follow_target`）が 1 つでも成功した時、`routes` は指示の後に `verify` のスレッドを起こし、LLM にもう一度確かめさせる（`[llm] verify_rounds` = 2 回まで。0 で切る）。映像を見るかは、ふつうの指示と同じく LLM が決める。

1. 機体が止まるまで待つ（接近も操作も終わり、`RELOCATE_SETTLE_S` 待つ。上限は `TRACK_MAX_DURATION_S` + `MOVE_TIMEOUT_S`）
2. 記録に「結果を確かめています（n/N）」を出し、`VERIFY_PROMPT`（「［確認 n/N］直前の指示「…」の操作が終わりました。実行の結果: …」。接近の止まった理由も添える）で `think()` を呼ぶ（映像が要るなら LLM が `look` を返し、最新の画像を付けて聞き直す）
3. 考えと返事は記録に `data.check = true` を付けて出し、画面は「AI の返事」に出して読み上げる
4. 操作が無ければ終わる。あれば実行し、また移動・回転・接近が成功していれば次の回へ

追従を始めた時は、これとは別に、追従中の見直し（[tracking.md](tracking.md#追従中の見直しllm)）も動く。

次の指示が来た時、停止・緊急着陸でエポックが変わった時は、確かめを捨てる（結果を出さない、操作もしない）。確かめの LLM を待っている間に来た指示は、その応答（`[llm] timeout_s` まで）を待ってから進む（その間、機体は止まっている）。

## 目標の探し直し

`approach_target` の枠は、LLM が見た画像の座標。機体がその後に動いたり、時間が経ったりすると、枠が今の映像と合わない。そこで `DroneController._start_approach()` は、次の時に `relocate` を呼んで枠を出し直してもらう。

- 同じ計画の前のステップで機体が動いた（離陸・移動・回転・宙返りが成功した）。
- LLM に見せた画像が無い。
- LLM に見せた画像が `APPROACH_SNAPSHOT_MAX_AGE_S` = 10.0 秒より古い（考えるのに時間がかかった）。

`routes.relocate(label)` の流れ:

1. `RELOCATE_SETTLE_S` = 1.0 秒待つ（離陸・移動の直後の揺れが収まるのを待つ）。
2. `llm_snapshot()` で今のフレームを取る。画像が無ければ見つからなかったことにする。
3. 記録に「いまの映像で「{label}」を探し直しています…」を出す。
4. `LLMAgent.locate(label, jpeg)` を呼ぶ。システムの文は `LOCATE_PROMPT`（{label} を探し、見つかれば `{"found": true, "ymin", "xmin", "ymax", "xmax"}`、無ければ `{"found": false}` だけを出す）。
5. 座標を整数に丸めて 0〜1000 に収め、幅と高さが 5 以上なら、枠・そのフレーム・番号を返す。LLM の失敗は記録せずに「見つからない」にする。

見つからなければ、ステップは `error`「いまの映像で「{label}」を見つけられませんでした」。見つかれば、注記「視点が変わったため、いまの映像で目標を探し直しました」を付けて接近を始める。

`locate()` も `plan()` と同じ `_complete()`（同じ温度・JSON モード・ロック）を使う。`judge_stop()` も `_complete()` を使うが、ロックは取らない（下）。

## 止めてほしい発話

止めるかどうかは、決まった言葉では決めず、LLM が発話の意味で決める。「止まって」「ちょっと待った」「そこまで」「危ない」「もういいよ」など言い方は問わず、「始まった」「待ち合わせ」のような止める意味でない発話では止めない。

| その時の様子 | 流れ |
| --- | --- |
| 指示を受け付けられる（何も処理していない。接近中・追従中もここ。接近は裏で続き、`instruct_lock` は取られていない） | いつも通り `think()` で LLM に送る。LLM が `stop_action` を返し、`_hover()` で接近をやめてホバリングする。止める発話は映像を見ずに答えるよう頼んでいるので、待ちは LLM 1 回分 |
| 前の指示を処理中（`instruct_lock` が取れない。LLM が考え中、または計画を実行中） | `routes.interrupt()`。`LLMAgent.judge_stop()` で、止めてほしい発話かだけを短く聞く（`STOP_JUDGE_PROMPT`。画像・会話の記憶なし。`plan()` のロックを取らず、考え中の LLM と並んで聞く）。止めるなら `stop_motion("「{指示}」により接近をやめ、ホバリングします")`（[drone.md](drone.md#その場で停止stop_motion)）。エポックが変わるので、考え中・実行中の計画は取り消される。止める発話でなければ 409 |
| 操作の後の確かめを考えている最中 | 機体は止まっているので、確かめの応答（`[llm] timeout_s` まで）を待ってから、ふつうの指示として LLM に送る |

`judge_stop()` の答えは `{"stop": true / false, "reply": "…"}`。迷ったら止める（その場で止まる方が安全）ように頼んでいる。止めた時の `/api/instruct` は 200 で、`reply` は LLM の返事（無ければ「止まります。」。止められなかった時は `stop_motion()` の文）、`thought`「前の指示の処理中に、止めてほしいという発話だと判断したので、止めました。」、`stopped`（`stop_motion()` の結果）。記録には「user」と「reply」を出し、ログに「処理中の発話 ({声か字}, {秒}s): {指示} -> 止める / 止めない」を出す。

LLM の答えを待つので、止まるまでに LLM の応答 1 回分（数秒）かかる。すぐに止める時は、画面の「その場で停止」（`POST /api/stop`）か、Esc の緊急着陸を使う（[safety.md](safety.md#止める手段)）。LLM に届かない時（タイムアウト・接続できない）は止まらず、502「止めるかどうかを判断できませんでした: …」になる。

## モデルと設定

秘密の 2 つは `.env`、ほかは `config/llm.toml` の `[llm]` で設定する（[config.md](config.md#llm)）。

| 設定 | 置き場所 | いまの値 | 使い方 |
| --- | --- | --- | --- |
| `LLM_BASE_URL` | `.env` | — | OpenAI 互換 API の入口 |
| `LLM_API_KEY` | `.env` | — | API キー。`LLM_BASE_URL` と両方そろわないと LLM は使えない（`Settings.llm_configured`） |
| モデル | `[llm] model`（環境変数 `LLM_MODEL` で上書きできる） | `"gpt-6-luna"` | モデル名。画像を入力できるモデルを使う |
| 推論の深さ | `[llm] reasoning_effort`（環境変数 `LLM_REASONING_EFFORT`） | `"none"` | 空でない時だけ `reasoning_effort` として API に渡す（`low`・`medium`・`high` など、API が受け付ける値） |
| タイムアウト | `[llm] timeout_s`（環境変数 `LLM_TIMEOUT_S`） | 45.0 秒 | OpenAI クライアントのタイムアウト |
| 再試行 | `[llm] max_retries`（`LLM_MAX_RETRIES`） | 1 | OpenAI クライアントの `max_retries` |
| 温度 | `[llm] temperature`（`LLM_TEMPERATURE`） | 0.3 | 応答のばらつき |
| 出力の上限 | `[llm] max_tokens`（`LLM_MAX_TOKENS`）・`max_tokens_reasoning`（`LLM_MAX_TOKENS_REASONING`） | 1500・6000 | 下の「呼び出しの引数」 |
| 履歴 | `[llm] history_turns`（`LLM_HISTORY_TURNS`） | 4 | プロンプトに入れる直近の往復。機体との接続が変わると空にする |
| 操作の後の確認 | `[llm] verify_rounds`（`LLM_VERIFY_ROUNDS`） | 2 | 移動・回転・接近の後に、映像で確かめ直す回数の上限（0〜5。0 で確かめない） |

### 呼び出しの引数

`LLMAgent._complete()` は `chat.completions.create` を次の引数で呼ぶ。

| 引数 | 値 |
| --- | --- |
| `model` | `[llm] model` |
| `temperature` | `LLM_TEMPERATURE` = 0.3 |
| `max_tokens` | `LLM_MAX_TOKENS` = 1500。推論の深さがある時は `LLM_MAX_TOKENS_REASONING` = 6000（推論のトークンも上限に含まれ、`high` で 800 トークンを超える推論が確かめられているため。`config_schema.py` は `max_tokens` ≦ `max_tokens_reasoning` を求める） |
| `reasoning_effort` | `[llm] reasoning_effort` が空でない時だけ |
| `response_format` | `{"type": "json_object"}`（JSON モード。使えないモデルでは外す） |

OpenAI クライアントは `timeout` = `[llm] timeout_s`（45.0 秒）、`max_retries` = `LLM_MAX_RETRIES` = 1 で作る。SDK はタイムアウト・接続エラー・一部の HTTP エラーで `max_retries` 回までやり直すので、いまの値では最悪でタイムアウトの約 2 倍待ってから失敗する。

### JSON モード

API が `response_format` を受け付けず `BadRequestError` を返し、その文に `response_format` が入っていれば、ログに「JSON mode unsupported by {model}; falling back to prompt-only JSON」を出し、JSON モードを外して同じ要求をすぐにやり直す。この後、プロセスが終わるまで JSON モードは使わない（プロンプトの指示と `_extract_json()` だけで JSON を取り出す）。

### 失敗の文

| 失敗 | 文 | `/api/instruct` の HTTP |
| --- | --- | --- |
| LLM が未設定 | 「LLM が設定されていません（.env を確認してください）」（`routes` が先に返す） | 503 |
| タイムアウト | 「LLM の応答がタイムアウトしました」 | 502 |
| 接続できない | 「LLM API に接続できません（インターネット側の接続を確認してください）」 | 502 |
| API のエラー | 「LLM API エラー (HTTP {番号}): {文}」 | 502 |
| 選択肢が空 | 「LLM から応答がありませんでした」 | 502 |
| 本文が空 | 「LLM から空の応答が返りました」。出力トークンの上限で切れた時は「（出力トークン上限）」を付ける | 502 |
| JSON でない | 「LLM の応答を JSON として解釈できませんでした」 | 502 |
| 形が合わない | 「LLM の応答形式が不正です: …」 | 502 |

502 の時は記録に「error」を出す。会話の履歴には入らない。
