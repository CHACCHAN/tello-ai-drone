AI.dro — DJI Tello を、声と字と AI で操縦する
=============================================

ブラウザで話しかける（または字で指示する）と、AI（OpenAI 互換の LLM）が Tello を操縦します。
目標に近づく時は、この PC の GPU で、言葉で指した物を映像から見つけて追い、距離を測りながら近づきます。


■ 要る物
- Windows 11（x64）で DirectX 12 の GPU がある PC、または Apple Silicon の Mac（macOS 13.4 以降）
  GPU が無い・足りない PC では、理由を出して起動しません。
- DJI Tello（Tello EDU を含む）
- Chrome か Edge（声の入力に使います）
- 2 つのネットワーク: Tello の Wi-Fi と、LLM の API に届くインターネット（有線 LAN・2 枚目の Wi-Fi・USB テザリングなど）
- OpenAI 互換の LLM の API（接続先と API キー）


■ 始め方
1. この zip を、好きなフォルダーに展開します（中のファイルは、全部同じフォルダーに置いたまま使います）。
2. .env.example を .env という名前で写し、LLM_BASE_URL と LLM_API_KEY を書きます。
3. 起動します。
   Windows: aidro.exe をダブルクリックします。
            「Windows によって PC が保護されました」と出たら、「詳細情報」→「実行」を押します（署名をしていないため）。
   Mac:     ターミナルでこのフォルダーに移り、次の 2 行を打ちます（1 行目は、ダウンロードした印を消して、起動を許すため）。
              xattr -d com.apple.quarantine aidro
              ./aidro
4. 窓に出た http://localhost:5000 をブラウザで開きます。止める時は、窓で Ctrl+C を押します。

初めての起動では、次の物を実行ファイルの隣に作ります。
- config.toml  設定（LLM のモデル・Tello の IP・画面のポート。各項目の説明は、ファイルの中のコメントにあります）
- models/      推論のモデル（約 530 MB をダウンロードし、SHA-256 を確かめてから置きます）
- logs/        ログ（1 日 1 つ。ファイル名の日付は UTC。7 日分を残します）
- aidro.lock   動いている間の印（同じフォルダーで 2 つ起動しないため。消してもかまいません）

起動の時に、モデルを GPU に載せて試しに動かします（初めての起動は、GPU 向けの変換で数分かかることがあります）。
Windows 11 24H2 以降では、初めての起動の時に、Windows が GPU の会社の推論の部品
（NVIDIA・Intel・AMD など）をダウンロードすることがあります。使えない時は DirectML で動きます。


■ 確かめるだけ
  aidro --check   設定・この PC（OS・GPU・メモリ）・推論の実行環境を確かめて終わります（ダウンロードはしません）
  aidro --help    使い方

終わる時の番号（エラーの理由は、窓と logs/ のログに出ます）
  0  ふつうに終わった
  1  そのほかのエラー
  2  設定の誤り（直す所を全部並べます）
  3  もう動いている（同じポートを、ほかのアプリが使っている。config.toml の [web] port で変えられます）
  4  この PC では動かせない（OS・GPU・メモリ・推論の実行環境）
  5  モデルをダウンロードできない


■ 同梱の物とライセンス（licenses/）
- AI.dro: MIT か Apache-2.0 の、好きな方（AI.dro-LICENSE-MIT.txt・AI.dro-LICENSE-APACHE.txt）
- 実行ファイルの中に入っている Rust のクレート（rust-crates.txt）
- 画面の字: M PLUS 1p（SIL Open Font License 1.1。M-PLUS-1p-OFL.txt）
- Windows: Windows ML（onnxruntime.dll・DirectML.dll・Microsoft.Windows.AI.MachineLearning.dll）。
  Microsoft のライセンス（WindowsML-license.txt）に従います。使うと、その条件に同意したことになります。
- Mac: ONNX Runtime（MIT。ONNXRuntime-LICENSE.txt・ONNXRuntime-ThirdPartyNotices.txt）
- ダウンロードするモデル（zip には入っていません。取得元のライセンスに従います）:
  見つける  YOLO-World v2-L（AGPL-3.0。重みは Ultralytics。https://huggingface.co/Instemic/yolo-world-onnx）
  言葉      CLIP ViT-B/32 の文の側（MIT。重みは OpenAI。https://huggingface.co/Xenova/clip-vit-base-patch32）
  追う      SAM 2.1 Hiera-Small（Apache-2.0。重みは Meta。https://huggingface.co/diffusionstudio/sam2.1-small-video-onnx-fp16）
  近さ      Depth Anything V2 Small（Apache-2.0。https://github.com/fabio-sim/Depth-Anything-ONNX）

ソース: https://github.com/CHACCHAN/tello-ai-drone
