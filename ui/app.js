const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const ROUTE = (location.hash || "#mini").slice(1);

// Crisp Lucide-style inline SVG icons
const SVG = {
  ocr: `<svg viewBox="0 0 24 24"><path d="M3 7V5a2 2 0 0 1 2-2h2"/><path d="M17 3h2a2 2 0 0 1 2 2v2"/><path d="M21 17v2a2 2 0 0 1-2 2h-2"/><path d="M7 21H5a2 2 0 0 1-2-2v-2"/><line x1="7" y1="12" x2="17" y2="12"/></svg>`,
  settings: `<svg viewBox="0 0 24 24"><circle cx="12" cy="12" r="3"/><path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 1 1-4 0v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 1 1 0-4h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33H9a1.65 1.65 0 0 0 1-1.51V3a2 2 0 1 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82V9a1.65 1.65 0 0 0 1.51 1H21a2 2 0 1 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1z"/></svg>`,
  volume: `<svg viewBox="0 0 24 24"><polygon points="11 5 6 9 2 9 2 15 6 15 11 19 11 5"/><path d="M15.54 8.46a5 5 0 0 1 0 7.07"/><path d="M19.07 4.93a10 10 0 0 1 0 14.14"/></svg>`,
  copy: `<svg viewBox="0 0 24 24"><rect x="9" y="9" width="13" height="13" rx="2"/><path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1"/></svg>`,
  check: `<svg viewBox="0 0 24 24"><polyline points="20 6 9 17 4 12"/></svg>`,
  retry: `<svg viewBox="0 0 24 24"><polyline points="23 4 23 10 17 10"/><path d="M20.49 15a9 9 0 1 1-2.12-9.36L23 10"/></svg>`,
  swap: `<svg viewBox="0 0 24 24"><polyline points="17 1 21 5 17 9"/><path d="M3 11V9a4 4 0 0 1 4-4h14"/><polyline points="7 23 3 19 7 15"/><path d="M21 13v2a4 4 0 0 1-4 4H3"/></svg>`,
  clear: `<svg viewBox="0 0 24 24"><line x1="18" y1="6" x2="6" y2="18"/><line x1="6" y1="6" x2="18" y2="18"/></svg>`,
  pin: `<svg viewBox="0 0 24 24"><line x1="12" y1="17" x2="12" y2="22"/><path d="M5 17h14v-1.76a2 2 0 0 0-1.11-1.79l-1.78-.9A2 2 0 0 1 15 10.76V6h1a2 2 0 0 0 0-4H8a2 2 0 0 0 0 4h1v4.76a2 2 0 0 1-1.11 1.79l-1.78.9A2 2 0 0 0 5 15.24Z"/></svg>`,
  expand: `<svg viewBox="0 0 24 24"><polyline points="15 3 21 3 21 9"/><line x1="10" y1="14" x2="21" y2="3"/><path d="M18 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h6"/></svg>`,
  reticle: `<svg class="reticle" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M7 3H4a1 1 0 0 0-1 1v3"/><path d="M17 3h3a1 1 0 0 1 1 1v3"/><path d="M21 17v3a1 1 0 0 1-1 1h-3"/><path d="M7 21H4a1 1 0 0 1-1-1v-3"/><circle cx="12" cy="12" r="1.5" fill="currentColor"/></svg>`,
  fail: `<svg class="shake" width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round"><line x1="6" y1="6" x2="18" y2="18"/><line x1="18" y1="6" x2="6" y2="18"/></svg>`,
};

const LANGUAGES = [
  ["auto", "自动"],
  ["zh-CN", "中文"],
  ["en", "英文"],
  ["ja", "日语"],
  ["ko", "韩语"],
  ["fr", "法语"],
  ["de", "德语"],
  ["es", "西语"],
  ["ru", "俄语"],
  ["zh-TW", "繁体"],
];

function esc(s) {
  return String(s || "").replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));
}

function applyTheme(info) {
  document.documentElement.dataset.theme = info.dark ? "dark" : "light";
  if (info.font_size) {
    document.documentElement.style.setProperty("--font-size", `${info.font_size}px`);
  }
}

if (["mini", "pop", "hover"].includes(ROUTE)) {
  window.addEventListener("pointerdown", () => {
    invoke("mark_internal_click", { label: ROUTE }).catch(() => {});
  }, true);
}

async function boot() {
  try {
    const info = await invoke("get_theme");
    applyTheme(info);
  } catch {}
  listen("theme-changed", (e) => applyTheme(e.payload));

  if (ROUTE === "pop") return mountPop();
  if (ROUTE === "hover") return mountHover();
  if (ROUTE === "settings") return mountSettings();
  if (ROUTE === "snip") return mountSnip();
  return mountMini();
}

// ---------------- 1. Unified Mini Translator Window ----------------
function mountMini() {
  const root = document.getElementById("app");
  const langOpts = LANGUAGES.map(([k, v]) => `<option value="${k}">${v}</option>`).join("");

  root.innerHTML = `
    <div class="topbar">
      <div class="brand">
        <img src="app-icon.png" alt="" />
        <span>HoverDict</span>
        <button id="detected-badge" class="badge badge-btn" title="点击切换翻译语种">中英自动</button>
      </div>
      <div class="toolbar">
        <button class="icon-btn" id="btn-pin" title="置顶锁定（开启后失焦不自动关闭）">${SVG.pin}</button>
        <button class="icon-btn" id="btn-settings" title="设置">${SVG.settings}</button>
      </div>
    </div>
    <div class="query-wrap" id="query-wrap">
      <div class="input-pane" id="input-pane">
        <div class="card input-card">
          <textarea id="src" class="source-input" rows="1" placeholder="输入或粘贴要翻译的文本… (Enter 翻译)"></textarea>
          <div class="lang-drawer" id="lang-drawer" style="display:none;">
            <select id="from-lang" class="select-compact">${langOpts}</select>
            <button class="icon-btn" id="btn-swap" title="互换语种" style="width:24px;height:24px;">${SVG.swap}</button>
            <select id="to-lang" class="select-compact">${langOpts}</select>
          </div>
          <div class="input-footer">
            <div class="input-actions">
              <button class="icon-btn" id="btn-speak-src" title="朗读 / 停止">${SVG.volume}</button>
              <button class="icon-btn" id="btn-copy-src" title="复制原文">${SVG.copy}</button>
              <button class="icon-btn" id="btn-ocr" title="OCR 截图翻译">${SVG.ocr}</button>
              <button class="icon-btn" id="btn-clear" title="清空">${SVG.clear}</button>
            </div>
            <button class="btn btn-primary" id="btn-go" style="padding:4px 12px;">翻译</button>
          </div>
        </div>
      </div>
      <div class="splitter" id="splitter" title="拖动调整原文区域高度"></div>
      <div id="results" class="results-list"></div>
    </div>
  `;

  const queryWrap = document.getElementById("query-wrap");
  const inputPane = document.getElementById("input-pane");
  const splitter = document.getElementById("splitter");
  const srcEl = document.getElementById("src");
  const fromEl = document.getElementById("from-lang");
  const toEl = document.getElementById("to-lang");
  const badgeEl = document.getElementById("detected-badge");
  const resultsEl = document.getElementById("results");

  let manualHeight = false;
  let userResizedWin = false;
  let hideFailedServices = false;
  let prioritizeReadyResults = false;
  let lastAutoWinAt = 0;
  let fitWinTimer = null;

  const syncMiniPrefs = () =>
    invoke("get_config")
      .then((c) => {
        if (!c) return;
        if (c.window_geometry && c.window_geometry.mini) {
          userResizedWin = true;
        }
        hideFailedServices = !!c.hide_failed_services;
        prioritizeReadyResults = !!c.prioritize_ready_results;
      })
      .catch(() => {});
  syncMiniPrefs();
  listen("theme-changed", () => syncMiniPrefs());

  function scheduleFitWindow() {
    if (userResizedWin || window.innerWidth >= 720) return;
    clearTimeout(fitWinTimer);
    fitWinTimer = setTimeout(() => {
      if (userResizedWin || window.innerWidth >= 720) return;
      const topH = document.querySelector(".topbar")?.offsetHeight || 40;
      const inpH = inputPane.offsetHeight || 86;
      const resH = resultsEl.children.length ? resultsEl.scrollHeight : 0;
      const desired = Math.round(topH + inpH + 14 + resH + 22);
      lastAutoWinAt = Date.now();
      invoke("resize_mini_height", { height: desired }).catch(() => {});
    }, 55);
  }

  // Content-adaptive height: 1 crisp line for single words (no giant white void!),
  // smoothly expands up to 180px for long English paragraphs.
  function autoFitInput() {
    if (manualHeight || window.innerWidth >= 720) return;
    inputPane.style.height = "auto";
    srcEl.style.height = "auto";
    const desired = Math.max(28, Math.min(srcEl.scrollHeight, 180));
    srcEl.style.height = `${desired}px`;
  }

  srcEl.addEventListener("input", () => {
    manualHeight = false;
    autoFitInput();
    scheduleFitWindow();
  });
  window.addEventListener("resize", () => {
    if (Date.now() - lastAutoWinAt > 250) {
      userResizedWin = true;
    }
    autoFitInput();
  });

  // Draggable vertical splitter
  let dragging = false;
  splitter.addEventListener("pointerdown", (ev) => {
    ev.preventDefault();
    ev.stopPropagation();
    dragging = true;
    manualHeight = true;
    splitter.classList.add("dragging");
    splitter.setPointerCapture(ev.pointerId);
    invoke("mark_internal_click", { label: "mini" }).catch(() => {});
  });
  splitter.addEventListener("pointermove", (ev) => {
    if (!dragging) return;
    const rect = queryWrap.getBoundingClientRect();
    const h = Math.max(86, Math.min(rect.height - 130, ev.clientY - rect.top));
    inputPane.style.height = `${Math.round(h)}px`;
    srcEl.style.height = "100%";
  });
  const endDrag = () => {
    if (!dragging) return;
    dragging = false;
    splitter.classList.remove("dragging");
    invoke("mark_internal_click", { label: "mini" }).catch(() => {});
  };
  splitter.addEventListener("pointerup", endDrag);
  splitter.addEventListener("pointercancel", endDrag);

  let currentQid = 0;
  let detectedLang = "auto";
  const cardMap = new Map();
  const pendingResults = new Map();

  function reorderResultCards() {
    if (!prioritizeReadyResults) return;
    const cards = Array.from(resultsEl.children);
    cards.sort((a, b) => {
      const ra = Number(a.dataset.readyRank ?? 1);
      const rb = Number(b.dataset.readyRank ?? 1);
      if (ra !== rb) return ra - rb;
      return Number(a.dataset.orderIdx ?? 0) - Number(b.dataset.orderIdx ?? 0);
    });
    for (const c of cards) {
      resultsEl.appendChild(c);
    }
  }

  function applyResultToCard(r) {
    if (r.query_id !== currentQid) return;
    const card = cardMap.get(r.service_id);
    if (!card) return;
    card._data = r;
    const metaEl = card.querySelector("[data-meta]");
    const phEl = card.querySelector("[data-ph]");
    const bodyEl = card.querySelector("[data-body]");
    const partsEl = card.querySelector("[data-parts]");
    const exchEl = card.querySelector("[data-exchanges]");
    const exEl = card.querySelector("[data-examples]");

    if (r.error) {
      const hasPartial = Boolean(r.translated_text && r.translated_text.trim());
      card.dataset.readyRank = hasPartial ? "1" : "2";
      metaEl.textContent = `${r.timing_ms} ms`;
      if (hideFailedServices && !hasPartial) {
        card.style.display = "none";
        // If every single card ended with an error, show the first one so the window isn't blank
        const allCards = Array.from(cardMap.values());
        const anyVisible = allCards.some((c) => c.style.display !== "none");
        if (!anyVisible && allCards.length) {
          allCards[0].style.display = "";
        }
      } else {
        card.style.display = "";
      }
      bodyEl.style.display = "block";
      if (hasPartial) {
        bodyEl.innerHTML = `${esc(r.translated_text)}<div class="result-error" style="margin-top:6px">流式传输中断：${esc(r.error)}</div>`;
      } else {
        bodyEl.innerHTML = `<span class="result-error">${esc(r.error)}</span>`;
      }
      reorderResultCards();
      scheduleFitWindow();
      return;
    }
    card.dataset.readyRank = "0";
    card.style.display = "";
    metaEl.textContent = r.is_streaming ? "流式输出…" : (r.timing_ms === 0 ? "缓存" : `${r.timing_ms} ms`);

    if (r.phonetics && r.phonetics.length) {
      phEl.style.display = "flex";
      phEl.innerHTML = r.phonetics.map((p) =>
        `<button class="phonetic-pill" data-audio="${esc(p.audio_url)}">${esc(p.accent ? p.accent + " " : "")}${esc(p.text)}</button>`
      ).join("");
      phEl.querySelectorAll("button").forEach((b) => {
        b.onclick = () => invoke("speak_text", { text: r.original_text, lang: "en", audioUrl: b.dataset.audio || null });
      });
    }
    if (r.parts && r.parts.length) {
      partsEl.style.display = "flex";
      partsEl.innerHTML = r.parts.map((pt) =>
        `<div class="part-row">${pt.pos ? `<span class="part-pos">${esc(pt.pos)}</span>` : ""}<span>${esc(pt.means.join("；"))}</span></div>`
      ).join("");
      bodyEl.style.display = "none";
    } else {
      bodyEl.style.display = "block";
      bodyEl.textContent = r.translated_text || "";
    }
    if (r.exchanges && r.exchanges.length) {
      exchEl.style.display = "flex";
      exchEl.innerHTML = r.exchanges.map((x) =>
        `<span class="exchange-tag"><b>${esc(x.name)}</b> ${esc(x.value)}</span>`
      ).join("");
    }
    if (r.examples && r.examples.length) {
      exEl.style.display = "flex";
      exEl.innerHTML = r.examples.slice(0, 3).map((ex) =>
        `<div class="example-item"><div class="example-src">${esc(ex.source)}</div>${ex.target ? `<div class="example-tgt">${esc(ex.target)}</div>` : ""}</div>`
      ).join("");
    }
    reorderResultCards();
    scheduleFitWindow();
  }

  async function doTranslate(bypassCache = false) {
    const text = srcEl.value.trim();
    if (!text) return;
    try {
      const meta = await invoke("start_translate", {
        text,
        fromLang: fromEl.value,
        toLang: toEl.value,
        bypassCache,
      });
      currentQid = meta.query_id;
      for (const qid of pendingResults.keys()) {
        if (qid < currentQid) pendingResults.delete(qid);
      }
      detectedLang = meta.detected_lang;
      badgeEl.textContent = `${meta.detected_label} → ${meta.target_label}`;
      badgeEl.style.display = "inline-block";

      resultsEl.innerHTML = "";
      cardMap.clear();
      if (!meta.services.length) {
        resultsEl.innerHTML = `<div class="muted" style="padding:12px;">没有启用的翻译服务，请在设置中启用。</div>`;
        return;
      }
      meta.services.forEach((svc, idx) => {
        const card = document.createElement("div");
        card.className = "card result-card";
        card.dataset.orderIdx = String(idx);
        card.dataset.readyRank = "1";
        card.innerHTML = `
          <div class="result-head">
            <img src="${esc(svc.icon)}" onerror="this.src='icons/CustomOpenAI.png'" />
            <span class="result-title">${esc(svc.service_name)}</span>
            <span class="result-meta" data-meta>翻译中…</span>
            <div class="result-tools">
              <button class="icon-btn" data-act="speak" title="朗读 / 停止">${SVG.volume}</button>
              <button class="icon-btn" data-act="copy" title="复制">${SVG.copy}</button>
              <button class="icon-btn" data-act="retry" title="重试">${SVG.retry}</button>
            </div>
          </div>
          <div class="phonetics-row" data-ph style="display:none;"></div>
          <div class="result-body" data-body><span class="muted">…</span></div>
          <div class="parts-list" data-parts style="display:none;"></div>
          <div class="exchanges-row" data-exchanges style="display:none;"></div>
          <div class="examples-list" data-examples style="display:none;"></div>
        `;
        card._data = null;
        card.addEventListener("click", (ev) => {
          const btn = ev.target.closest("button[data-act]");
          if (!btn) return;
          const act = btn.dataset.act;
          const d = card._data;
          if (act === "copy" && d?.translated_text) {
            invoke("copy_text", { text: d.translated_text });
            btn.innerHTML = SVG.check;
            btn.style.color = "#22c55e";
            setTimeout(() => { btn.innerHTML = SVG.copy; btn.style.color = ""; }, 1100);
          } else if (act === "speak" && d?.translated_text) {
            invoke("speak_text", { text: d.translated_text, lang: d.target_lang || "zh-CN", audioUrl: null });
          } else if (act === "retry") {
            doTranslate(true);
          }
        });
        resultsEl.appendChild(card);
        cardMap.set(svc.service_id, card);
      });

      const buffered = pendingResults.get(currentQid);
      if (buffered) {
        pendingResults.delete(currentQid);
        for (const r of buffered) applyResultToCard(r);
      }
      scheduleFitWindow();
    } catch {}
  }

  listen("translate-result", (e) => {
    const r = e.payload;
    if (r.query_id === currentQid && cardMap.has(r.service_id)) {
      applyResultToCard(r);
    } else if (r.query_id > currentQid || (r.query_id === currentQid && !cardMap.has(r.service_id))) {
      const list = pendingResults.get(r.query_id) || [];
      list.push(r);
      pendingResults.set(r.query_id, list);
    }
  });

  listen("set-query", (e) => {
    manualHeight = false;
    srcEl.value = e.payload || "";
    requestAnimationFrame(() => {
      autoFitInput();
      if (!userResizedWin) scheduleFitWindow();
    });
    doTranslate();
  });

  srcEl.addEventListener("keydown", (ev) => {
    if (ev.key === "Enter" && !ev.shiftKey) {
      ev.preventDefault();
      doTranslate();
    } else if (ev.key === "Escape") {
      invoke("hide_window", { label: "mini" });
    }
  });

  document.getElementById("btn-go").onclick = () => doTranslate();
  const langDrawer = document.getElementById("lang-drawer");
  badgeEl.onclick = () => {
    const open = langDrawer.style.display === "none";
    langDrawer.style.display = open ? "flex" : "none";
    scheduleFitWindow();
  };
  document.getElementById("btn-clear").onclick = () => {
    manualHeight = false;
    userResizedWin = false;
    srcEl.value = "";
    resultsEl.innerHTML = "";
    badgeEl.textContent = "中英自动";
    autoFitInput();
    scheduleFitWindow();
  };
  document.getElementById("btn-copy-src").onclick = () => invoke("copy_text", { text: srcEl.value });
  document.getElementById("btn-speak-src").onclick = () => invoke("speak_text", { text: srcEl.value, lang: detectedLang, audioUrl: null });
  document.getElementById("btn-ocr").onclick = () => invoke("trigger_ocr");
  document.getElementById("btn-settings").onclick = () => invoke("open_window", { label: "settings", query: null });
  document.getElementById("btn-swap").onclick = () => {
    const f = fromEl.value === "auto" ? detectedLang : fromEl.value;
    const t = toEl.value;
    if (t !== "auto") fromEl.value = t;
    if (f !== "auto") toEl.value = f;
    if (srcEl.value.trim()) doTranslate();
  };

  let pinned = false;
  const pinBtn = document.getElementById("btn-pin");
  pinBtn.onclick = () => {
    pinned = !pinned;
    pinBtn.classList.toggle("active", pinned);
    invoke("set_mini_pinned", { pinned });
  };

  requestAnimationFrame(autoFitInput);
}

// ---------------- 2. Floating '译' Pop Button ----------------
function mountPop() {
  document.documentElement.classList.add("transparent-mode");
  document.body.classList.add("transparent-mode");
  document.getElementById("app").innerHTML = `
    <div class="pop-wrap">
      <button class="pop-btn" id="pop-go" title="点击翻译选中文字" aria-label="翻译">
        <svg class="pop-icon" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
          <path d="M4 6h10"/>
          <path d="M9 4v2"/>
          <path d="M12.5 6c-.8 3.6-3.1 6.7-6.5 8.6"/>
          <path d="M6.8 9.2c1.2 2 2.9 3.6 5 4.8"/>
          <path d="M14 19l3-8 3 8"/>
          <path d="M15 16.5h4"/>
        </svg>
      </button>
    </div>
  `;
  let timer = null;
  const resetTimer = () => {
    clearTimeout(timer);
    timer = setTimeout(() => invoke("hide_window", { label: "pop" }), 2000);
  };
  const btn = document.getElementById("pop-go");
  btn.onclick = () => {
    clearTimeout(timer);
    invoke("pop_button_clicked");
  };
  btn.onmouseenter = () => clearTimeout(timer);
  btn.onmouseleave = () => {
    timer = setTimeout(() => invoke("hide_window", { label: "pop" }), 1200);
  };
  listen("pop-show", resetTimer);
}

// ---------------- 3. Hover Word Lookup Card ----------------
function mountHover() {
  document.documentElement.classList.add("transparent-mode");
  document.body.classList.add("transparent-mode");
  const root = document.getElementById("app");
  let hovered = false;
  let hideTimer = null;
  let currentState = "";

  const setHovered = (v) => {
    if (hovered === v) return;
    hovered = v;
    invoke("set_hover_card_hovered", { hovered: v }).catch(() => {});
  };

  root.onmouseover = (e) => {
    if (e.target && e.target.closest && e.target.closest(".hover-card")) {
      setHovered(true);
      clearTimeout(hideTimer);
    } else if (hovered) {
      setHovered(false);
    }
  };
  root.onmouseleave = () => {
    setHovered(false);
    if (currentState === "focusing" || currentState === "loading" || currentState === "need_auth") return;
    hideTimer = setTimeout(() => invoke("hide_window", { label: "hover" }), 1100);
  };

  listen("hover-release", () => {
    // Do NOT prematurely hide while OCR or translation is still in flight!
    if (currentState === "focusing" || currentState === "loading" || currentState === "need_auth") {
      return;
    }
    if (!hovered) {
      clearTimeout(hideTimer);
      hideTimer = setTimeout(() => {
        if (!hovered) invoke("hide_window", { label: "hover" });
      }, 3500);
    }
  });

  listen("hover-state", (e) => {
    const p = e.payload;
    currentState = p.state || "";
    clearTimeout(hideTimer);

    if (p.state === "focusing") {
      root.innerHTML = `
        <div class="hover-wrap">
          <div class="hover-card">
            <div class="focus-row">${SVG.reticle}<span class="muted">正在取词…</span></div>
          </div>
        </div>
      `;
      return;
    }

    if (p.state === "need_auth") {
      root.innerHTML = `
        <div class="hover-wrap">
          <div class="hover-card">
            <div style="font-weight:600;font-size:13px;">需要一次静默截屏授权</div>
            <div class="muted">悬浮取词通过本地 OCR 识别单词，授权一次后永久记住。</div>
            <div style="display:flex;justify-content:flex-end;gap:6px;margin-top:4px;">
              <button class="btn" id="auth-cancel">取消</button>
              <button class="btn btn-primary" id="auth-ok">立即授权</button>
            </div>
          </div>
        </div>
      `;
      document.getElementById("auth-cancel").onclick = () => invoke("hide_window", { label: "hover" });
      document.getElementById("auth-ok").onclick = () => invoke("authorize_screencast");
      return;
    }

    if (p.state === "miss") {
      root.innerHTML = `
        <div class="hover-wrap">
          <div class="hover-card">
            <div class="focus-row">${SVG.fail}<span class="muted">${esc(p.message || "未识别到单词")}</span></div>
          </div>
        </div>
      `;
      hideTimer = setTimeout(() => invoke("hide_window", { label: "hover" }), 1100);
      return;
    }

    if (p.state === "loading") {
      root.innerHTML = `
        <div class="hover-wrap">
          <div class="hover-card">
            <div class="hover-head"><span class="hover-word">${esc(p.word)}</span></div>
            <div class="muted">正在查询释义…</div>
          </div>
        </div>
      `;
      // Safety guard: never stay stuck on "正在查询释义…" forever if an event is superseded or times out
      hideTimer = setTimeout(() => {
        if (currentState === "loading") {
          currentState = "miss";
          root.innerHTML = `
            <div class="hover-wrap">
              <div class="hover-card">
                <div class="hover-head"><span class="hover-word">${esc(p.word)}</span></div>
                <div class="muted">查询超时，请重试</div>
              </div>
            </div>
          `;
          hideTimer = setTimeout(() => invoke("hide_window", { label: "hover" }), 1400);
        }
      }, 12000);
      return;
    }

    if (p.state === "result") {
      const r = p.result || {};
      const phHtml = (r.phonetics || []).slice(0, 2).map((x) => `${x.accent ? x.accent + " " : ""}${x.text}`).join("  ");
      let bodyHtml = "";
      if (r.error) {
        bodyHtml = `<span class="result-error">${esc(r.error)}</span>`;
      } else if (r.parts && r.parts.length) {
        bodyHtml = r.parts.slice(0, 3).map((pt) =>
          `<div>${pt.pos ? `<span class="part-pos">${esc(pt.pos)}</span>` : ""}${esc(pt.means.slice(0, 3).join("；"))}</div>`
        ).join("");
      } else {
        bodyHtml = esc(r.translated_text || "(无结果)").replace(/\n/g, "<br>");
      }

      const audioUrl = (r.phonetics && r.phonetics.find((x) => x.audio_url)?.audio_url) || null;
      root.innerHTML = `
        <div class="hover-wrap">
          <div class="hover-card">
            <div class="hover-head">
              <span class="hover-word">${esc(p.word)}</span>
              ${r.service_name ? `<span class="muted" style="font-size:11px;">${esc(r.service_name)}</span>` : ""}
              <div class="result-tools">
                <button class="icon-btn" id="hv-spk" title="朗读 / 停止">${SVG.volume}</button>
                <button class="icon-btn" id="hv-cp" title="复制">${SVG.copy}</button>
                <button class="icon-btn" id="hv-open" title="在翻译窗口打开">${SVG.expand}</button>
                <button class="icon-btn" id="hv-x" title="关闭">${SVG.clear}</button>
              </div>
            </div>
            ${phHtml ? `<div class="muted">${esc(phHtml)}</div>` : ""}
            <div class="hover-body">${bodyHtml}</div>
          </div>
        </div>
      `;
      document.getElementById("hv-spk").onclick = () => invoke("speak_text", { text: p.word, lang: r.detected_lang || "en", audioUrl });
      document.getElementById("hv-cp").onclick = () => invoke("copy_text", { text: r.translated_text || p.word });
      document.getElementById("hv-open").onclick = () => {
        invoke("hide_window", { label: "hover" });
        invoke("open_window", { label: "mini", query: p.word });
      };
      document.getElementById("hv-x").onclick = () => invoke("hide_window", { label: "hover" });
    }
  });
}

// ---------------- 4. Reorganized 4-Tab Settings ----------------
async function mountSettings() {
  let cfg = await invoke("get_config");
  const appVersion = await invoke("get_app_version").catch(() => "");
  const justUpdated = await invoke("take_just_updated").catch(() => null);
  let tab = justUpdated ? "network" : "general";
  let selectedSvc = cfg.service_order[0] || "youdao";
  let saveTimer = null;
  let checkingUpdate = false;
  let applyingUpdate = false;
  let availableUpdate = null;
  let updateMsg = justUpdated ? `✓ 已成功更新至 v${justUpdated}` : "";
  let updateMsgColor = justUpdated ? "#22c55e" : "";
  const root = document.getElementById("app");

  listen("updated-notice", (e) => {
    const ver = e.payload || appVersion;
    tab = "network";
    availableUpdate = null;
    updateMsg = `✓ 已成功更新至 v${ver}`;
    updateMsgColor = "#22c55e";
    render();
  });

  const BUILTIN_AI_IDS = new Set(["deepseek", "openai", "gemini", "ollama"]);
  const DEFAULT_PROMPT_HINT = "留空使用默认提示词。支持 {target_lang} 占位符，例如：你是专业翻译助手，请将用户输入精准翻译为{target_lang}，只输出译文。";

  function svcIcon(sid, s) {
    if (s && s.icon_url) return s.icon_url;
    if (sid === "youdao") return "icons/Youdao.png";
    if (sid === "google") return "icons/google_web.png";
    if (sid === "bing" || sid === "bing_dict") return "icons/Bing.png";
    if (sid === "deepl") return "icons/DeepL.png";
    if (sid === "deepseek") return "icons/DeepSeek.png";
    if (sid === "openai") return "icons/OpenAI.png";
    if (sid === "gemini") return "icons/Gemini.png";
    if (sid === "ollama") return "icons/Ollama.png";
    if (sid === "freedict" || sid === "mymemory") return "app-icon.png";
    return "icons/CustomOpenAI.png";
  }

  async function persistNow() {
    const st = document.getElementById("save-status");
    const res = await invoke("save_config", { newCfg: cfg });
    if (!st) return;
    if (!res.ok) {
      st.style.color = "var(--danger)";
      st.textContent = "快捷键冲突：" + res.conflicts.join("；");
    } else {
      st.style.color = "#22c55e";
      st.textContent = "✓ 已自动保存并生效";
    }
  }

  function autoSave(immediate = true) {
    clearTimeout(saveTimer);
    if (immediate) {
      persistNow();
    } else {
      saveTimer = setTimeout(persistNow, 350);
    }
  }

  async function tryFetchCustomIcon(sid, showFeedback = false) {
    const s = cfg.services[sid];
    if (!s || s.builtin || !s.endpoint || !s.endpoint.trim()) return;
    const out = showFeedback ? document.getElementById("svc-test-out") : null;
    if (out) {
      out.style.color = "";
      out.textContent = "正在获取网站图标…";
    }
    try {
      const icon = await invoke("fetch_service_icon", {
        endpoint: s.endpoint.trim(),
        name: s.name || "",
      });
      if (icon && cfg.services[sid]) {
        cfg.services[sid].icon_url = icon;
        autoSave(true);
        if (tab === "services") render();
        if (showFeedback) {
          const out2 = document.getElementById("svc-test-out");
          if (out2) {
            out2.style.color = "#22c55e";
            out2.textContent = "✓ 已获取图标";
          }
        }
      } else if (out) {
        out.style.color = "var(--danger)";
        out.textContent = "未获取到该站点的图标，已保留默认图标";
      }
    } catch {
      if (out) {
        out.style.color = "var(--danger)";
        out.textContent = "获取图标失败";
      }
    }
  }

  function render() {
    root.innerHTML = `
      <div class="settings-wrap">
        <div class="settings-body">
          <div class="settings-nav">
            <button class="nav-item ${tab === "general" ? "active" : ""}" data-tab="general">常规</button>
            <button class="nav-item ${tab === "services" ? "active" : ""}" data-tab="services">翻译服务</button>
            <button class="nav-item ${tab === "hotkeys" ? "active" : ""}" data-tab="hotkeys">取词与快捷键</button>
            <button class="nav-item ${tab === "network" ? "active" : ""}" data-tab="network">网络与更新</button>
          </div>
          <div class="settings-pane" id="pane"></div>
        </div>
        <div class="settings-footer">
          <span class="muted" id="save-status">所有更改自动保存并即时生效</span>
        </div>
      </div>
    `;

    root.querySelectorAll(".nav-item").forEach((b) => {
      b.onclick = () => { tab = b.dataset.tab; render(); };
    });

    const pane = document.getElementById("pane");
    if (tab === "general") {
      pane.innerHTML = `
        <div class="settings-section">
          <div class="section-title">外观与显示</div>
          <div class="form-row">
            <span class="form-label">外观主题</span>
            <select id="s-theme" class="select">
              <option value="auto" ${cfg.theme === "auto" ? "selected" : ""}>跟随系统</option>
              <option value="dark" ${cfg.theme === "dark" ? "selected" : ""}>深色模式</option>
              <option value="light" ${cfg.theme === "light" ? "selected" : ""}>浅色模式</option>
            </select>
          </div>
          <div class="form-row">
            <span class="form-label">界面字号</span>
            <div class="font-slider-row">
              <input id="s-font" type="range" min="12" max="20" step="1" value="${cfg.font_size || 14}" />
              <span class="font-size-val" id="s-font-val">${cfg.font_size || 14}px</span>
            </div>
          </div>
        </div>

        <div class="settings-section">
          <div class="section-title">启动与窗口</div>
          <label class="check-row"><input type="checkbox" id="s-autostart" ${cfg.auto_start ? "checked" : ""} /> 开机自动启动</label>
          <label class="check-row"><input type="checkbox" id="s-hidden" ${cfg.start_hidden ? "checked" : ""} /> 静默启动（启动时隐藏到系统托盘）</label>
          <label class="check-row"><input type="checkbox" id="s-auto-hide" ${cfg.mini_auto_hide !== false ? "checked" : ""} /> 翻译窗口失焦后自动隐藏（置顶锁定时除外）</label>
          <label class="check-row"><input type="checkbox" id="s-stop-tts" ${cfg.stop_tts_on_hide !== false ? "checked" : ""} /> 窗口失焦或关闭时自动停止朗读</label>
        </div>

        <div class="settings-section">
          <div class="section-title">结果显示</div>
          <label class="check-row"><input type="checkbox" id="s-hide-failed" ${cfg.hide_failed_services ? "checked" : ""} /> 自动隐藏出错或未收录词条的翻译服务</label>
          <label class="check-row"><input type="checkbox" id="s-prio-ready" ${cfg.prioritize_ready_results ? "checked" : ""} /> 优先展示先返回的结果（按默认优先级动态顶序）</label>
          <div class="muted">默认自动识别中英互译，支持在翻译窗口随时切换任意语种。</div>
        </div>
      `;
      document.getElementById("s-theme").onchange = (e) => { cfg.theme = e.target.value; autoSave(true); };
      const fontEl = document.getElementById("s-font");
      const fontValEl = document.getElementById("s-font-val");
      fontEl.oninput = (e) => {
        const sz = Math.max(12, Math.min(20, Number(e.target.value) || 14));
        cfg.font_size = sz;
        fontValEl.textContent = `${sz}px`;
        document.documentElement.style.setProperty("--font-size", `${sz}px`);
        autoSave(false);
      };
      fontEl.onchange = () => autoSave(true);
      document.getElementById("s-autostart").onchange = (e) => { cfg.auto_start = e.target.checked; autoSave(true); };
      document.getElementById("s-hidden").onchange = (e) => { cfg.start_hidden = e.target.checked; autoSave(true); };
      document.getElementById("s-auto-hide").onchange = (e) => { cfg.mini_auto_hide = e.target.checked; autoSave(true); };
      document.getElementById("s-stop-tts").onchange = (e) => { cfg.stop_tts_on_hide = e.target.checked; autoSave(true); };
      document.getElementById("s-hide-failed").onchange = (e) => { cfg.hide_failed_services = e.target.checked; autoSave(true); };
      document.getElementById("s-prio-ready").onchange = (e) => { cfg.prioritize_ready_results = e.target.checked; autoSave(true); };
    } else if (tab === "services") {
      const scfg = cfg.services[selectedSvc] || {};
      const isBuiltin = !!scfg.builtin;
      const isBuiltinAi = BUILTIN_AI_IDS.has(selectedSvc);
      const isAi = isBuiltinAi || !isBuiltin;
      const isDeepL = selectedSvc === "deepl";
      const isBing = selectedSvc === "bing" || selectedSvc === "bing_dict";
      const builtinDesc = {
        youdao: "免费免配置词典与翻译，支持英美音标、多词性释义、词态变化与双语例句。",
        google: "免费免配置多语种神经机器翻译。",
        bing: "免费免配置微软必应翻译。",
        bing_dict: "免费免配置必应词典，提供英美音标、多词性释义、词态变化与双语例句。",
        freedict: "免费免配置英文词典 (dictionaryapi.dev)，提供英英多义项、发音与例句。",
        mymemory: "免费免配置多语种翻译接口 (MyMemory)，适合作为句段补充对照。",
        deepl: "支持 DeepL 官方 Auth Key（:fx 免费 Key 自动走 api-free）或自建 DeepLX 接口地址。",
        deepseek: "DeepSeek OpenAI 兼容接口，填入 API Key 即可使用（默认 deepseek-chat，支持流式输出）。",
        openai: "OpenAI 官方或兼容中转接口，填入 API Key 即可使用（默认 gpt-4o-mini）。",
        gemini: "Google Gemini OpenAI 兼容接口，填入 Gemini API Key 即可使用（默认 gemini-2.0-flash）。",
        ollama: "本地 Ollama 模型服务，无需 API Key，确保本地 Ollama 已启动并拉取对应模型即可。",
      };
      const listHtml = cfg.service_order.map((sid) => {
        const s = cfg.services[sid] || {};
        const ic = svcIcon(sid, s);
        return `
          <div class="svc-item ${sid === selectedSvc ? "active" : ""}" data-sid="${esc(sid)}" role="button" tabindex="0" title="按住上下拖动可调整翻译显示与取词优先级顺序">
            <span class="svc-grip">⋮⋮</span>
            <img src="${esc(ic)}" onerror="this.src='icons/CustomOpenAI.png'" draggable="false" />
            <span>${esc(s.name || sid)}</span>
            <span class="svc-dot ${s.enabled ? "on" : ""}"></span>
          </div>
        `;
      }).join("");

      pane.innerHTML = `
        <div class="svc-split">
          <div class="svc-list-col">
            <div class="svc-list">${listHtml}</div>
            <div style="display:flex;gap:4px;">
              <button class="btn" id="svc-add" style="flex:1;">+ 自定义 AI</button>
              <button class="btn" id="svc-up" title="上移">↑</button>
              <button class="btn" id="svc-dn" title="下移">↓</button>
            </div>
          </div>
          <div class="svc-detail">
            <div class="settings-section">
              <div style="display:flex;align-items:center;gap:8px;">
                <img src="${esc(svcIcon(selectedSvc, scfg))}" onerror="this.src='icons/CustomOpenAI.png'" style="width:20px;height:20px;border-radius:4px;object-fit:contain;" />
                <span style="font-weight:700;font-size:var(--fs-lg);">${esc(scfg.name || selectedSvc)}</span>
              </div>
              <label class="check-row"><input type="checkbox" id="svc-en" ${scfg.enabled ? "checked" : ""} /> 启用此服务</label>
              ${builtinDesc[selectedSvc] ? `<div class="muted">${builtinDesc[selectedSvc]}</div>` : ""}
              ${isDeepL ? `
                <div class="form-row"><span class="form-label">Auth Key</span><input class="text-input" type="password" id="svc-key" value="${esc(scfg.api_key)}" placeholder="DeepL Auth Key（使用自建 DeepLX 可留空）" /></div>
                <div class="form-row"><span class="form-label">接口地址</span><input class="text-input" id="svc-ep" value="${esc(scfg.endpoint)}" placeholder="留空自动识别官方 Free/Pro，或填 DeepLX 地址" /></div>
              ` : isBing ? `
                <div class="form-row">
                  <span class="form-label">线路域名</span>
                  <select class="select" id="svc-bing-host">
                    <option value="" ${!scfg.endpoint ? "selected" : ""}>自动（失败时自动切换）</option>
                    <option value="cn.bing.com" ${scfg.endpoint === "cn.bing.com" ? "selected" : ""}>cn.bing.com（国内直连推荐）</option>
                    <option value="www.bing.com" ${scfg.endpoint === "www.bing.com" ? "selected" : ""}>www.bing.com（海外 / 代理推荐）</option>
                  </select>
                </div>
              ` : isAi ? `
                ${!isBuiltin ? `<div class="form-row"><span class="form-label">名称</span><input class="text-input" id="svc-name" value="${esc(scfg.name)}" placeholder="例如 Groq / Kimi / 智谱 / OpenRouter" /></div>` : ""}
                <div class="form-row"><span class="form-label">接口地址</span><input class="text-input" id="svc-ep" value="${esc(scfg.endpoint)}" placeholder="https://api.openai.com/v1/chat/completions" /></div>
                <div class="form-row"><span class="form-label">API Key</span><input class="text-input" type="password" id="svc-key" value="${esc(scfg.api_key)}" placeholder="${selectedSvc === "ollama" ? "本地服务可留空" : "填入 API Key"}" /></div>
                <div class="form-row"><span class="form-label">模型</span><input class="text-input" id="svc-model" value="${esc(scfg.model)}" placeholder="gpt-4o-mini / deepseek-chat" /></div>
                <div style="display:flex;flex-direction:column;gap:4px;">
                  <span class="form-label" style="width:auto;">自定义 Prompt（可选）</span>
                  <textarea class="prompt-input" id="svc-prompt" placeholder="${esc(DEFAULT_PROMPT_HINT)}">${esc(scfg.prompt || "")}</textarea>
                </div>
              ` : ""}
              <div style="display:flex;gap:8px;margin-top:2px;flex-wrap:wrap;">
                <button class="btn" id="svc-test">测试连接</button>
                ${!isBuiltin ? `<button class="btn" id="svc-fetch-icon">获取图标</button>` : ""}
                ${!isBuiltin ? `<button class="btn btn-danger" id="svc-del">删除</button>` : ""}
              </div>
              <div class="muted" id="svc-test-out"></div>
            </div>
          </div>
        </div>
      `;

      // Smooth live-displace Pointer Events drag-and-drop reorder
      const listEl = pane.querySelector(".svc-list");
      let dragEl = null;
      let dragSid = null;
      let anchorY = 0;
      let isDragging = false;
      let orderChanged = false;

      pane.querySelectorAll(".svc-item").forEach((el) => {
        el.addEventListener("pointerdown", (ev) => {
          if (ev.button !== 0) return;
          dragEl = el;
          dragSid = el.dataset.sid;
          anchorY = ev.clientY;
          isDragging = false;
          orderChanged = false;
          el.setPointerCapture(ev.pointerId);
        });
        el.addEventListener("pointermove", (ev) => {
          if (dragEl !== el) return;
          const dy = ev.clientY - anchorY;
          if (!isDragging && Math.abs(dy) > 4) {
            isDragging = true;
            el.classList.add("dragging");
          }
          if (!isDragging) return;
          el.style.transform = `translateY(${dy}px)`;

          const rect = el.getBoundingClientRect();
          const midY = rect.top + rect.height / 2;

          const prev = el.previousElementSibling;
          if (prev) {
            const pr = prev.getBoundingClientRect();
            if (midY < pr.top + pr.height / 2) {
              const beforeTop = el.offsetTop;
              listEl.insertBefore(el, prev);
              const shift = el.offsetTop - beforeTop;
              anchorY += shift;
              el.style.transform = `translateY(${ev.clientY - anchorY}px)`;
              prev.style.transition = "none";
              prev.style.transform = `translateY(${shift}px)`;
              requestAnimationFrame(() => {
                prev.style.transition = "";
                prev.style.transform = "";
              });
              orderChanged = true;
              return;
            }
          }
          const next = el.nextElementSibling;
          if (next) {
            const nr = next.getBoundingClientRect();
            if (midY > nr.top + nr.height / 2) {
              const beforeTop = el.offsetTop;
              listEl.insertBefore(next, el);
              const shift = el.offsetTop - beforeTop;
              anchorY += shift;
              el.style.transform = `translateY(${ev.clientY - anchorY}px)`;
              next.style.transition = "none";
              next.style.transform = `translateY(${shift}px)`;
              requestAnimationFrame(() => {
                next.style.transition = "";
                next.style.transform = "";
              });
              orderChanged = true;
            }
          }
        });
        const finishDrag = (ev) => {
          if (dragEl !== el) return;
          try { el.releasePointerCapture(ev.pointerId); } catch {}
          el.classList.remove("dragging");
          el.style.transform = "";
          const src = dragSid;
          const wasDragging = isDragging;
          const changed = orderChanged;
          dragEl = null;
          dragSid = null;
          isDragging = false;
          orderChanged = false;

          if (wasDragging && changed) {
            cfg.service_order = Array.from(listEl.querySelectorAll(".svc-item")).map((x) => x.dataset.sid);
            selectedSvc = src;
            render();
            autoSave(true);
          } else if (!wasDragging) {
            selectedSvc = src;
            render();
          }
        };
        el.addEventListener("pointerup", finishDrag);
        el.addEventListener("pointercancel", finishDrag);
      });

      document.getElementById("svc-en").onchange = (e) => { scfg.enabled = e.target.checked; render(); autoSave(true); };
      if (isDeepL) {
        document.getElementById("svc-key").oninput = (e) => { scfg.api_key = e.target.value; autoSave(false); };
        document.getElementById("svc-ep").oninput = (e) => { scfg.endpoint = e.target.value; autoSave(false); };
      } else if (isBing) {
        document.getElementById("svc-bing-host").onchange = (e) => { scfg.endpoint = e.target.value; autoSave(true); };
      } else if (isAi) {
        if (!isBuiltin) {
          document.getElementById("svc-name").oninput = (e) => { scfg.name = e.target.value; autoSave(false); };
        }
        const epEl = document.getElementById("svc-ep");
        const initialEp = scfg.endpoint || "";
        epEl.oninput = (e) => { scfg.endpoint = e.target.value; autoSave(false); };
        if (!isBuiltin) {
          epEl.onblur = () => {
            if (!scfg.icon_url || (scfg.endpoint || "").trim() !== initialEp.trim()) {
              tryFetchCustomIcon(selectedSvc, false);
            }
          };
        }
        document.getElementById("svc-key").oninput = (e) => { scfg.api_key = e.target.value; autoSave(false); };
        document.getElementById("svc-model").oninput = (e) => { scfg.model = e.target.value; autoSave(false); };
        document.getElementById("svc-prompt").oninput = (e) => { scfg.prompt = e.target.value; autoSave(false); };
        if (!isBuiltin) {
          document.getElementById("svc-fetch-icon").onclick = () => tryFetchCustomIcon(selectedSvc, true);
          document.getElementById("svc-del").onclick = () => {
            delete cfg.services[selectedSvc];
            cfg.service_order = cfg.service_order.filter((x) => x !== selectedSvc);
            selectedSvc = cfg.service_order[0] || "youdao";
            render();
            autoSave(true);
          };
        }
      }

      document.getElementById("svc-add").onclick = () => {
        const sid = "custom_" + Math.random().toString(36).slice(2, 8);
        cfg.services[sid] = {
          enabled: true,
          builtin: false,
          name: "自定义 AI",
          endpoint: "https://api.openai.com/v1/chat/completions",
          api_key: "",
          model: "gpt-4o-mini",
          icon_url: "",
          prompt: "",
        };
        cfg.service_order.push(sid);
        selectedSvc = sid;
        render();
        autoSave(true);
      };
      const move = (d) => {
        const i = cfg.service_order.indexOf(selectedSvc);
        const j = i + d;
        if (i >= 0 && j >= 0 && j < cfg.service_order.length) {
          [cfg.service_order[i], cfg.service_order[j]] = [cfg.service_order[j], cfg.service_order[i]];
          render();
          autoSave(true);
        }
      };
      document.getElementById("svc-up").onclick = () => move(-1);
      document.getElementById("svc-dn").onclick = () => move(1);
      document.getElementById("svc-test").onclick = async () => {
        const out = document.getElementById("svc-test-out");
        out.style.color = "";
        out.textContent = "测试中…";
        if (!isBuiltin && !scfg.icon_url && scfg.endpoint) {
          tryFetchCustomIcon(selectedSvc, false);
        }
        try {
          const r = await invoke("test_service", { serviceId: selectedSvc, scfg });
          const hasResult = Boolean(
            (r.translated_text && r.translated_text.trim()) ||
            (r.parts && r.parts.length > 0)
          );
          if (r.error || !hasResult) {
            out.style.color = "var(--danger)";
            out.textContent = `失败：${r.error || "接口未返回有效翻译结果"}`;
          } else {
            const preview = (r.translated_text || "").trim() || (r.parts[0]?.means?.[0] || "");
            out.style.color = "#22c55e";
            out.textContent = `✓ 成功 (${r.timing_ms} ms)：hello → ${preview}`;
          }
        } catch (err) {
          out.style.color = "var(--danger)";
          out.textContent = `失败：${err}`;
        }
      };
    } else if (tab === "hotkeys") {
      const hkDefs = [
        ["toggle_mini", "显示 / 隐藏翻译窗口"],
        ["translate_selection", "翻译选中 / 剪贴板"],
        ["ocr_translate", "OCR 截图翻译"],
        ["ocr_silent", "静默 OCR 仅复制"],
      ];
      pane.innerHTML = `
        <div class="settings-section">
          <div class="section-title">全局快捷键</div>
          ${hkDefs.map(([k, lbl]) => `
            <div class="form-row">
              <span class="form-label">${lbl}</span>
              <input class="text-input" data-hk="${k}" value="${esc(cfg.hotkeys[k] || "")}" />
            </div>
          `).join("")}
        </div>

        <div class="settings-section">
          <div class="section-title">划词与悬浮取词</div>
          <label class="check-row"><input type="checkbox" id="hk-pop" ${cfg.enable_mouse_selection_popup ? "checked" : ""} /> 划词或双击选中文字时弹出「译」图标</label>
          <label class="check-row"><input type="checkbox" id="hk-hov" ${cfg.enable_hover_lookup ? "checked" : ""} /> 鼠标悬停本地静默 OCR 取词</label>
          <label class="check-row"><input type="checkbox" id="hk-hov-spk" ${cfg.hover_auto_speak !== false ? "checked" : ""} /> 悬浮取词时自动朗读识别到的单词</label>
          <div class="form-row">
            <span class="form-label">悬浮取词触发键</span>
            <select id="hk-mod" class="select">
              <option value="ctrl" ${cfg.hover_lookup_modifier === "ctrl" ? "selected" : ""}>Ctrl</option>
              <option value="alt" ${cfg.hover_lookup_modifier === "alt" ? "selected" : ""}>Alt</option>
              <option value="shift" ${cfg.hover_lookup_modifier === "shift" ? "selected" : ""}>Shift</option>
              <option value="none" ${cfg.hover_lookup_modifier === "none" ? "selected" : ""}>无（仅悬停即可触发）</option>
            </select>
          </div>
          <div class="form-row">
            <span class="form-label">悬浮取词翻译服务</span>
            <select id="hk-svc" class="select">
              <option value="auto" ${(!cfg.hover_service || cfg.hover_service === "auto") ? "selected" : ""}>自动（按服务列表首个启用）</option>
              ${cfg.service_order.map((sid) => {
                const s = cfg.services[sid] || {};
                return `<option value="${esc(sid)}" ${cfg.hover_service === sid ? "selected" : ""}>${esc(s.name || sid)}</option>`;
              }).join("")}
            </select>
          </div>
          <div class="form-row">
            <span class="form-label">鼠标悬停时长 (ms)</span>
            <input id="hk-delay" type="number" min="150" max="3000" step="50" value="${cfg.hover_lookup_delay_ms || 350}" class="text-input" />
          </div>
          <div class="muted">选择修饰键时仅单独按住且鼠标静止满该时长才触发（不误触 Ctrl+C 等组合键）；选择「无」则鼠标静止悬停即可自动取词。</div>
        </div>
      `;
      pane.querySelectorAll("input[data-hk]").forEach((el) => {
        el.oninput = () => { cfg.hotkeys[el.dataset.hk] = el.value.trim(); autoSave(false); };
      });
      document.getElementById("hk-pop").onchange = (e) => { cfg.enable_mouse_selection_popup = e.target.checked; autoSave(true); };
      document.getElementById("hk-hov").onchange = (e) => { cfg.enable_hover_lookup = e.target.checked; autoSave(true); };
      document.getElementById("hk-hov-spk").onchange = (e) => { cfg.hover_auto_speak = e.target.checked; autoSave(true); };
      document.getElementById("hk-mod").onchange = (e) => { cfg.hover_lookup_modifier = e.target.value; autoSave(true); };
      document.getElementById("hk-svc").onchange = (e) => { cfg.hover_service = e.target.value; autoSave(true); };
      document.getElementById("hk-delay").onchange = (e) => {
        const v = Number(e.target.value) || 350;
        cfg.hover_lookup_delay_ms = Math.max(150, Math.min(3000, v));
        autoSave(true);
      };
    } else if (tab === "network") {
      pane.innerHTML = `
        <div class="settings-section">
          <div class="section-title">网络代理</div>
          <div class="form-row">
            <span class="form-label">代理模式</span>
            <select id="s-proxy-mode" class="select">
              <option value="system" ${(!cfg.proxy_mode || cfg.proxy_mode === "system") ? "selected" : ""}>跟随系统代理（默认）</option>
              <option value="custom" ${cfg.proxy_mode === "custom" ? "selected" : ""}>自定义代理</option>
              <option value="none" ${cfg.proxy_mode === "none" ? "selected" : ""}>直连（不使用代理）</option>
            </select>
          </div>
          ${cfg.proxy_mode === "custom" ? `
          <div class="form-row">
            <span class="form-label">代理地址</span>
            <input id="s-proxy-url" class="text-input" value="${esc(cfg.proxy_url || "")}" placeholder="http://127.0.0.1:7890 或 socks5://127.0.0.1:1080" />
          </div>
          ` : ""}
          <div class="muted">翻译请求、图标获取与应用更新均会自动使用此处配置的代理。</div>
        </div>

        <div class="settings-section">
          <div class="section-title">版本与更新</div>
          <div class="form-row">
            <span class="form-label">当前版本</span>
            <div style="display:flex;align-items:center;gap:8px;flex:1;justify-content:flex-end;flex-wrap:wrap;">
              <span style="font-weight:600;">${appVersion ? `v${esc(appVersion)}` : "未知"}</span>
              <button class="btn" id="s-check-btn" ${(checkingUpdate || applyingUpdate) ? "disabled" : ""}>${checkingUpdate ? "检查中…" : "检查更新"}</button>
              ${availableUpdate ? `<button class="btn btn-primary" id="s-apply-btn" ${applyingUpdate ? "disabled" : ""}>${applyingUpdate ? "下载更新中…" : `一键更新到 v${esc(availableUpdate.latest_version)}`}</button>` : ""}
            </div>
          </div>
          ${updateMsg ? `<div class="muted" style="${updateMsgColor ? `color:${updateMsgColor};font-weight:500;` : ""}">${esc(updateMsg)}</div>` : ""}
          <label class="check-row"><input type="checkbox" id="s-auto-update" ${cfg.auto_update ? "checked" : ""} /> 启动时自动检查并静默更新到最新版本</label>
          <div class="muted">先检查是否有新版本，再一键下载替换当前应用并在重启后提示更新结果。</div>
        </div>
      `;
      document.getElementById("s-proxy-mode").onchange = (e) => { cfg.proxy_mode = e.target.value; render(); autoSave(true); };
      const proxyUrlEl = document.getElementById("s-proxy-url");
      if (proxyUrlEl) {
        proxyUrlEl.oninput = (e) => { cfg.proxy_url = e.target.value.trim(); autoSave(false); };
      }
      document.getElementById("s-auto-update").onchange = (e) => { cfg.auto_update = e.target.checked; autoSave(true); };
      document.getElementById("s-check-btn").onclick = async () => {
        if (checkingUpdate || applyingUpdate) return;
        checkingUpdate = true;
        availableUpdate = null;
        updateMsg = "正在向 GitHub Releases 检查更新…";
        updateMsgColor = "";
        render();
        try {
          const res = await invoke("check_update");
          if (res.has_update) {
            availableUpdate = res;
            updateMsg = res.message || `发现新版本 v${res.latest_version}`;
            updateMsgColor = "var(--accent)";
          } else {
            updateMsg = res.message || `当前已是最新版本 (v${appVersion})`;
            updateMsgColor = "#22c55e";
          }
        } catch (err) {
          updateMsg = String(err || "检查更新失败");
          updateMsgColor = "var(--danger)";
        } finally {
          checkingUpdate = false;
          render();
        }
      };
      const applyBtn = document.getElementById("s-apply-btn");
      if (applyBtn) {
        applyBtn.onclick = async () => {
          if (applyingUpdate || checkingUpdate) return;
          applyingUpdate = true;
          updateMsg = `正在下载 v${availableUpdate?.latest_version || ""} 并准备替换…`;
          updateMsgColor = "";
          render();
          try {
            const res = await invoke("apply_update");
            updateMsg = res.message || "正在重启完成更新…";
            updateMsgColor = "#22c55e";
          } catch (err) {
            updateMsg = String(err || "更新失败");
            updateMsgColor = "var(--danger)";
            applyingUpdate = false;
            render();
          }
        };
      }
    }
  }
  render();
}

// ---------------- 5. Fullscreen PipeWire Snip Overlay (Linux Wayland) ----------------
async function mountSnip() {
  const dataUrl = await invoke("get_snip_image");
  if (!dataUrl) {
    invoke("finish_snip", { rect: null });
    return;
  }
  document.documentElement.style.cssText = "margin:0;padding:0;overflow:hidden;width:100vw;height:100vh;background:#000;";
  document.body.style.cssText = "margin:0;padding:0;overflow:hidden;width:100vw;height:100vh;cursor:crosshair;user-select:none;background:#000;";
  const root = document.getElementById("app");
  root.style.cssText = "width:100vw;height:100vh;margin:0;padding:0;overflow:hidden;position:relative;";
  root.innerHTML = `
    <canvas id="snip-cv" style="display:block;width:100vw;height:100vh;cursor:crosshair;"></canvas>
    <div id="snip-hint" style="position:fixed;top:16px;left:50%;transform:translateX(-50%);padding:6px 14px;border-radius:999px;background:rgba(15,23,42,0.78);color:#f8fafc;font-size:12px;letter-spacing:0.01em;pointer-events:none;box-shadow:0 4px 16px rgba(0,0,0,0.3);backdrop-filter:blur(6px);">拖拽框选区域，松开即识别 · 右键 / Esc 取消</div>
  `;

  const cv = document.getElementById("snip-cv");
  const hint = document.getElementById("snip-hint");
  const ctx = cv.getContext("2d");
  const img = new Image();
  let dragging = false;
  let shown = false;
  let sx = 0, sy = 0, cx = 0, cy = 0;

  function draw() {
    const w = cv.width, h = cv.height;
    if (!w || !h || !img.complete || !img.naturalWidth) return;
    ctx.imageSmoothingEnabled = true;
    ctx.imageSmoothingQuality = "high";
    ctx.clearRect(0, 0, w, h);
    ctx.drawImage(img, 0, 0, w, h);
    ctx.fillStyle = "rgba(0, 0, 0, 0.32)";
    ctx.fillRect(0, 0, w, h);
    if (dragging) {
      const rx = Math.min(sx, cx), ry = Math.min(sy, cy);
      const rw = Math.abs(cx - sx), rh = Math.abs(cy - sy);
      if (rw > 2 && rh > 2) {
        ctx.save();
        ctx.beginPath();
        ctx.rect(rx, ry, rw, rh);
        ctx.clip();
        ctx.drawImage(img, 0, 0, w, h);
        ctx.restore();

        const dpr = window.devicePixelRatio || 1;
        ctx.strokeStyle = "#3b82f6";
        ctx.lineWidth = Math.max(2, Math.round(2 * dpr));
        ctx.strokeRect(rx + 0.5, ry + 0.5, rw - 1, rh - 1);

        // Live pixel-dimension badge
        const label = `${Math.round(rw)} × ${Math.round(rh)}`;
        ctx.font = `${Math.round(12 * dpr)}px system-ui, -apple-system, sans-serif`;
        const tw = ctx.measureText(label).width;
        const padX = Math.round(8 * dpr);
        const bh = Math.round(22 * dpr);
        const bw = tw + padX * 2;
        const bx = Math.min(w - bw - 4, Math.max(4, rx));
        const by = ry >= bh + 6 ? ry - bh - 6 : ry + 6;
        ctx.fillStyle = "rgba(15, 23, 42, 0.82)";
        ctx.fillRect(bx, by, bw, bh);
        ctx.fillStyle = "#f8fafc";
        ctx.textBaseline = "middle";
        ctx.fillText(label, bx + padX, by + bh / 2);
      }
    }
  }

  function syncCanvasSize() {
    const dpr = window.devicePixelRatio || 1;
    const nw = Math.round((window.innerWidth || img.naturalWidth) * dpr);
    const nh = Math.round((window.innerHeight || img.naturalHeight) * dpr);
    if (nw > 0 && nh > 0 && (cv.width !== nw || cv.height !== nh)) {
      cv.width = nw;
      cv.height = nh;
    }
    draw();
  }

  img.onload = () => {
    syncCanvasSize();
    if (!shown) {
      shown = true;
      // Call show_snip_window directly (never inside requestAnimationFrame, because
      // WebKitGTK suspends rAF on hidden windows!).
      invoke("show_snip_window").catch(() => {});
      setTimeout(syncCanvasSize, 40);
      setTimeout(syncCanvasSize, 120);
    }
  };
  img.src = dataUrl;

  window.addEventListener("resize", syncCanvasSize);

  const toCanvas = (e) => {
    const r = cv.getBoundingClientRect();
    return [(e.clientX - r.left) * (cv.width / r.width), (e.clientY - r.top) * (cv.height / r.height)];
  };

  cv.addEventListener("mousedown", (e) => {
    if (e.button === 2) { invoke("finish_snip", { rect: null }); return; }
    if (e.button !== 0) return;
    dragging = true;
    if (hint) hint.style.display = "none";
    [sx, sy] = toCanvas(e);
    [cx, cy] = [sx, sy];
    draw();
  });
  cv.addEventListener("mousemove", (e) => {
    if (!dragging) return;
    [cx, cy] = toCanvas(e);
    draw();
  });
  cv.addEventListener("mouseup", (e) => {
    if (!dragging || e.button !== 0) return;
    dragging = false;
    [cx, cy] = toCanvas(e);
    const x0 = Math.min(sx, cx) / cv.width;
    const y0 = Math.min(sy, cy) / cv.height;
    const x1 = Math.max(sx, cx) / cv.width;
    const y1 = Math.max(sy, cy) / cv.height;
    if (Math.abs(cx - sx) >= 8 && Math.abs(cy - sy) >= 8) {
      invoke("finish_snip", { rect: [x0, y0, x1, y1] });
    } else {
      invoke("finish_snip", { rect: null });
    }
  });
  cv.addEventListener("contextmenu", (e) => {
    e.preventDefault();
    invoke("finish_snip", { rect: null });
  });
  window.addEventListener("keydown", (e) => {
    if (e.key === "Escape") invoke("finish_snip", { rect: null });
  });
}

boot();
