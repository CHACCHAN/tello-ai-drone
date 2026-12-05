# 画面の型の表

AI.dro の画面（`/` の 1 面だけ）の、型と言葉の正。作り方と決まりの訳は、プロジェクトのスキル `.claude/skills/aidro-ui/SKILL.md`。
見た目の土台は [hairline-ui](https://github.com/CHACCHAN/hairline-ui)（平ら・四角・1px の線・主役は 1 つ）。
Tailwind も React も使わないので、スキルの部品を素の CSS の class に写してある。

| ファイル | 書く物 |
| --- | --- |
| `crates/aidro/ui/static/theme.css` | hairline-ui の `assets/theme.css` を素の CSS 変数にした物（`@theme` → `:root`）。色・字・大きさ・明暗・色合い。値はスキルと同じ |
| `crates/aidro/ui/static/ui.css` | 部品の見た目（色・枠・字の大きさ・余白）。**見た目はここにだけ書く** |
| `crates/aidro/ui/static/app.css` | 画面の並べ方だけ（grid・flex・gap・幅・順番・出す／隠す・どこを送るか） |
| `crates/aidro/ui/static/app.js` | 動き。様子の言葉の辞書 `WORDS`。間隔・件数・表示の時間は、サーバーが `#ui-config` に書いた物を読む（`crates/aidro/src/web/mod.rs` の `ui_config`） |
| `crates/aidro/ui/static/brand/` | ロゴ（`symbol.svg`・`logo.svg`・`logo-dark.svg`・`favicon.svg`）。`cargo xtask brand` で書き出す |
| `crates/aidro/ui/static/fonts/m-plus-1p/` | M PLUS 1p の 400・500・700（woff2・字の範囲ごと。SIL OFL 1.1） |

## この面でしたい事

**話して（書いて）ドローンに指示を出す。いつでもすぐ止められる。** 主役（`btn-primary`）は「送る」の 1 つ。

**PC の横画面だけ**（1280×650 〜 1920×1080。レスポンシブにしない）。**1 画面に全部を入れ、面は送らない。**

```
上の帯: ロゴ ………………………………… 接続する（要る時だけ）・モーターを止める
知らせの帯（ある時だけ）
┌ 左の柱 ───────────────────┬ 右の柱（27〜36rem・幅の 34%）──┐
│ 映像（残りの高さいっぱい・4:3）│ 機体（6 つの升）                  │
│ その場で停止｜緊急着陸｜接近の帯│ AI の返事・読み上げ（中だけ送る） │
│ 指示: マイク・欄・送る         │ 記録（中だけ送る・伸びる）        │
│                                │ 表示と安全の決まり（畳む）        │
└────────────────────────────────┴───────────────────────────────────┘
```

- **止めるボタンは映像のすぐ下。** 画面の高さが変わっても、伸び縮みするのは映像だけ（止めるボタン・接近の帯・指示の段は、下の端からの位置が変わらない）。
- **接近の帯の高さは変えない。** 2 行（名前と % ／ 棒と前の様子）。どの行も 1 行で、入らない分は「…」（全文は記録に）。棒が無い時は、言葉が左に寄るだけ。
- **送るのは中だけ。** AI の返事と記録は段の中を送る。字が大きい・畳んだ段を開いた時だけ、右の柱の中が送れる。面そのものは送らない
  （幅 60rem・高さ 30rem より小さい時だけ、崩さずに面が送れる）。
- **右の柱の高さ。** AI の返事は中身の高さで、柱の 36% まで。記録は残りいっぱい（先に 11rem を取っておく。長い返事で記録が潰れない）。
  段の見出しの行は 1 行に収める（見出しの横は、小さな操作 1 つだけ）。
- **縦は flex で積む。** grid の行にすると、知らせの帯が空で消えた時に、操縦席が上の `auto` の行に入り、画面の下が空く。
- モーターの緊急停止の入口は、上の帯の右の端（どの段にも入れず、いつも同じ所に見える）。
- **Esc はいつでも緊急着陸。** だから「Esc で閉じる」物を作らない。ダイアログはモーター停止の確かめだけ。表示の設定と安全の決まりは、畳める段に。
- 接続のボタン（上の帯の右）は、接続していない・通信が途絶えた・応答が無い時だけ出す（飛行中に押す物ではない）。
- 映像の様子の札は、映像が止まった・無い時だけ出す。

## 型

| 物 | class | 決まり |
| --- | --- | --- |
| 押す物 | `btn` ＋ `btn-primary` / `btn-secondary` / `btn-frame` / `btn-quiet` / `btn-danger` / `btn-danger-quiet` / `btn-go` | `btn-primary` は面に 1 つ（`data-primary` を付ける）。`btn-go` は「接続する」。絵だけのボタンは `btn-icon`＋`aria-label`。押している間点く物（聞いているマイク）は `aria-pressed="true"` で灯りの橙 |
| 入れる／切る（このアプリだけ） | `btn btn-quiet btn-toggle`（`aria-pressed`）＋ 中に `lamp` | 読み上げ。塗らずに、前の四角だけが点く（入れている時は灯りの橙、切っている時は枠だけ）。段の見出しの横に置ける小ささ |
| 赤の塗り（このアプリで決めた例外） | `btn-danger` | hairline-ui では赤は「削除・失敗」だけだが、このアプリでは**取り返しのつかない安全の操作の実行**（緊急着陸・確かめの後の「モーターを止める」）にも使う。入口は上の帯の右の `btn-danger-quiet`。ほかの物には使わない |
| ボタンの中の補う字・キーの説明 | `btn-key`・`key-only` | キーの名前（「Esc」）・「Space 長押しで話す」 |
| 様子の 1 言 | `status-word`（`is-quiet` / `is-danger`）＋ `lamp`（`data-state="lit|off|dim"`） | 言葉は `app.js` の `WORDS` から。灯りだけで言わない |
| 札 | `tag` ＋ `tag-lamp` / `tag-frame` / `tag-caution` / `tag-plain` / `tag-danger` | `tag-lamp` はいま起きている（映像の上の「接近中」「手動操作中」）、`tag-caution` は気を付けて（見失いかけ・前の物に近すぎます・注意・止まった理由の見失いなど）、`tag-danger` は失敗（字だけ）。待機は札にせず `video-chip` |
| 棒 | `meter`（`is-over`）＋中に `<span>` | 数と言葉を隣に。止める所まで来た・電池が少ない時は黄 |
| 知らせ | `notice` ＋ `notice-info` / `notice-ok` / `notice-caution` / `notice-danger`（`app.js` の `notice()` で作る） | 上の帯のすぐ下の `page-band` に。続いている問題だけ。うすい黄（ok・caution）は 1 つまで。2 つ以上は横に並べる（`app.css`。縦に積むと、ノートの画面と大きな字で 1 画面に入らない） |
| 一時の知らせ | `toast` の中に `notice` | 押した結果（停止・緊急着陸・失敗） |
| 上の帯 | `topbar` ＞ `topbar-inner` ＞ `topbar-brand`（中に `brand-logo`）・`topbar-end` | 画面の幅いっぱい。右の端は面全体に効く道具（接続する・モーターを止める） |
| ロゴ | `brand-logo`（index.html・login.html に埋め込んだ svg。中の `logo-sun`・`logo-lamp`） | 骨組みは `currentColor`（`frame`）、帯は `sun`、灯りは `lamp`。形は `cargo xtask brand`（`xtask/src/brand.rs`）で書き出す |
| 操縦席の段（右の柱） | `panel` ＞ `panel-head`（`panel-title` と操作）・`panel-body` | 余白を詰めた段。段の間は線。右の柱は `cockpit-side`（左に線） |
| 畳める段 | `fold`（`data-open`）＞ 見出しの中の `fold-head`（`aria-expanded`）・`fold-body` | めったに触らない物（表示の設定・安全の決まり）。開いたかどうかは覚えておく |
| 細い帯 | `strip` | 左の柱の短い 1 段（止めるボタン・接近の帯・指示の段） |
| 止める段 | `deck` ＞ `strip.safety`・`strip.track-strip` | 止めるボタンの帯と接近の帯を 1 段に並べ、間に線 |
| 段の中の 1〜2 行 | `lead`・`note`（`is-clip`） | `lead` は AI の返事。`note` は補足・まだ何も無い時。`note is-clip` は 1 行に切って「…」（あなたの指示。全文は `title` と記録に） |
| 一覧 | `line-list`（`is-narrow`・`is-dense`）＞ `line-row`（`line-row-words`・`line-row-title`・`line-row-detail`・`line-row-hint`・`line-row-value`） | カードを並べない。名前と数だけの行は `is-dense`（安全の決まり） |
| 記録 | `line-list` ＞ `log-row`（`log-meta`・`log-text`・`log-note`）、AI の考えは `log-row is-aside` | 詰めた行。時刻と種類の行の下に文。新しい順に `log_page` 件ずつ（`#ui-config`）。AI の考えは静かな小さい字 |
| 数の升 | `readouts` ＞ `readout`（`readout-label`・`readout-value`・`meter`・`readout-tag`） | 機体の様子。3 列。電池の棒は升の下の端に重ねる（升の高さを変えない）。電池が少ない時の札（`tag tag-caution readout-tag`「少ない」）は升の右上の角（値の横では狭い升に入らず、下に回すと面が高くなる） |
| 入力 | `field-label`・`field-hint`・`field-input`（`is-interim`） | 名前は必ず見える `label`（「指示」）。placeholder を名前の代わりにしない |
| 2〜4 つから 1 つ | `segmented` ＞ `segmented-label`・`segmented-options` ＞ `segmented-option`（中に radio） | 表示の設定・記録の絞り込み |
| ダイアログ | `dialog`（`dialog-danger`）＋ `dialog-panel` ＞ `dialog-head`・`dialog-body`・`dialog-lead`・`dialog-actions` | モーター停止の確かめだけ（Esc は緊急着陸なので、ほかに作らない） |
| 映像の升（このアプリだけ） | `video-stage` ＞ `video` ＞ `img`・`canvas`・`video-empty`・`video-top`（`video-chip`）・`video-bottom`（`video-caption`） | 台の中に 4:3 のまま収める。枠は canvas に灯りの橙（確かでない間は黄）と、名前・信頼度。札は面の色に置いて、映像の明るさに関係なく読めるように |
| 接近の帯の中身（このアプリだけ） | `track-head`（`track-title`・`track-value`）・`track-foot`（`meter`・`track-detail`） | `strip` に入れる。高さを変えない（上の決まり） |
| 長さの読めない文 | `app.js` の `setText()`（終わりの 4 字を `keep` で包む） | AI の返事・記録。1〜2 字だけが次の行に落ちない |
| AI の返事の段 | `note`（まだ無い時）→ `lead`（返事）・`note`（あなたの指示・AI の考え）・`line-list`（実行した操作） | 画面を開き直した時は、記録から最後の返事を出す |

## 様子の言葉（`app.js` の `WORDS`）

| 様子 | 言葉 |
| --- | --- |
| 接続 | 未接続・接続中・接続済み・接続できない・通信が途絶・応答なし・サーバーなし（画面がサーバーに届かない間。ほかの値は「—」にし、送るを押せなくする） |
| 飛行 | 地上・飛行中・実行中 |
| 制御 | 待機・接近中・追従中（`follow_target` の間。接近の帯は「「目標」に追従中」で、棒と % は出さない）・手動操作中（画面では「追尾」と言わず「接近」にそろえる。サーバーの知らせも同じ） |
| 映像 | 映像が止まった・映像なし（映像が来ている間は出さない） |
| AI が映像を見なかった | 映像を見ずに判断（AI の考えと記録の「AI の考え」に添える。映像を見るかは AI が決める） |
| 前の様子（奥行きの推定） | 前を測っています・前が測れていません・前は空いています・前の物に近づいています・前の物に近すぎます |
| 操作の結果 | 実行・見送り・断った・取り消し・失敗（記録では「操作」の札の横に、実行以外だけ） |
| 止まった理由の札 | 見失い・近すぎ・映像が途切れた・通信が途絶・電池が少ない・時間切れ・失敗・緊急停止（着いた・解除は、札を付けず文だけ） |
| 記録の種類 | あなた（声）/（入力）・AI・AI の考え・操作・機体・注意・失敗・緊急 |
| 接続のボタン | 接続する・接続中・接続し直す |

## 確かめ方

スキルの「撮って、測る」（`.claude/skills/aidro-ui/scripts/shoot.mjs` と `shoot.config.json`）。
PC の 4 つの大きさ（1280×650・1280×800・1440×900・1920×960）× 明暗 × 文字サイズで、
4 つの場面（開いたまま・長い返事と多い記録・畳んだ段を開く・モーター停止の確かめ）を撮る。
崩れ 0 件（**面が送れない・モーターを止める・止めるボタン・接近の帯・指示の段が画面の中**を含む）を確かめ、写真を開いて見る。
接近中の画面は、接近を始めてから撮る。
