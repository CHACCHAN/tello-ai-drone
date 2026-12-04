# 研究紹介パネル

展示で掲げる A3 横のパネル。操縦席の画面は、となりのモニターで実際に動かすので、パネルには「しくみのイメージ画像」を載せる（画面の写真は載せない）。

| ファイル | 中身 |
| --- | --- |
| `panel.html` | パネルの本体（A3 横・420 × 297 mm）。色と字は、操縦席と同じ物（`crates/aidro/ui/static/` の `theme.css` と M PLUS 1p）を読む |
| `panel.pdf` | 印刷用。`panel.html` から書き出した物（下の「書き出す」） |
| `panel-assets/concept.png` | しくみのイメージ画像（1536 × 1024・3:2）。ChatGPT で作った物。枠は 16:9 で、上の空きを切って見せる（`object-position`）。無い時は、枠の中に置き場の名前が出る |

## 直す時

- 書く事は、今の作り（Rust の実行ファイル・GPU の推論・YOLO-World と SAM 2.1）に合わせる。仕組みの一覧は [rust-port.md](../rust-port.md)、モデルは `crates/aidro/src/models.rs`。
- 05 の設計値（30 Hz・1.5 秒・2 回・6 秒・速さの棒）は、実機で決めた値。元は [behavior.md](../behavior.md)。値を直したら、下の帯の「※1」の日付も直す。
- 字を足すと、A3 に収まらなくなりやすい。書き出した PDF が 1 ページで、左右の柱の最後（03 の表・05 の棒）が下の帯に重なっていないことを見る。

## 書き出す

プロジェクトの根で（開発用コンテナには Chromium が入っている）:

```sh
chromium --headless --no-pdf-header-footer --print-to-pdf=docs/panel/panel.pdf docs/panel/panel.html
```

Chrome の印刷でもよい（送信先「PDF に保存」・用紙 A3・横・余白なし・「背景のグラフィック」に印）。

## イメージ画像（ChatGPT で作る）

ChatGPT の画像の生成に、下のどちらかをそのまま渡す（横長 1536 × 1024 で出す）。出た画像を `panel-assets/concept.png` に置き、PDF を書き出し直す。

- 字・数字・ロゴが入ったら、「文字を全部消して、ほかは変えないで」と頼み直す。
- 実在の機体（DJI など）に似すぎたら、「どこの製品にも見えない、ただの白い小さなドローンにして」と頼み直す。
- 枠に入れる時は、上が 1/6 ほど切れる（16:9 で下に寄せて見せる）。大事な物は真ん中から下に寄せてもらう。

### 日本語

```text
研究紹介パネルに載せる、横長（3:2、1536×1024）のフラットなイラストを描いてください。

内容: 「話しかけるだけでドローンが目標に近づく」AI ドローンのしくみのイメージ。
- 左: 机に向かって座り、ノートパソコンに話しかけている人（性別や年齢が分からない、簡単な人の形。顔は描き込まない）。口元から、声を表す短い弧の線を 3 本。
- ノートパソコンの画面: カメラの映像の枠の中に、段ボール箱と、その形に沿ったオレンジの細い輪郭線。画面の下に、字の無い横長の帯を 2〜3 本。
- 右: 床に置いた段ボール箱が 1 つ。箱の形に沿って、オレンジ（#FF9416）の細い輪郭線と、ごく薄いオレンジの塗り（物の形を追っている印）。
- 中央: 白い小さなクアッドコプター（4 つのプロペラを囲むガード付き。どこのメーカーにも見えない形。ロゴ無し）が、箱の手前に浮かんでいる。ドローンから箱へ、細い点線の矢印。箱の少し手前に、短い縦の線（ここで止まる印）。
- 人・パソコン・ドローン・箱が、左から右へ 1 列に並ぶ構図。物は真ん中の高さに寄せ、周りに広い余白を残す。

見た目:
- 平らな色の面と、細く均一な濃い茶色（#3D2B1F）の線だけ。角は四角く、丸みを付けない。
- 背景はクリーム色（#FFF8EC）の無地。床は少し濃いクリーム（#F4E6D2）の帯 1 本。
- 使う色は、クリーム（#FFF8EC・#F4E6D2）、濃い茶色（#3D2B1F）、茶色みの灰色（#6E5646）、白（#FFFFFF）、オレンジ（#FF9416）、ひまわりの黄色（#F5B83D。ごく少し）だけ。
- グラデーション・影・光・ぼかし・立体感・写真風・アニメ風・かわいいキャラクターは使わない。落ち着いた、スイスのグラフィックデザインのような、静かで整った図。

入れない物: 文字・数字・記号・吹き出しの中の字・ロゴ・透かし・UI の文言。
```

### 英語（日本語でうまくいかない時）

```text
Create a flat, minimal illustration in landscape 3:2 (1536x1024) for a research exhibition panel.

Subject: a concept image of an AI drone that approaches a target when you simply talk to it.
- Left: a person sitting at a desk, speaking to a laptop (simple, gender-neutral figure, no facial details). Three short arcs near the mouth to suggest voice.
- Laptop screen: a camera-view frame showing a cardboard box with a thin orange outline that follows the box's silhouette; below it, two or three blank horizontal bars (no text).
- Right: one cardboard box on the floor, with a thin orange (#FF9416) outline hugging its shape and a very light orange tint inside (it is being tracked as a segmentation mask).
- Center: a small white quadcopter with full propeller guards, generic and unbranded (must not resemble any real product, no logos), hovering just in front of the box. A thin dotted arrow from the drone to the box, and a short vertical line slightly before the box marking where it stops.
- Person, laptop, drone and box line up left to right. Keep everything near the vertical center with generous empty space around it.

Style:
- Only flat color fields and thin, uniform dark cocoa (#3D2B1F) lines. Square corners, no rounded shapes.
- Plain cream background (#FFF8EC); the floor is a single band of deeper cream (#F4E6D2).
- Palette limited to: cream #FFF8EC and #F4E6D2, dark cocoa #3D2B1F, warm gray-brown #6E5646, white #FFFFFF, orange #FF9416, and a tiny touch of sunflower yellow #F5B83D.
- No gradients, shadows, glow, blur, 3D, photorealism, anime, or cute mascots. Calm and orderly, like Swiss modernist graphic design.

Do not include: any text, letters, numbers, symbols, speech-bubble text, logos, watermarks, or UI labels.
```
