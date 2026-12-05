//! `cargo xtask brand`: AI.dro のロゴ（記号・横組み・ファビコン・上の帯に埋め込む形）を、1 つの形の定義から書き出す。
//!
//! 形を変える時は、ここ（symbol・LETTERS）だけを直して走らせる。crates/aidro/ui/static/brand/ の SVG と
//! index.html・login.html の .brand-logo を手で描き直さない。

use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail};

const FRAME: &str = "#3d2b1f";
const FRAME_DARK: &str = "#f6ebda";
const SUN: &str = "#f5b83d";
const LAMP: &str = "#ff9416";

/// 記号（32 の升目）: 四隅のプロペラの枠・腕・胴体（左に黄の帯、右寄りに橙の灯り）。
fn symbol(frame: &str, stroke: f64) -> String {
    let h = stroke / 2.0;
    let s = 8.0 - stroke; // 枠の内寸＋線
    let rotors: String = [(0.0, 0.0), (24.0, 0.0), (0.0, 24.0), (24.0, 24.0)]
        .iter()
        .map(|(x, y)| format!(r#"<rect x="{}" y="{}" width="{s}" height="{s}"/>"#, x + h, y + h))
        .collect();
    let (a, b) = (8.0 - h, 10.0 + h); // 腕は、枠の角から胴体の角へ（端は枠と胴体に隠れる）
    let (fa, fb) = (32.0 - a, 32.0 - b);
    let arms = format!(r#"<path d="M{a} {a} {b} {b}M{fa} {a} {fb} {b}M{a} {fa} {b} {fb}M{fa} {fa} {fb} {fb}"/>"#);
    format!(
        r#"<g fill="none" stroke="{frame}" stroke-width="{stroke}">{rotors}{arms}</g><rect x="10" y="10" width="12" height="12" fill="{frame}"/><rect x="10" y="10" width="2" height="12" fill="{SUN}"/><rect x="16.5" y="14.5" width="3" height="3" fill="{LAMP}"/>"#
    )
}

/// 文字「AI.dro」（線の太さ 2・大文字の高さ 10・小文字の高さ 7。角は 45° で落とす）。
const LETTERS: &str = concat!(
    "M0 10V1.5L1.5 0H6.5L8 1.5V10H6V6.6H2V10ZM2 2V4.6H6V2Z", // A
    "M9.25 0H12.75V2H12V8H12.75V10H9.25V8H10V2H9.25Z",       // I
    "M21.75 0H23.75V10H18.75L17.25 8.5V3H21.75ZM19.25 5V8H21.75V5Z", // d
    "M25 3H29.25V5H27V10H25Z",                               // r
    "M31.5 3H36L37 4V9L36 10H31.5L30.5 9V4ZM32.5 5V8H35V5Z", // o
);

fn wordmark(frame: &str) -> String {
    format!(
        r#"<path fill="{frame}" fill-rule="evenodd" d="{LETTERS}"/><rect x="14" y="8" width="2" height="2" fill="{LAMP}"/>"#
    )
}

/// 横組み: 記号の高さ 16（大文字の 1.6 倍）、文字は縦のまん中に。
fn lockup(frame: &str) -> String {
    format!(
        r#"<g transform="scale(.5)">{}</g><g transform="translate(18.5 3)">{}</g>"#,
        symbol(frame, 1.0),
        wordmark(frame)
    )
}

fn svg(view: &str, body: &str, title: &str) -> String {
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="{view}" role="img" aria-label="{title}"><title>{title}</title>{body}</svg>"#
    ) + "\n"
}

/// 画面の上の帯のロゴ（この開きの札と、次の </svg> の間を置き換える）。
const INLINE_OPEN: &str = r#"<svg class="brand-logo" viewBox="0 0 55.5 16" role="img" aria-label="AI.dro">"#;
/// ロゴを埋め込む画面
const TEMPLATES: [&str; 2] = ["index.html", "login.html"];

pub fn run(repo: &Path) -> Result<()> {
    let out = repo.join("crates/aidro/ui/static/brand");
    fs::create_dir_all(&out)?;
    let write =
        |name: &str, text: String| fs::write(out.join(name), text).with_context(|| format!("{name} を書けません"));
    write("symbol.svg", svg("0 0 32 32", &symbol(FRAME, 1.0), "AI.dro"))?;
    write("logo.svg", svg("0 0 55.5 16", &lockup(FRAME), "AI.dro"))?;
    write("logo-dark.svg", svg("0 0 55.5 16", &lockup(FRAME_DARK), "AI.dro"))?;
    // ファビコン: 16px でも枠が消えないよう、線を太く
    write("favicon.svg", svg("0 0 32 32", &symbol(FRAME, 2.0), "AI.dro"))?;

    // 画面の上の帯に埋め込む形（色は theme.css の役目の色に従う）
    let inline = lockup("currentColor")
        .replace(&format!(r#"fill="{SUN}""#), r#"class="logo-sun""#)
        .replace(&format!(r#"fill="{LAMP}""#), r#"class="logo-lamp""#);
    // 上の帯のある画面（操縦・ログイン）
    for page in TEMPLATES {
        let path = repo.join("crates/aidro/ui/templates").join(page);
        let html = fs::read_to_string(&path).with_context(|| format!("{page} を読めません"))?;
        if html.matches(INLINE_OPEN).count() != 1 {
            bail!("{page} に .brand-logo の svg が 1 つ見つかりません");
        }
        let start = html.find(INLINE_OPEN).unwrap_or_default() + INLINE_OPEN.len();
        let end = start
            + html[start..].find("</svg>").with_context(|| format!("{page} の .brand-logo の </svg> がありません"))?;
        fs::write(&path, format!("{}{inline}{}", &html[..start], &html[end..]))?;
    }
    println!(
        "書き出した: {}（symbol・logo・logo-dark・favicon）と {} の .brand-logo",
        out.display(),
        TEMPLATES.join("・")
    );
    Ok(())
}
