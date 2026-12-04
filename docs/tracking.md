# 視覚追尾と接近（tracking.py・vision.py）

`approach_target` で始まる接近の仕組みを書く。LLM は目標の枠を 1 回だけ決め、その後は [tracking.py](../src/tello_llm/tracking.py) の `VisualServo` が、[vision.py](../src/tello_llm/vision.py) の ONNX モデルで目標を追い、rc 指令で近づき、止まる条件で止める。
値は `config/` で設定する（[config.md](config.md)）。ここでは Python の定数名と、いまの値を書く。定数名と `config/` のキーの対応は [config_schema.py](../src/tello_llm/config_schema.py) の `FIELDS` にある（例: `STOP_GROWTH_RATIO` は `[tracking.stop] growth_ratio`）。調整でよく触る物は「[実機での調整](#実機での調整)」の表に並べた。

## 全体

```text
LLM（1 回だけ）: 目標の枠を決める
    │
    ▼
DroneController._start_approach()  … 確かめ・枠をピクセルに・通信確認
    │
    ▼
VisualServo.start()  … テンプレートを作り、2 本のスレッドを始めてすぐ戻る
    ├─ 追尾ループ（servo-{id}、新しいフレームごと）
    │     MixFormerV2-S で枠を更新 → approach_command() で rc を計算 → 止まる条件 → rc lr fb ud yaw
    └─ 深度ワーカー（depth-{id}、最大 DEPTH_MAX_HZ = 5.0 Hz）
          Depth Anything V2 Small で、目標の枠と画面中央の「近さ」を、始めた時の何倍かで測る
```

どの止まる条件でも `rc 0 0 0 0` を `RC_ZERO_REPEATS` = 3 回送り、待機（IDLE）に戻る。機体はその場でホバリングする。

## モデル

### ファイルと出どころ

`tello-llm-models`（[model_fetch.py](../src/tello_llm/model_fetch.py)）が `config/models.toml` の `[models]` に書いた置き場に取得し、SHA-256 が合った時だけ置く（[development.md](development.md#モデルの取得)）。

| 置き場（既定） | 設定 | モデル | 取得元 | ライセンス |
| --- | --- | --- | --- | --- |
| `models/mixformerv2_small.onnx` | `[models] tracker_path`・`tracker_url`・`tracker_sha256` | MixFormerV2-S（単一物体追尾） | [AXERA-TECH/MixFormerV2](https://huggingface.co/AXERA-TECH/MixFormerV2) の `onnx/mixformer_v2_sim.onnx`（元: [MCG-NJU/MixFormerV2](https://github.com/MCG-NJU/MixFormerV2)） | MIT |
| `models/depth_anything_v2_vits.onnx` | `[models] depth_path`・`depth_url`・`depth_sha256` | Depth Anything V2 Small（単眼の相対深度） | [fabio-sim/Depth-Anything-ONNX](https://github.com/fabio-sim/Depth-Anything-ONNX) v2.0.0 の `depth_anything_v2_vits.onnx` | Apache-2.0 |

| ファイル | SHA-256（`[models] tracker_sha256`・`depth_sha256` のいまの値） |
| --- | --- |
| `mixformerv2_small.onnx` | `9863932c9d18e6c75adcbec1871d293440bd350bc08f76707ca8088312e2175c` |
| `depth_anything_v2_vits.onnx` | `d2b11a11c1d4a12b47608fa65a17ee9a4c605b55ee1730c8e3b526304f2562be` |

置き場所は `[models] tracker_path`・`depth_path` で変える（相対パスはプロジェクトのルートから）。環境変数 `TRACKER_MODEL_PATH`・`DEPTH_MODEL_PATH` でも一時的に上書きできる（[config.md](config.md#models)）。モデルを替えても、前処理と後処理は [vision.py](../src/tello_llm/vision.py) がこの 2 つのモデルに合わせて書いてあるので、同じ形式の物でないと動かない。

### ONNX Runtime のセッション

`create_session(path, threads)` の設定:

| 項目 | 値 |
| --- | --- |
| 実行プロバイダ | `CPUExecutionProvider` だけ |
| `intra_op_num_threads` | 追尾は `[models] tracker_threads`、深度は `[models] depth_threads`（環境変数 `ONNX_TRACKER_THREADS`・`ONNX_DEPTH_THREADS` でも上書きできる）。いまの値は 0 = 自動で、追尾は論理コア数 ÷ 5 を 2〜6 に、深度は ÷ 4 を 2〜8 に収めた数 |
| `inter_op_num_threads` | 1 |
| 実行モード | `ORT_SEQUENTIAL` |
| グラフ最適化 | `ORT_ENABLE_ALL` |
| ログ | 重大度 3（エラー以上） |

既定のスレッド数は、追尾と深度を同時に動かしても映像のデコードを詰まらせないように決めてある。

### 読み込みと「使えない」の判定

- `DroneController` を作る時、`VisualServo.preload()` が `onnx-load` スレッドで 2 つのモデルを読む（最初の接近の待ちを減らすため）。ログに「ONNX モデルを読み込みました（… 秒）: 追尾 … (N threads)・深度 … (518, 518) (N threads)」が出る。
- 読み込みに失敗すると、その文を覚える。以後 `availability()` は「使えない」を返し、`approach_target` は「目標への接近は使えません: …」で失敗する。モデルを取得した後は、アプリを起動し直す。
- ファイルが無い時の文は「モデルファイルがありません: …（.\uv.exe run tello-llm-models で取得できます）」。画面はこの理由を知らせに出し、LLM のプロンプトにも「使えない」と書く。
- セッションは使い回し、追尾の状態（`MixFormerTracker`）だけを接近ごとに作り直す。

## 接近の始め方

`approach_target` のステップは、`DroneController._run_step()` が「接続済み・通信が途絶していない・飛行中」を確かめた後、`_start_approach()` に渡す。

| 順 | すること | 失敗の時 |
| --- | --- | --- |
| 1 | 操作画面が開いているか（Web 画面から呼んだ時だけ。`watched`） | `error`「操作画面との接続が無いため接近を始めません（画面を開いたまま指示してください）」 |
| 2 | モデルが使えるか（`availability()`） | `error`「目標への接近は使えません: …」 |
| 3 | 電池が `TRACK_MIN_BATTERY` = 15% 以上か | `error`「バッテリー N% では接近を始めません（15% 以上が必要）」 |
| 4 | LLM に見せた画像が使えるか。画像があり、`APPROACH_SNAPSHOT_MAX_AGE_S` = 10.0 秒以内で、同じ計画で機体が動いていない | 使えなければ探し直す（[llm.md](llm.md#目標の探し直し)）。見つからなければ `error` |
| 5 | 0〜1000 の枠をピクセルの `(x, y, w, h)` にする | — |
| 6 | 短い辺が `TRACK_MIN_BOX_PX` = 16 px 以上か | `error`「目標が小さすぎて追えません。もう少し近づいてから指示してください」 |
| 7 | すでに停止ライン（幅 `STOP_WIDTH_RATIO` = 0.6 以上、または面積 `STOP_AREA_RATIO` = 0.35 以上）か | 接近せず `ok`「すでに目標の手前にいます」（接近は始めていないので、同じ計画の後ろのステップは実行する） |
| 8 | `_cmd_lock` の中で `_handshake()`（[drone.md](drone.md#動かす前の通信確認ハンドシェイク)） | `error` |
| 9 | エポックが変わっていないか | `aborted` |
| 10 | `VisualServo.start(frame, box_px, label, seq, should_start=…)` | モデルの例外は `error`。始める直前に止められていたら `aborted`（画面が閉じていたら `error`） |

`VisualServo.start()` は次をしてすぐ戻る。

1. モデルを読む（まだなら）。
2. 前の接近があれば `cancel(None)` で解除する（rc 0 を送ってから切り替える）。
3. LLM が見たフレーム（または探し直したフレーム）と枠で `MixFormerTracker.init()` する。
4. `cancel()`・`halt_now()` と同じロック（`_lock`）の中で `should_start()` を確かめる。`DroneController` が渡すのは「エポックが変わっていない、かつ操作画面が開いている」。偽なら始めずに `False` を返す。
5. `_Run`（接近 1 回分の状態）を作り、追尾ループ `servo-{id}` と深度ワーカー `depth-{id}` を始めて `True` を返す。

4 は、モデルの読み込みとテンプレート作り（1〜3）の間に来た停止・緊急操作を見落とさないため。その時の `cancel()`・`halt_now()` は、まだ `_Run` が無いので何も止めない。停止・緊急操作・画面の切断は、取り消す前にエポックを進める（[drone.md](drone.md#エポック)）ので、4 が先なら取り消しが `_Run` を見つけ、4 が後なら `should_start()` が偽になる。

ステップの結果は `ok`「接近を始めました」（`StepResult.tracking_started` が真）。同じ計画の後ろのステップは実行しない。

## 追尾（MixFormerV2-S）

`MixFormerTracker` は公式実装（MCG-NJU/MixFormerV2 の `lib/test/tracker/mixformer2_vit_online.py`）と同じ前処理・切り出し・枠の戻し方を、torch を使わずに numpy と OpenCV で行う。切り出しの設定は公式の `experiments/mixformer2_vit_online/224_depth4_mlp1_score.yaml` と同じ。

### 入力

モデルの入力は 3 つで、この順（公式の ONNX 書き出しの順）。数が違えば「追尾モデルの入力が想定と違います」。

| 入力 | 大きさ | 中身 |
| --- | --- | --- |
| テンプレート | 112×112（`TEMPLATE_SIZE` = 112） | 最初の枠の見た目。接近の間は変えない |
| オンラインテンプレート | 112×112 | 確かなフレームから作り直す見た目 |
| 探索領域 | 224×224（`SEARCH_SIZE` = 224） | 前の枠の周りを切り出した物 |

`TEMPLATE_SIZE`・`SEARCH_SIZE`・`TEMPLATE_FACTOR`・`SEARCH_FACTOR` は [vision.py](../src/tello_llm/vision.py) の定数。モデルの学習と書き出しの時に決まった値なので、`config/` には置かない。

### 切り出し（`sample_target()`）

枠の中心を中心に、一辺 `ceil(sqrt(w × h) × factor)` の正方形を切り出し、`out_size` に縮める。画像の外は黒で埋める。

| 切り出し | `factor` | `out_size` | 例: 枠が 100×100 px の時 |
| --- | --- | --- | --- |
| テンプレート | `TEMPLATE_FACTOR` = 2.0 | 112 | 200×200 px を 112×112 に |
| 探索領域 | `SEARCH_FACTOR` = 4.5 | 224 | 450×450 px を 224×224 に |

公式は「切り出し → 余白を足す → `cv2.resize`」だが、大きな枠では巨大な中間画像ができるので、同じ写像を `cv2.warpAffine` 1 回で行う（画素の中心の合わせ方も `cv2.resize` と同じ）。

切り出した画像は RGB にし、0〜1 にして ImageNet の平均（0.485, 0.456, 0.406）を引き、標準偏差（0.229, 0.224, 0.225）で割り、`1×3×H×W` の float32 にする（`_to_tensor()`）。

### 出力と信頼度

| 出力 | 扱い |
| --- | --- |
| `pred_boxes` | 探索領域の中の `(cx, cy, w, h)`（0〜1）。平均を取って探索領域の大きさに戻し、前の枠の中心を基準に元の画像の座標へ移す |
| `pred_scores` | 信頼度。0〜1 に収めてそのまま使う |

この ONNX は書き出しの時点で sigmoid を含んでいる（コードの注記: 参照動画で 0.0016〜0.99995、対象を消すと 0.02）。公式の追尾器のようにもう一度 sigmoid を掛けると 0.02 が約 0.5 になり、見失いを検知できない。

新しい枠は `clip_box()` で画像の中に収める（端から 10 px は残し、辺は 10 px 以上）。

### オンラインテンプレート

接近すると目標の見た目が大きく変わるので、テンプレートを作り直す。

- 信頼度が `TRACKER_UPDATE_MIN_SCORE` = 0.5 を超え、かつその区間でいちばん高いフレームから、新しい枠でテンプレートを切り出して候補にする。
- `TRACKER_UPDATE_INTERVAL` = 25 フレームごとに、候補をオンラインテンプレートにし、候補を最初のテンプレートに戻す。
- 公式の LaSOT 向けの設定（200）より短い。30 fps なら約 0.83 秒ごと。

## 深度（Depth Anything V2 Small）

### 入力と出力

`DepthEstimator` は、モデルの入力の大きさが固定ならその大きさ、可変なら 518×518（14 の倍数）でフレームを入れる。取得するモデルは入力が 518×518 に固定されているので、可変の時の 518 は使われない（大きさは起動時のログに出る）。

- フレームを RGB にし、入力の大きさへ `INTER_CUBIC` で縮める。縦横比は保たない。
- 追尾と同じ ImageNet の正規化をする。
- 出力は相対的な逆深度のマップ（大きいほど近い）。メートルではない。

### 2 つの読み（`depth_readings()`）

| 読み | 範囲（0〜1 の正規化座標） | 値 |
| --- | --- | --- |
| 目標 | 目標の枠の中央 50%（枠の左右と上下をそれぞれ 25% ずつ削った範囲） | 中央値 |
| 画面中央 | `DEPTH_CENTER_REGION` = (0.35, 0.30, 0.65, 0.70)。x 35〜65%、y 30〜70% | 90 パーセンタイル（近い側） |

枠は 0〜1 の座標で渡すので、深度マップの縦横比が変わっていても合う。範囲は最低 1 画素。

画面中央の読みは、目標の手前にある別の物（進む先の障害物）を見るため。近い側の値を取るので、範囲の一部に近い物があれば上がる。

### 基準と倍率

逆深度は相対値なので、接近を始めた時の値を基準に「何倍近づいたか」で見る。

1. 最初の結果で基準を決める。
   - 下限 `floor` = 最初の深度マップの 99 パーセンタイル × 0.05。遠くの物の逆深度は 0 に近く、わずかな揺れで倍率が跳ねるので、画面の近い側の 5% を下限にする。
   - 目標の基準 = max(目標の読み, 下限)。
   - 画面中央の基準 = max(画面中央の読み, 目標の読み, 下限)。始めに目標が中央に無くても、後から中央に入っただけで「急に近づいた」としないため。
2. 毎回、倍率 = max(読み, 下限) / 基準 を、目標と画面中央それぞれで出す。直近 2 回の平均を使う。
3. 到達率に直す。

```text
深度の到達率（目標）   tp = max(0, (目標の倍率 − 1) / (DEPTH_DANGER_RATIO − 1))
深度の到達率（中央）   cp = max(0, (中央の倍率 − 1) / (DEPTH_DANGER_RATIO − 1))
depth_progress = max(tp, cp)   … どちらが決めたか（target / center）も返す
```

`DEPTH_DANGER_RATIO` = 3.0 なので、倍率 2.0 で 0.5、3.0 で 1.0（止まる）。逆深度はおよそ 1/距離 に比例するので、3.0 倍は距離が始めの約 3 割になった所（`config/approach.toml` の `[depth] danger_ratio` の注記）。実機の記録を見て調整する前提の値（[config.md](config.md#安全に関わる値)）。

深度ワーカー（`_depth_loop()`）は、追尾ループが置いた最新の（フレーム, 正規化した枠, 受信時刻）を取り、前と同じフレームなら 0.02 秒待つ。推論の後、最大 `DEPTH_MAX_HZ` = 5.0 Hz になるよう待つ。結果には、元のフレームの受信時刻と推論時間を残す。

`_depth_progress()` は、結果がまだ無いか、最後の結果が届いてから `DEPTH_STALE_S` = 3.5 秒を超えていれば `None` を返す。`None` の間は前進しない（向きと高さの合わせは続ける）。

## 1 フレームの処理

追尾ループ `_track()` は、止められるまで次を繰り返す。

1. 新しいフレームを最大 0.1 秒待つ。止められていたら終わる。
2. 新しいフレームが無い、または受信から `TRACK_FRAME_TIMEOUT_S` = 0.5 秒を超えている: 最後の新しいフレームから 0.5 秒を超えていたら止める（`video`）。そうでなければ 1 に戻る。
3. `MixFormerTracker.update()` で枠と信頼度を出す。
4. 機体の様子（`_flight_info()`）を見る。未接続・通信が途絶なら止める（`link`）、飛行中でなければ止める（`landed`）、電池が `TRACK_ABORT_BATTERY` = 10% 未満なら止める（`battery`）、始めてから `TRACK_MAX_DURATION_S` = 60.0 秒を超えたら止める（`timeout`）。
5. 深度の到達率を読む。
6. 信頼度が `TRACK_SCORE_MIN` = 0.35 以上なら「確か」。確かでなければ見失いの回数を 1 増やし、確かなら 0 に戻す。
7. 拡大率の基準がまだ無く、確かなフレームなら、枠の大きさを集める（後述）。
8. `approach_command()` で rc を計算する。
9. 確かでない、または拡大率の基準がまだ無いなら、送る rc は `(0, 0, 0, 0)`。前後の速さの履歴もこの値にする（次に動く時は、また 0 から加速する）。
10. 枠・信頼度・到達率・rc を画面用に置き、深度ワーカーにフレームと枠を渡す。
11. 止まる条件（見失い・停止ライン・拡大率・深度）を見る。信頼度に関係なく見る（止まる側は常に安全）。
12. 前の rc の送信から 0.8 / `TRACK_RC_MAX_HZ`（≒ 26.7 ms）以上経っていれば rc を送る。新しいフレームごとに送り、フレームが速すぎる時だけ間引く（揺らぎの分 2 割の余裕）。

止まる条件に当たったフレームの rc は送らず、代わりに rc 0 を `RC_ZERO_REPEATS` = 3 回送る。

## 制御則（`approach_command()`）

`[tracking.control] mode = "progress"` の時の前後の速さと、どちらの時も使う旋回・上下の式。`"distance"`（いまの既定）の前後は、後の「距離をリアルタイムに見る制御」。

1 フレーム分の比例制御。入力は枠 `(x, y, w, h)`、画面の大きさ `W`・`H`、深度の到達率、高さ、前の前後の速さ、前のフレームからの時間、拡大率の基準。

### 画面の中心からのずれ

```text
e_x = (x + w/2 − W/2) / (W/2)    … -1（左端）〜 1（右端）
e_y = (y + h/2 − H/2) / (H/2)    … -1（上端）〜 1（下端）
```

### 軸ごとの式

| 軸 | rc の位置 | 式 | 定数 |
| --- | --- | --- | --- |
| 左右 `lr` | 1 番目 | 常に 0 | — |
| 前後 `fb` | 2 番目 | 下の「前後」 | `FB_MAX` = 35、`FB_MIN` = 12、`FB_SLOW_START` = 0.4、`FB_ACCEL_PER_S` = 40.0、`FB_ALIGN_START` = 0.3、`FB_ALIGN_STOP` = 0.6 |
| 上下 `ud` | 3 番目 | `abs(e_y) < UD_DEADZONE` なら 0、そうでなければ `round(clamp(−UD_GAIN × e_y, ±UD_MAX))` | `UD_GAIN` = 30.0、`UD_MAX` = 20、`UD_DEADZONE` = 0.15 |
| 旋回 `yaw` | 4 番目 | `abs(e_x) < YAW_DEADZONE` なら 0、そうでなければ `round(clamp(YAW_GAIN × e_x, ±YAW_MAX))` | `YAW_GAIN` = 60.0、`YAW_MAX` = 50、`YAW_DEADZONE` = 0.05 |

- **旋回**: 目標が右（`e_x` が正）なら正（右回り）。`abs(e_x)` が 40 / 60 ≒ 0.67 以上で上限 40 に張り付く。
- **上下**: 目標が画面の下（`e_y` が正）なら負（下がる）。前進中は機首が下がって目標が画面の上へずれて見えるので、`UD_DEADZONE` = 0.15 の小さなずれでは高さを変えない。`abs(e_y)` が 20 / 30 ≒ 0.67 以上で上限 20。
- **高さの制限**: 高さが分かっている時、`MAX_HEIGHT_CM` − `UD_CEILING_MARGIN_CM` = 200 − 10 = 190 cm 以上では上がらない（`ud > 0` を 0 に）、`TRACK_MIN_HEIGHT_CM` = 20 cm 以下では下がらない（`ud < 0` を 0 に）。高さが分からない時は、上限と下限を守れないので上下に動かない（`ud` = 0）。

### 前後

1. **目標の速さ**。深度の到達率が `None`（まだ無い・古い）なら 0。そうでなければ到達率 `progress`（後述）で決める。

   ```text
   progress ≦ FB_SLOW_START: fb_target = FB_MAX
   progress > FB_SLOW_START: fb_target = max(FB_MIN, FB_MIN + (FB_MAX − FB_MIN) × (1 − progress) / (1 − FB_SLOW_START))
   ```

   | `progress` | 0.4 以下 | 0.55 | 0.7 | 0.85 | 1.0 |
   | --- | --- | --- | --- | --- | --- |
   | `fb_target` | 35 | 29.25 | 23.5 | 17.75 | 12 |

2. **向きが合うまで絞る**（横にずれたまま進まない）。

   | `abs(e_x)` | 倍率 |
   | --- | --- |
   | `FB_ALIGN_START` = 0.3 以下 | 1 |
   | 0.3〜0.6 | `(FB_ALIGN_STOP − abs(e_x)) / (FB_ALIGN_STOP − FB_ALIGN_START)`（例: 0.45 で 0.5） |
   | `FB_ALIGN_STOP` = 0.6 以上 | 0（向きを合わせるまで前進しない） |

3. **加速だけをなめらかにする**。目標の速さが前の値より大きい時だけ、1 秒あたり `FB_ACCEL_PER_S` = 40.0 までしか上げない。減速と停止はすぐに効かせる。30 fps なら 1 フレーム約 1.3 ずつ上がり、0 から 35 まで約 0.9 秒。

   ```text
   fb = min(fb_target, prev_fb + FB_ACCEL_PER_S × dt)   … fb_target > prev_fb の時
   fb = fb_target                                       … それ以外
   ```

`DroneController._send_rc()` が最後に各値を整数にし、-100〜100 に収めて送る。

## 到達率

到達率（`progress`）は「止まる所までどれだけ来たか」。3 つの大きい方を使い、1 以上で止まる。減速（`FB_SLOW_START` から先）もこの値で決まる。

| 種類 | 式 | 1 になる所 |
| --- | --- | --- |
| 大きさ `size_progress` | `max((w/W) / STOP_WIDTH_RATIO, (w·h)/(W·H) / STOP_AREA_RATIO)` | 枠の幅が画面の 50%、または面積が 25% |
| 拡大率 `growth_progress` | `max(0, (growth − 1) / (STOP_GROWTH_RATIO − 1))`、`growth = max(w / base_w, h / base_h)`。基準が決まるまでは 0 | 枠が始めの 5 倍 |
| 深度 `depth_progress` | 前節の `max(tp, cp)`。無い・古い時は 0 として扱う | 目標か画面中央の逆深度が始めの 3.0 倍 |

```text
progress = max(size_progress, growth_progress, depth_progress または 0)
```

## 距離をリアルタイムに見る制御（`distance_command()`）

`[tracking.control] mode = "distance"`（既定）と、追従の時の前後の速さ。旋回と上下は `approach_command()` と同じ。
深度の推定は飛行中に 1 回 2 秒ほどかかり、近さに気づくのが遅れる（ドアに当たった原因）。そこで、毎フレーム（10〜30 fps）測れる**枠の大きさ**から、距離と近づく速さを測って速さを決める。

### 近さ

見かけの大きさは距離にほぼ反比例するので、停止ラインに対する「近さ」を長さの比にそろえる（`closeness_of()`）。

```text
near = max((w/W) / STOP_WIDTH_RATIO, sqrt((w·h)/(W·H) / STOP_AREA_RATIO), growth / STOP_GROWTH_RATIO)
     ≒ 停止ラインの距離 / いまの距離        … 1 で停止ラインの距離。0.5 ならその 2 倍の所
```

`growth` の項は接近だけ（追従は目標が動くので、始めの大きさとの比は使わない）。面積は平方根を取り、幅と同じ「長さ」の比にする。

### 残りの距離と近づく速さ

```text
e      = ln(目指す近さ / near)  ≒ ln(いまの距離 / 目指す距離)   … 目指す近さは接近 1、追従 hold
rate   = d ln(near) / dt                                         … 直近 RATE_WINDOW_S 秒の最小二乗の傾き（正 = 近づいている）
ttc    = ln(1 / near) / rate                                     … いまの近づき方のまま、停止ラインに着くまでの秒数
```

`rate` は「近づく速さ ÷ 距離」なので、絶対の距離が分からなくても、着くまでの秒数が出る（単眼の time-to-contact）。

### 前後の速さ

1. `e > 0`（遠い）: `fb_target = clamp(DISTANCE_GAIN × e, 下限, 上限)`。上限は接近 `FB_MAX`、追従 `FOLLOW_FB_MAX`。下限は接近 `FB_MIN`（止まる所まで這って進み切る）、追従 0。
   - 深度が無い・古い間、前の物に近すぎる間（深度の到達率 1 以上）、`abs(e_x) ≧ FB_ALIGN_STOP` の間は進まない。`FB_ALIGN_START` を超えたら絞る（`approach_command()` と同じ）。
   - **近づき方の上限**: `rate > ln(1/near) / TTC_S`（`TTC_S` 秒より早く停止ラインに着く）なら、`fb_target = min(fb_target, max(下限, prev_fb × 許す rate / rate))`。速さと距離の換算が分からなくても、測った近づき方との比で絞れる。止まる所に近いほど許す近づき方が小さくなるので、手前で自然に遅くなり、慣性で行き過ぎにくい。
2. 追従で `abs(e) < FOLLOW_DEADBAND`: 0（保つ距離の前後で揺れない）。
3. `e < 0`（追従で近すぎる）: `fb = max(−FOLLOW_BACK_MAX, DISTANCE_GAIN × e)`。後ろは見えないので遅く下がる。0 なら下がらない。
4. 前への加速だけを `FB_ACCEL_PER_S` でなめらかにする。減速・停止・後退はすぐ効かせる。

止まる条件（停止ライン・拡大率・深度）は `"progress"` と同じ。`"distance"` は速さの決め方だけを変える。

## 追従（`follow_target`）

LLM が `follow_target` を選ぶと、`VisualServo.start(..., follow=True)` で始まる。接近との違い:

| | 接近（`approach_target`） | 追従（`follow_target`） |
| --- | --- | --- |
| 目指す所 | 停止ライン（近さ 1）で止まる | 近さ `FOLLOW_HOLD`（0.7 ≒ 停止ラインの距離の 1.4 倍）を保ち続ける |
| 前後 | 前だけ | 前と後ろ（後ろは `FOLLOW_BACK_MAX` まで） |
| 前の速さの上限 | `FB_MAX` = 35 | `FOLLOW_FB_MAX` = 50 |
| 着いた・拡大率・目標の深度 | 止まる | 止まらない（目標が動くので、始めの大きさ・奥行きとの比を使わない） |
| 画面中央の深度が近すぎる | 止まる | 前に進まないだけ（下がるのはよい） |
| 時間の上限 | `TRACK_MAX_DURATION_S` = 60 秒 | `FOLLOW_MAX_DURATION_S` = 180 秒 |
| すでに手前にいる時 | 始めない（「すでに目標の手前にいます」） | 始める（下がって距離を取る） |

見失い・映像・通信・電池・着地・取り消しで止まるのは同じ。見失って止まった時は、操作の後の確認（[llm.md](llm.md#操作の後の確認)）で LLM が映像を見直し、見えていれば `follow_target` を出し直せる（`[llm] verify_rounds` 回まで）。

## 止まる条件

どれか 1 つで止まり、`rc 0 0 0 0` を `RC_ZERO_REPEATS` = 3 回送り、最後の結果（`last`）に理由を残して、記録に文を出す。上から順に見る（`video` はフレームを待つ所、`link`〜`timeout` は追尾の後、`lost`〜`depth` は rc の計算の後）。

| 条件 | 定数 = 値 | 理由（`kind`） | 記録の種類 | 文 |
| --- | --- | --- | --- | --- |
| 新しいフレームが来ない | `TRACK_FRAME_TIMEOUT_S` = 0.5 秒 | `video` | 注意 | 「映像が途切れたため接近をやめ、ホバリングします」 |
| 未接続・状態パケットの途絶 | `LINK_LOST_AFTER_S` = 3.0 秒 | `link` | 注意 | 「機体との通信が途絶えたため接近をやめました」 |
| 飛行中でなくなった | — | `landed` | 注意 | 「機体が飛行中ではなくなったため接近をやめました」 |
| 電池が下がった | `TRACK_ABORT_BATTERY` = 10% 未満 | `battery` | 注意 | 「バッテリーが N% に下がったため接近をやめ、ホバリングします」 |
| 時間切れ | `TRACK_MAX_DURATION_S` = 60.0 秒 | `timeout` | 注意 | 「60 秒以内に到達できなかったため停止しました」（秒は `TRACK_MAX_DURATION_S` から） |
| 見失い | `TRACK_SCORE_MIN` = 0.35 未満が `TRACK_LOST_FRAMES` = 15 フレーム続いた（30 fps で約 0.5 秒） | `lost` | 注意 | 「ターゲット見失いにより停止しました」 |
| 停止ライン | `STOP_WIDTH_RATIO` = 0.6（幅）または `STOP_AREA_RATIO` = 0.35（面積）。下の「確かめた値」で見る | `arrived` | 機体 | 「「{label}」の手前に着きました」 |
| 拡大率 | `STOP_GROWTH_RATIO` = 5.0 倍 | `arrived` | 機体 | 「「{label}」に十分近づいたため止まりました（始めの距離の約 1/5）」（5 は `STOP_GROWTH_RATIO` から） |
| 深度（目標） | `DEPTH_DANGER_RATIO` = 3.0 倍 | `depth` | 注意 | 「「{label}」に十分近づいたため止まりました（奥行きの推定）」 |
| 深度（画面中央） | `DEPTH_DANGER_RATIO` = 3.0 倍 | `depth` | 注意 | 「前の物に近づきすぎたため止まりました」 |
| 追尾ループの例外 | — | `error` | 失敗 | 「接近中にエラーが発生したため止まり、ホバリングします」 |
| 深度ワーカーの例外 | — | `error` | 失敗 | 「奥行きの推定に失敗したため接近をやめ、ホバリングします」 |
| 追尾ループが想定外に終わった | — | `error` | 注意 | 「接近を終えてホバリングします」 |

外からの取り消し:

| きっかけ | 呼ぶ物 | 理由（`kind`） | 記録 |
| --- | --- | --- | --- |
| 手動の操作（離着陸・移動・回転・宙返り） | `cancel()` | `cancelled` | 機体「手動の操作のため接近をやめました」 |
| 停止ボタン（`POST /api/stop`・WebSocket の `stop`） | `cancel()` | `cancelled` | 機体「停止ボタンにより接近をやめ、ホバリングします」 |
| 止めてほしい発話（前の指示の処理中に届き、LLM が止めると判断した） | `cancel()` | `cancelled` | 機体「「{指示}」により接近をやめ、ホバリングします」 |
| `stop_action` | `cancel()` | `cancelled` | 機体「停止の指示により接近をやめ、ホバリングします」 |
| 画面との WebSocket がすべて切れた | `cancel(level="warn")`（その前にエポックを進め、実行待ち・考え中の計画も破棄） | `cancelled` | 注意「Web 画面との接続が切れたため、接近をやめてホバリングします」 |
| 新しい `approach_target` | `cancel(None)` | `cancelled` | なし（`last` の文は「接近をやめました」） |
| 手動の操作中の停止・終了時 | `cancel(None)` | `cancelled` | なし |
| 緊急着陸・モーター停止 | `halt_now()` | `emergency` | 接近の記録はなし（`last` の文は「緊急操作のため接近を中止しました」。緊急の記録は `DroneController` が出す） |

画面は `kind` を札の言葉に直して出す（`app.js` の `WORDS.stop`、[ui.md](ui.md#様子の言葉appjs-の-words)）。

## 拡大率の基準と、置いている理由

### 基準の決め方

- 接近を始めた直後、確かな（信頼度 `TRACK_SCORE_MIN` = 0.35 以上の）フレームの枠の幅と高さを `TRACK_BASELINE_FRAMES` = 5 フレーム分集める。
- 基準 = (幅の中央値, 高さの中央値)。追尾器の枠だけから決める。
- 基準が決まるまでは機体を動かさない（rc 0）。拡大率の到達率も 0。

LLM の枠は粗いので、追尾器が合わせた枠の中央値を使う。以前は「細い物では追尾器の枠が太りやすい」として LLM の枠と小さい方を取っていたが、基準（LLM の枠）と今の枠（追尾器の枠）を別の物で測ることになり、小さな目標で LLM の枠が追尾器の枠よりずっと小さいと、動く前に「始めの 5 倍」になって止まった（2026-12-04 の実機。紫の椅子で 0.4 秒で止まった）。追尾器の枠どうしで比べれば、太り方は始めと今でほぼ同じなので、倍率は正しく出る。

`growth = max(w / base_w, h / base_h)` と、幅と高さの大きい方を使う。近づいて片方が画面の端で切れても、もう片方で測れる。見かけの大きさは距離にほぼ反比例するので、4 倍は距離が始めの約 1/4。

### なぜ置くか（細い物）

停止ライン（幅 50% / 面積 25%）は、ふつうの大きさの物には合うが、柱・机や椅子の脚のような細い物では、枠が停止ラインに届く前にぶつかる距離まで寄ってしまう。相対深度も、その物がシーンでいちばん近い物になると頭打ちになり、倍率が伸びない。そこでモデルに頼らない幾何の安全網として、拡大率の上限を置いている。

拡大率は「始めの距離」に対する割合なので、止まる距離は始めた距離で変わる。例えば 4 m から始めれば約 80 cm、1 m から始めれば約 20 cm で止まる。

### 確かめた値と、速さの下限（接近だけ）

停止ラインと拡大率は、1 フレームの値ではなく**確かめた値**で見る。

- 確かな（信頼度が `TRACK_SCORE_MIN` 以上の）フレームごとに、近さ・大きさの到達率・拡大率の到達率・到達率を、直近 `STOP_CONFIRM_FRAMES` = 2 フレーム分だけ持つ。
- その最小が「確かめた値」。追尾器の枠が 1 フレームだけ跳ねても、止まらない。
- 確かめた値のそれまでの最大（`peak_*`）が 1 に達したら止まる。

同じ最大を、速さを決める時の下限にもする（`distance_command()` の `floor_near`、`approach_command()` の `floor_progress`）。止まっている物へ前に進むだけなら、近さは減らない。ところが、近づいた目標が画面の端からはみ出すと枠が小さく見え、遠いと見なして速くなる（2026-12-04 の実機で、机の天板に近づく最後に前の速さが 35 まで上がった）。下限があれば、はみ出しても速くならない。止まる判定は、その時に測れた値で行う。

追従は目標が動くので、この下限と確かめは使わない（停止ラインでも止まらない）。

## 追従中の見直し（LLM）

追尾器は、似た物・背景に移っても信頼度が下がらないことがある（2026-12-04 の実機で、人の追従が 40 秒ほど別の物を追っていた）。そこで追従中は、`routes.follow_check()` が `[tracking.follow] recheck_s` = 6 秒ごとに、いまの映像で LLM に目標を探してもらう（`locate()`）。

| LLM の答え | すること |
| --- | --- |
| 見つかり、追尾の枠との重なり（IoU）が `recheck_iou` = 0.3 以上 | 何もしない |
| 見つかったが、重なりが 0.3 未満 | LLM の枠で追尾を掛け直す（`VisualServo.relock()`。枠はそのフレームの物なので、そのフレームで初期化してから今のフレームを追う）。記録に「「{label}」の枠を、いまの映像で掛け直しました」 |
| 見つからない回が `recheck_misses` = 2 回続いた | 追従をやめてホバリングする（「「{label}」が映像に見当たらないため、追従をやめてホバリングします」）。この後、操作の後の確認で LLM が映像を見直し、見えていれば追従を出し直せる |

1 回ごとに LLM を 1 回呼ぶ（2〜5 秒）。その間に来た指示の LLM は、終わるのを待つ。`recheck_s = 0` で見直さない。

## 止め方

| 関数 | 呼ぶ所 | rc を止める | rc 0 を `RC_ZERO_REPEATS` 回 | スレッドの終わりを待つ | 記録 |
| --- | --- | --- | --- | --- | --- |
| `_finish(run, message, kind, level)` | 追尾ループ・深度ワーカーの中 | する | する | しない | する |
| `cancel(reason, level="system")` | 外（手動の操作・停止・画面の切断など） | する | する | する（各 1.5 秒まで） | `reason` がある時 |
| `halt_now()` | 緊急着陸・モーター停止 | する | しない | しない | しない |

- rc の送信（`_send_rc()`）と止める処理は `_rc_lock` で守る。止める側がこのロックの中で「止めた」印を立てるので、その後は追尾ループの rc が 1 つも出ない。
- `halt_now()` が rc 0 を送らず待たないのは、すぐ後に `DroneController` が `stop` / `land` / `emergency` を送るため。rc 0 で上書きしない。
- rc 0 は UDP の取りこぼしに備えて `RC_ZERO_INTERVAL_S` = 0.04 秒おきに `RC_ZERO_REPEATS` = 3 回送る（`_zero_burst()`）。
- 止まると `last`（`label`・`kind`・`message`・`progress`・`elapsed_s`・時刻）を残し、ログに「接近を終了 ({kind}): {message}  到達率 N%」を出す。`last` は画面と、次の指示のプロンプトに出る。

## 制御の状態

`DroneController.status()` と `telemetry()` の `control` は、接近が動いていれば `tracking`、手動の SDK コマンドを送って応答を待っている間（`_manual`）なら `manual`、どちらでもなければ `idle`。

```mermaid
stateDiagram-v2
    [*] --> IDLE
    IDLE --> MANUAL: 離着陸・移動・回転・宙返りを送る
    MANUAL --> IDLE: 応答・失敗・取り消し
    IDLE --> TRACKING: approach_target（VisualServo.start）
    TRACKING --> TRACKING: 新しい approach_target（前の目標を解除して切り替え）
    TRACKING --> IDLE: 止まる条件（rc 0 を 3 回）
    TRACKING --> IDLE: 停止・stop_action・画面の切断（cancel、rc 0 を 3 回）
    TRACKING --> IDLE: 緊急着陸・モーター停止（halt_now）
    TRACKING --> MANUAL: 手動の操作（cancel して MANUAL_AFTER_CANCEL_S 後に送る）
```

- IDLE では rc を送り続けない。止まった時の rc 0 の後、Tello は自分でその場にとどまる。
- MANUAL は `_cmd_lock` の中で SDK のコマンドを送っている間だけ。終われば IDLE。
- TRACKING から MANUAL へは、先に接近を解除して rc 0 を送り、`MANUAL_AFTER_CANCEL_S` = 0.2 秒待ってから手動のコマンドを送る。

## 実機での調整

値は `config/` で変える（[config.md](config.md)）。まず広い場所で、目標を画面の中ほどに大きめに映してから試す。

### 見る物

| 物 | 場所 |
| --- | --- |
| 深度の倍率 | ログファイル（`logs/` の下）の `depth #N: target=… (x1.55) center=… (x1.20) …ms`（1 回目と 10 回ごと） |
| 止まった理由と到達率 | ログファイルの「接近を終了 (kind): …  到達率 N%」、画面の接近の帯 |
| 開始時の枠の大きさ | ログファイルの「開始時の枠の大きさ: WxH（追尾 … / LLM …）」 |
| 追尾の速さ・深度の古さ・推論時間 | `/ws/telemetry` の `fps`・`depth.age_s`・`depth.infer_ms`（[web-api.md](web-api.md#追尾のテレメトリーwstelemetry)） |
| 実際に止まった距離 | 目で測る |

### 症状と触る値

「触る値」は `config/` のキー。括弧の中は `config.py` の定数名といまの値。

| 症状 | 触る値 | 考え方 |
| --- | --- | --- |
| 「前の物に近づきすぎたため止まりました」で、かなり手前で止まる | `[depth] danger_ratio`（`DEPTH_DANGER_RATIO` = 3.0）、`[depth] center_region`（`DEPTH_CENTER_REGION`） | 床の模様や手前の物が画面中央の範囲に入ると中央の倍率が先に伸びる。目標を正面にしてから指示するか、倍率を少し上げる。単眼深度は相対値なので、照明・床・目標の色で伸び方が変わる |
| 目標に寄りすぎる（ふつうの大きさの物） | `[tracking.stop] width_ratio`（`STOP_WIDTH_RATIO` = 0.6）、`area_ratio`（`STOP_AREA_RATIO` = 0.35）、`[tracking.control] fb_min`（`FB_MIN` = 12） | 停止ラインを下げると手前で止まる。rc 0 の後も惰性で少し進むので、終盤の速さ `fb_min` も下げられる |
| 細い物に寄りすぎる | `[tracking.stop] growth_ratio`（`STOP_GROWTH_RATIO` = 5.0） | 下げると遠めで止まる。止まる距離は始めた距離 × 1 / この値 |
| 遠くから始めると手前で止まりすぎる | `[tracking.stop] growth_ratio` | 上げると寄れるが、細い物には近づく |
| 前に進まない（向きと高さだけ動く） | `[depth] stale_s`（`DEPTH_STALE_S` = 3.5）、`[models] depth_threads` | 最後の深度の結果から `stale_s` を超えても次が届かないと前進しない。画面に「前が測れていません」。`depth.infer_ms` を見て、スレッド数を増やすか PC の負荷を下げる |
| 動き出すまでが遅い | `[tracking] baseline_frames`（`TRACK_BASELINE_FRAMES` = 5）、`[tracking.control] fb_accel_per_s`（`FB_ACCEL_PER_S` = 40.0） | 基準が決まるまで動かない。加速の上限で 35 まで約 0.9 秒かかる |
| すぐ「見失い」で止まる | `[tracking] score_min`（`TRACK_SCORE_MIN` = 0.35）、`lost_frames`（`TRACK_LOST_FRAMES` = 15） | 小さい・速い・画面の端の目標で起きる。回数はフレーム数なので、`fps` が低いと時間は長くなる。回数を増やすと短い隠れに耐えるが、その間は止まっている（rc 0） |
| 首振りが揺れる | `[tracking.control] yaw_gain`（`YAW_GAIN` = 60.0）、`yaw_deadzone`（`YAW_DEADZONE` = 0.05） | ゲインを下げるか、不感帯を広げる |
| 高さが上下に揺れる | `[tracking.control] ud_deadzone`（`UD_DEADZONE` = 0.15）、`ud_gain`（`UD_GAIN` = 30.0） | 前進中の機首下げで目標が上にずれて見えるので、不感帯は狭めすぎない |
| 横にずれたまま進む / 止まりがち | `[tracking.control] fb_align_start`（`FB_ALIGN_START` = 0.3）、`fb_align_stop`（`FB_ALIGN_STOP` = 0.6） | 前者は値を下げ、後者は上げる |
| 近づくと追尾がずれる | `[tracking] template_update_interval`（`TRACKER_UPDATE_INTERVAL` = 25） | 短くすると見た目の変化に早く合わせるが、別の物に乗り移りやすい |
| 60 秒で止まる | `[tracking] max_duration_s`（`TRACK_MAX_DURATION_S` = 60.0） | まず前進しない理由（深度・向き・信頼度）を見る |

許す範囲と、項目どうしの決まり（例: `fb_align_start` < `fb_align_stop`、`abort_battery` ≦ `min_battery`）は [config.md](config.md#項目どうしの決まり) にある。範囲の外の値や決まりに反する値では起動しない。

## 画面に流す値

`VisualServo.telemetry()` の項目（枠・信頼度・到達率・rc・深度の様子など）は [web-api.md](web-api.md#追尾のテレメトリーwstelemetry) にある。
