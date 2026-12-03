# AI.dro（tello-ai-drone）

## 画面
- 見た目は `.claude/skills/aidro-ui`（hairline-ui をこのアプリ用に絞ったスキル。元: https://github.com/CHACCHAN/hairline-ui）。画面を作る・直す時は、先にスキルを読む。
- PC の横画面だけ（レスポンシブにしない）。1 画面に全部を入れ、面は送らない（送るのは AI の返事と記録の中だけ）。
- 部品の見た目は src/tello_llm/static/ui.css。app.css には並べ方だけを書く（色・枠・字の大きさを書かない）。足りない型は ui.css に足し、docs/ui.md の表に書く。
- 色は theme.css の役目の色だけ。主役（btn-primary）は 1 つの面に 1 つ（いまは「送る」）。様子の言葉は app.js の WORDS から取る。
- Esc はいつでも緊急着陸。Esc で閉じる物（設定のダイアログ・ポップオーバー）を作らない。
- ロゴは `.claude/skills/aidro-ui/scripts/make_brand.py` で書き出す（static/brand/ と index.html の .brand-logo を手で描き直さない）。
- 画面を変えたら、スキルの「撮って、測る」（shoot.mjs）で崩れ 0 件と写真を確かめる。

## 設定と実行
- 秘密（LLM_API_KEY・LLM_BASE_URL）は .env だけ。それ以外の設定は config.toml（一覧は docs/config.md）。コードと画面に設定の値を書かない。
- .env は書き換えない。試験で値を変える時は、環境変数で上書きする。
- 実行・追加は `.\uv.exe run …`・`.\uv.exe add …`（グローバルの python・pip を使わない）。
