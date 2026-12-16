import { invoke, listen, SVG, LANGUAGES, extractResultText, flashCopySuccess, html, raw, setHtml } from "./shared.js";

export function mountMini() {
  const root = document.getElementById("app");
  const langOpts = LANGUAGES.map(([k, v]) => html`<option value="${k}">${v}</option>`);

  setHtml(
    root,
    html`
      <div class="topbar">
        <div class="brand">
          <img src="app-icon.png" alt="" />
          <span class="brand-name">HoverDict</span>
          <button id="detected-badge" class="badge badge-btn" title="点击切换翻译语种">中英自动</button>
        </div>
        <div class="toolbar">
          <span class="nav-group" id="nav-group" style="display:none;">
            <button class="icon-btn" id="btn-back" title="返回上一个 (← / Alt+←)" disabled>${raw(SVG.arrowLeft)}</button>
            <button class="icon-btn" id="btn-fwd" title="前进下一个 (→ / Alt+→)" disabled>${raw(SVG.arrowRight)}</button>
          </span>
          <button class="icon-btn" id="btn-pin" title="置顶锁定（开启后失焦不自动关闭）">${raw(SVG.pin)}</button>
          <button class="icon-btn" id="btn-settings" title="设置">${raw(SVG.settings)}</button>
        </div>
      </div>
      <div class="query-wrap" id="query-wrap">
        <div class="input-pane" id="input-pane">
          <div class="card input-card">
            <textarea id="src" class="source-input" rows="1" placeholder="输入或粘贴要翻译的文本… (Enter 翻译)"></textarea>
            <div class="lang-drawer" id="lang-drawer" style="display:none;">
              <select id="from-lang" class="select-compact">${langOpts}</select>
              <button class="icon-btn" id="btn-swap" title="互换语种" style="width:24px;height:24px;">${raw(SVG.swap)}</button>
              <select id="to-lang" class="select-compact">${langOpts}</select>
            </div>
            <div class="input-footer">
              <div class="input-actions">
                <button class="icon-btn" id="btn-star-src" title="收藏到生词本">${raw(SVG.star)}</button>
                <button class="icon-btn" id="btn-speak-src" title="朗读 / 停止">${raw(SVG.volume)}</button>
                <button class="icon-btn" id="btn-copy-src" title="复制原文">${raw(SVG.copy)}</button>
                <button class="icon-btn" id="btn-ocr" title="OCR 截图翻译">${raw(SVG.ocr)}</button>
                <button class="icon-btn" id="btn-clear" title="清空">${raw(SVG.clear)}</button>
              </div>
              <button class="btn btn-primary" id="btn-go" style="padding:4px 12px;">翻译</button>
            </div>
          </div>
        </div>
        <div class="splitter" id="splitter" title="拖动调整原文区域高度"></div>
        <div id="results" class="results-list"></div>
      </div>
    `
  );

  const queryWrap = document.getElementById("query-wrap");
  const inputPane = document.getElementById("input-pane");
  const splitter = document.getElementById("splitter");
  const srcEl = document.getElementById("src");
  const fromEl = document.getElementById("from-lang");
  const toEl = document.getElementById("to-lang");
  const badgeEl = document.getElementById("detected-badge");
  const resultsEl = document.getElementById("results");
  const navGroupEl = document.getElementById("nav-group");
  const backBtn = document.getElementById("btn-back");
  const fwdBtn = document.getElementById("btn-fwd");
  const starSrcBtn = document.getElementById("btn-star-src");

  let manualHeight = false;
  let userResizedWin = false;
  let miniFollowCursor = false;
  let hideFailedServices = false;
  let prioritizeReadyResults = false;
  let autoCopyTranslation = false;
  let lastAutoWinAt = 0;
  let fitWinTimer = null;

  const navStack = [];
  let navIdx = -1;
  let lastSavedHistoryQid = 0;

  function setMiniStarUi(saved) {
    if (!starSrcBtn) return;
    setHtml(starSrcBtn, raw(saved ? SVG.starFilled : SVG.star));
    starSrcBtn.classList.toggle("starred", !!saved);
    starSrcBtn.title = saved ? "已收藏（点击取消）" : "收藏到生词本";
  }

  function refreshMiniStar(text) {
    const t = (text || "").trim();
    if (!t) {
      setMiniStarUi(false);
      return;
    }
    invoke("is_vocab_saved", { word: t })
      .then(setMiniStarUi)
      .catch(() => {});
  }

  // Hydrate persistent query history from disk on startup
  invoke("get_query_history")
    .then((entries) => {
      if (!Array.isArray(entries) || !entries.length) return;
      const items = entries
        .slice(0, 30)
        .map((e) => (e && e.text ? String(e.text).trim() : ""))
        .filter(Boolean)
        .reverse();
      if (items.length && navStack.length === 0) {
        navStack.push(...items);
        navIdx = navStack.length;
        updateNavUi();
      }
    })
    .catch(() => {});

  function updateNavUi() {
    if (navStack.length <= 1) {
      navGroupEl.style.display = "none";
      return;
    }
    navGroupEl.style.display = "inline-flex";
    backBtn.disabled = navIdx <= 0;
    fwdBtn.disabled = navIdx >= navStack.length - 1;
    const prevLabel = navIdx > 0 ? navStack[navIdx - 1].slice(0, 24) : "";
    const nextLabel = navIdx < navStack.length - 1 ? navStack[navIdx + 1].slice(0, 24) : "";
    backBtn.title = prevLabel ? `返回上一个：${prevLabel} (← / Alt+←)` : "返回上一个 (← / Alt+←)";
    fwdBtn.title = nextLabel ? `前进下一个：${nextLabel} (→ / Alt+→)` : "前进下一个 (→ / Alt+→)";
  }

  function pushNavHistory(text) {
    const t = text.trim();
    if (!t) return;
    refreshMiniStar(t);
    if (navIdx >= 0 && navStack[navIdx] === t) return;
    navStack.splice(navIdx + 1);
    navStack.push(t);
    if (navStack.length > 30) {
      navStack.shift();
    }
    navIdx = navStack.length - 1;
    updateNavUi();
  }

  function navigateHistory(delta) {
    const next = navIdx + delta;
    if (next < 0 || next >= navStack.length) return;
    navIdx = next;
    updateNavUi();
    manualHeight = false;
    srcEl.value = navStack[navIdx];
    refreshMiniStar(srcEl.value);
    autoFitInput();
    doTranslate(false, true);
  }

  const syncMiniPrefs = () =>
    invoke("get_config")
      .then((c) => {
        if (!c) return;
        miniFollowCursor = !!c.mini_follow_cursor;
        if (miniFollowCursor) {
          userResizedWin = false;
        } else if (c.window_geometry && c.window_geometry.mini) {
          userResizedWin = true;
        }
        hideFailedServices = !!c.hide_failed_services;
        prioritizeReadyResults = !!c.prioritize_ready_results;
        autoCopyTranslation = !!c.auto_copy_translation;
      })
      .catch(() => {});
  syncMiniPrefs();
  listen("theme-changed", () => syncMiniPrefs());
  listen("vocab-updated", () => refreshMiniStar(srcEl.value || currentQueryText));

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

  let dragging = false;
  splitter.addEventListener("pointerdown", (ev) => {
    ev.preventDefault();
    ev.stopPropagation();
    dragging = true;
    manualHeight = true;
    splitter.classList.add("dragging");
    splitter.setPointerCapture(ev.pointerId);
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
  let currentQueryText = "";
  let autoCopiedQid = 0;
  let detectedLang = "auto";
  const cardMap = new Map();
  const pendingResults = new Map();

  function triggerSingleService(card, serviceId, bypassCache = false) {
    if (!currentQueryText) return;
    card.classList.remove("collapsed");
    card.dataset.collapsed = "0";
    card.dataset.readyRank = "1";
    const hint = card.querySelector("[data-expand-hint]");
    if (hint) hint.style.display = "none";
    const metaEl = card.querySelector("[data-meta]");
    const bodyEl = card.querySelector("[data-body]");
    if (metaEl) metaEl.textContent = "翻译中…";
    if (bodyEl) {
      bodyEl.style.display = "block";
      setHtml(bodyEl, html`<span class="muted">…</span>`);
    }
    for (const sel of ["[data-ph]", "[data-parts]", "[data-exchanges]", "[data-examples]"]) {
      const el = card.querySelector(sel);
      if (el) {
        el.style.display = "none";
        el.replaceChildren();
      }
    }
    invoke("translate_single_service", {
      queryId: currentQid,
      serviceId,
      text: currentQueryText,
      fromLang: fromEl.value,
      toLang: toEl.value,
      bypassCache,
    }).catch(() => {});
  }

  function reorderResultCards() {
    if (!prioritizeReadyResults) return;
    const current = Array.from(resultsEl.children);
    const sorted = [...current].sort((a, b) => {
      const ra = Number(a.dataset.readyRank ?? 1);
      const rb = Number(b.dataset.readyRank ?? 1);
      if (ra !== rb) return ra - rb;
      return Number(a.dataset.orderIdx ?? 0) - Number(b.dataset.orderIdx ?? 0);
    });
    if (sorted.every((c, i) => c === current[i])) return;
    for (const c of sorted) {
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
        const allCards = Array.from(cardMap.values());
        const anyVisible = allCards.some((c) => c.style.display !== "none");
        if (!anyVisible && allCards.length) {
          allCards[0].style.display = "";
        }
      } else {
        card.style.display = "";
      }
      for (const el of [phEl, partsEl, exchEl, exEl]) {
        el.style.display = "none";
        el.replaceChildren();
      }
      bodyEl.style.display = "block";
      if (hasPartial) {
        setHtml(
          bodyEl,
          html`${r.translated_text}<div class="result-error" style="margin-top:6px">流式传输中断：${r.error}</div>`
        );
      } else {
        setHtml(bodyEl, html`<span class="result-error">${r.error}</span>`);
      }
      reorderResultCards();
      scheduleFitWindow();
      return;
    }
    card.classList.remove("collapsed");
    card.dataset.collapsed = "0";
    const hintEl = card.querySelector("[data-expand-hint]");
    if (hintEl) hintEl.style.display = "none";
    card.dataset.readyRank = "0";
    card.style.display = "";
    metaEl.textContent = r.is_streaming ? "流式输出…" : r.timing_ms === 0 ? "缓存" : `${r.timing_ms} ms`;

    if (r.is_finished && !r.is_streaming && lastSavedHistoryQid !== currentQid) {
      const summary = extractResultText(r).slice(0, 160);
      if (summary && currentQueryText) {
        lastSavedHistoryQid = currentQid;
        invoke("record_query_history", {
          text: currentQueryText,
          summary,
          lang: r.detected_lang || detectedLang || "auto",
        }).catch(() => {});
      }
    }

    if (autoCopyTranslation && r.is_finished && !r.is_streaming && autoCopiedQid !== currentQid) {
      const toCopy = extractResultText(r);
      if (toCopy) {
        autoCopiedQid = currentQid;
        invoke("copy_text", { text: toCopy }).catch(() => {});
        flashCopySuccess(card.querySelector('button[data-act="copy"]'), 900);
      }
    }

    if (r.phonetics && r.phonetics.length) {
      phEl.style.display = "flex";
      setHtml(
        phEl,
        html`${r.phonetics.map(
          (p) =>
            html`<button class="phonetic-pill" data-audio="${p.audio_url}">${p.accent ? p.accent + " " : ""}${p.text}</button>`
        )}`
      );
      phEl.querySelectorAll("button").forEach((b) => {
        b.onclick = () =>
          invoke("speak_text", { text: r.original_text, lang: "en", audioUrl: b.dataset.audio || null });
      });
    }
    if (r.parts && r.parts.length) {
      partsEl.style.display = "flex";
      setHtml(
        partsEl,
        html`${r.parts.map(
          (pt) =>
            html`<div class="part-row">${pt.pos ? html`<span class="part-pos">${pt.pos}</span>` : ""}<span>${pt.means.join("；")}</span></div>`
        )}`
      );
      bodyEl.style.display = "none";
    } else {
      bodyEl.style.display = "block";
      bodyEl.textContent = r.translated_text || "";
    }
    if (r.exchanges && r.exchanges.length) {
      exchEl.style.display = "flex";
      setHtml(
        exchEl,
        html`${r.exchanges.map((x) => html`<span class="exchange-tag"><b>${x.name}</b> ${x.value}</span>`)}`
      );
    }
    if (r.examples && r.examples.length) {
      exEl.style.display = "flex";
      setHtml(
        exEl,
        html`${r.examples
          .slice(0, 3)
          .map(
            (ex) =>
              html`<div class="example-item"><div class="example-src">${ex.source}</div>${ex.target ? html`<div class="example-tgt">${ex.target}</div>` : ""}</div>`
          )}`
      );
    }
    reorderResultCards();
    scheduleFitWindow();
  }

  async function doTranslate(bypassCache = false, skipNavPush = false) {
    const text = srcEl.value.trim();
    if (!text) return;
    if (!skipNavPush) pushNavHistory(text);
    try {
      const meta = await invoke("start_translate", {
        text,
        fromLang: fromEl.value,
        toLang: toEl.value,
        bypassCache,
      });
      currentQid = meta.query_id;
      currentQueryText = meta.query_text || text;
      autoCopiedQid = 0;
      for (const qid of pendingResults.keys()) {
        if (qid < currentQid) pendingResults.delete(qid);
      }
      detectedLang = meta.detected_lang;
      badgeEl.textContent = `${meta.detected_label} → ${meta.target_label}`;
      badgeEl.style.display = "inline-block";

      resultsEl.replaceChildren();
      cardMap.clear();
      if (!meta.services.length) {
        setHtml(
          resultsEl,
          html`<div class="muted" style="padding:12px;display:flex;align-items:center;gap:8px;"><span>没有启用的翻译服务，请在设置中启用。</span><button class="btn" id="btn-empty-settings" style="padding:3px 10px;">前往设置</button></div>`
        );
        const goSet = document.getElementById("btn-empty-settings");
        if (goSet) goSet.onclick = () => invoke("open_window", { label: "settings", query: null });
        return;
      }
      meta.services.forEach((svc, idx) => {
        const isManual = svc.auto_translate === false;
        const card = document.createElement("div");
        card.className = `card result-card${isManual ? " collapsed" : ""}`;
        card.dataset.orderIdx = String(idx);
        card.dataset.readyRank = isManual ? "3" : "1";
        card.dataset.collapsed = isManual ? "1" : "0";
        if (isManual) {
          card.setAttribute("role", "button");
          card.setAttribute("tabindex", "0");
          card.addEventListener("keydown", (ev) => {
            if (card.dataset.collapsed === "1" && (ev.key === "Enter" || ev.key === " ")) {
              ev.preventDefault();
              triggerSingleService(card, svc.service_id, false);
            }
          });
        }
        setHtml(
          card,
          html`
            <div class="result-head">
              <img src="${svc.icon}" data-fallback-icon="1" />
              <span class="result-title">${svc.service_name}</span>
              <span class="result-meta" data-meta>${isManual ? "" : "翻译中…"}</span>
              <span class="result-expand-hint" data-expand-hint style="display:${isManual ? "inline-flex" : "none"};">点击展开翻译 ${raw(SVG.chevron)}</span>
              <div class="result-tools">
                <button class="icon-btn" data-act="speak" title="朗读 / 停止">${raw(SVG.volume)}</button>
                <button class="icon-btn" data-act="copy" title="复制">${raw(SVG.copy)}</button>
                <button class="icon-btn" data-act="retry" title="重试">${raw(SVG.retry)}</button>
              </div>
            </div>
            <div class="phonetics-row" data-ph style="display:none;"></div>
            <div class="result-body" data-body style="display:${isManual ? "none" : "block"};"><span class="muted">…</span></div>
            <div class="parts-list" data-parts style="display:none;"></div>
            <div class="exchanges-row" data-exchanges style="display:none;"></div>
            <div class="examples-list" data-examples style="display:none;"></div>
          `
        );
        const iconImg = card.querySelector("img[data-fallback-icon]");
        if (iconImg) {
          iconImg.addEventListener("error", () => {
            iconImg.src = "icons/CustomOpenAI.png";
          }, { once: true });
        }
        card._data = null;
        card.addEventListener("click", (ev) => {
          if (card.dataset.collapsed === "1") {
            triggerSingleService(card, svc.service_id, false);
            return;
          }
          const btn = ev.target.closest("button[data-act]");
          if (!btn) return;
          const act = btn.dataset.act;
          const d = card._data;
          if (act === "copy" && d) {
            const copyVal = extractResultText(d);
            if (copyVal) {
              invoke("copy_text", { text: copyVal });
              flashCopySuccess(btn);
            }
          } else if (act === "speak" && d) {
            const speakVal = extractResultText(d);
            if (speakVal) {
              invoke("speak_text", { text: speakVal, lang: d.target_lang || "zh-CN", audioUrl: null });
            }
          } else if (act === "retry") {
            triggerSingleService(card, svc.service_id, true);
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
    } catch (err) {
      setHtml(
        resultsEl,
        html`<div class="card result-card"><div class="result-error" style="padding:4px 0;">翻译启动失败：${String(err)}</div></div>`
      );
      scheduleFitWindow();
    }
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
    if (miniFollowCursor) {
      userResizedWin = false;
    }
    srcEl.value = e.payload || "";
    // Blur input on external lookup so plain ← / → keys immediately navigate history
    if (document.activeElement === srcEl) {
      srcEl.blur();
    }
    requestAnimationFrame(() => {
      autoFitInput();
      if (!userResizedWin) scheduleFitWindow();
    });
    doTranslate();
  });

  srcEl.addEventListener("keydown", (ev) => {
    if (ev.isComposing || ev.keyCode === 229) return;
    if (ev.key === "Enter" && !ev.shiftKey) {
      ev.preventDefault();
      doTranslate();
    } else if (ev.key === "Escape") {
      invoke("hide_window", { label: "mini" });
    }
  });

  // Auto-focus source input when mini opens empty; if a query is already loaded,
  // keep input unfocused so ← / → keys immediately flip through lookup history.
  window.addEventListener("focus", () => {
    if (!srcEl.value.trim()) {
      srcEl.focus({ preventScroll: true });
    }
  });

  // Keyboard shortcuts:
  // - Ctrl/Cmd + 1..9: copy N-th visible translation card and hide mini (unless pinned)
  // - ← / → (when not editing text) or Alt+← / Alt+→ (always): navigate lookup history
  // - Printable key when input is unfocused: focus input so user can start typing immediately
  window.addEventListener("keydown", (ev) => {
    if (ev.isComposing || ev.keyCode === 229) return;
    const tag = document.activeElement?.tagName;
    const inEditable = tag === "TEXTAREA" || tag === "INPUT" || tag === "SELECT";

    if ((ev.ctrlKey || ev.metaKey) && !ev.altKey && !ev.shiftKey && /^[1-9]$/.test(ev.key)) {
      const idx = Number(ev.key) - 1;
      const visibleCards = Array.from(resultsEl.children).filter(
        (c) => c.style.display !== "none" && c.dataset.collapsed !== "1" && c._data
      );
      const card = visibleCards[idx];
      if (!card) return;
      const d = card._data;
      const copyVal = extractResultText(d);
      if (!copyVal) return;
      ev.preventDefault();
      invoke("copy_text", { text: copyVal });
      flashCopySuccess(card.querySelector('button[data-act="copy"]'), 900);
      if (!pinned) {
        setTimeout(() => invoke("hide_window", { label: "mini" }), 180);
      }
    } else if (
      !ev.ctrlKey &&
      !ev.metaKey &&
      !ev.shiftKey &&
      (ev.altKey || !inEditable) &&
      ev.key === "ArrowLeft"
    ) {
      if (navStack.length > 1) {
        ev.preventDefault();
        navigateHistory(-1);
      }
    } else if (
      !ev.ctrlKey &&
      !ev.metaKey &&
      !ev.shiftKey &&
      (ev.altKey || !inEditable) &&
      ev.key === "ArrowRight"
    ) {
      if (navStack.length > 1) {
        ev.preventDefault();
        navigateHistory(1);
      }
    } else if (ev.key === "Escape" && document.activeElement !== srcEl) {
      invoke("hide_window", { label: "mini" });
    } else if (!inEditable && !ev.ctrlKey && !ev.metaKey && !ev.altKey && ev.key.length === 1) {
      srcEl.focus({ preventScroll: true });
    }
  });

  backBtn.onclick = () => navigateHistory(-1);
  fwdBtn.onclick = () => navigateHistory(1);
  if (starSrcBtn) {
    starSrcBtn.onclick = () => {
      const word = (srcEl.value || currentQueryText || "").trim();
      if (!word) return;
      const firstReady = Array.from(cardMap.values()).find(
        (c) => c._data && !c._data.error && extractResultText(c._data)
      );
      const d = firstReady?._data || {};
      const phonetic = (d.phonetics || [])
        .slice(0, 2)
        .map((x) => `${x.accent ? x.accent + " " : ""}${x.text}`)
        .join("  ");
      invoke("toggle_vocab", {
        word,
        phonetic,
        meaning: extractResultText(d, ""),
        lang: d.detected_lang || detectedLang || "auto",
        tags: [],
      })
        .then(setMiniStarUi)
        .catch(() => {});
    };
  }
  srcEl.addEventListener("input", () => refreshMiniStar(srcEl.value));

  // Double-click any word inside results/examples for instant recursive lookup
  resultsEl.addEventListener("dblclick", (ev) => {
    if (ev.target.closest("button")) return;
    const sel = (window.getSelection()?.toString() || "").trim();
    if (!sel || sel.includes("\n") || sel.length > 48) return;
    if (sel.toLowerCase() === srcEl.value.trim().toLowerCase()) return;
    manualHeight = false;
    srcEl.value = sel;
    autoFitInput();
    doTranslate();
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
    currentQid += 1;
    currentQueryText = "";
    cardMap.clear();
    pendingResults.clear();
    srcEl.value = "";
    resultsEl.replaceChildren();
    badgeEl.textContent = "中英自动";
    autoFitInput();
    scheduleFitWindow();
  };
  const copySrcBtn = document.getElementById("btn-copy-src");
  copySrcBtn.onclick = () => {
    const val = srcEl.value.trim();
    if (!val) return;
    invoke("copy_text", { text: srcEl.value });
    flashCopySuccess(copySrcBtn);
  };
  document.getElementById("btn-speak-src").onclick = () => {
    const val = srcEl.value.trim();
    if (!val) return;
    invoke("speak_text", { text: val, lang: detectedLang, audioUrl: null });
  };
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
