#!/usr/bin/env node
/**
 * 画面の写真を撮り、「崩れ」を数える（hairline-ui の道具。試験ではない）。Node 18+ か Bun で、そのまま動く。
 *
 * AI.dro 用に書き換えた写し（元: https://github.com/CHACCHAN/hairline-ui の scripts/shoot.mjs）。元との違い:
 *   - PC の大きさ laptop=1280×650（いちばん低い PC の画面）・fhd=1920×960 を足した。PC の大きさでは指で押す端末を真似ない
 *   - 「1 画面に入らない（面が送れる）」を崩れとして数える（shoot.config.json の "fit": true か --fit）
 *   - 「見えていないといけない物」（"mustSee": セレクタの並び）が、画面の中に全部入っていないと崩れ
 *   - 手順に eval（ページで走らせる式）を足した。長い返事・多い記録などの様子を、機体や AI を動かさずに作る
 *   - 映像（MJPEG）と WebSocket で通信が止まないので、既定は load で待ち、少し置いてから撮る（"waitUntil"・"settleMs"）
 *   - Chrome を自分で指す時は SHOOT_BROWSER（例: C:/Program Files/Google/Chrome/Application/chrome.exe）
 * Playwright は、走らせた場所（cwd）のプロジェクトから借りる（無ければ `bun add -d playwright && bunx playwright install chromium`）。
 *
 *   node shoot.mjs http://localhost:5173 / /settings            その道を撮る（名前は道から付ける）
 *   node shoot.mjs http://localhost:5173 home=/ edit=/items/1   名前を付けて撮る
 *   node shoot.mjs --config shoot.config.json [名前の一部 ...]   場面を JSON に書いておく（操作の手順も書ける。下の例）
 *
 * 選べる事（flag か、環境変数）:
 *   --sizes laptop,tablet,desktop,fhd （SHOOT_SIZES） laptop=1280×650 tablet=1280×800 desktop=1440×900 fhd=1920×960
 *                                                    （small=360×640 phone=390×844 portrait=800×1280 も残してある）
 *   --fit                         （SHOOT_FIT=1）   面が送れたら崩れ（1 画面に全部入れる画面のため）
 *   --base http://127.0.0.1:5000  （SHOOT_BASE）    shoot.config.json の baseURL を替える
 *   --schemes light,dark          （SHOOT_SCHEMES） 明暗（prefers-color-scheme を真似る）
 *   --scroll                      （SHOOT_SCROLL=1）下に隠れている所も、送って撮る（`.p2.png`…。5 枚まで）
 *   --large-text                  （SHOOT_LARGE=1） 文字サイズ「大」でも撮る（`.large.`）。hairline-ui の Theme.tsx と同じく、
 *                                                    localStorage の `ui.textSize` を "large" にし、html[data-text-size="large"] も付ける
 *   --out shots                   （SHOOT_OUT）    写真の置き場
 *   --min-touch 48 --min-font 14                  押す所と字の、いちばん小さい大きさ（px）
 *
 * 写真は `<out>/<名前>.<大きさ>.<明暗>.png`。終わりに「崩れ」（直す物）と「気配」（見て決める物）を並べ、`<out>/inspect.json` にも書く。
 * 崩れが 0 件でも、良い画面とは限らない。写真を開いて見る。
 *
 * shoot.config.json の例:
 *   {
 *     "baseURL": "http://localhost:5173",
 *     "sizes": ["small", "phone", "desktop"],
 *     "localStorage": { "token": "dev" },
 *     "scenes": [
 *       { "name": "home", "path": "/" },
 *       { "name": "add-dialog", "path": "/items",
 *         "steps": [{ "click": "role=button[name=\"追加\"]" }, { "fill": ["role=textbox[name=\"名前\"]", "とても長い名前をいれてみる"] }, { "wait": 300 }] }
 *     ]
 *   }
 *   steps: click（Playwright のセレクタ）・fill（[セレクタ, 値]）・press（キー）・waitFor（セレクタ）・wait（ms）・eval（ページで走らせる式。AI.dro で足した）
 */
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { createRequire } from "node:module";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

const VIEWPORTS = {
  laptop: { width: 1280, height: 650 },
  fhd: { width: 1920, height: 960 },
  small: { width: 360, height: 640 },
  phone: { width: 390, height: 844 },
  portrait: { width: 800, height: 1280 },
  tablet: { width: 1280, height: 800 },
  desktop: { width: 1440, height: 900 },
};

// --- 引数 ---
const argv = process.argv.slice(2);
const flags = {};
const rest = [];
for (let i = 0; i < argv.length; i++) {
  const arg = argv[i];
  if (!arg.startsWith("--")) {
    rest.push(arg);
    continue;
  }
  const key = arg.slice(2);
  if (["scroll", "large-text", "fit"].includes(key)) flags[key] = true;
  else flags[key] = argv[++i];
}
const env = process.env;
const list = (value) => (value ? String(value).split(",").map((s) => s.trim()).filter(Boolean) : null);

let config = {};
if (flags.config) config = JSON.parse(await readFile(flags.config, "utf8"));

let baseURL = flags.base ?? env.SHOOT_BASE ?? config.baseURL; // --base か SHOOT_BASE で、config の baseURL を替える（ポートを変えた時）
let scenes = config.scenes ?? [];
let filters = [];
if (flags.config) {
  filters = rest;
} else {
  baseURL = rest.shift() ?? baseURL;
  scenes = rest.map((item) => {
    const eq = item.indexOf("=");
    const path = eq >= 0 ? item.slice(eq + 1) : item;
    const name = eq >= 0 ? item.slice(0, eq) : path.replace(/^\/+|\/+$/g, "").replace(/[^\w-]+/g, "-") || "top";
    return { name, path };
  });
}
if (!baseURL || scenes.length === 0) {
  console.error("使い方: node shoot.mjs <baseURL> <道 ...>  か  node shoot.mjs --config shoot.config.json");
  process.exit(2);
}
if (filters.length > 0) scenes = scenes.filter((s) => filters.some((f) => s.name.includes(f)));

const sizes = list(flags.sizes) ?? list(env.SHOOT_SIZES) ?? config.sizes ?? ["small", "phone", "desktop"];
const schemes = list(flags.schemes) ?? list(env.SHOOT_SCHEMES) ?? config.schemes ?? ["light", "dark"];
const scroll = flags.scroll ?? (env.SHOOT_SCROLL === "1" || config.scroll === true);
const large = flags["large-text"] ?? (env.SHOOT_LARGE === "1" || config.largeText === true);
const fit = flags.fit ?? (env.SHOOT_FIT === "1" || config.fit === true);
const mustSee = config.mustSee ?? [];
const waitUntil = env.SHOOT_WAIT ?? config.waitUntil ?? "load";
const settleMs = Number(env.SHOOT_SETTLE ?? config.settleMs ?? 1200);
const out = resolve(flags.out ?? env.SHOOT_OUT ?? config.out ?? "shots");
const minTouch = Number(flags["min-touch"] ?? config.minTouch ?? 48);
const minFont = Number(flags["min-font"] ?? config.minFont ?? 14);
for (const size of sizes) {
  if (!VIEWPORTS[size]) {
    console.error(`知らない大きさ: ${size}（${Object.keys(VIEWPORTS).join("・")}）`);
    process.exit(2);
  }
}

// --- Playwright を、走らせた場所のプロジェクトから借りる ---
async function loadChromium() {
  const require = createRequire(pathToFileURL(`${process.cwd()}/`).href);
  for (const name of ["playwright", "@playwright/test", "playwright-core"]) {
    try {
      const mod = await import(pathToFileURL(require.resolve(name)).href);
      const chromium = mod.chromium ?? mod.default?.chromium;
      if (chromium) return chromium;
    } catch {
      // 次を試す
    }
  }
  console.error(
    "Playwright が見つかりません。プロジェクトの中で走らせるか、入れてください: bun add -d playwright && bunx playwright install chromium",
  );
  process.exit(2);
}

/**
 * 崩れを測る（ページの中で走る。外の物は使えない）。
 *   崩れ … 直す物: 横にはみ出す・字が切れる・押す所が小さい・押す所の短い言葉が折れる・1〜2 字だけ次の行に落ちる・字が小さい
 *   気配 … 見て決める物: 枠の中の枠の中の枠・主役（data-primary）がいくつも見える・字の大きさの種類が多い・影や丸い角が残っている
 */
function inspectLayout({ minTouch, minFont, fit, mustSee }) {
  const root = [...document.querySelectorAll("dialog[open]")].at(-1) ?? document.body;
  const vw = document.documentElement.clientWidth;
  const vh = document.documentElement.clientHeight;
  const findings = [];
  const seen = new Set();
  const nameOf = (el) => {
    const label = el.getAttribute("aria-label") ?? (el.textContent ?? "").replace(/\s+/g, " ").trim();
    return `<${el.tagName.toLowerCase()}> 「${label.slice(0, 26)}」`;
  };
  const add = (level, kind, el, note) => {
    const where = el ? nameOf(el) : "画面の全体";
    const key = `${kind}|${where}`;
    if (seen.has(key)) return;
    seen.add(key);
    findings.push({ level, kind, where, note });
  };
  const shown = (el) => {
    if (el.checkVisibility && !el.checkVisibility({ checkOpacity: true, checkVisibilityCSS: true })) return false;
    const r = el.getBoundingClientRect();
    return r.width > 1 && r.height > 1;
  };
  const px = (n) => `${Math.round(n)}px`;
  const meaningful = (el) =>
    el.closest("[aria-hidden=true]") === null &&
    ((el.textContent ?? "").trim() !== "" || el.matches("img, video, canvas, svg"));
  const PRESSABLE =
    "button, a[href], select, textarea, summary, [role=button], [role=tab], [role=switch], " +
    "input:not([type=hidden]):not([type=checkbox]):not([type=radio]):not([type=file])";

  // 横にはみ出す（切り取る・送れる親の中は、字の所で見る）
  const outside = new Set();
  for (const el of root.querySelectorAll("*")) {
    if (!shown(el) || !meaningful(el)) continue;
    const r = el.getBoundingClientRect();
    if (r.right <= vw + 1 && r.left >= -1) continue;
    let clipped = false;
    for (let p = el.parentElement; p && p !== document.body; p = p.parentElement) {
      if (getComputedStyle(p).overflowX !== "visible") {
        clipped = true;
        break;
      }
    }
    if (clipped) continue;
    const inside = el.parentElement !== null && outside.has(el.parentElement);
    outside.add(el);
    if (!inside) add("崩れ", "横にはみ出す", el, `右の端 ${px(r.right)}（画面の幅 ${px(vw)}）`);
  }

  // 押す所の大きさ（ラジオ・チェックは、重ねた行の大きさで見る）
  for (const el of root.querySelectorAll(PRESSABLE)) {
    if (!shown(el)) continue;
    const r = el.getBoundingClientRect();
    if (Math.min(r.width, r.height) < minTouch - 0.5) {
      add("崩れ", "押す所が小さい", el, `${px(r.width)} × ${px(r.height)}（${minTouch}px 以上）`);
    }
  }

  // 字（切れる・折れる・落ちる・小さい）
  const fontSizes = new Set();
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
  for (let node = walker.nextNode(); node; node = walker.nextNode()) {
    const text = (node.textContent ?? "").trim();
    const el = node.parentElement;
    if (text === "" || el === null || !shown(el) || el.closest("[aria-hidden=true]")) continue;
    const style = getComputedStyle(el);
    const size = Number.parseFloat(style.fontSize);
    const range = document.createRange();
    range.selectNodeContents(node);
    const rects = [...range.getClientRects()].filter((r) => r.width > 0 && r.height > 0);
    if (rects.length === 0) continue;
    fontSizes.add(Math.round(size));
    if (size < minFont - 0.1) add("崩れ", "字が小さい", el, `${px(size)}（${minFont}px 以上）`);

    const lines = [];
    for (const r of rects) {
      const line = lines.find((l) => Math.abs(l.top - r.top) < size * 0.5);
      if (line) {
        line.left = Math.min(line.left, r.left);
        line.right = Math.max(line.right, r.right);
      } else lines.push({ top: r.top, left: r.left, right: r.right });
    }
    const left = Math.min(...rects.map((r) => r.left));
    const right = Math.max(...rects.map((r) => r.right));
    const bottom = Math.max(...rects.map((r) => r.bottom));
    for (let box = el; box && box !== document.body; box = box.parentElement) {
      const s = getComputedStyle(box);
      const hidesX = s.overflowX === "hidden" || s.overflowX === "clip";
      const hidesY = s.overflowY === "hidden" || s.overflowY === "clip";
      if (!hidesX && !hidesY) {
        if (s.overflowX !== "visible" || s.overflowY !== "visible") break;
        continue;
      }
      const b = box.getBoundingClientRect();
      const ellipsis = s.textOverflow === "ellipsis" || (s.webkitLineClamp && s.webkitLineClamp !== "none");
      if (hidesX && !ellipsis && (right > b.right + 1.5 || left < b.left - 1.5)) {
        add("崩れ", "字が横で切れる", el, `「${text.slice(0, 20)}」`);
      }
      if (hidesY && !ellipsis && bottom > b.bottom + size * 0.3) {
        add("崩れ", "字が下で切れる", el, `「${text.slice(0, 20)}」`);
      }
      break;
    }
    if (lines.length < 2) continue;
    const pressable = el.closest(PRESSABLE);
    if (pressable && text.length <= 12) {
      add("崩れ", "押す所の言葉が折れる", pressable, `「${text}」が ${lines.length} 行`);
    }
    const last = lines[lines.length - 1];
    if (el.childNodes.length === 1 && last && last.right - last.left < size * 2.2) {
      add("崩れ", "1〜2 字だけ次の行に落ちる", el, `「${text.slice(0, 20)}」`);
    }
  }

  // 気配: 枠の中の枠の中の枠（枠＝線か、地と違う塗りのある、大きな物。押す所は数えない）
  const backgroundOf = (el) => {
    for (let p = el; p; p = p.parentElement) {
      const bg = getComputedStyle(p).backgroundColor;
      if (bg !== "rgba(0, 0, 0, 0)" && bg !== "transparent") return bg;
    }
    return "";
  };
  const isBox = (el) => {
    if (el.matches(PRESSABLE) || el.closest(PRESSABLE)) return false;
    const s = getComputedStyle(el);
    const edged = ["Top", "Right", "Bottom", "Left"].every(
      (side) => Number.parseFloat(s[`border${side}Width`]) > 0 && s[`border${side}Style`] !== "none",
    );
    const own = s.backgroundColor;
    const filled =
      own !== "rgba(0, 0, 0, 0)" && own !== "transparent" && el.parentElement && own !== backgroundOf(el.parentElement);
    return edged || filled;
  };
  // 影（ずらすか、ぼかした物）。内側の帯（主役の黄の帯）と、選んだ欄の輪（ずらさず、ぼかさない）は、影に数えない
  const castsShadow = (value) =>
    value !== "none" &&
    value.split(/,(?![^(]*\))/).some((part) => {
      if (/inset/.test(part)) return false;
      const lengths = (part.replace(/[a-z-]+\([^)]*\)|#[0-9a-f]+/gi, "").match(/-?\d*\.?\d+px/g) ?? []).map(
        Number.parseFloat,
      );
      return lengths.slice(0, 3).some((n) => n !== 0);
    });
  let shadows = 0;
  let rounded = 0;
  for (const el of root.querySelectorAll("*")) {
    if (!shown(el) || !meaningful(el)) continue;
    const s = getComputedStyle(el);
    const r = el.getBoundingClientRect();
    if (castsShadow(s.boxShadow) && r.width >= 48) shadows++;
    if (Number.parseFloat(s.borderTopLeftRadius) >= 6 && r.width >= 48 && r.height >= 32) rounded++;
    if (r.width < 120 || r.height < 48 || !isBox(el)) continue;
    let depth = 1;
    for (let p = el.parentElement; p && p !== root.parentElement; p = p.parentElement) {
      if (p.tagName === "DIALOG") break;
      if (isBox(p)) depth++;
    }
    if (depth >= 3) add("気配", "枠の中の枠の中の枠", el, `${depth} 重`);
  }
  if (shadows > 0) add("気配", "影が付いている物がある", null, `${shadows} 個（境目は線で引く）`);
  if (rounded > 0) add("気配", "角の丸い面・ボタンがある", null, `${rounded} 個（角は丸めない）`);

  // 気配: 主役（data-primary）が、いくつも見えている
  const primaries = [...root.querySelectorAll("[data-primary]")].filter((el) => {
    if (!shown(el)) return false;
    const r = el.getBoundingClientRect();
    return r.bottom > 0 && r.top < vh;
  });
  if (primaries.length >= 2) add("気配", "主役のボタンが、いくつも見える", primaries[0], `${primaries.length} 個`);

  // 崩れ（AI.dro）: 1 画面に入らない。面（ページ）が送れる
  if (fit && root === document.body) {
    const se = document.scrollingElement;
    if (se.scrollHeight > vh + 1) add("崩れ", "1 画面に入らない（面が縦に送れる）", null, `${se.scrollHeight - vh}px はみ出す`);
    if (se.scrollWidth > vw + 1) add("崩れ", "1 画面に入らない（面が横に送れる）", null, `${se.scrollWidth - vw}px はみ出す`);
  }
  // 崩れ（AI.dro）: 見えていないといけない物（止めるボタン・主役）が、画面の外か、隠れている
  if (root === document.body) {
    for (const selector of mustSee) {
      const el = document.querySelector(selector);
      if (!el || !shown(el)) {
        add("崩れ", "見えていないといけない物が無い", null, selector);
        continue;
      }
      const r = el.getBoundingClientRect();
      if (r.top < 0 || r.left < 0 || r.bottom > vh + 0.5 || r.right > vw + 0.5) {
        add("崩れ", "見えていないといけない物が、画面の外にはみ出す", el, selector);
      }
    }
  }

  const sizesSeen = [...fontSizes].sort((a, b) => a - b);
  if (sizesSeen.length >= 7) {
    add("気配", "字の大きさの種類が多い", null, `${sizesSeen.length} 種（${sizesSeen.join("・")}px）`);
  }
  return { findings, fontSizes: sizesSeen };
}

async function runSteps(page, steps = []) {
  for (const step of steps) {
    if (step.click) await page.locator(step.click).first().click();
    else if (step.fill) await page.locator(step.fill[0]).first().fill(String(step.fill[1]));
    else if (step.press) await page.keyboard.press(step.press);
    else if (step.waitFor) await page.locator(step.waitFor).first().waitFor();
    else if (step.wait) await page.waitForTimeout(step.wait);
    else if (step.eval) await page.evaluate(step.eval); // AI.dro: 様子を作る（長い返事・多い記録など。サーバーを動かさずに）
  }
}

async function scrollOnce(page) {
  return page.evaluate(() => {
    const top = [...document.querySelectorAll("dialog[open]")].at(-1) ?? document;
    const scroller = [...top.querySelectorAll("*")]
      .filter((el) => /auto|scroll/.test(getComputedStyle(el).overflowY))
      .filter((el) => el.scrollHeight > el.clientHeight + 8)
      .sort((a, b) => b.clientHeight - a.clientHeight)[0];
    if (!scroller) {
      if (top !== document) return false;
      const from = window.scrollY;
      window.scrollTo(0, from + window.innerHeight * 0.85);
      return window.scrollY > from + 4;
    }
    const before = scroller.scrollTop;
    scroller.scrollTop = before + scroller.clientHeight * 0.85;
    return scroller.scrollTop > before + 4;
  });
}

const chromium = await loadChromium();
const browser = await chromium.launch({ ignoreDefaultArgs: ["--hide-scrollbars"], executablePath: env.SHOOT_BROWSER || undefined });
await mkdir(out, { recursive: true });
const report = [];
const texts = large ? ["normal", "large"] : ["normal"];

for (const scene of scenes) {
  for (const size of sizes) {
    for (const text of texts) {
      let inspected = false;
      for (const scheme of schemes) {
        const context = await browser.newContext({
          viewport: VIEWPORTS[size],
          colorScheme: scheme,
          reducedMotion: "reduce",
          ignoreHTTPSErrors: true,
          deviceScaleFactor: 1,
          hasTouch: ["small", "phone", "portrait"].includes(size),
        });
        const storage = { ...(config.localStorage ?? {}), ...(scene.localStorage ?? {}) };
        await context.addInitScript(
          ({ storage, large }) => {
            try {
              for (const [k, v] of Object.entries(storage)) localStorage.setItem(k, String(v));
              // 文字サイズ「大」は、アプリが覚えている値（Theme.tsx の鍵）にも入れる（設定の面が「標準」と出ないように）
              if (large) localStorage.setItem("ui.textSize", "large");
            } catch {}
            if (large && document.documentElement) document.documentElement.dataset.textSize = "large";
          },
          { storage, large: text === "large" },
        );
        const page = await context.newPage();
        const errors = [];
        page.on("pageerror", (error) => errors.push(String(error)));
        await page.goto(new URL(scene.path, baseURL).href, { waitUntil });
        if (settleMs > 0) await page.waitForTimeout(settleMs);
        if (text === "large") await page.evaluate(() => (document.documentElement.dataset.textSize = "large"));
        await runSteps(page, scene.steps);
        await page.evaluate(() => document.fonts.ready);
        await page.waitForTimeout(250);
        const base = `${scene.name}.${size}${text === "large" ? ".large" : ""}.${scheme}`;
        const file = join(out, `${base}.png`);
        // 出る途中の動き（フェード）を撮らないよう、動きを止めて撮る
        await page.screenshot({ path: file, animations: "disabled" });
        // 並べ方は明暗で変わらないので、測るのは 1 度だけ
        if (!inspected) {
          const result = await page.evaluate(inspectLayout, { minTouch, minFont, fit, mustSee });
          report.push({ shot: base, ...result, errors });
          inspected = true;
        }
        if (scroll) {
          for (let n = 2; n <= 5; n++) {
            if (!(await scrollOnce(page))) break;
            await page.waitForTimeout(200);
            await page.screenshot({ path: join(out, `${base}.p${n}.png`), animations: "disabled" });
          }
        }
        await context.close();
      }
    }
  }
}
await browser.close();

await writeFile(join(out, "inspect.json"), JSON.stringify(report, null, 2));
let broken = 0;
let hints = 0;
for (const entry of report) {
  for (const f of entry.findings) {
    if (f.level === "崩れ") broken++;
    else hints++;
    console.log(`${f.level}  ${entry.shot}  ${f.kind}  ${f.where}  ${f.note}`);
  }
  for (const e of entry.errors) console.log(`エラー  ${entry.shot}  ${e}`);
}
console.log(`\n${report.length} 枚を測った → ${out}`);
console.log(`崩れ ${broken} 件・気配 ${hints} 件（${join(out, "inspect.json")}）`);
process.exitCode = broken > 0 ? 1 : 0;
