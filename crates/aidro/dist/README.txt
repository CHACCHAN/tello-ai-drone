AI.dro — DJI Tello を、声と字と AI で操縦する
=============================================

ブラウザで話しかける（または字で指示する）と、AI（LLM）が Tello を操縦します。
AI は、OpenAI 互換の API か、この PC でログインした Claude Code・OpenAI Codex CLI・Google Antigravity CLI から選べます。
目標に近づく時は、この PC の GPU で、言葉で指した物を映像から見つけて追い、距離を測りながら近づきます。


■ 要る物
- Windows 11（x64）で DirectX 12 の GPU がある PC、または Apple Silicon の Mac（macOS 13.4 以降）
  GPU が無い・足りない PC では、理由を出して起動しません。
- DJI Tello（Tello EDU を含む）
- Chrome か Edge（声の入力に使います）
- 2 つのネットワーク: Tello の Wi-Fi と、AI に届くインターネット（有線 LAN・2 枚目の Wi-Fi・USB テザリングなど）
- AI（LLM）: OpenAI 互換の API（接続先と API キー）か、ログインした Claude Code・Codex CLI・Antigravity CLI のどれか
  （下の「AI（LLM）の選び方」）


■ 始め方
1. この zip を、好きなフォルダーに展開します（中のファイルは、全部同じフォルダーに置いたまま使います）。
2. CLI の AI（Claude Code・Codex CLI・Antigravity CLI）を使うなら、下の「AI（LLM）の選び方」のとおりに入れて、ログインしておきます。
   API を使うなら、接続先（LLM_BASE_URL）と API キー（LLM_API_KEY）を手元に用意します。
3. 起動します。
   Windows: aidro.exe をダブルクリックします。
            「Windows によって PC が保護されました」と出たら、「詳細情報」→「実行」を押します（署名をしていないため）。
   Mac:     ターミナルでこのフォルダーに移り、次の 2 行を打ちます（1 行目は、ダウンロードした印を消して、起動を許すため）。
              xattr -d com.apple.quarantine aidro
              ./aidro
   初めての起動では、窓で設定を聞きます（AI の呼び方・モデル・API の接続先とキー・使う GPU（2 つ以上ある時）・
   Tello の IP・ほかの PC からも使うか・画面のポート）。↑↓ で選んで Enter、字を打って Enter です。Enter だけなら、出ている値のままです。
   あとで決め直す時は、aidro --setup で起動します（Windows はこのフォルダーで PowerShell を開き、.\aidro.exe --setup）。
4. 窓に出た http://localhost:5000 をブラウザで開きます。止める時は、窓で Ctrl+C を押します。

初めての起動では、次の物を実行ファイルの隣に作ります。
- config.toml  設定（AI の呼び方とモデル・Tello の IP・画面のポート・ほかの PC から使うか・使う GPU。各項目の説明は、ファイルの中のコメントにあります）
- .env         API の接続先とキー（設定で "api" を選んだ時だけ。.env.example を写して、手で書いてもかまいません）
- models/      推論のモデル（約 530 MB をダウンロードし、SHA-256 を確かめてから置きます）
- logs/        ログ（1 日 1 つ。ファイル名の日付は UTC。7 日分を残します）
- tls/         ほかの PC から開くための証明書（ほかの PC から使う設定の時だけ）
- aidro.lock   動いている間の印（同じフォルダーで 2 つ起動しないため。消してもかまいません）

起動の時に、モデルを GPU に載せて試しに動かします（初めての起動は、GPU 向けの変換で数分〜10 分ほどかかることがあります。Mac と AMD の GPU では、変換した物を models の中に残し、2 回目から速くなります）。
Windows 11 24H2 以降では、初めての起動の時に、Windows が GPU の会社の推論の部品
（NVIDIA・Intel・AMD など）をダウンロードすることがあります。使えない時は DirectML で動きます。


■ AI（LLM）の選び方
初めての起動の設定（あとで aidro --setup）で選びます。config.toml の [llm] backend を書き換えてもかまいません（変えたら起動し直します）。

  "api"          OpenAI 互換の API（既定）。.env に LLM_BASE_URL と LLM_API_KEY を書きます。
  "claude"       Claude Code。入れてから、ターミナルで一度 claude auth login を実行してログインします。
  "codex"        OpenAI Codex CLI。入れてから、ターミナルで一度 codex login を実行し、ChatGPT のアカウントでログインします。
  "antigravity"  Google Antigravity CLI（agy）。入れてから、ターミナルで一度 agy を引数なしで起動し、
                 Google のアカウントでログインします。

[llm] model には、"api" では API に渡すモデルの名前（画像を入力できる物）を書きます。
CLI では、その CLI のモデルの名前（例: claude は "haiku"・"sonnet"、codex は "gpt-6-luna"、antigravity は
"gemini-4-hydrogen-low"）か、""（その CLI の既定のモデル）にします。設定の対話では、CLI が言うモデルの一覧から選べます。ほかの会社のモデルの名前のまま（claude に
"gpt-6-luna" など）だと、起動の時に設定の誤りとして止まります。

- 起動の時に、CLI が見つかるか・ログインしているかを確かめ、窓・ログ・画面に出します（使えなくても起動はします）。
  使えない間は 15 秒ごとに確かめ直すので、起動したままログインすれば、そのまま使えるようになります。
  CLI は、PATH と、ふつうに入れた時の場所から探します。見つからない時は、入れ方を窓に出します。
- CLI は 1 回ごとに起動するので、API より数秒遅くなります（Antigravity CLI は 1 回に 15〜20 秒ほど）。
- CLI には、API キーの環境変数（ANTHROPIC_API_KEY・OPENAI_API_KEY など）と .env の値を渡しません
  （ログインで動かし、API の料金にしないため）。

使い方の約束:
- CLI の 3 つは、使う人自身のアカウント（サブスクリプションのログイン）で動きます。自分で使うための呼び方です。
  ほかの人にも使わせる時（展示で来た人が話しかける・共有の PC に置くなど）は、"api"（API キーの契約）にしてください。
- Google Antigravity の追加の規約 §6(b) は、Antigravity のハーネスを、外のエージェントのループや推論の裏方のための
  「生のモデルの代理」に作り替えることを禁じています。一方で、CLI をヘッドレスで使うことと、ほかのハーネスから
  道具やサブエージェントとして呼ぶことは、はっきり許しています。AI.dro での使い方がどちらに当たるかは、
  ご自身のアカウントの規約を読んで判断してください。
- 各サービスの規約は変わることがあります。使う前に、いまの規約を確かめてください。


■ ほかの PC から使う
同じ Wi-Fi・LAN のほかの PC のブラウザーからも操作できます（設定の対話か、config.toml の [web] lan = true）。
- 起動すると、ターミナルに https://この PC の IP:5001（画面のポート + 1）とパスワードが出ます。パスワードは起動ごとに変わります。
- 初回は、ブラウザーが証明書の警告を出します（自己署名の証明書のため）。「詳細設定」から進んでください。
  証明書は tls/ に残し、この PC の IP が変わった時と、約 10 か月ごと（期限は 1 年）に作り直します。警告がまた出たら、同じように進んでください。
- Windows ファイアウォールの確認が出たら、「プライベート ネットワーク」で許可してください。
- パスワードを知っている人は、ドローンを操作できます。知らない人がいる Wi-Fi では使わないでください。
- 声の入力も使えます（HTTPS のため）。

■ 確かめるだけ
  aidro --setup   設定を対話で決め直してから起動します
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
- ONNX のモデルの形の定義（onnx.proto から作った型。Apache-2.0。ONNX-proto-LICENSE.txt）
- Windows: Windows ML（onnxruntime.dll・DirectML.dll・Microsoft.Windows.AI.MachineLearning.dll）。
  Microsoft のライセンス（WindowsML-license.txt）に従います。使うと、その条件に同意したことになります。
- Mac: ONNX Runtime（MIT。ONNXRuntime-LICENSE.txt・ONNXRuntime-ThirdPartyNotices.txt）
- ダウンロードするモデル（zip には入っていません。取得元のライセンスに従います）:
  見つける  YOLO-World v2-L（AGPL-3.0。重みは Ultralytics。https://huggingface.co/Instemic/yolo-world-onnx）
  言葉      CLIP ViT-B/32 の文の側（MIT。重みは OpenAI。https://huggingface.co/Xenova/clip-vit-base-patch32）
  追う      SAM 2.1 Hiera-Small（Apache-2.0。重みは Meta。https://huggingface.co/diffusionstudio/sam2.1-small-video-onnx-fp16）
  近さ      Depth Anything V2 Small（Apache-2.0。https://github.com/fabio-sim/Depth-Anything-ONNX）

ソース: https://github.com/CHACCHAN/tello-ai-drone
