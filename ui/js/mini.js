import { invoke, listen, SVG, LANGUAGES, esc } from "./shared.js";

export function mountMini() {
  const root = document.getElementById("app");
  const langOpts = LANGUAGES.map(([k, v]) => `<option value="${k}">${v}</option>`).join("");

  root.innerHTML = `
    <div class="topbar">
      <div class="brand">
        <img src="app-icon.png" alt="" />
        <span>HoverDict</span>
        <button id="detected-badge" class="badge badge-btn" title="点击切换翻译语种">中英自动</button>
        <select id="ai-mode" class="select-compact" style="display:none;" title="AI 处理模式">
          <option value="translate">翻译</option>
          <option value="polish">AI 润色</option>
          <option value="grammar">语法纠错</option>
          <option value="explain">词汇详解</option>
          <option value="summarize">要点总结</option>
        </select>
      </div>
      <div class="toolbar">
        <button class="icon-btn" id="btn-history" title="查询历史与生词本">${SVG.history}</button>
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
              <button class="icon-btn" id="btn-unwrap" title="去除 PDF 句中断行并翻译">${SVG.unwrap}</button>
              <button class="icon-btn" id="btn-ocr" title="OCR 截图翻译">${SVG.ocr}</button>
              <button class="icon-btn" id="btn-clear" title="清空">${SVG.clear}</button>
            </div>
            <button class="btn btn-primary" id="btn-go" style="padding:4px 12px;">翻译</button>
          </div>
        </div>
      </div>
      <div class="splitter" id="splitter" title="拖动调整原文区域高度"></div>
      <div id="results" class="results-list"></div>
      <div id="history-panel" class="history-panel" style="display:none;"></div>
    </div>
  `;

  const queryWrap = document.getElementById("query-wrap");
  const inputPane = document.getElementById("input-pane");
  const splitter = document.getElementById("splitter");
  const srcEl = document.getElementById("src");
  const fromEl = document.getElementById("from-lang");
  const toEl = document.getElementById("to-lang");
  const badgeEl = document.getElementById("detected-badge");
  const aiModeEl = document.getElementById("ai-mode");
  const resultsEl = document.getElementById("results");
  const historyPanelEl = document.getElementById("history-panel");
  const historyBtn = document.getElementById("btn-history");

  let manualHeight = false;
  let userResizedWin = false;
  let hideFailedServices = false;
  let prioritizeReadyResults = false;
  let autoCopyTranslation = false;
  let lastAutoWinAt = 0;
  let fitWinTimer = null;
  let historyOpen = false;
  let historyItems = [];
  let historyTab = "all";
  let historyFilter = "";
  let historyStatus = "";

  const AI_BUILTIN_IDS = new Set(["deepseek", "openai", "gemini", "ollama"]);
  const syncMiniPrefs = () =>
    invoke("get_config")
      .then((c) => {
        if (!c) return;
        if (c.window_geometry && c.window_geometry.mini) {
          userResizedWin = true;
        }
        hideFailedServices = !!c.hide_failed_services;
        prioritizeReadyResults = !!c.prioritize_ready_results;
        autoCopyTranslation = !!c.auto_copy_translation;
        const hasAi = Object.entries(c.services || {}).some(
          ([id, s]) =>
            s &&
            s.enabled &&
            (AI_BUILTIN_IDS.has(id) ||
              (!s.builtin && !(s.endpoint || "").toLowerCase().includes("deepl")))
        );
        aiModeEl.style.display = hasAi ? "inline-block" : "none";
        if (!hasAi) aiModeEl.value = "translate";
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
  let currentQueryText = "";
  let autoCopiedQid = 0;
  let detectedLang = "auto";
  const cardMap = new Map();
  const pendingResults = new Map();

  function setHistoryOpen(open) {
    historyOpen = open;
    historyBtn.classList.toggle("active", open);
    inputPane.style.display = open ? "none" : "";
    splitter.style.display = open ? "none" : "";
    resultsEl.style.display = open ? "none" : "";
    historyPanelEl.style.display = open ? "flex" : "none";
    if (open) {
      historyStatus = "";
      invoke("get_history")
        .then((items) => {
          historyItems = items || [];
          renderHistory();
        })
        .catch(() => {});
    }
  }

  function renderHistory() {
    const q = historyFilter.trim().toLowerCase();
    const list = historyItems.filter((it) => {
      if (historyTab === "fav" && !it.favorite) return false;
      if (!q) return true;
      return (
        (it.text || "").toLowerCase().includes(q) ||
        (it.summary || "").toLowerCase().includes(q)
      );
    });
    historyPanelEl.innerHTML = `
      <div class="history-head">
        <div class="history-tabs">
          <button class="history-tab ${historyTab === "all" ? "active" : ""}" data-htab="all">全部 (${historyItems.length})</button>
          <button class="history-tab ${historyTab === "fav" ? "active" : ""}" data-htab="fav">收藏 (${historyItems.filter((x) => x.favorite).length})</button>
        </div>
        <input id="h-search" class="text-input" style="padding:4px 8px;font-size:var(--fs-xs);" value="${esc(historyFilter)}" placeholder="搜索历史或生词…" />
      </div>
      <div class="history-list">
        ${
          list.length
            ? list
                .map(
                  (it) => `
          <div class="history-item" data-hid="${esc(it.id)}">
            <div class="history-item-body">
              <div class="history-src">${esc(it.text)}</div>
              ${it.summary ? `<div class="history-sum">${esc(it.summary)}</div>` : ""}
            </div>
            <button class="icon-btn ${it.favorite ? "fav-on" : ""}" data-hact="fav" data-hid="${esc(it.id)}" title="${it.favorite ? "取消收藏" : "加入生词本"}">${it.favorite ? SVG.starFilled : SVG.star}</button>
            <button class="icon-btn" data-hact="del" data-hid="${esc(it.id)}" title="删除">${SVG.clear}</button>
          </div>
        `
                )
                .join("")
            : `<div class="muted" style="padding:16px;text-align:center;">${historyTab === "fav" ? "暂无收藏的生词" : "暂无查询历史"}</div>`
        }
      </div>
      <div class="history-foot">
        <button class="btn" id="h-exp-md" style="padding:4px 9px;font-size:var(--fs-xs);">复制 Markdown</button>
        <button class="btn" id="h-exp-anki" style="padding:4px 9px;font-size:var(--fs-xs);">复制 Anki (TSV)</button>
        <button class="btn btn-danger" id="h-clear" style="padding:4px 9px;font-size:var(--fs-xs);margin-left:auto;">清空非收藏</button>
      </div>
      ${historyStatus ? `<div class="muted" style="color:#22c55e;">${esc(historyStatus)}</div>` : ""}
    `;
    historyPanelEl.querySelectorAll("[data-htab]").forEach((b) => {
      b.onclick = () => {
        historyTab = b.dataset.htab;
        renderHistory();
      };
    });
    const hs = document.getElementById("h-search");
    if (hs) {
      hs.oninput = (e) => {
        historyFilter = e.target.value;
        renderHistory();
        const el2 = document.getElementById("h-search");
        if (el2) {
          el2.focus();
          el2.setSelectionRange(el2.value.length, el2.value.length);
        }
      };
    }
    historyPanelEl.querySelectorAll(".history-item").forEach((row) => {
      row.onclick = (ev) => {
        const btn = ev.target.closest("button[data-hact]");
        if (btn) {
          ev.stopPropagation();
          const id = btn.dataset.hid;
          if (btn.dataset.hact === "fav") {
            invoke("toggle_favorite", { id })
              .then((items) => {
                historyItems = items || [];
                renderHistory();
              })
              .catch(() => {});
          } else if (btn.dataset.hact === "del") {
            invoke("delete_history_item", { id })
              .then((items) => {
                historyItems = items || [];
                renderHistory();
              })
              .catch(() => {});
          }
          return;
        }
        const item = historyItems.find((x) => x.id === row.dataset.hid);
        if (item) {
          setHistoryOpen(false);
          srcEl.value = item.text;
          autoFitInput();
          doTranslate();
        }
      };
    });
    document.getElementById("h-exp-md").onclick = () => {
      invoke("export_vocabulary", { format: "markdown", favoritesOnly: historyTab === "fav" })
        .then((out) => {
          historyStatus = out ? "✓ 已复制 Markdown 到剪贴板" : "没有可导出的条目";
          renderHistory();
        })
        .catch(() => {});
    };
    document.getElementById("h-exp-anki").onclick = () => {
      invoke("export_vocabulary", { format: "anki", favoritesOnly: historyTab === "fav" })
        .then((out) => {
          historyStatus = out ? "✓ 已复制 Anki TSV 到剪贴板" : "没有可导出的条目";
          renderHistory();
        })
        .catch(() => {});
    };
    document.getElementById("h-clear").onclick = () => {
      invoke("clear_history", { keepFavorites: true })
        .then((items) => {
          historyItems = items || [];
          historyStatus = "✓ 已清空非收藏历史";
          renderHistory();
        })
        .catch(() => {});
    };
  }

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
      bodyEl.innerHTML = `<span class="muted">…</span>`;
    }
    invoke("translate_single_service", {
      queryId: currentQid,
      serviceId,
      text: currentQueryText,
      fromLang: fromEl.value,
      toLang: toEl.value,
      bypassCache,
      aiMode: aiModeEl.value || "translate",
    }).catch(() => {});
  }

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
    card.classList.remove("collapsed");
    card.dataset.collapsed = "0";
    const hintEl = card.querySelector("[data-expand-hint]");
    if (hintEl) hintEl.style.display = "none";
    card.dataset.readyRank = "0";
    card.style.display = "";
    metaEl.textContent = r.is_streaming ? "流式输出…" : r.timing_ms === 0 ? "缓存" : `${r.timing_ms} ms`;

    if (autoCopyTranslation && r.is_finished && !r.is_streaming && autoCopiedQid !== currentQid) {
      const toCopy =
        (r.translated_text || "").trim() ||
        (r.parts && r.parts.length ? r.parts.map((pt) => `${pt.pos ? pt.pos + " " : ""}${pt.means.join("；")}`).join("\n") : "");
      if (toCopy) {
        autoCopiedQid = currentQid;
        invoke("copy_text", { text: toCopy }).catch(() => {});
      }
    }

    if (r.phonetics && r.phonetics.length) {
      phEl.style.display = "flex";
      phEl.innerHTML = r.phonetics
        .map(
          (p) =>
            `<button class="phonetic-pill" data-audio="${esc(p.audio_url)}">${esc(p.accent ? p.accent + " " : "")}${esc(p.text)}</button>`
        )
        .join("");
      phEl.querySelectorAll("button").forEach((b) => {
        b.onclick = () =>
          invoke("speak_text", { text: r.original_text, lang: "en", audioUrl: b.dataset.audio || null });
      });
    }
    if (r.parts && r.parts.length) {
      partsEl.style.display = "flex";
      partsEl.innerHTML = r.parts
        .map(
          (pt) =>
            `<div class="part-row">${pt.pos ? `<span class="part-pos">${esc(pt.pos)}</span>` : ""}<span>${esc(pt.means.join("；"))}</span></div>`
        )
        .join("");
      bodyEl.style.display = "none";
    } else {
      bodyEl.style.display = "block";
      bodyEl.textContent = r.translated_text || "";
    }
    if (r.exchanges && r.exchanges.length) {
      exchEl.style.display = "flex";
      exchEl.innerHTML = r.exchanges
        .map((x) => `<span class="exchange-tag"><b>${esc(x.name)}</b> ${esc(x.value)}</span>`)
        .join("");
    }
    if (r.examples && r.examples.length) {
      exEl.style.display = "flex";
      exEl.innerHTML = r.examples
        .slice(0, 3)
        .map(
          (ex) =>
            `<div class="example-item"><div class="example-src">${esc(ex.source)}</div>${ex.target ? `<div class="example-tgt">${esc(ex.target)}</div>` : ""}</div>`
        )
        .join("");
    }
    reorderResultCards();
    scheduleFitWindow();
  }

  async function doTranslate(bypassCache = false) {
    const text = srcEl.value.trim();
    if (!text) return;
    if (historyOpen) setHistoryOpen(false);
    try {
      const meta = await invoke("start_translate", {
        text,
        fromLang: fromEl.value,
        toLang: toEl.value,
        bypassCache,
        aiMode: aiModeEl.value || "translate",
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

      resultsEl.innerHTML = "";
      cardMap.clear();
      if (!meta.services.length) {
        resultsEl.innerHTML = `<div class="muted" style="padding:12px;">没有启用的翻译服务，请在设置中启用。</div>`;
        return;
      }
      meta.services.forEach((svc, idx) => {
        const isManual = svc.auto_translate === false;
        const card = document.createElement("div");
        card.className = `card result-card${isManual ? " collapsed" : ""}`;
        card.dataset.orderIdx = String(idx);
        card.dataset.readyRank = isManual ? "3" : "1";
        card.dataset.collapsed = isManual ? "1" : "0";
        card.innerHTML = `
          <div class="result-head">
            <img src="${esc(svc.icon)}" onerror="this.src='icons/CustomOpenAI.png'" />
            <span class="result-title">${esc(svc.service_name)}</span>
            <span class="result-meta" data-meta>${isManual ? "" : "翻译中…"}</span>
            <span class="result-expand-hint" data-expand-hint style="display:${isManual ? "inline-flex" : "none"};">点击展开翻译 ${SVG.chevron}</span>
            <div class="result-tools">
              <button class="icon-btn" data-act="speak" title="朗读 / 停止">${SVG.volume}</button>
              <button class="icon-btn" data-act="copy" title="复制">${SVG.copy}</button>
              <button class="icon-btn" data-act="retry" title="重试">${SVG.retry}</button>
            </div>
          </div>
          <div class="phonetics-row" data-ph style="display:none;"></div>
          <div class="result-body" data-body style="display:${isManual ? "none" : "block"};"><span class="muted">…</span></div>
          <div class="parts-list" data-parts style="display:none;"></div>
          <div class="exchanges-row" data-exchanges style="display:none;"></div>
          <div class="examples-list" data-examples style="display:none;"></div>
        `;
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
            const copyVal =
              (d.translated_text || "").trim() ||
              (d.parts && d.parts.length
                ? d.parts.map((pt) => `${pt.pos ? pt.pos + " " : ""}${pt.means.join("；")}`).join("\n")
                : "");
            if (copyVal) {
              invoke("copy_text", { text: copyVal });
              btn.innerHTML = SVG.check;
              btn.style.color = "#22c55e";
              setTimeout(() => {
                btn.innerHTML = SVG.copy;
                btn.style.color = "";
              }, 1100);
            }
          } else if (act === "speak" && d?.translated_text) {
            invoke("speak_text", { text: d.translated_text, lang: d.target_lang || "zh-CN", audioUrl: null });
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
  aiModeEl.onchange = () => {
    if (srcEl.value.trim()) doTranslate();
  };
  historyBtn.onclick = () => setHistoryOpen(!historyOpen);
  document.getElementById("btn-unwrap").onclick = () => {
    const raw = srcEl.value;
    if (!raw.trim()) return;
    const cleaned = raw
      .replace(/\r\n/g, "\n")
      .replace(/([A-Za-z])-\n([a-z])/g, "$1$2")
      .replace(/([^\n])\n(?!\n|[-*•·]\s|\d{1,3}[.)]\s)/g, "$1 ");
    srcEl.value = cleaned.replace(/[ \t]{2,}/g, " ").trim();
    autoFitInput();
    doTranslate();
  };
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
  document.getElementById("btn-speak-src").onclick = () =>
    invoke("speak_text", { text: srcEl.value, lang: detectedLang, audioUrl: null });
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
