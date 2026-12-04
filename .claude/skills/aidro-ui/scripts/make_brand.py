r"""AI.dro のロゴ（記号・横組み・ファビコン・上の帯に埋め込む形）を、1 つの形の定義から書き出す。

  uv run --no-project python .claude/skills/aidro-ui/scripts/make_brand.py

形を変える時は、ここ（symbol・LETTERS）だけを直して走らせる。static/brand/ の SVG と index.html の .brand-logo を手で描き直さない。
"""
import sys
import re
from pathlib import Path

ROOT = Path(__file__).resolve().parents[4]  # .claude/skills/aidro-ui/scripts → プロジェクト
OUT = ROOT / "crates/aidro/ui/static/brand"
INDEX = ROOT / "crates/aidro/ui/templates/index.html"
FRAME, FRAME_DARK, SUN, LAMP = "#3d2b1f", "#f6ebda", "#f5b83d", "#ff9416"

# 記号（32 の升目）: 四隅のプロペラの枠・腕・胴体（左に黄の帯、右寄りに橙の灯り）
def symbol(frame, stroke=1.0):
    h = stroke / 2
    s = 8 - stroke  # 枠の内寸＋線
    rotors = "".join(
        f'<rect x="{x + h:g}" y="{y + h:g}" width="{s:g}" height="{s:g}"/>' for x, y in ((0, 0), (24, 0), (0, 24), (24, 24))
    )
    a, b = 8 - h, 10 + h  # 腕は、枠の角から胴体の角へ（端は枠と胴体に隠れる）
    arms = f'<path d="M{a:g} {a:g} {b:g} {b:g}M{32 - a:g} {a:g} {32 - b:g} {b:g}M{a:g} {32 - a:g} {b:g} {32 - b:g}M{32 - a:g} {32 - a:g} {32 - b:g} {32 - b:g}"/>'
    return (
        f'<g fill="none" stroke="{frame}" stroke-width="{stroke:g}">{rotors}{arms}</g>'
        f'<rect x="10" y="10" width="12" height="12" fill="{frame}"/>'
        f'<rect x="10" y="10" width="2" height="12" fill="{SUN}"/>'
        f'<rect x="16.5" y="14.5" width="3" height="3" fill="{LAMP}"/>'
    )

# 文字「AI.dro」（線の太さ 2・大文字の高さ 10・小文字の高さ 7。角は 45° で落とす）
LETTERS = (
    "M0 10V1.5L1.5 0H6.5L8 1.5V10H6V6.6H2V10ZM2 2V4.6H6V2Z"  # A
    "M9.25 0H12.75V2H12V8H12.75V10H9.25V8H10V2H9.25Z"  # I
    "M21.75 0H23.75V10H18.75L17.25 8.5V3H21.75ZM19.25 5V8H21.75V5Z"  # d
    "M25 3H29.25V5H27V10H25Z"  # r
    "M31.5 3H36L37 4V9L36 10H31.5L30.5 9V4ZM32.5 5V8H35V5Z"  # o
)
def wordmark(frame):
    return f'<path fill="{frame}" fill-rule="evenodd" d="{LETTERS}"/><rect x="14" y="8" width="2" height="2" fill="{LAMP}"/>'

def lockup(frame):
    # 記号の高さ 16（大文字の 1.6 倍）、文字は縦のまん中に
    return f'<g transform="scale(.5)">{symbol(frame)}</g><g transform="translate(18.5 3)">{wordmark(frame)}</g>'

def svg(view, body, title):
    return f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="{view}" role="img" aria-label="{title}"><title>{title}</title>{body}</svg>\n'

OUT.mkdir(parents=True, exist_ok=True)
(OUT / "symbol.svg").write_text(svg("0 0 32 32", symbol(FRAME), "AI.dro"), encoding="utf-8")
(OUT / "logo.svg").write_text(svg("0 0 55.5 16", lockup(FRAME), "AI.dro"), encoding="utf-8")
(OUT / "logo-dark.svg").write_text(svg("0 0 55.5 16", lockup(FRAME_DARK), "AI.dro"), encoding="utf-8")
# ファビコン: 16px でも枠が消えないよう、線を太く
(OUT / "favicon.svg").write_text(svg("0 0 32 32", symbol(FRAME, stroke=2), "AI.dro"), encoding="utf-8")
# 画面の上の帯に埋め込む形（色は theme.css の役目の色に従う）
inline = (
    lockup("currentColor")
    .replace(f'fill="{SUN}"', 'class="logo-sun"')
    .replace(f'fill="{LAMP}"', 'class="logo-lamp"')
)

# index.html の上の帯のロゴを、同じ形で置き換える

html = INDEX.read_text(encoding="utf-8")
new, n = re.subn(
    r'(<svg class="brand-logo" viewBox="0 0 55\.5 16" role="img" aria-label="AI\.dro">).*?(</svg>)',
    lambda m: m.group(1) + inline + m.group(2),
    html,
    flags=re.S,
)
if n != 1:
    raise SystemExit("index.html に .brand-logo の svg が 1 つ見つかりません")
INDEX.write_text(new, encoding="utf-8")
print(f"書き出した: {OUT}（symbol・logo・logo-dark・favicon）と {INDEX.name} の .brand-logo")
