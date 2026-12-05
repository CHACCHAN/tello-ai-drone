/* AI.dro — 画面の動き
 * - /api/status を読み、機体の様子・知らせ・記録を出す
 * - /ws/telemetry（WebSocket）で接近の様子を受け、映像の上に目標の枠を描く（接続が切れると、サーバーが接近をやめる）
 * - 音声入力（Web Speech API, ja-JP）: Space 長押し＝押している間だけ聞く（指示の欄が空なら、欄の中でも）/ マイクのボタン＝開始と停止
 * - Esc＝緊急着陸（字を入れている間も効く）
 * 画面に出す様子の言葉は、下の WORDS（1 つの辞書）から取る。
 */
(() => {
  "use strict";

  // 間隔・件数・表示の時間は、サーバーが index.html の #ui-config に書く（crates/aidro/src/web/mod.rs の ui_config）
  const UI = JSON.parse(document.getElementById("ui-config").textContent);
  const POLL_MS = UI.poll_ms;
  const MAX_EVENTS = UI.max_events;
  const LOG_PAGE = UI.log_page;
  const LAST_RESULT_SHOWN_S = UI.last_result_shown_s;
  const CAPTION_MS = UI.caption_s * 1000;
  const RECONNECT_MS = UI.reconnect_s * 1000; // 接近の様子の WebSocket をつなぎ直すまで
  const VIDEO_RETRY_MS = UI.video_retry_s * 1000; // 映像を読み直すまで
  const BATTERY_LOW = UI.battery_low_pct; // これ未満で電池の升に「少ない」（接近を始められない境目と同じ）

  // ---------------------------------------------------------------- 言葉
  const WORDS = {
    connection: {
      disconnected: "未接続", connecting: "接続中", connected: "接続済み", error: "接続できない",
      lost: "通信が途絶", noReply: "応答なし", offline: "サーバーなし",
    },
    flight: { ground: "地上", flying: "飛行中", executing: "実行中" },
    control: { idle: "待機", tracking: "接近中", follow: "追従中", manual: "手動操作中" },
    video: { live: "映像あり", stale: "映像が止まった", off: "映像なし" },
    // AI が映像を見ずに決めた時、AI の考えに添える（映像を見るかは AI が決める）
    unseen: "映像を見ずに判断",
    // 接近中の「前の様子」（単眼の奥行きの推定）。仕組みの名前（深度）は出さない
    ahead: {
      measuring: "前を測っています", stale: "前が測れていません", clear: "前は空いています",
      near: "前の物に近づいています", danger: "前の物に近すぎます",
    },
    step: { ok: "実行", skipped: "見送り", rejected: "断った", aborted: "取り消し", error: "失敗" },
    event: {
      user: "あなた", reply: "AI", thought: "AI の考え", command: "操作", system: "機体",
      warn: "注意", error: "失敗", emergency: "緊急",
    },
    stop: {
      arrived: "到着", depth: "近すぎ", lost: "見失い", video: "映像が途切れた", link: "通信が途絶",
      landed: "着地", battery: "電池が少ない", timeout: "時間切れ", error: "失敗", cancelled: "解除",
      emergency: "緊急停止",
    },
    // 電池の値に添える札（升の幅に入る短さにする）
    batteryLow: "少ない",
    unknown: "—",
  };
  // 止まった理由のうち、札で知らせる物（着いた・解除した、は文で足りる）
  const STOP_CAUTION = new Set(["lost", "video", "link", "battery", "timeout", "error", "depth", "emergency"]);
  const EVENT_GROUP = {
    user: "talk", thought: "talk", reply: "talk", command: "command",
    system: "system", warn: "system", error: "system", emergency: "system",
  };

  const SpeechRecognition = window.SpeechRecognition || window.webkitSpeechRecognition;
  const $ = (id) => document.getElementById(id);
  const el = {
    connect: $("btn-connect"),
    connectCell: $("connect-cell"),
    notices: $("notices"),
    videoWrap: $("video-wrap"),
    video: $("video"),
    videoEmpty: $("video-empty"),
    overlay: $("overlay"),
    controlTag: $("control-tag"),
    videoChip: $("video-chip"),
    thinking: $("thinking"),
    caption: $("caption"),
    trackTitle: $("track-title"),
    trackValue: $("track-value"),
    trackMeter: $("track-meter"),
    settingsFold: $("settings-fold"),
    settingsToggle: $("settings-toggle"),
    trackDetail: $("track-detail"),
    form: $("composer"),
    mic: $("btn-mic"),
    input: $("instruction"),
    send: $("btn-send"),
    stop: $("btn-stop"),
    land: $("btn-land"),
    kill: $("btn-kill"),
    speak: $("btn-speak"),
    killDialog: $("kill-dialog"),
    killConfirm: $("kill-confirm"),
    killCancel: $("kill-cancel"),
    killClose: $("kill-close"),
    rConn: $("r-conn"),
    rFlight: $("r-flight"),
    rBattery: $("r-battery"),
    rBatteryMeter: $("r-battery-meter"),
    rHeight: $("r-height"),
    rTemp: $("r-temp"),
    rTime: $("r-time"),
    aiUser: $("ai-user"),
    aiReply: $("ai-reply"),
    aiThought: $("ai-thought"),
    aiSteps: $("ai-steps"),
    log: $("log"),
    logEmpty: $("log-empty"),
    logMore: $("log-more"),
    toast: $("toast"),
  };

  const state = {
    lastEventId: 0,
    events: [],
    logFilter: "all",
    logLimit: LOG_PAGE,
    busy: false,
    serverOnline: true,
    drone: null,
    agent: null,
    telemetry: null, // WebSocket の最新（つながっていない間は null）
    ws: null,
    noticeKey: "",
    pollTimer: null,
    polling: false,
    captionTimer: null,
    toastTimer: null,
    speechNotice: null,
    aiTouched: false, // この画面から指示を送った（それまでは、記録から最後の返事を出す）
  };

  // ---------------------------------------------------------------- 小物

  const fmtTime = (ts) => new Date(ts * 1000).toLocaleTimeString("ja-JP", { hour12: false });

  function node(tag, className, text) {
    const n = document.createElement(tag);
    if (className) n.className = className;
    if (text != null) n.textContent = text;
    return n;
  }

  const SVG_NS = "http://www.w3.org/2000/svg";
  const ICON_PATHS = {
    info: ["M12 11v7", "M12 6.5h.01"],
    bang: ["M12 6v8", "M12 18.5h.01"],
    check: ["m5 12.5 4.5 4.5L19 7.5"],
  };
  function icon(name) {
    const svg = document.createElementNS(SVG_NS, "svg");
    svg.setAttribute("class", "icon");
    svg.setAttribute("viewBox", "0 0 24 24");
    svg.setAttribute("aria-hidden", "true");
    for (const d of ICON_PATHS[name]) {
      const path = document.createElementNS(SVG_NS, "path");
      path.setAttribute("d", d);
      if (d.endsWith("h.01")) path.setAttribute("stroke-width", "2.6");
      svg.append(path);
    }
    return svg;
  }

  /** 知らせ（.notice）。tone: info / ok / caution / danger */
  function notice(tone, text) {
    const box = node("div", `notice notice-${tone}`);
    box.setAttribute("role", tone === "danger" ? "alert" : "status");
    const badge = node("span", "notice-badge");
    badge.setAttribute("aria-hidden", "true");
    badge.append(icon(tone === "ok" ? "check" : tone === "info" ? "info" : "bang"));
    box.append(badge, node("div", "notice-body", text));
    return box;
  }

  /** 様子の 1 言（灯り＋言葉）。lamp: lit / off / dim / null。mood: "" / "quiet" / "danger" */
  function statusWord(text, lamp = null, mood = "") {
    const word = node("span", `status-word${mood ? ` is-${mood}` : ""}`);
    if (lamp) {
      const l = node("span", "lamp");
      l.dataset.state = lamp;
      l.setAttribute("aria-hidden", "true");
      word.append(l);
    }
    word.append(document.createTextNode(text));
    return word;
  }

  /** 長さの読めない文を入れる。終わりの 4 字を 1 つにまとめ、1〜2 字だけが次の行に落ちないようにする。 */
  function setText(target, text) {
    text = text == null ? "" : String(text);
    if (text.length <= 8) {
      target.textContent = text;
      return target;
    }
    target.replaceChildren(document.createTextNode(text.slice(0, -4)), node("span", "keep", text.slice(-4)));
    return target;
  }

  function tag(text, tone = "plain") {
    return node("span", `tag tag-${tone}`, text);
  }

  function setMeter(meter, ratio, over = false) {
    const value = Math.max(0, Math.min(1, ratio || 0));
    meter.firstElementChild.style.width = `${value * 100}%`;
    meter.classList.toggle("is-over", over);
    meter.setAttribute("aria-valuenow", String(Math.round(value * 100)));
  }

  function toast(message, tone = "info", ms = 3600) {
    el.toast.replaceChildren(notice(tone, message));
    clearTimeout(state.toastTimer);
    state.toastTimer = setTimeout(() => el.toast.replaceChildren(), ms);
  }

  function setBusyButton(button, busy, label) {
    button.disabled = busy;
    button.setAttribute("aria-busy", busy ? "true" : "false");
    button.replaceChildren();
    if (busy) {
      const spin = node("span", "spinner");
      spin.setAttribute("aria-hidden", "true");
      button.append(spin);
    }
    button.append(document.createTextNode(label));
  }

  /** ほかの PC から開いていて、ログインが切れた（AI.dro を起動し直した時など）: ログイン画面へ。この PC の画面は 401 を返さない */
  function signedOut(res) {
    if (res.status !== 401) return false;
    window.location.replace("/login");
    return true;
  }

  async function postJSON(path, body = {}) {
    try {
      const res = await fetch(path, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(body),
      });
      signedOut(res);
      let data = {};
      try { data = await res.json(); } catch { /* 空の返事 */ }
      return { ok: res.ok, status: res.status, data };
    } catch {
      return { ok: false, status: 0, data: { error: "サーバーにつながりません" } };
    }
  }

  // ---------------------------------------------------------- 表示の設定
  // 鍵は index.html の head の 1 行と同じ（hairline-ui の Theme.tsx と同じ形）
  const DISPLAY_KEYS = { theme: "ui.theme", palette: "ui.palette", textSize: "ui.textSize" };
  const DISPLAY_DEFAULTS = { theme: "auto", palette: "cocoa", textSize: "normal" };
  const DARK = window.matchMedia("(prefers-color-scheme: dark)");

  function readSetting(key, fallback) {
    try { return localStorage.getItem(key) || fallback; } catch { return fallback; }
  }
  function writeSetting(key, value) {
    try { localStorage.setItem(key, value); } catch { /* 覚えられなくても、いまの画面には効く */ }
  }
  const display = Object.fromEntries(
    Object.entries(DISPLAY_KEYS).map(([name, key]) => [name, readSetting(key, DISPLAY_DEFAULTS[name])]),
  );

  function applyDisplay() {
    const root = document.documentElement;
    const dark = display.theme === "auto" ? DARK.matches : display.theme === "dark";
    root.dataset.theme = dark ? "dark" : "light";
    if (display.palette === "cocoa") delete root.dataset.palette;
    else root.dataset.palette = display.palette;
    if (display.textSize === "large") root.dataset.textSize = "large";
    else delete root.dataset.textSize;
    drawOverlay();
  }

  for (const name of Object.keys(DISPLAY_KEYS)) {
    for (const input of document.querySelectorAll(`input[name="${name}"]`)) {
      input.checked = input.value === display[name];
      input.addEventListener("change", () => {
        display[name] = input.value;
        writeSetting(DISPLAY_KEYS[name], input.value);
        applyDisplay();
      });
    }
  }
  DARK.addEventListener("change", () => { if (display.theme === "auto") applyDisplay(); });

  // 表示と安全の決まり（畳める段。めったに触らないので、ふだんは畳んでおく）
  function setSettingsOpen(open) {
    el.settingsFold.dataset.open = String(open);
    el.settingsToggle.setAttribute("aria-expanded", String(open));
    writeSetting("ui.settingsOpen", open ? "1" : "0");
  }
  el.settingsToggle.addEventListener("click", () => setSettingsOpen(el.settingsFold.dataset.open !== "true"));
  setSettingsOpen(readSetting("ui.settingsOpen", "0") === "1");

  // -------------------------------------------------------------- 機体の様子

  function connectionWord(drone) {
    const c = WORDS.connection;
    if (drone.connection === "connected" && drone.link === "lost") return [c.lost, "off", "danger"];
    if (drone.connection === "connected" && drone.responding === false) return [c.noReply, "off", "danger"];
    switch (drone.connection) {
      case "connected": return [c.connected, "lit", ""];
      case "connecting": return [c.connecting, "dim", ""];
      case "error": return [c.error, "off", "danger"];
      default: return [c.disconnected, "off", "quiet"];
    }
  }

  function renderConnectButton(connection, drone = null) {
    // 接続済みで、通信も応答も良い間は出さない（飛行中に押す物ではない）
    const healthy = connection === "connected" && drone && drone.link !== "lost" && drone.responding !== false;
    el.connectCell.hidden = !!healthy;
    const b = el.connect;
    if (connection === "connecting") {
      b.className = "btn btn-go";
      setBusyButton(b, true, "接続中");
    } else if (connection === "connected") {
      b.className = "btn btn-quiet";
      setBusyButton(b, false, "接続し直す");
    } else {
      b.className = "btn btn-go";
      setBusyButton(b, false, connection === "error" ? "接続し直す" : "接続する");
    }
  }

  function renderReadouts(drone) {
    const [word, lamp, mood] = connectionWord(drone);
    el.rConn.replaceChildren(statusWord(word, lamp, mood));

    const flight = drone.executing ? WORDS.flight.executing : drone.flying ? WORDS.flight.flying : WORDS.flight.ground;
    el.rFlight.textContent = flight;

    const bat = drone.battery;
    el.rBattery.replaceChildren(document.createTextNode(bat == null ? WORDS.unknown : `${bat}%`));
    const low = bat != null && bat < BATTERY_LOW;
    batteryTag(low);
    setMeter(el.rBatteryMeter, bat == null ? 0 : bat / 100, low);

    el.rHeight.textContent = drone.height_cm == null ? WORDS.unknown : `${drone.height_cm} cm`;
    el.rTemp.textContent = drone.temperature_c == null ? WORDS.unknown : `${Math.round(drone.temperature_c)} °C`;
    const t = drone.flight_time_s;
    el.rTime.textContent = t == null ? WORDS.unknown : t < 60 ? `${t} 秒` : `${Math.floor(t / 60)} 分 ${t % 60} 秒`;
  }

  /** 電池の升の右上の札（少ない時だけ）。 */
  function batteryTag(low) {
    const cell = el.rBattery.parentElement;
    cell.querySelector(".readout-tag")?.remove();
    if (low) cell.append(tag(WORDS.batteryLow, "caution readout-tag"));
  }

  function renderVideoState(drone) {
    const v = drone.video;
    const [lamp, word] = v === "live" ? ["lit", WORDS.video.live] : v === "stale" ? ["dim", WORDS.video.stale] : ["off", WORDS.video.off];
    const chip = el.videoChip;
    chip.hidden = v === "live"; // 映像が来ている間は何も言わない
    chip.firstElementChild.dataset.state = lamp;
    chip.lastElementChild.textContent = word;
    el.video.style.visibility = v === "off" ? "hidden" : "visible";
  }

  function renderNotices() {
    const list = [];
    const drone = state.drone;
    const agent = state.agent;
    if (!state.serverOnline) {
      list.push(["danger", "サーバーにつながっていません。接続し直しています"]);
    } else if (drone) {
      if (drone.connection === "connected" && drone.link === "lost") {
        list.push(["danger", "機体との通信が途絶えています。自動で接続し直しています（Tello の Wi-Fi のつながりも確かめてください）"]);
      } else if (drone.connection === "connected" && drone.responding === false) {
        list.push(["danger", "機体が指示に応答していません。Tello の Wi-Fi のつながりを確かめてください"]);
      } else if (drone.connection === "error") {
        list.push(["danger", "機体に接続できませんでした。Tello の Wi-Fi につないでください（つながるまで、自動で接続し直します）"]);
      }
      if (agent && !agent.available) list.push(["caution", `AI を使えません: ${agent.reason || "設定を確かめてください"}`]);
      if (drone.tracking_available === false && drone.tracking_unavailable_reason) {
        list.push(["info", `目標への接近は使えません: ${drone.tracking_unavailable_reason}`]);
      }
    }
    if (state.speechNotice) list.push(["info", state.speechNotice]);
    const key = JSON.stringify(list);
    if (key === state.noticeKey) return; // 同じ知らせを出し直さない（出る時のフェードを繰り返さない）
    state.noticeKey = key;
    el.notices.replaceChildren(...list.map(([tone, text]) => notice(tone, text)));
  }

  function setServerOnline(online) {
    if (online === state.serverOnline) return;
    state.serverOnline = online;
    if (online) {
      reloadVideo(); // サーバーが起き直したら、映像を張り直す
    } else {
      // 前の値を出したままにしない（機体の様子は分からない。送っても届かない）
      state.drone = null;
      el.send.disabled = true;
      el.rConn.replaceChildren(statusWord(WORDS.connection.offline, "off", "danger"));
      for (const r of [el.rFlight, el.rHeight, el.rTemp, el.rTime]) r.textContent = WORDS.unknown;
      el.rBattery.textContent = WORDS.unknown;
      batteryTag(false);
      setMeter(el.rBatteryMeter, 0, false);
    }
    renderNotices();
  }

  async function poll() {
    if (state.polling) return;
    state.polling = true;
    clearTimeout(state.pollTimer);
    try {
      const res = await fetch(`/api/status?after=${state.lastEventId}`, { cache: "no-store" });
      if (signedOut(res)) return;
      if (!res.ok) throw new Error(String(res.status));
      const data = await res.json();
      if (data.last_id < state.lastEventId) {
        state.lastEventId = 0; // サーバーが起き直した: 記録を取り直す
        state.events = [];
        renderLog();
      } else if (data.events.length) {
        addEvents(data.events);
      }
      state.drone = data.drone;
      state.agent = data.agent;
      setServerOnline(true);
      renderConnectButton(data.drone.connection, data.drone);
      renderReadouts(data.drone);
      renderVideoState(data.drone);
      renderNotices();
      if (!state.telemetry) renderControl(); // WebSocket がつながっていない間は、こちらの値で出す
      el.send.disabled = state.busy || !data.agent.available;
    } catch {
      setServerOnline(false);
    } finally {
      state.polling = false;
      state.pollTimer = setTimeout(poll, POLL_MS);
    }
  }

  // ------------------------------------------------------ 追尾（WebSocket）

  function connectTelemetry() {
    const proto = location.protocol === "https:" ? "wss" : "ws";
    let ws;
    try {
      ws = new WebSocket(`${proto}://${location.host}/ws/telemetry`);
    } catch {
      setTimeout(connectTelemetry, RECONNECT_MS);
      return;
    }
    state.ws = ws;
    ws.addEventListener("message", (event) => {
      try {
        state.telemetry = JSON.parse(event.data);
      } catch {
        return;
      }
      renderControl();
    });
    ws.addEventListener("close", () => {
      state.ws = null;
      state.telemetry = null;
      renderControl();
      setTimeout(connectTelemetry, RECONNECT_MS);
    });
    ws.addEventListener("error", () => ws.close());
  }

  /** いまの制御の状態と、追尾の様子（WebSocket が無い時は /api/status のまとめから）。 */
  function currentControl() {
    const t = state.telemetry;
    if (t) return { control: t.control, servo: t.servo };
    const d = state.drone;
    if (!d) return { control: "idle", servo: { active: false, last: null } };
    const s = d.tracking || {};
    return {
      control: d.control || "idle",
      servo: { active: !!s.active, mode: s.mode, label: s.label, progress: s.progress, last: s.last, summaryOnly: true },
    };
  }

  function renderControl() {
    const { control, servo } = currentControl();
    const tagEl = el.controlTag;
    const following = control === "tracking" && servo.active && servo.mode === "follow";
    tagEl.textContent = WORDS.control[following ? "follow" : control] || WORDS.control.idle;
    tagEl.className = control === "idle" ? "video-chip" : "tag tag-lamp"; // 動いている間だけ灯りの橙
    renderTrack(control, servo);
    drawOverlay();
  }

  function renderTrack(control, servo) {
    const detail = [];
    let title;
    let value = "";
    let meter = null;
    if (control === "tracking" && servo.active) {
      if (servo.mode === "follow") {
        // 追従: 棒は出さない（保つ距離の前後を行き来するので、到達率に意味が無い）
        title = `「${servo.label}」に${WORDS.control.follow}`;
      } else {
        const pct = Math.round(Math.min(1, servo.progress || 0) * 100);
        title = `「${servo.label}」に接近中`;
        value = `${pct}%`;
        meter = pct / 100;
      }
      if (!servo.summaryOnly) {
        const ahead = (servo.depth || {}).status;
        if (!servo.confident) detail.push(tag("見失いかけ", "caution"));
        if (ahead === "danger") detail.push(tag(WORDS.ahead.danger, "caution"));
        else if (WORDS.ahead[ahead]) detail.push(node("span", null, WORDS.ahead[ahead]));
      }
    } else if (control === "manual") {
      title = "手動の操作を実行中";
    } else if (servo.last && (servo.last.ago_s == null || servo.last.ago_s < LAST_RESULT_SHOWN_S)) {
      const last = servo.last;
      title = last.message;
      if (STOP_CAUTION.has(last.kind) && WORDS.stop[last.kind]) detail.push(tag(WORDS.stop[last.kind], "caution"));
      if (last.ago_s != null) detail.push(node("span", null, `${Math.round(last.ago_s)} 秒前`));
    } else {
      title = "目標なし";
      const available = !state.drone || state.drone.tracking_available !== false;
      detail.push(node("span", null, available ? "例:「赤い箱に近づいて」" : "目標への接近は使えません"));
    }
    el.trackTitle.textContent = title;
    el.trackTitle.title = title; // 「…」で切れた時に読める
    el.trackValue.textContent = value;
    el.trackMeter.hidden = meter == null; // 棒が無くても、言葉が左に寄るだけで帯の高さは変わらない
    setMeter(el.trackMeter, meter || 0, (meter || 0) >= 1);
    el.trackDetail.replaceChildren(...detail);
  }

  // 映像の上の枠（canvas）。枠は灯りの橙、確かでない間は黄
  const overlayCtx = el.overlay.getContext("2d");
  function cssColor(name) {
    return getComputedStyle(document.documentElement).getPropertyValue(name).trim();
  }

  function sizeOverlay() {
    const dpr = window.devicePixelRatio || 1;
    const w = Math.round(el.overlay.clientWidth * dpr);
    const h = Math.round(el.overlay.clientHeight * dpr);
    if (el.overlay.width !== w || el.overlay.height !== h) {
      el.overlay.width = w;
      el.overlay.height = h;
    }
    return dpr;
  }

  function drawOverlay() {
    const dpr = sizeOverlay();
    const ctx = overlayCtx;
    const W = el.overlay.width;
    const H = el.overlay.height;
    ctx.clearRect(0, 0, W, H);
    const t = state.telemetry;
    const s = t && t.servo;
    if (!s || !s.active || !s.box) return;
    const [bx, by, bw, bh] = s.box;
    const x = bx * W;
    const y = by * H;
    const w = bw * W;
    const h = bh * H;
    const color = s.confident ? cssColor("--color-lamp") : cssColor("--color-sun");
    const onColor = s.confident ? cssColor("--color-on-lamp") : cssColor("--color-on-sun");
    ctx.lineWidth = 3 * dpr;
    ctx.strokeStyle = color;
    ctx.strokeRect(x, y, w, h);

    const fontPx = 15 * dpr;
    ctx.font = `700 ${fontPx}px "M PLUS 1p", sans-serif`;
    const label = `${s.label}  ${Math.round((s.score || 0) * 100)}%`;
    const padX = 8 * dpr;
    const tagH = fontPx * 1.6;
    const tagW = ctx.measureText(label).width + padX * 2;
    let ty = y - tagH;
    if (ty < 0) ty = Math.min(H - tagH, y + h); // 上に余地が無ければ枠の下へ
    const tx = Math.max(0, Math.min(W - tagW, x - ctx.lineWidth / 2));
    ctx.fillStyle = color;
    ctx.fillRect(tx, ty, tagW, tagH);
    ctx.fillStyle = onColor;
    ctx.textBaseline = "middle";
    ctx.fillText(label, tx + padX, ty + tagH / 2);
  }

  new ResizeObserver(() => drawOverlay()).observe(el.overlay);

  // ---------------------------------------------------------------- 記録

  function addEvents(events) {
    const live = state.lastEventId > 0; // 開いた時に取り寄せた分ではなく、いま起きた出来事
    let check = null;
    for (const ev of events) {
      state.lastEventId = Math.max(state.lastEventId, ev.id);
      state.events.push(ev);
      // 動いた後に、AI が映像で結果を確かめた時の考えと返事（サーバーが裏で出す）
      if (live && ev.data && ev.data.check) {
        if (ev.kind === "thought") check = { thought: ev.message, used_image: ev.data.image !== false };
        else if (ev.kind === "reply") check = { ...(check || {}), reply: ev.message, done: true };
      }
    }
    if (check && check.done) {
      showResult({ reply: check.reply, thought: check.thought, used_image: check.used_image !== false, results: [] });
      speak(check.reply);
    }
    if (state.events.length > MAX_EVENTS) state.events.splice(0, state.events.length - MAX_EVENTS);
    renderLog();
    if (!state.aiTouched) showLastFromLog();
  }

  /** 記録から、最後の返事を AI の段に出す（画面を開き直した時に、空に見えないように）。 */
  function showLastFromLog() {
    let reply = -1;
    for (let i = state.events.length - 1; i >= 0; i--) {
      if (state.events[i].kind === "reply") {
        reply = i;
        break;
      }
    }
    if (reply < 0) return;
    let user = null;
    let thought = null;
    for (let i = reply - 1; i >= 0 && !user; i--) {
      const ev = state.events[i];
      if (ev.kind === "thought" && !thought) thought = ev;
      if (ev.kind === "user") user = ev;
    }
    el.aiUser.hidden = !user;
    if (user) el.aiUser.textContent = el.aiUser.title = `あなた: ${user.message}`; // 1 行で切る。全文は title と記録に
    setReply(state.events[reply].message);
    el.aiThought.hidden = !thought;
    if (thought) setText(el.aiThought, `AI の考え: ${thought.message}`);
    el.aiSteps.hidden = true;
  }

  function logRow(ev) {
    const li = node("li", "log-row");
    const meta = node("span", "log-meta");
    const time = node("time", null, fmtTime(ev.ts));
    time.dateTime = new Date(ev.ts * 1000).toISOString();
    meta.append(time);
    const text = setText(node("span", "log-text"), ev.message);
    if (ev.kind === "command") {
      const d = ev.data || {};
      const bad = d.status === "rejected" || d.status === "error";
      meta.append(tag(WORDS.event.command));
      if (d.status && d.status !== "ok") meta.append(tag(WORDS.step[d.status] || d.status, bad ? "danger" : "plain"));
      if (d.note) text.append(node("span", "log-note", d.note));
    } else {
      let word = WORDS.event[ev.kind] || WORDS.event.system;
      if (ev.kind === "user") word += ev.data?.source === "voice" ? "（声）" : "（入力）";
      if (ev.kind === "thought") li.classList.add("is-aside");
      const tone = ev.kind === "warn" ? "caution" : ev.kind === "error" || ev.kind === "emergency" ? "danger" : "plain";
      meta.append(tag(word, tone));
      if (ev.kind === "thought" && ev.data && ev.data.image === false) text.append(node("span", "log-note", WORDS.unseen));
    }
    li.append(meta, text);
    return li;
  }

  function renderLog() {
    const shown = state.events.filter((ev) => state.logFilter === "all" || EVENT_GROUP[ev.kind] === state.logFilter);
    const newest = shown.slice(-state.logLimit).reverse();
    el.log.replaceChildren(...newest.map(logRow));
    el.log.hidden = newest.length === 0;
    el.logEmpty.hidden = newest.length > 0;
    el.logMore.hidden = shown.length <= state.logLimit;
  }

  for (const input of document.querySelectorAll('input[name="log-filter"]')) {
    input.addEventListener("change", () => {
      state.logFilter = input.value;
      state.logLimit = LOG_PAGE;
      renderLog();
    });
  }
  el.logMore.addEventListener("click", () => {
    state.logLimit += LOG_PAGE;
    renderLog();
  });

  // ---------------------------------------------------------- AI の返事

  function setBusy(busy) {
    state.busy = busy;
    el.thinking.hidden = !busy;
    if (busy) el.caption.hidden = true;
    setBusyButton(el.send, busy, "送る");
    el.send.disabled = busy || (state.agent ? !state.agent.available : false);
    el.mic.disabled = busy || !SpeechRecognition;
    el.input.disabled = busy;
    if (!busy) el.input.focus({ preventScroll: true });
  }

  function setReply(text) {
    el.aiReply.className = "lead";
    setText(el.aiReply, text);
  }

  function showPending(text) {
    state.aiTouched = true;
    el.aiUser.hidden = false;
    el.aiUser.textContent = el.aiUser.title = `あなた: ${text}`;
    setReply("考えています");
    el.aiThought.hidden = true;
    el.aiSteps.hidden = true;
    el.aiSteps.replaceChildren();
  }

  function stepRow(r) {
    const li = node("li", "line-row");
    const words = node("span", "line-row-words");
    words.append(node("span", "line-row-title", r.label || WORDS.event.command));
    const detail = node("span", "line-row-detail");
    const bad = r.status === "rejected" || r.status === "error";
    detail.append(tag(WORDS.step[r.status] || r.status, bad ? "danger" : "plain"));
    words.append(detail);
    if (r.note) words.append(node("span", "line-row-hint", r.note));
    li.append(words);
    return li;
  }

  function showResult(data) {
    setReply(data.reply || "（返事がありません）");
    const thought = data.thought ? `AI の考え: ${data.thought}${data.used_image ? "" : `（${WORDS.unseen}）`}` : "";
    setText(el.aiThought, thought);
    el.aiThought.hidden = !thought;
    const results = data.results || [];
    el.aiSteps.replaceChildren(...results.map(stepRow));
    el.aiSteps.hidden = results.length === 0;
    showCaption(data.reply);
  }

  function showError(message) {
    setReply(message);
    el.aiThought.hidden = true;
  }

  function showCaption(text) {
    if (!text) return;
    setText(el.caption, text);
    el.caption.hidden = false;
    clearTimeout(state.captionTimer);
    state.captionTimer = setTimeout(() => { el.caption.hidden = true; }, CAPTION_MS);
  }

  async function sendInstruction(text, source = "text") {
    text = (text || "").trim();
    if (!text || state.busy) return;
    stopSpeaking();
    setBusy(true);
    showPending(text);
    el.input.value = "";
    el.input.classList.remove("is-interim");

    const { ok, status, data } = await postJSON("/api/instruct", { text, source });
    setBusy(false);
    if (ok) {
      showResult(data);
      speak(data.reply);
    } else {
      const message = data.error || `うまくいきませんでした（${status || "通信"}）`;
      showError(message);
      toast(message, status === 409 ? "caution" : "danger");
    }
    poll();
  }

  el.form.addEventListener("submit", (event) => {
    event.preventDefault();
    el.input.blur(); // 欄から出る: 次は Space 長押しでそのまま話せる
    sendInstruction(el.input.value, "text");
  });

  // ------------------------------------------------------------ 読み上げ

  // 読み上げのボタン: 押している間（aria-pressed）は灯りの橙で点く
  let speakOn = readSetting("tello.speak", "1") !== "0";
  el.speak.setAttribute("aria-pressed", String(speakOn));
  el.speak.addEventListener("click", () => {
    speakOn = !speakOn;
    el.speak.setAttribute("aria-pressed", String(speakOn));
    writeSetting("tello.speak", speakOn ? "1" : "0");
    if (!speakOn) stopSpeaking();
  });

  function speak(text) {
    if (!text || !speakOn || !("speechSynthesis" in window)) return;
    speechSynthesis.cancel();
    const u = new SpeechSynthesisUtterance(text);
    u.lang = "ja-JP";
    u.rate = 1.05;
    const voice = speechSynthesis.getVoices().find((v) => v.lang && v.lang.toLowerCase().startsWith("ja"));
    if (voice) u.voice = voice;
    speechSynthesis.speak(u);
  }

  function stopSpeaking() {
    if ("speechSynthesis" in window) speechSynthesis.cancel();
  }

  // ------------------------------------------------------------ 音声入力

  const PLACEHOLDER = el.input.placeholder;
  // starting: start() を呼んで、まだ onstart が来ていない。aborted: 緊急着陸で捨てた（この回の聞き取りは送らない）
  const speech = { rec: null, listening: false, starting: false, aborted: false, finalText: "", pushToTalk: false };

  function setupSpeech() {
    if (!SpeechRecognition) {
      el.mic.disabled = true;
      state.speechNotice = "このブラウザは音声入力に対応していません。Chrome か Edge を使うか、字で指示してください";
      return;
    }
    if (!window.isSecureContext) {
      state.speechNotice = "音声入力は http://localhost か HTTPS で開いた時だけ使えます。字の指示は使えます";
    }

    const rec = new SpeechRecognition();
    rec.lang = "ja-JP";
    rec.interimResults = true;
    rec.continuous = false;
    rec.maxAlternatives = 1;

    rec.onstart = () => {
      speech.starting = false;
      speech.listening = true;
      speech.finalText = "";
      el.mic.setAttribute("aria-pressed", "true");
      el.input.value = "";
      el.input.placeholder = "聞いています。話しかけてください";
    };

    rec.onresult = (event) => {
      if (speech.aborted) return; // 捨てた後に遅れて届いた結果
      let interim = "";
      for (let i = event.resultIndex; i < event.results.length; i++) {
        const result = event.results[i];
        if (result.isFinal) speech.finalText += result[0].transcript;
        else interim += result[0].transcript;
      }
      el.input.value = speech.finalText + interim;
      el.input.classList.toggle("is-interim", interim.length > 0);
    };

    rec.onerror = (event) => {
      const messages = {
        "no-speech": "声が聞き取れませんでした。もう一度どうぞ",
        "audio-capture": "マイクが見つかりません",
        "not-allowed": "マイクを使う許可がありません（ブラウザの設定を確かめてください）",
        network: "音声認識につながりません（インターネットのつながりを確かめてください）",
      };
      if (event.error !== "aborted") toast(messages[event.error] || "音声認識がうまくいきませんでした", "caution");
    };

    rec.onend = () => {
      const aborted = speech.aborted;
      speech.aborted = false;
      speech.starting = false;
      speech.listening = false;
      speech.pushToTalk = false;
      el.mic.setAttribute("aria-pressed", "false");
      el.input.placeholder = PLACEHOLDER;
      el.input.classList.remove("is-interim");
      const text = speech.finalText.trim();
      speech.finalText = "";
      if (text && !aborted) sendInstruction(text, "voice"); // 聞き取れたら、そのまま送る
      else el.input.value = "";
    };

    speech.rec = rec;
  }

  function startListening(pushToTalk = false) {
    if (!speech.rec || speech.listening || speech.starting || state.busy) return;
    stopSpeaking(); // 読み上げの声を拾わない
    speech.pushToTalk = pushToTalk;
    speech.aborted = false;
    try {
      speech.rec.start();
      speech.starting = true;
    } catch {
      /* もう始まりかけている */
    }
  }

  function stopListening() {
    // 聞き始めの途中（onstart の前）に離しても止める
    if (speech.rec && (speech.listening || speech.starting)) speech.rec.stop();
  }

  el.mic.addEventListener("click", () => {
    if (speech.listening) stopListening();
    else startListening(false);
  });

  // ---------------------------------------------------------- 止める操作

  el.stop.addEventListener("click", async () => {
    el.stop.disabled = true;
    const { ok, data } = await postJSON("/api/stop");
    el.stop.disabled = false;
    const sent = ok && data.ok !== false;
    toast(data.message || data.error || (sent ? "止めました" : "止められませんでした"), sent ? "info" : "caution");
    poll();
  });

  async function emergencyLand() {
    // 聞き取った字を捨ててから止める（止まった後の onend が、聞き取った指示を送らないように）。
    // 聞き始めの途中（listening がまだ false）でも止める
    speech.finalText = "";
    speech.aborted = true;
    if (speech.rec) {
      try {
        speech.rec.abort();
      } catch {
        /* 始まっていない */
      }
    }
    stopSpeaking();
    const { ok, data } = await postJSON("/api/land");
    const sent = ok && data.ok !== false;
    const detail = data.message || data.error || (sent ? "送りました" : "送れませんでした");
    toast(sent ? `緊急着陸: ${detail}` : `緊急着陸を送れませんでした: ${detail}`, "danger", 5000);
    poll();
  }
  el.land.addEventListener("click", emergencyLand);

  const closeKill = () => { if (el.killDialog.open) el.killDialog.close(); };
  el.kill.addEventListener("click", () => el.killDialog.showModal());
  el.killCancel.addEventListener("click", closeKill);
  el.killClose.addEventListener("click", closeKill);
  el.killDialog.addEventListener("click", (event) => {
    if (event.target === el.killDialog) closeKill(); // 後ろの幕を押した
  });
  el.killConfirm.addEventListener("click", async () => {
    closeKill();
    const { ok, data } = await postJSON("/api/emergency_stop", { confirm: true });
    const sent = ok && data.ok !== false;
    const detail = data.message || data.error || (sent ? "送りました" : "送れませんでした");
    toast(sent ? `モーターを止めました: ${detail}` : `モーターを止められませんでした: ${detail}`, "danger", 5000);
    poll();
  });

  // ------------------------------------------------------------- キー

  const isTextField = (n) =>
    n instanceof HTMLElement &&
    ((n.tagName === "INPUT" && n.type === "text") || n.tagName === "TEXTAREA" || n.isContentEditable);
  // Space 長押しで話す: 字を入れている途中（欄に字がある・変換中）だけは、ふつうの空白にする。
  // 空の指示の欄にいる時も話せるようにする（毎回マウスでマイクを押さなくてよい）
  const spaceTalks = (event) =>
    event.code === "Space" && !event.isComposing && !el.killDialog.open &&
    (!isTextField(event.target) || (event.target === el.input && el.input.value.trim() === "") || speech.pushToTalk);

  // 緊急着陸はいつでも効かせる（モーター停止の確かめが開いていれば、それも閉じる）。
  // 日本語の変換中は key が "Process" になるので code でも見る。先に受ける（capture）ので、ほかの物に止められない。
  // 押したままの繰り返しでは送り直さない
  document.addEventListener(
    "keydown",
    (event) => {
      if (event.key !== "Escape" && event.code !== "Escape") return;
      event.preventDefault();
      if (event.repeat) return;
      closeKill();
      emergencyLand();
    },
    { capture: true },
  );

  document.addEventListener("keydown", (event) => {
    if (event.key === "Escape" || event.code === "Escape") return;
    if (spaceTalks(event)) {
      event.preventDefault(); // 選んでいるボタンが押されない・欄に空白が入らないように
      if (!event.repeat) startListening(true);
    }
  });

  document.addEventListener("keyup", (event) => {
    if (event.code === "Space" && speech.pushToTalk) {
      event.preventDefault();
      stopListening();
    }
  });

  // -------------------------------------------------------------- つなぐ

  el.connect.addEventListener("click", async () => {
    renderConnectButton("connecting");
    const { ok, data } = await postJSON("/api/connect");
    if (!ok) toast(data.error || "接続の頼みが届きませんでした", "danger");
    poll();
  });

  // ---------------------------------------------------------------- 映像

  function reloadVideo() {
    el.video.src = `/video_feed?t=${Date.now()}`;
  }
  el.video.addEventListener("error", () => setTimeout(reloadVideo, VIDEO_RETRY_MS));

  // ---------------------------------------------------------------- 始め

  applyDisplay();
  setupSpeech();
  if ("speechSynthesis" in window) speechSynthesis.getVoices(); // 声の一覧を先に読む
  renderControl();
  renderLog();
  poll();
  connectTelemetry();
})();
