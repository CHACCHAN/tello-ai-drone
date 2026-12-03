# AI.dro ドキュメント

このフォルダは、AI.dro（DJI Tello を声と字で飛ばすアプリ）の仕組みを、いまのコードに合わせて説明する。
リポジトリ名は `tello-ai-drone`、Python のパッケージ名は `tello_llm` のまま。
使い方の手順（セットアップ・起動・指示の例）はルートの [README.md](../README.md) にある。ここではそれより深く、「どう動くか」と「どこを触ればよいか」を書く。

数値はいまの設定とコードから取り、Python の定数名を値の隣に書いてある（例: `STOP_GROWTH_RATIO` = 4.0）。値はプロジェクトルートの `config.toml` で設定し、変え方を書く所では `config.toml` のキーも書く（例: `[tracking.stop] growth_ratio`）。秘密の値（API キーと接続先）だけは `.env` に置く。設定の一覧は [config.md](config.md)。

## 一覧

| ファイル | 目的 |
| --- | --- |
| [overview.md](overview.md) | アプリがすること・しないこと、機体とネットワークのつなぎ方、部品のつながり、用語集 |
| [architecture.md](architecture.md) | モジュールの役目、スレッドとロック、1 つの指示が機体の動きになるまでの流れ、イベントとログの流れ |
| [drone.md](drone.md) | Tello との UDP 通信、接続・Keep-Alive・通信確認、離着陸の確かめと再送、コマンドの直列化と計画の取り消し、緊急操作、途絶の検知 |
| [llm.md](llm.md) | LLM に送るプロンプトと画像、ツールと引数、返事の検証・クランプ・実行、LLM を通さない「止まって」、モデルの設定 |
| [tracking.md](tracking.md) | 視覚追尾（MixFormerV2-S）と深度（Depth Anything V2 Small）による接近、軸ごとの制御則、止まる条件、実機での調整 |
| [safety.md](safety.md) | 安全のための仕組みと制限値を 1 か所にまとめた表 |
| [web-api.md](web-api.md) | HTTP と WebSocket の API、画面が使う JSON の項目、画面との接続が切れた時の動き、画面の機能の一覧 |
| [config.md](config.md) | 全設定の一覧と config.toml / .env の役目 |
| [development.md](development.md) | `.\uv.exe` でのセットアップ・起動・モデル取得・ログ、機体なしでの確かめ方、トラブルシューティング、ツールや止まる条件の足し方 |
| [ui.md](ui.md) | 画面の見た目の決まり（hairline-ui の型の表・様子の言葉・確かめ方） |

## 読む順番

1. [overview.md](overview.md) で全体と用語をつかむ。
2. [architecture.md](architecture.md) で、指示から機体の動きまでの流れを追う。
3. 触る所に合わせて [drone.md](drone.md)・[llm.md](llm.md)・[tracking.md](tracking.md)・[web-api.md](web-api.md) を読む。
4. 飛ばす前に [safety.md](safety.md) を読む。値を変える時は [config.md](config.md)。

## コードの場所

| ファイル | 中身 |
| --- | --- |
| [config.py](../src/tello_llm/config.py) | `.env` と `config.toml` を読み、値をモジュールの定数名（`C.MOVE_MAX_CM` など）で渡す |
| [config_schema.py](../src/tello_llm/config_schema.py) | `config.toml` の項目・型・許す範囲・環境変数での上書き・誤りの一覧（`FIELDS`・`ConfigError`） |
| [config.toml](../config.toml) | 秘密の値以外のすべての設定（プロジェクトルート） |
| [drone.py](../src/tello_llm/drone.py) | `DroneController`（機体との通信・実行・緊急操作） |
| [llm_agent.py](../src/tello_llm/llm_agent.py) | `LLMAgent`（プロンプト・呼び出し・返事の検証） |
| [tracking.py](../src/tello_llm/tracking.py) | `VisualServo`（追尾ループ・深度ワーカー・止まる条件）と `approach_command` |
| [vision.py](../src/tello_llm/vision.py) | ONNX Runtime の `MixFormerTracker`・`DepthEstimator` |
| [routes.py](../src/tello_llm/routes.py) | Flask の Blueprint（HTTP API・MJPEG・WebSocket）と `EventLog` |
| [main.py](../src/tello_llm/main.py) | 起動（`create_app`・`main`）、設定の誤りの表示、ログ（Loguru）の出し先 |
| [model_fetch.py](../src/tello_llm/model_fetch.py) | モデルの取得（`tello-llm-models`） |
| [templates/index.html](../src/tello_llm/templates/index.html)・[static/app.js](../src/tello_llm/static/app.js) | 画面 |
