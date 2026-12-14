import { invoke, listen, SVG, esc, DEFAULT_PROMPT_HINT } from "./shared.js";

export async function mountSettings() {
  const [cfg, appVersion, justUpdated, catalogList, resolvedIcons, initialLogInfo, canReauthScreencast] =
    await Promise.all([
      invoke("get_config"),
      invoke("get_app_version").catch(() => ""),
      invoke("take_just_updated").catch(() => null),
      invoke("get_service_catalog").catch(() => []),
      invoke("resolve_service_icons").catch(() => ({})),
      invoke("get_log_info").catch(() => ({ path: "", size_bytes: 0 })),
      invoke("can_reauth_screencast").catch(() => false),
    ]);

  const catalogMap = new Map((catalogList || []).map((m) => [m.id, m]));
  const iconDisplayMap = { ...(resolvedIcons || {}) };
  let logInfo = initialLogInfo || { path: "", size_bytes: 0 };

  let tab = justUpdated ? "network" : "general";
  let selectedSvc = cfg.service_order[0] || "youdao";
  let saveTimer = null;
  let checkingUpdate = false;
  let applyingUpdate = false;
  let availableUpdate = null;
  let updateMsg = justUpdated ? `✓ 已成功更新至 v${justUpdated}` : "";
  let updateMsgColor = justUpdated ? "#22c55e" : "";
  let logMsg = "";
  let saveStatusText = "所有更改自动保存并即时生效";
  let saveStatusColor = "";
  let lastSavedHotkeys = { ...(cfg.hotkeys || {}) };
  let runningApps = [];
  let runningAppsLoaded = false;
  let vocabItems = [];
  let historyItems = [];
  let vocabSubTab = "vocab";
  let vocabSearch = "";
  let vocabMsg = "";
  let reviewQueue = [];
  let reviewTotal = 0;
  let reviewMastered = 0;
  let reviewAgainCount = 0;
  let reviewWeakWords = new Set();
  let reviewRevealed = false;
  let reviewScope = "all"; // "all" | "unmastered"
  let reviewOrder = "weakest"; // "weakest" | "random"
  let reviewMode = "en2zh"; // "en2zh" | "zh2en"
  let reviewAutoSpeak = (() => {
    try {
      return localStorage.getItem("hd_review_auto_speak") !== "0";
    } catch {
      return true;
    }
  })();
  const root = document.getElementById("app");

  // Disable useless default browser right-click menu in settings except inside editable inputs or text selections
  window.addEventListener("contextmenu", (ev) => {
    const target = ev.target;
    if (
      target instanceof Element &&
      target.closest("input:not([readonly]):not([type='checkbox']):not([type='range']), textarea")
    ) {
      return;
    }
    const sel = window.getSelection?.()?.toString?.() || "";
    if (sel.trim().length > 0) return;
    ev.preventDefault();
  });

  function speakReviewCard(card) {
    if (!card || !card.word) return;
    invoke("speak_text", { text: card.word, lang: card.lang || "en", audioUrl: null }).catch(() => {});
  }

  function startReviewSession(onlyWeakSet = null) {
    let pool = [...vocabItems];
    if (onlyWeakSet && onlyWeakSet.size > 0) {
      pool = pool.filter((v) => onlyWeakSet.has((v.word || "").toLowerCase()));
    } else if (reviewScope === "unmastered") {
      pool = pool.filter((v) => (v.review_count || 0) < 3);
    }
    if (reviewOrder === "random") {
      for (let i = pool.length - 1; i > 0; i -= 1) {
        const j = Math.floor(Math.random() * (i + 1));
        [pool[i], pool[j]] = [pool[j], pool[i]];
      }
    } else {
      pool.sort(
        (a, b) => (a.review_count || 0) - (b.review_count || 0) || (a.updated_at || 0) - (b.updated_at || 0)
      );
    }
    reviewQueue = pool;
    reviewTotal = reviewQueue.length;
    reviewMastered = 0;
    reviewAgainCount = 0;
    reviewWeakWords = new Set();
    reviewRevealed = false;
  }

  function revealReviewCard() {
    const cur = reviewQueue[0];
    if (!cur) return;
    if (!reviewRevealed) {
      reviewRevealed = true;
      render();
      if (reviewAutoSpeak) speakReviewCard(cur);
    } else {
      speakReviewCard(cur);
    }
  }

  function markReviewAgain() {
    const cur = reviewQueue.shift();
    if (!cur) return;
    reviewAgainCount += 1;
    reviewWeakWords.add((cur.word || "").toLowerCase());
    const insertAt = Math.min(reviewQueue.length, 3);
    reviewQueue.splice(insertAt, 0, cur);
    reviewRevealed = false;
    render();
  }

  function markReviewKnow() {
    const cur = reviewQueue.shift();
    if (!cur) return;
    reviewMastered += 1;
    reviewRevealed = false;
    render();
    invoke("bump_vocab_review", { word: cur.word })
      .then((list) => {
        if (Array.isArray(list)) vocabItems = list;
      })
      .catch(() => {});
  }

  function skipReviewCard() {
    if (reviewQueue.length <= 1) return;
    const cur = reviewQueue.shift();
    if (cur) reviewQueue.push(cur);
    reviewRevealed = false;
    render();
  }

  function refreshVocabData() {
    Promise.all([
      invoke("get_vocab").catch(() => []),
      invoke("get_query_history").catch(() => []),
    ]).then(([v, h]) => {
      const prevKeys = new Set(vocabItems.map((x) => (x.word || "").toLowerCase()));
      vocabItems = Array.isArray(v) ? v : [];
      historyItems = Array.isArray(h) ? h : [];

      // Keep an active review session in sync with external additions/deletions
      if (reviewTotal > 0 || reviewQueue.length > 0) {
        const latestMap = new Map(vocabItems.map((x) => [(x.word || "").toLowerCase(), x]));
        const nextQueue = [];
        const queuedKeys = new Set();
        for (const item of reviewQueue) {
          const k = (item.word || "").toLowerCase();
          const fresh = latestMap.get(k);
          if (fresh) {
            nextQueue.push(fresh);
            queuedKeys.add(k);
          }
        }
        // Append newly added vocab items to the active queue if they match current scope
        for (const item of vocabItems) {
          const k = (item.word || "").toLowerCase();
          if (!prevKeys.has(k) && !queuedKeys.has(k)) {
            if (reviewScope !== "unmastered" || (item.review_count || 0) < 3) {
              nextQueue.push(item);
              reviewTotal += 1;
            }
          }
        }
        reviewQueue = nextQueue;
        if (reviewTotal < reviewMastered + reviewQueue.length) {
          reviewTotal = reviewMastered + reviewQueue.length;
        }
      } else if (vocabSubTab === "review" && vocabItems.length > 0) {
        startReviewSession();
      }

      if (tab === "vocab") {
        const searchFocused = document.activeElement?.id === "vb-search";
        const selPos = searchFocused ? document.activeElement.selectionStart : null;
        render();
        if (searchFocused) {
          const inp = document.getElementById("vb-search");
          if (inp) {
            inp.focus();
            if (typeof selPos === "number") inp.setSelectionRange(selPos, selPos);
          }
        }
      }
    });
  }

  refreshVocabData();
  listen("vocab-updated", () => refreshVocabData());
  listen("history-updated", () => refreshVocabData());
  window.addEventListener("focus", () => {
    if (tab === "vocab") refreshVocabData();
  });

  window.addEventListener("keydown", (ev) => {
    if (tab !== "vocab" || vocabSubTab !== "review" || !reviewQueue.length) return;
    const tag = document.activeElement?.tagName;
    if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") return;
    if (ev.key === " " || ev.code === "Space") {
      ev.preventDefault();
      revealReviewCard();
    } else if (ev.key === "r" || ev.key === "R") {
      ev.preventDefault();
      speakReviewCard(reviewQueue[0]);
    } else if (ev.key === "s" || ev.key === "S") {
      ev.preventDefault();
      skipReviewCard();
    } else if (reviewRevealed && (ev.key === "1" || ev.key === "ArrowLeft")) {
      ev.preventDefault();
      markReviewAgain();
    } else if (reviewRevealed && (ev.key === "2" || ev.key === "ArrowRight" || ev.key === "Enter")) {
      ev.preventDefault();
      markReviewKnow();
    }
  });

  function refreshRunningApps() {
    invoke("list_running_apps")
      .then((apps) => {
        runningApps = Array.isArray(apps) ? apps : [];
        runningAppsLoaded = true;
        if (tab === "capture") render();
      })
      .catch(() => {
        runningAppsLoaded = true;
      });
  }

  listen("updated-notice", (e) => {
    const ver = e.payload || appVersion;
    tab = "network";
    availableUpdate = null;
    updateMsg = `✓ 已成功更新至 v${ver}`;
    updateMsgColor = "#22c55e";
    render();
  });

  function svcIcon(sid) {
    if (iconDisplayMap[sid]) return iconDisplayMap[sid];
    const meta = catalogMap.get(sid);
    if (meta && meta.icon) return meta.icon;
    return "icons/CustomOpenAI.png";
  }

  function applySaveStatusEl() {
    const st = document.getElementById("save-status");
    if (!st) return;
    st.style.color = saveStatusColor;
    st.textContent = saveStatusText;
  }

  async function persistNow() {
    try {
      const res = await invoke("save_config", { newCfg: cfg });
      if (!res.ok) {
        // Revert conflicting hotkeys back to last valid state so unrelated settings can still save
        cfg.hotkeys = { ...lastSavedHotkeys };
        saveStatusColor = "var(--danger)";
        saveStatusText = "快捷键冲突（已恢复原快捷键）：" + res.conflicts.join("；");
        if (tab === "hotkeys") render();
        else applySaveStatusEl();
      } else {
        lastSavedHotkeys = { ...(cfg.hotkeys || {}) };
        saveStatusColor = "var(--success, #16a34a)";
        saveStatusText = "✓ 已自动保存并生效";
        applySaveStatusEl();
      }
    } catch (err) {
      saveStatusColor = "var(--danger)";
      saveStatusText = "保存失败：" + String(err);
      applySaveStatusEl();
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
      const fetched = await invoke("fetch_service_icon", {
        endpoint: s.endpoint.trim(),
        name: s.name || "",
      });
      if (fetched && fetched.stored && cfg.services[sid]) {
        cfg.services[sid].icon_url = fetched.stored;
        iconDisplayMap[sid] = fetched.display || fetched.stored;
        autoSave(true);
        // Update matching <img> elements in-place without wiping test output via full render()
        if (tab === "services") {
          const itemImg = root.querySelector(`.svc-item[data-sid="${CSS.escape(sid)}"] img`);
          if (itemImg) itemImg.src = iconDisplayMap[sid];
          if (sid === selectedSvc) {
            const detailImg = root.querySelector(".svc-detail img[data-fallback-icon]");
            if (detailImg) detailImg.src = iconDisplayMap[sid];
          }
        }
        if (showFeedback) {
          const out2 = document.getElementById("svc-test-out");
          if (out2) {
            out2.style.color = "var(--success, #15803d)";
            out2.textContent = "✓ 已获取并缓存图标";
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

  const NAV_ICONS = {
    general: SVG.settings,
    services: `<svg viewBox="0 0 24 24"><path d="m5 8 6 6"/><path d="m4 14 6-6 2-3"/><path d="M2 5h12"/><path d="M7 2h1"/><path d="m22 22-5-10-5 10"/><path d="M14 18h6"/></svg>`,
    capture: `<svg viewBox="0 0 24 24"><path d="M3 7V5a2 2 0 0 1 2-2h2"/><path d="M17 3h2a2 2 0 0 1 2 2v2"/><path d="M21 17v2a2 2 0 0 1-2 2h-2"/><path d="M7 21H5a2 2 0 0 1-2-2v-2"/><circle cx="12" cy="12" r="2"/></svg>`,
    hotkeys: `<svg viewBox="0 0 24 24"><rect x="2" y="4" width="20" height="16" rx="2"/><path d="M6 8h.01"/><path d="M10 8h.01"/><path d="M14 8h.01"/><path d="M18 8h.01"/><path d="M8 12h.01"/><path d="M12 12h.01"/><path d="M16 12h.01"/><path d="M7 16h10"/></svg>`,
    vocab: SVG.book,
    network: `<svg viewBox="0 0 24 24"><circle cx="12" cy="12" r="10"/><path d="M2 12h20"/><path d="M12 2a15.3 15.3 0 0 1 4 10 15.3 15.3 0 0 1-4 10 15.3 15.3 0 0 1-4-10 15.3 15.3 0 0 1 4-10z"/></svg>`,
  };

  function getSelectionMode() {
    if (["hotkey", "popup", "both", "none"].includes(cfg.selection_trigger_mode)) {
      return cfg.selection_trigger_mode;
    }
    return cfg.enable_mouse_selection_popup ? "both" : "hotkey";
  }

  function setRecording(flag) {
    invoke("set_hotkey_recording", { recording: !!flag }).catch(() => {});
  }

  window.addEventListener("blur", () => setRecording(false));

  function modKeyName(ev) {
    if (ev.key === "Control") return "Ctrl";
    if (ev.key === "Alt") return "Alt";
    if (ev.key === "Shift") return "Shift";
    if (ev.key === "Meta") return "Super";
    return null;
  }

  function formatKeyEvent(ev) {
    const modOnly = new Set(["Control", "Shift", "Alt", "Meta"]);
    if (modOnly.has(ev.key)) return null;
    let main = "";
    const code = ev.code || "";
    if (/^Key[A-Z]$/.test(code)) {
      main = code.slice(3);
    } else if (/^Digit[0-9]$/.test(code)) {
      main = code.slice(5);
    } else if (/^F([1-9]|1[0-2])$/.test(code)) {
      main = code;
    } else if (code === "Space") {
      main = "Space";
    } else if (code === "Tab") {
      main = "Tab";
    } else if (code === "Enter") {
      main = "Enter";
    } else if (/^[a-zA-Z0-9]$/.test(ev.key)) {
      main = ev.key.toUpperCase();
    } else {
      return null;
    }
    const parts = [];
    if (ev.ctrlKey) parts.push("Ctrl");
    if (ev.altKey) parts.push("Alt");
    if (ev.shiftKey) parts.push("Shift");
    if (ev.metaKey) parts.push("Super");
    // Require at least one modifier for non-function keys to avoid blocking normal typing
    if (parts.length === 0 && !/^F([1-9]|1[0-2])$/.test(main)) {
      return null;
    }
    parts.push(main);
    return parts.join("+");
  }

  function bindHotkeyRecorders(container) {
    container.querySelectorAll("input[data-hk]").forEach((el) => {
      const hkKey = el.dataset.hk;
      const allowSingleMod = hkKey === "translate_selection";
      let pendingSingleMod = null;

      el.addEventListener("focus", () => {
        pendingSingleMod = null;
        setRecording(true);
        el.classList.add("recording");
        el.value = "";
        el.placeholder = allowSingleMod
          ? "请按下单键(如 Ctrl)或组合键 (Esc 取消)"
          : "请按下快捷键 (Esc 取消)";
      });
      el.addEventListener("blur", () => {
        pendingSingleMod = null;
        setRecording(false);
        el.classList.remove("recording");
        el.placeholder = "点击录入快捷键";
        el.value = cfg.hotkeys[hkKey] || "";
      });
      el.addEventListener("keydown", (ev) => {
        ev.preventDefault();
        ev.stopPropagation();
        if (ev.key === "Escape") {
          pendingSingleMod = null;
          el.blur();
          return;
        }
        if ((ev.key === "Backspace" || ev.key === "Delete") && !ev.ctrlKey && !ev.altKey && !ev.shiftKey && !ev.metaKey) {
          pendingSingleMod = null;
          cfg.hotkeys[hkKey] = "";
          el.value = "";
          autoSave(true);
          el.blur();
          return;
        }
        const mName = modKeyName(ev);
        if (mName) {
          if (allowSingleMod) {
            const activeCount = [ev.ctrlKey, ev.altKey, ev.shiftKey, ev.metaKey].filter(Boolean).length;
            if (activeCount === 1) {
              pendingSingleMod = mName;
              el.value = `${mName}（松开确认，或继续按键组合）`;
            } else {
              pendingSingleMod = null;
              el.value = "";
            }
          }
          return;
        }
        pendingSingleMod = null;
        const spec = formatKeyEvent(ev);
        if (spec) {
          cfg.hotkeys[hkKey] = spec;
          el.value = spec;
          autoSave(true);
          el.blur();
        }
      });
      el.addEventListener("keyup", (ev) => {
        if (!allowSingleMod || !pendingSingleMod) return;
        const mName = modKeyName(ev);
        if (mName && mName === pendingSingleMod) {
          ev.preventDefault();
          ev.stopPropagation();
          const chosen = pendingSingleMod;
          pendingSingleMod = null;
          cfg.hotkeys[hkKey] = chosen;
          el.value = chosen;
          autoSave(true);
          el.blur();
        }
      });
    });
    container.querySelectorAll("button[data-hk-clear]").forEach((btn) => {
      btn.onclick = () => {
        const hkKey = btn.dataset.hkClear;
        cfg.hotkeys[hkKey] = "";
        const inp = container.querySelector(`input[data-hk="${hkKey}"]`);
        if (inp) inp.value = "";
        autoSave(true);
      };
    });
  }

  function renderHotkeyRow(k, lbl, extraHint = "") {
    return `
      <div class="form-row">
        <span class="form-label">${lbl}</span>
        <div class="hk-box">
          <input class="text-input hk-input" data-hk="${k}" value="${esc(cfg.hotkeys[k] || "")}" readonly placeholder="点击录入快捷键" title="点击后直接按下组合键录入，按 Backspace 清空" />
          <button type="button" class="hk-clear" data-hk-clear="${k}" title="清空快捷键">×</button>
        </div>
      </div>
      ${extraHint}
    `;
  }

  let lastRenderedTab = tab;

  function render() {
    const sameTab = lastRenderedTab === tab;
    const prevPaneScroll = sameTab ? document.getElementById("pane")?.scrollTop || 0 : 0;
    const prevSvcListScroll = sameTab ? root.querySelector(".svc-list")?.scrollTop || 0 : 0;
    const prevSvcDetailScroll = sameTab ? root.querySelector(".svc-detail")?.scrollTop || 0 : 0;
    lastRenderedTab = tab;

    root.innerHTML = `
      <div class="settings-wrap">
        <div class="settings-body">
          <div class="settings-nav">
            <button class="nav-item ${tab === "general" ? "active" : ""}" data-tab="general">${NAV_ICONS.general}<span>常规</span></button>
            <button class="nav-item ${tab === "services" ? "active" : ""}" data-tab="services">${NAV_ICONS.services}<span>翻译服务</span></button>
            <button class="nav-item ${tab === "capture" ? "active" : ""}" data-tab="capture">${NAV_ICONS.capture}<span>取词设置</span></button>
            <button class="nav-item ${tab === "hotkeys" ? "active" : ""}" data-tab="hotkeys">${NAV_ICONS.hotkeys}<span>快捷键</span></button>
            <button class="nav-item ${tab === "vocab" ? "active" : ""}" data-tab="vocab">${NAV_ICONS.vocab}<span>生词与历史</span></button>
            <button class="nav-item ${tab === "network" ? "active" : ""}" data-tab="network">${NAV_ICONS.network}<span>网络与关于</span></button>
          </div>
          <div class="settings-pane" id="pane"></div>
        </div>
        <div class="settings-footer">
          <span class="muted" id="save-status" role="status" aria-live="polite" style="color:${esc(saveStatusColor)};">${esc(saveStatusText)}</span>
        </div>
      </div>
    `;

    root.querySelectorAll(".nav-item").forEach((b) => {
      b.onclick = () => {
        setRecording(false);
        tab = b.dataset.tab;
        if (tab === "vocab") {
          refreshVocabData();
        }
        render();
      };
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
          <label class="check-row"><input type="checkbox" id="s-follow-cursor" ${cfg.mini_follow_cursor ? "checked" : ""} /> 翻译窗口弹出时跟随鼠标位置</label>
          <label class="check-row"><input type="checkbox" id="s-stop-tts" ${cfg.stop_tts_on_hide !== false ? "checked" : ""} /> 窗口失焦或关闭时自动停止朗读</label>
        </div>

        <div class="settings-section">
          <div class="section-title">文本处理与结果显示</div>
          <label class="check-row"><input type="checkbox" id="s-unwrap" ${cfg.auto_remove_line_breaks ? "checked" : ""} /> PDF 自动去除句中断行</label>
          <label class="check-row"><input type="checkbox" id="s-split-id" ${cfg.auto_split_code_identifier !== false ? "checked" : ""} /> 自动拆分代码标识符（camelCase / snake_case）</label>
          <label class="check-row"><input type="checkbox" id="s-auto-copy" ${cfg.auto_copy_translation ? "checked" : ""} /> 翻译完成后自动复制首个译文</label>
          <label class="check-row"><input type="checkbox" id="s-hide-failed" ${cfg.hide_failed_services ? "checked" : ""} /> 自动隐藏出错或未收录词条的服务</label>
          <label class="check-row"><input type="checkbox" id="s-prio-ready" ${cfg.prioritize_ready_results ? "checked" : ""} /> 优先展示先返回的结果</label>
        </div>
      `;
      document.getElementById("s-theme").onchange = (e) => {
        cfg.theme = e.target.value;
        autoSave(true);
      };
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
      document.getElementById("s-autostart").onchange = (e) => {
        cfg.auto_start = e.target.checked;
        autoSave(true);
      };
      document.getElementById("s-hidden").onchange = (e) => {
        cfg.start_hidden = e.target.checked;
        autoSave(true);
      };
      document.getElementById("s-auto-hide").onchange = (e) => {
        cfg.mini_auto_hide = e.target.checked;
        autoSave(true);
      };
      document.getElementById("s-follow-cursor").onchange = (e) => {
        cfg.mini_follow_cursor = e.target.checked;
        autoSave(true);
      };
      document.getElementById("s-stop-tts").onchange = (e) => {
        cfg.stop_tts_on_hide = e.target.checked;
        autoSave(true);
      };
      document.getElementById("s-unwrap").onchange = (e) => {
        cfg.auto_remove_line_breaks = e.target.checked;
        autoSave(true);
      };
      document.getElementById("s-split-id").onchange = (e) => {
        cfg.auto_split_code_identifier = e.target.checked;
        autoSave(true);
      };
      document.getElementById("s-auto-copy").onchange = (e) => {
        cfg.auto_copy_translation = e.target.checked;
        autoSave(true);
      };
      document.getElementById("s-hide-failed").onchange = (e) => {
        cfg.hide_failed_services = e.target.checked;
        autoSave(true);
      };
      document.getElementById("s-prio-ready").onchange = (e) => {
        cfg.prioritize_ready_results = e.target.checked;
        autoSave(true);
      };
    } else if (tab === "services") {
      const scfg = cfg.services[selectedSvc] || {};
      const meta = catalogMap.get(selectedSvc);
      const isBuiltin = !!scfg.builtin;
      const isAi = (meta && meta.is_ai) || !isBuiltin;
      const isDeepL = selectedSvc === "deepl";
      const isBing = selectedSvc === "bing" || selectedSvc === "bing_dict";

      const listHtml = cfg.service_order
        .map((sid) => {
          const s = cfg.services[sid] || {};
          const ic = svcIcon(sid);
          return `
            <div class="svc-item ${sid === selectedSvc ? "active" : ""}" data-sid="${esc(sid)}" role="button" tabindex="0" title="按住上下拖动可调整翻译显示与取词优先级顺序">
              <span class="svc-grip">⋮⋮</span>
              <img src="${esc(ic)}" data-fallback-icon="1" draggable="false" />
              <span class="svc-item-name">${esc(s.name || sid)}</span>
              <span class="svc-dot ${s.enabled ? (s.auto_translate === false ? "manual" : "on") : ""}" title="${s.enabled ? (s.auto_translate === false ? "已启用（点击展开再翻译）" : "已启用（自动翻译）") : "未启用"}"></span>
            </div>
          `;
        })
        .join("");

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
                <img src="${esc(svcIcon(selectedSvc))}" data-fallback-icon="1" style="width:20px;height:20px;border-radius:4px;object-fit:contain;" />
                <span style="font-weight:700;font-size:var(--fs-lg);">${esc(scfg.name || selectedSvc)}</span>
              </div>
              <label class="check-row"><input type="checkbox" id="svc-en" ${scfg.enabled ? "checked" : ""} /> 启用此服务</label>
              <div class="sub-group ${scfg.enabled ? "" : "is-disabled"}" style="gap:7px;">
                <label class="check-row"><input type="checkbox" id="svc-auto" ${scfg.auto_translate !== false ? "checked" : ""} /> 自动翻译（关闭后折叠显示，点击卡片再触发翻译）</label>
                <div class="check-inline-group">
                  <label class="check-row"><input type="checkbox" id="svc-word" ${scfg.query_word !== false ? "checked" : ""} /> 单词查询</label>
                  <label class="check-row"><input type="checkbox" id="svc-sent" ${scfg.query_sentence !== false ? "checked" : ""} /> 句子 / 段落翻译</label>
                </div>
              </div>
              ${meta && meta.description ? `<div class="muted">${esc(meta.description)}</div>` : ""}
              ${
                isDeepL
                  ? `
                <div class="form-row"><span class="form-label">Auth Key</span><input class="text-input" type="password" id="svc-key" value="${esc(scfg.api_key)}" placeholder="DeepL Auth Key（使用自建 DeepLX 可留空）" /></div>
                <div class="form-row"><span class="form-label">接口地址</span><input class="text-input" id="svc-ep" value="${esc(scfg.endpoint)}" placeholder="留空自动识别官方 Free/Pro，或填 DeepLX 地址" /></div>
              `
                  : isBing
                    ? `
                <div class="form-row">
                  <span class="form-label">线路域名</span>
                  <select class="select" id="svc-bing-host">
                    <option value="" ${!scfg.endpoint ? "selected" : ""}>自动（失败时自动切换）</option>
                    <option value="cn.bing.com" ${scfg.endpoint === "cn.bing.com" ? "selected" : ""}>cn.bing.com（国内直连推荐）</option>
                    <option value="www.bing.com" ${scfg.endpoint === "www.bing.com" ? "selected" : ""}>www.bing.com（海外 / 代理推荐）</option>
                  </select>
                </div>
              `
                    : isAi
                      ? `
                ${!isBuiltin ? `<div class="form-row"><span class="form-label">名称</span><input class="text-input" id="svc-name" value="${esc(scfg.name)}" placeholder="例如 Groq / Kimi / 智谱 / OpenRouter" /></div>` : ""}
                <div class="form-row"><span class="form-label">接口地址</span><input class="text-input" id="svc-ep" value="${esc(scfg.endpoint)}" placeholder="https://api.openai.com/v1/chat/completions" /></div>
                <div class="form-row"><span class="form-label">API Key</span><input class="text-input" type="password" id="svc-key" value="${esc(scfg.api_key)}" placeholder="${selectedSvc === "ollama" ? "本地服务可留空" : "填入 API Key"}" /></div>
                <div class="form-row"><span class="form-label">模型</span><input class="text-input" id="svc-model" value="${esc(scfg.model)}" placeholder="gpt-4o-mini / deepseek-chat" /></div>
                <div style="display:flex;flex-direction:column;gap:4px;">
                  <span class="form-label" style="width:auto;">自定义 Prompt（可选）</span>
                  <textarea class="prompt-input" id="svc-prompt" placeholder="${esc(DEFAULT_PROMPT_HINT)}">${esc(scfg.prompt || "")}</textarea>
                </div>
              `
                      : ""
              }
              <div class="svc-action-bar">
                <button class="btn" id="svc-test">测试连接</button>
                ${!isBuiltin ? `<button class="btn" id="svc-fetch-icon">获取图标</button>` : ""}
                ${!isBuiltin ? `<button class="btn btn-danger" id="svc-del">删除</button>` : ""}
                <span class="svc-test-inline" id="svc-test-out"></span>
              </div>
            </div>
          </div>
        </div>
      `;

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
          try {
            el.releasePointerCapture(ev.pointerId);
          } catch {}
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

      document.getElementById("svc-en").onchange = (e) => {
        scfg.enabled = e.target.checked;
        render();
        autoSave(true);
      };
      document.getElementById("svc-auto").onchange = (e) => {
        scfg.auto_translate = e.target.checked;
        render();
        autoSave(true);
      };
      document.getElementById("svc-word").onchange = (e) => {
        scfg.query_word = e.target.checked;
        autoSave(true);
      };
      document.getElementById("svc-sent").onchange = (e) => {
        scfg.query_sentence = e.target.checked;
        autoSave(true);
      };
      if (isDeepL) {
        document.getElementById("svc-key").oninput = (e) => {
          scfg.api_key = e.target.value;
          autoSave(false);
        };
        document.getElementById("svc-ep").oninput = (e) => {
          scfg.endpoint = e.target.value;
          autoSave(false);
        };
      } else if (isBing) {
        document.getElementById("svc-bing-host").onchange = (e) => {
          scfg.endpoint = e.target.value;
          autoSave(true);
        };
      } else if (isAi) {
        if (!isBuiltin) {
          document.getElementById("svc-name").oninput = (e) => {
            scfg.name = e.target.value;
            autoSave(false);
          };
        }
        const epEl = document.getElementById("svc-ep");
        const initialEp = scfg.endpoint || "";
        epEl.oninput = (e) => {
          scfg.endpoint = e.target.value;
          autoSave(false);
        };
        if (!isBuiltin) {
          epEl.onblur = () => {
            if (!scfg.icon_url || (scfg.endpoint || "").trim() !== initialEp.trim()) {
              tryFetchCustomIcon(selectedSvc, false);
            }
          };
        }
        document.getElementById("svc-key").oninput = (e) => {
          scfg.api_key = e.target.value;
          autoSave(false);
        };
        document.getElementById("svc-model").oninput = (e) => {
          scfg.model = e.target.value;
          autoSave(false);
        };
        document.getElementById("svc-prompt").oninput = (e) => {
          scfg.prompt = e.target.value;
          autoSave(false);
        };
        if (!isBuiltin) {
          document.getElementById("svc-fetch-icon").onclick = () => tryFetchCustomIcon(selectedSvc, true);
          const delBtn = document.getElementById("svc-del");
          let delArmed = false;
          let delTimer = null;
          delBtn.onclick = () => {
            if (!delArmed) {
              delArmed = true;
              delBtn.textContent = "再次点击确认删除";
              clearTimeout(delTimer);
              delTimer = setTimeout(() => {
                delArmed = false;
                if (delBtn.isConnected) delBtn.textContent = "删除";
              }, 3000);
              return;
            }
            clearTimeout(delTimer);
            delete cfg.services[selectedSvc];
            delete iconDisplayMap[selectedSvc];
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
          auto_translate: true,
          query_word: true,
          query_sentence: true,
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
      const testBtn = document.getElementById("svc-test");
      testBtn.onclick = async () => {
        if (testBtn.disabled) return;
        const out = document.getElementById("svc-test-out");
        testBtn.disabled = true;
        out.style.color = "";
        out.textContent = "测试中…";
        out.scrollIntoView({ block: "nearest" });
        if (!isBuiltin && !scfg.icon_url && scfg.endpoint) {
          tryFetchCustomIcon(selectedSvc, false);
        }
        try {
          const r = await invoke("test_service", { serviceId: selectedSvc, scfg });
          const hasResult = Boolean(
            (r.translated_text && r.translated_text.trim()) || (r.parts && r.parts.length > 0)
          );
          if (r.error || !hasResult) {
            out.style.color = "var(--danger)";
            out.textContent = `失败：${r.error || "无有效结果"}`;
          } else {
            const preview = (r.translated_text || "").trim() || r.parts[0]?.means?.[0] || "";
            out.style.color = "var(--success, #15803d)";
            out.textContent = `✓ ${r.timing_ms}ms · hello → ${preview}`;
          }
          out.scrollIntoView({ block: "nearest" });
        } catch (err) {
          out.style.color = "var(--danger)";
          out.textContent = `失败：${err}`;
          out.scrollIntoView({ block: "nearest" });
        } finally {
          testBtn.disabled = false;
        }
      };
    } else if (tab === "capture") {
      if (!runningAppsLoaded) refreshRunningApps();
      const bl = Array.isArray(cfg.app_blacklist) ? cfg.app_blacklist : [];
      const availApps = runningApps.filter((a) => !bl.includes(a));
      const selMode = getSelectionMode();
      const popupOn = selMode === "popup" || selMode === "both";
      const hkOn = selMode === "hotkey" || selMode === "both";
      const modeDefs = [
        ["both", "图标 + 快捷键", "同时启用"],
        ["popup", "仅「译」图标", "选中即弹出"],
        ["hotkey", "仅快捷键", "选中后按键"],
        ["none", "关闭", "不启用划词"],
      ];
      const modeBadge = modeDefs.find(([k]) => k === selMode)?.[1] || "";

      pane.innerHTML = `
        <div class="settings-section">
          <div class="section-header">
            <div class="section-title">划词与双击取词</div>
            <span class="section-badge">${esc(modeBadge)}</span>
          </div>
          <div class="seg-group" id="sel-mode-group">
            ${modeDefs
              .map(
                ([k, title, sub]) => `
              <button type="button" class="seg-btn ${selMode === k ? "active" : ""}" data-sel-mode="${k}">
                <span>${title}</span>
                <span class="seg-sub">${sub}</span>
              </button>
            `
              )
              .join("")}
          </div>
          <div class="sub-group ${hkOn ? "" : "is-disabled"}">
            ${renderHotkeyRow("translate_selection", "划词翻译快捷键")}
          </div>
          <div class="sub-group ${popupOn ? "" : "is-disabled"}">
            <div class="form-row">
              <span class="form-label">「译」图标自动隐去 (ms)</span>
              <input id="hk-pop-hide" type="number" min="500" max="15000" step="200" value="${cfg.pop_auto_hide_ms || 2000}" class="text-input" />
            </div>
          </div>
          <div class="muted">划词或双击选中文字后，点击「译」图标或按下划词翻译快捷键即可翻译；快捷键支持单个修饰键（如 Ctrl / Alt / Shift）或组合键，与悬停取词触发键相同时优先响应划词翻译。</div>
        </div>

        <div class="settings-section">
          <div class="section-header">
            <div class="section-title">鼠标悬停取词 (OCR)</div>
            <span class="section-badge">${cfg.enable_hover_lookup ? "已启用" : "已关闭"}</span>
          </div>
          <label class="check-row"><input type="checkbox" id="hk-hov" ${cfg.enable_hover_lookup ? "checked" : ""} /> 启用鼠标悬停本地静默 OCR 取词</label>
          <div class="sub-group ${cfg.enable_hover_lookup ? "" : "is-disabled"}">
            <div class="form-grid-2">
              <div class="form-field">
                <span class="form-label">触发修饰键</span>
                <select id="hk-mod" class="select">
                  <option value="ctrl" ${cfg.hover_lookup_modifier === "ctrl" ? "selected" : ""}>Ctrl</option>
                  <option value="alt" ${cfg.hover_lookup_modifier === "alt" ? "selected" : ""}>Alt</option>
                  <option value="shift" ${cfg.hover_lookup_modifier === "shift" ? "selected" : ""}>Shift</option>
                  <option value="none" ${cfg.hover_lookup_modifier === "none" ? "selected" : ""}>无（仅悬停触发）</option>
                </select>
              </div>
              <div class="form-field">
                <span class="form-label">悬浮取词翻译服务</span>
                <select id="hk-svc" class="select">
                  <option value="auto" ${!cfg.hover_service || cfg.hover_service === "auto" ? "selected" : ""}>自动（首个启用）</option>
                  ${cfg.service_order
                    .map((sid) => {
                      const s = cfg.services[sid] || {};
                      return `<option value="${esc(sid)}" ${cfg.hover_service === sid ? "selected" : ""}>${esc(s.name || sid)}</option>`;
                    })
                    .join("")}
                </select>
              </div>
              <div class="form-field">
                <span class="form-label">鼠标悬停时长 (ms)</span>
                <input id="hk-delay" type="number" min="150" max="3000" step="50" value="${cfg.hover_lookup_delay_ms || 350}" class="text-input" />
              </div>
              <div class="form-field">
                <span class="form-label">悬浮卡片自动隐去 (ms)</span>
                <input id="hk-hov-hide" type="number" min="800" max="30000" step="200" value="${cfg.hover_auto_hide_ms || 3500}" class="text-input" />
              </div>
            </div>
            <label class="check-row"><input type="checkbox" id="hk-hov-spk" ${cfg.hover_auto_speak !== false ? "checked" : ""} /> 悬浮取词时自动朗读识别到的单词</label>
            <label class="check-row"><input type="checkbox" id="hk-hov-move" ${cfg.hover_hide_on_move ? "checked" : ""} /> 移动鼠标时自动隐藏悬浮窗（朝向卡片移动时保持显示）</label>
            <label class="check-row"><input type="checkbox" id="hk-hov-cache" ${cfg.keep_hover_cache ? "checked" : ""} /> 永久保留悬浮取词的单词翻译与音频缓存（不自动清理）</label>
            <label class="check-row"><input type="checkbox" id="hk-hov-spell" ${cfg.hover_spell_suggest ? "checked" : ""} /> 试验性：悬停英文词查无释义时自动请求多源拼写建议纠错（有道 / Datamuse / Bing）</label>
            <div class="muted">选择修饰键时仅单独按住且鼠标静止满该时长才触发（不误触 Ctrl+C 等组合键）；选择「无」则鼠标静止悬停即可自动取词。</div>
          </div>
          ${
            canReauthScreencast
              ? `
          <div class="form-row" style="margin-top:2px;">
            <span class="form-label">Wayland 截屏授权</span>
            <div style="display:flex;align-items:center;gap:8px;flex:1;justify-content:flex-end;">
              <button class="btn" id="hk-reauth-sc">重新授权多屏静默截屏</button>
            </div>
          </div>
          <div class="muted" id="hk-reauth-msg">新增显示器或副屏无法取词/截图时，点此重新勾选所有显示器（截屏取词后会自动释放录屏）。</div>
          `
              : ""
          }
        </div>

        <div class="settings-section">
          <div class="section-title">原地遮挡替换译文</div>
          <label class="check-row"><input type="checkbox" id="hk-ocr-overlay" ${cfg.ocr_overlay_replace ? "checked" : ""} /> 框选 OCR 翻译时直接在原位置贴片遮挡替换为译文</label>
          <label class="check-row"><input type="checkbox" id="hk-sel-overlay" ${cfg.selection_overlay_replace ? "checked" : ""} /> 划词 / 双击翻译时直接在选中文字处贴片遮挡替换为译文</label>
          <div class="muted">自动采样原区域背景色覆盖原文，悬停右上角可按住透视原文、复制、固定或打开翻译窗口；右键 / Esc / 滚轮自动收起。</div>
        </div>

        <div class="settings-section">
          <div class="section-header">
            <div class="section-title">应用黑名单</div>
            <button type="button" class="link-btn" id="hk-bl-refresh">刷新应用列表</button>
          </div>
          <div class="form-row">
            <select id="hk-bl-pick" class="select">
              <option value="">${runningAppsLoaded ? (availApps.length ? "选择运行中的应用加入黑名单…" : "暂无可添加的运行中应用") : "正在获取运行中的应用…"}</option>
              ${availApps.map((a) => `<option value="${esc(a)}">${esc(a)}</option>`).join("")}
            </select>
          </div>
          <div class="form-row">
            <input id="hk-bl-manual" class="text-input" placeholder="或手动输入程序名后回车（如 keepass、cs2）" />
            <button type="button" class="btn" id="hk-bl-add">添加</button>
          </div>
          ${
            bl.length
              ? `<div class="chip-list">${bl
                  .map(
                    (a) =>
                      `<span class="app-chip"><span>${esc(a)}</span><button type="button" data-bl-rm="${esc(a)}" title="移除">×</button></span>`
                  )
                  .join("")}</div>`
              : `<div class="muted">未添加黑名单应用（前台命中时自动暂停划词与悬停取词）。</div>`
          }
        </div>
      `;

      pane.querySelectorAll("button[data-sel-mode]").forEach((btn) => {
        btn.onclick = () => {
          const m = btn.dataset.selMode;
          cfg.selection_trigger_mode = m;
          cfg.enable_mouse_selection_popup = m === "popup" || m === "both";
          render();
          autoSave(true);
        };
      });
      bindHotkeyRecorders(pane);
      document.getElementById("hk-pop-hide").onchange = (e) => {
        const v = Number(e.target.value) || 2000;
        cfg.pop_auto_hide_ms = Math.max(500, Math.min(15000, v));
        e.target.value = String(cfg.pop_auto_hide_ms);
        autoSave(true);
      };
      document.getElementById("hk-hov").onchange = (e) => {
        cfg.enable_hover_lookup = e.target.checked;
        render();
        autoSave(true);
      };
      document.getElementById("hk-hov-spk").onchange = (e) => {
        cfg.hover_auto_speak = e.target.checked;
        autoSave(true);
      };
      document.getElementById("hk-hov-move").onchange = (e) => {
        cfg.hover_hide_on_move = e.target.checked;
        autoSave(true);
      };
      document.getElementById("hk-hov-cache").onchange = (e) => {
        cfg.keep_hover_cache = e.target.checked;
        autoSave(true);
      };
      document.getElementById("hk-hov-spell").onchange = (e) => {
        cfg.hover_spell_suggest = e.target.checked;
        autoSave(true);
      };
      document.getElementById("hk-mod").onchange = (e) => {
        cfg.hover_lookup_modifier = e.target.value;
        autoSave(true);
      };
      document.getElementById("hk-svc").onchange = (e) => {
        cfg.hover_service = e.target.value;
        autoSave(true);
      };
      document.getElementById("hk-delay").onchange = (e) => {
        const v = Number(e.target.value) || 350;
        cfg.hover_lookup_delay_ms = Math.max(150, Math.min(3000, v));
        e.target.value = String(cfg.hover_lookup_delay_ms);
        autoSave(true);
      };
      document.getElementById("hk-hov-hide").onchange = (e) => {
        const v = Number(e.target.value) || 3500;
        cfg.hover_auto_hide_ms = Math.max(800, Math.min(30000, v));
        e.target.value = String(cfg.hover_auto_hide_ms);
        autoSave(true);
      };
      document.getElementById("hk-ocr-overlay").onchange = (e) => {
        cfg.ocr_overlay_replace = e.target.checked;
        autoSave(true);
      };
      document.getElementById("hk-sel-overlay").onchange = (e) => {
        cfg.selection_overlay_replace = e.target.checked;
        autoSave(true);
      };
      const addBlacklistApp = (raw) => {
        const name = String(raw || "").trim().toLowerCase();
        if (!name) return;
        if (!Array.isArray(cfg.app_blacklist)) cfg.app_blacklist = [];
        if (!cfg.app_blacklist.includes(name)) {
          cfg.app_blacklist.push(name);
          render();
          autoSave(true);
        }
      };
      document.getElementById("hk-bl-refresh").onclick = () => {
        runningAppsLoaded = false;
        render();
        refreshRunningApps();
      };
      document.getElementById("hk-bl-pick").onchange = (e) => {
        if (e.target.value) addBlacklistApp(e.target.value);
      };
      const blManual = document.getElementById("hk-bl-manual");
      document.getElementById("hk-bl-add").onclick = () => addBlacklistApp(blManual.value);
      blManual.onkeydown = (e) => {
        if (e.isComposing || e.keyCode === 229) return;
        if (e.key === "Enter") {
          e.preventDefault();
          addBlacklistApp(blManual.value);
        }
      };
      pane.querySelectorAll("button[data-bl-rm]").forEach((btn) => {
        btn.onclick = () => {
          const target = btn.dataset.blRm;
          cfg.app_blacklist = (cfg.app_blacklist || []).filter((x) => x !== target);
          render();
          autoSave(true);
        };
      });
      const reauthBtn = document.getElementById("hk-reauth-sc");
      if (reauthBtn) {
        reauthBtn.onclick = async () => {
          const msgEl = document.getElementById("hk-reauth-msg");
          reauthBtn.disabled = true;
          if (msgEl) {
            msgEl.style.color = "";
            msgEl.textContent = "请在系统弹窗中同时勾选所有显示器并点击共享…";
          }
          try {
            await invoke("authorize_screencast");
            if (msgEl) {
              msgEl.style.color = "#22c55e";
              msgEl.textContent = "✓ 多屏静默截屏授权成功（已自动释放闲置录屏）";
            }
          } catch (err) {
            if (msgEl) {
              msgEl.style.color = "var(--danger)";
              msgEl.textContent = `授权未完成：${err}`;
            }
          } finally {
            reauthBtn.disabled = false;
          }
        };
      }
    } else if (tab === "hotkeys") {
      const selMode = getSelectionMode();
      const selHkOn = selMode === "hotkey" || selMode === "both";
      const hkDefs = [
        ["toggle_mini", "显示 / 隐藏翻译窗口"],
        ["translate_selection", "划词与双击翻译"],
        ["ocr_translate", "OCR 截图翻译"],
        ["ocr_silent", "静默 OCR 仅复制"],
      ];
      pane.innerHTML = `
        <div class="settings-section">
          <div class="section-header">
            <div class="section-title">全局快捷键</div>
            <button type="button" class="link-btn" id="hk-reset-defaults">恢复推荐预设</button>
          </div>
          ${hkDefs
            .map(([k, lbl]) => {
              const extra =
                k === "translate_selection" && !selHkOn
                  ? `<div class="muted">当前划词触发方式未启用快捷键，可前往 <button type="button" class="link-btn" id="jump-capture">取词设置</button> 开启。</div>`
                  : "";
              return renderHotkeyRow(k, lbl, extra);
            })
            .join("")}
          <div class="muted">点击输入框按键录入（录入时自动暂停取词）；「划词与双击翻译」支持单修饰键（如 Ctrl）。</div>
        </div>
      `;
      bindHotkeyRecorders(pane);
      document.getElementById("hk-reset-defaults").onclick = () => {
        cfg.hotkeys = {
          toggle_mini: "Ctrl+Alt+N",
          translate_selection: "Ctrl",
          ocr_translate: "Ctrl+Shift+Z",
          ocr_silent: "Ctrl+Alt+Z",
        };
        render();
        autoSave(true);
      };
      const jumpBtn = document.getElementById("jump-capture");
      if (jumpBtn) {
        jumpBtn.onclick = () => {
          tab = "capture";
          render();
        };
      }
    } else if (tab === "network") {
      const kb = logInfo.size_bytes ? `${Math.max(1, Math.round(logInfo.size_bytes / 1024))} KB` : "0 KB";
      pane.innerHTML = `
        <div class="settings-section">
          <div class="section-title">网络代理</div>
          <div class="form-row">
            <span class="form-label">代理模式</span>
            <select id="s-proxy-mode" class="select">
              <option value="system" ${!cfg.proxy_mode || cfg.proxy_mode === "system" ? "selected" : ""}>跟随系统代理（默认）</option>
              <option value="custom" ${cfg.proxy_mode === "custom" ? "selected" : ""}>自定义代理</option>
              <option value="none" ${cfg.proxy_mode === "none" ? "selected" : ""}>直连（不使用代理）</option>
            </select>
          </div>
          ${
            cfg.proxy_mode === "custom"
              ? `
          <div class="form-row">
            <span class="form-label">代理地址</span>
            <input id="s-proxy-url" class="text-input" value="${esc(cfg.proxy_url || "")}" placeholder="http://127.0.0.1:7890 或 socks5://127.0.0.1:1080" />
          </div>
          `
              : ""
          }
          <div class="muted">翻译请求、图标获取与应用更新均会自动使用此处配置的代理。</div>
        </div>

        <div class="settings-section">
          <div class="section-title">版本与更新</div>
          <div class="form-row">
            <span class="form-label">当前版本</span>
            <div style="display:flex;align-items:center;gap:8px;flex:1;justify-content:flex-end;flex-wrap:wrap;">
              <span style="font-weight:600;">${appVersion ? `v${esc(appVersion)}` : "未知"}</span>
              <button class="btn" id="s-check-btn" ${checkingUpdate || applyingUpdate ? "disabled" : ""}>${checkingUpdate ? "检查中…" : "检查更新"}</button>
              ${availableUpdate ? `<button class="btn btn-primary" id="s-apply-btn" ${applyingUpdate ? "disabled" : ""}>${applyingUpdate ? "下载更新中…" : `一键更新到 v${esc(availableUpdate.latest_version)}`}</button>` : ""}
            </div>
          </div>
          ${updateMsg ? `<div class="muted" style="${updateMsgColor ? `color:${updateMsgColor};font-weight:500;` : ""}">${esc(updateMsg)}</div>` : ""}
          <label class="check-row"><input type="checkbox" id="s-auto-update" ${cfg.auto_update ? "checked" : ""} /> 启动时自动检查并静默更新</label>
        </div>

        <div class="settings-section">
          <div class="section-title">诊断日志</div>
          <label class="check-row"><input type="checkbox" id="s-debug-log" ${cfg.enable_debug_log ? "checked" : ""} /> 启用本地诊断日志</label>
          <div class="form-row">
            <span class="muted" style="flex:1;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;" title="${esc(logInfo.path)}">${esc(logInfo.path)} (${kb})</span>
            <button class="btn" id="s-copy-log-path">复制路径</button>
            <button class="btn" id="s-clear-log">清空</button>
          </div>
          ${logMsg ? `<div class="muted">${esc(logMsg)}</div>` : ""}
        </div>
      `;
      document.getElementById("s-proxy-mode").onchange = (e) => {
        cfg.proxy_mode = e.target.value;
        render();
        autoSave(true);
      };
      const proxyUrlEl = document.getElementById("s-proxy-url");
      if (proxyUrlEl) {
        proxyUrlEl.oninput = (e) => {
          cfg.proxy_url = e.target.value.trim();
          autoSave(false);
        };
      }
      document.getElementById("s-auto-update").onchange = (e) => {
        cfg.auto_update = e.target.checked;
        autoSave(true);
      };
      document.getElementById("s-debug-log").onchange = (e) => {
        cfg.enable_debug_log = e.target.checked;
        autoSave(true);
      };
      document.getElementById("s-copy-log-path").onclick = () => {
        if (logInfo.path) {
          invoke("copy_text", { text: logInfo.path });
          logMsg = "✓ 已复制日志文件路径";
          render();
        }
      };
      document.getElementById("s-clear-log").onclick = async () => {
        try {
          await invoke("clear_log");
          logInfo = await invoke("get_log_info").catch(() => ({ ...logInfo, size_bytes: 0 }));
          logMsg = "✓ 已清空诊断日志";
        } catch (err) {
          logMsg = String(err || "清空失败");
        }
        render();
      };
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
          updateMsg = `正在下载 v${availableUpdate?.latest_version || ""} 并校验替换…`;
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
    } else if (tab === "vocab") {
      const q = vocabSearch.trim().toLowerCase();
      const filteredVocab = vocabItems.filter(
        (v) =>
          !q ||
          (v.word || "").toLowerCase().includes(q) ||
          (v.meaning || "").toLowerCase().includes(q)
      );
      const filteredHistory = historyItems.filter(
        (h) =>
          !q ||
          (h.text || "").toLowerCase().includes(q) ||
          (h.summary || "").toLowerCase().includes(q)
      );

      const curCard = vocabSubTab === "review" ? reviewQueue[0] || null : null;
      const unmasteredCount = vocabItems.filter((v) => (v.review_count || 0) < 3).length;
      const progressPct = reviewTotal > 0 ? Math.min(100, Math.round((reviewMastered / reviewTotal) * 100)) : 0;
      const reviewControlsHtml = `
        <div class="flashcard-toolbar">
          <select id="vb-rev-scope" class="select select-compact" title="复习范围">
            <option value="all" ${reviewScope === "all" ? "selected" : ""}>全部生词 (${vocabItems.length})</option>
            <option value="unmastered" ${reviewScope === "unmastered" ? "selected" : ""}>未熟练 &lt;3次 (${unmasteredCount})</option>
          </select>
          <select id="vb-rev-order" class="select select-compact" title="出题顺序">
            <option value="weakest" ${reviewOrder === "weakest" ? "selected" : ""}>薄弱优先</option>
            <option value="random" ${reviewOrder === "random" ? "selected" : ""}>随机乱序</option>
          </select>
          <select id="vb-rev-mode" class="select select-compact" title="记忆方向">
            <option value="en2zh" ${reviewMode === "en2zh" ? "selected" : ""}>看词想义</option>
            <option value="zh2en" ${reviewMode === "zh2en" ? "selected" : ""}>看义想词</option>
          </select>
          <label class="check-row" style="font-size:var(--fs-xs);margin-left:auto;gap:5px;">
            <input type="checkbox" id="vb-rev-autospk" ${reviewAutoSpeak ? "checked" : ""} /> 揭晓朗读
          </label>
        </div>
      `;

      pane.innerHTML = `
        <div class="settings-section">
          <div class="section-header">
            <div class="section-title">生词本与查词历史</div>
            <div style="display:flex;gap:6px;">
              <button class="btn ${vocabSubTab === "vocab" ? "btn-primary" : ""}" id="vb-tab-vocab" style="padding:3px 10px;">生词本 (${vocabItems.length})</button>
              <button class="btn ${vocabSubTab === "review" ? "btn-primary" : ""}" id="vb-tab-review" style="padding:3px 10px;">刷词复习</button>
              <button class="btn ${vocabSubTab === "history" ? "btn-primary" : ""}" id="vb-tab-hist" style="padding:3px 10px;">历史记录 (${historyItems.length})</button>
            </div>
          </div>
          ${
            vocabSubTab === "review"
              ? !vocabItems.length
                ? `<div class="muted" style="padding:36px 0;text-align:center;">生词本为空，先在悬停卡片或主翻译窗点击 ★ 收藏单词后再开始刷词</div>`
                : `${reviewControlsHtml}
                  ${
                    !curCard
                      ? reviewTotal === 0 && reviewScope === "unmastered"
                        ? `<div class="flashcard-done">
                             <div class="flashcard-done-title">✨ 所有生词均已复习 3 次以上</div>
                             <div class="muted">可切换为「全部生词」继续巩固复习</div>
                             <button class="btn btn-primary" id="vb-rev-all">复习全部生词</button>
                           </div>`
                        : `<div class="flashcard-done">
                             <div class="flashcard-done-title">🎉 本轮 ${reviewTotal} 个生词已全部复习完成</div>
                             <div class="muted">本轮标记不熟 ${reviewAgainCount} 次（涉及 ${reviewWeakWords.size} 个词）</div>
                             <div style="display:flex;gap:8px;margin-top:4px;">
                               ${
                                 reviewWeakWords.size > 0
                                   ? `<button class="btn btn-primary" id="vb-rev-weak">重刷不熟词 (${reviewWeakWords.size})</button>`
                                   : ""
                               }
                               <button class="btn ${reviewWeakWords.size > 0 ? "" : "btn-primary"}" id="vb-rev-restart">再来一轮</button>
                             </div>
                           </div>`
                      : `<div class="flashcard-wrap">
                           <div class="flashcard-progress" title="本轮进度 ${progressPct}%">
                             <div class="flashcard-progress-bar" style="width:${progressPct}%;"></div>
                           </div>
                           <div class="flashcard-meta">
                             <span class="muted">进度 ${Math.min(reviewMastered + 1, reviewTotal)} / ${reviewTotal} · 剩余 ${reviewQueue.length} 张 · 已复习 ${curCard.review_count || 0} 次</span>
                             <div style="display:flex;gap:4px;align-items:center;">
                               <button class="icon-btn" id="vb-rev-spk" title="朗读 (R)">${SVG.volume}</button>
                               <button class="icon-btn" id="vb-rev-open" title="在主翻译窗查看完整释义与例句">${SVG.expand}</button>
                               ${reviewQueue.length > 1 ? `<button class="btn" id="vb-rev-skip" style="padding:2px 8px;font-size:var(--fs-xxs);" title="跳过到队尾 (S)">跳过</button>` : ""}
                               <button class="btn" id="vb-rev-restart" style="padding:2px 8px;font-size:var(--fs-xxs);">重来</button>
                             </div>
                           </div>
                           <div class="flashcard-box ${reviewRevealed ? "is-revealed" : "is-clickable"}" id="vb-rev-card">
                             ${
                               reviewMode === "zh2en"
                                 ? `<div class="flashcard-prompt">${esc(curCard.meaning || "(暂无释义)").replace(/\n/g, "<br>")}</div>
                                    ${
                                      reviewRevealed
                                        ? `<div class="flashcard-meaning">
                                             <div class="flashcard-word">${esc(curCard.word)}</div>
                                             ${curCard.phonetic ? `<div class="muted" style="font-size:var(--fs-sm);margin-top:4px;">${esc(curCard.phonetic)}</div>` : ""}
                                           </div>`
                                        : `<button class="btn btn-primary" id="vb-rev-show" style="margin-top:10px;">显示单词并朗读 (Space)</button>`
                                    }`
                                 : `<div class="flashcard-word">${esc(curCard.word)}</div>
                                    ${curCard.phonetic ? `<div class="muted" style="font-size:var(--fs-sm);">${esc(curCard.phonetic)}</div>` : ""}
                                    ${
                                      reviewRevealed
                                        ? `<div class="flashcard-meaning">${esc(curCard.meaning || "(暂无释义)").replace(/\n/g, "<br>")}</div>`
                                        : `<button class="btn btn-primary" id="vb-rev-show" style="margin-top:10px;">显示释义并朗读 (Space)</button>`
                                    }`
                             }
                           </div>
                           ${
                             reviewRevealed
                               ? `<div class="flashcard-actions">
                                    <button class="btn" id="vb-rev-again">不熟，稍后重来 (1 / ←)</button>
                                    <button class="btn btn-primary" id="vb-rev-know">记住了 +1 (2 / → / Enter)</button>
                                  </div>`
                               : `<div class="muted" style="text-align:center;">Space 揭晓并朗读 · R 重听 · S 跳过 · 1/← 不熟 · 2/→/Enter 记住了</div>`
                           }
                         </div>`
                  }`
              : `<div class="form-row">
                  <input class="text-input" id="vb-search" value="${esc(vocabSearch)}" placeholder="搜索单词、释义或历史记录…" />
                  ${
                    vocabSubTab === "vocab"
                      ? `<button class="btn" id="vb-exp-anki" title="复制并下载 Anki TSV">导出 Anki</button>
                         <button class="btn" id="vb-exp-csv" title="复制并下载 CSV">CSV</button>
                         <button class="btn" id="vb-exp-md" title="复制并下载 Markdown">MD</button>`
                      : `<button class="btn" id="vb-clear-hist">清空历史</button>`
                  }
                </div>
                ${vocabMsg ? `<div class="muted" style="color:var(--accent);">${esc(vocabMsg)}</div>` : ""}
                <div class="vocab-list" id="vb-list">
                  ${
                    vocabSubTab === "vocab"
                      ? filteredVocab.length
                        ? filteredVocab
                            .map(
                              (v) => `
                                <div class="vocab-item">
                                  <div class="vocab-main">
                                    <div class="vocab-head">
                                      <button class="link-btn vocab-word" data-open="${esc(v.word)}">${esc(v.word)}</button>
                                      ${v.phonetic ? `<span class="muted">${esc(v.phonetic)}</span>` : ""}
                                      <span class="badge" style="font-size:var(--fs-xxs);">复习 ${v.review_count || 0}</span>
                                    </div>
                                    <div class="vocab-meaning">${esc(v.meaning || "(无释义)")}</div>
                                  </div>
                                  <div class="vocab-actions">
                                    <button class="btn" data-rev="${esc(v.word)}" style="padding:2px 7px;font-size:var(--fs-xxs);">+1 复习</button>
                                    <button class="btn" data-del="${esc(v.word)}" style="padding:2px 7px;font-size:var(--fs-xxs);">删除</button>
                                  </div>
                                </div>`
                            )
                            .join("")
                        : `<div class="muted" style="padding:14px 0;text-align:center;">暂无收藏生词，可在悬停卡片或主翻译窗点击 ★ 收藏</div>`
                      : filteredHistory.length
                        ? filteredHistory
                            .map(
                              (h) => `
                                <div class="vocab-item">
                                  <div class="vocab-main">
                                    <div class="vocab-head">
                                      <button class="link-btn vocab-word" data-open="${esc(h.text)}">${esc(h.text.slice(0, 60))}${h.text.length > 60 ? "…" : ""}</button>
                                    </div>
                                    <div class="vocab-meaning">${esc(h.summary || "")}</div>
                                  </div>
                                </div>`
                            )
                            .join("")
                        : `<div class="muted" style="padding:14px 0;text-align:center;">暂无持久化查词历史</div>`
                  }
                </div>`
          }
        </div>
      `;

      document.getElementById("vb-tab-vocab").onclick = () => {
        vocabSubTab = "vocab";
        vocabMsg = "";
        render();
      };
      document.getElementById("vb-tab-review").onclick = () => {
        vocabSubTab = "review";
        vocabMsg = "";
        if (!reviewQueue.length && vocabItems.length) {
          startReviewSession();
        }
        render();
      };
      document.getElementById("vb-tab-hist").onclick = () => {
        vocabSubTab = "history";
        vocabMsg = "";
        render();
      };

      const selRevScope = document.getElementById("vb-rev-scope");
      if (selRevScope) {
        selRevScope.onchange = (e) => {
          reviewScope = e.target.value;
          e.target.blur();
          startReviewSession();
          render();
        };
      }
      const selRevOrder = document.getElementById("vb-rev-order");
      if (selRevOrder) {
        selRevOrder.onchange = (e) => {
          reviewOrder = e.target.value;
          e.target.blur();
          startReviewSession();
          render();
        };
      }
      const selRevMode = document.getElementById("vb-rev-mode");
      if (selRevMode) {
        selRevMode.onchange = (e) => {
          reviewMode = e.target.value;
          e.target.blur();
          reviewRevealed = false;
          render();
        };
      }
      const chkRevAutoSpk = document.getElementById("vb-rev-autospk");
      if (chkRevAutoSpk) {
        chkRevAutoSpk.onchange = (e) => {
          reviewAutoSpeak = e.target.checked;
          e.target.blur();
          try {
            localStorage.setItem("hd_review_auto_speak", reviewAutoSpeak ? "1" : "0");
          } catch {}
        };
      }
      const btnRevAll = document.getElementById("vb-rev-all");
      if (btnRevAll) {
        btnRevAll.onclick = () => {
          reviewScope = "all";
          startReviewSession();
          render();
        };
      }
      const btnRevWeak = document.getElementById("vb-rev-weak");
      if (btnRevWeak) {
        btnRevWeak.onclick = () => {
          startReviewSession(new Set(reviewWeakWords));
          render();
        };
      }
      const btnRevRestart = document.getElementById("vb-rev-restart");
      if (btnRevRestart) {
        btnRevRestart.onclick = (e) => {
          e.currentTarget.blur();
          startReviewSession();
          render();
        };
      }
      const btnRevSpk = document.getElementById("vb-rev-spk");
      if (btnRevSpk && curCard) {
        btnRevSpk.onclick = (e) => {
          e.currentTarget.blur();
          speakReviewCard(curCard);
        };
      }
      const btnRevOpen = document.getElementById("vb-rev-open");
      if (btnRevOpen && curCard) {
        btnRevOpen.onclick = (e) => {
          e.currentTarget.blur();
          invoke("open_window", { label: "mini", query: curCard.word });
        };
      }
      const btnRevSkip = document.getElementById("vb-rev-skip");
      if (btnRevSkip) {
        btnRevSkip.onclick = (e) => {
          e.currentTarget.blur();
          skipReviewCard();
        };
      }
      const cardEl = document.getElementById("vb-rev-card");
      if (cardEl && !reviewRevealed) {
        cardEl.onclick = (e) => {
          if (e.target.closest("button")) return;
          revealReviewCard();
        };
      }
      const btnRevShow = document.getElementById("vb-rev-show");
      if (btnRevShow) {
        btnRevShow.onclick = (e) => {
          e.currentTarget.blur();
          revealReviewCard();
        };
      }
      const btnRevAgain = document.getElementById("vb-rev-again");
      if (btnRevAgain) {
        btnRevAgain.onclick = (e) => {
          e.currentTarget.blur();
          markReviewAgain();
        };
      }
      const btnRevKnow = document.getElementById("vb-rev-know");
      if (btnRevKnow) {
        btnRevKnow.onclick = (e) => {
          e.currentTarget.blur();
          markReviewKnow();
        };
      }

      const searchEl = document.getElementById("vb-search");
      if (searchEl) {
        searchEl.oninput = () => {
          vocabSearch = searchEl.value;
          const pos = searchEl.selectionStart || vocabSearch.length;
          render();
          const nextInp = document.getElementById("vb-search");
          if (nextInp) {
            nextInp.focus();
            nextInp.setSelectionRange(pos, pos);
          }
        };
      }

      const doExport = async (fmt, ext, mime) => {
        if (!vocabItems.length) {
          vocabMsg = "生词本为空，暂无可导出内容";
          render();
          return;
        }
        try {
          const content = await invoke("export_vocab", { format: fmt });
          await invoke("copy_text", { text: content }).catch(() => {});
          const blob = new Blob([content], { type: mime });
          const url = URL.createObjectURL(blob);
          const a = document.createElement("a");
          a.href = url;
          a.download = `hoverdict-vocab.${ext}`;
          a.click();
          setTimeout(() => URL.revokeObjectURL(url), 1000);
          vocabMsg = `✓ 已导出 ${vocabItems.length} 条生词（${ext.toUpperCase()}）并复制到剪贴板`;
        } catch (err) {
          vocabMsg = `导出失败：${err}`;
        }
        render();
      };

      const btnAnki = document.getElementById("vb-exp-anki");
      if (btnAnki) btnAnki.onclick = () => doExport("anki", "tsv", "text/tab-separated-values;charset=utf-8");
      const btnCsv = document.getElementById("vb-exp-csv");
      if (btnCsv) btnCsv.onclick = () => doExport("csv", "csv", "text/csv;charset=utf-8");
      const btnMd = document.getElementById("vb-exp-md");
      if (btnMd) btnMd.onclick = () => doExport("markdown", "md", "text/markdown;charset=utf-8");

      const btnClearHist = document.getElementById("vb-clear-hist");
      if (btnClearHist) {
        btnClearHist.onclick = async () => {
          await invoke("clear_query_history").catch(() => {});
          historyItems = [];
          vocabMsg = "✓ 已清空查词历史";
          render();
        };
      }

      pane.querySelectorAll("button[data-open]").forEach((btn) => {
        btn.onclick = () => invoke("open_window", { label: "mini", query: btn.dataset.open });
      });
      pane.querySelectorAll("button[data-rev]").forEach((btn) => {
        btn.onclick = async () => {
          vocabItems = await invoke("bump_vocab_review", { word: btn.dataset.rev }).catch(() => vocabItems);
          render();
        };
      });
      pane.querySelectorAll("button[data-del]").forEach((btn) => {
        btn.onclick = async () => {
          vocabItems = await invoke("delete_vocab", { word: btn.dataset.del }).catch(() => vocabItems);
          render();
        };
      });
    }

    pane.querySelectorAll("img[data-fallback-icon]").forEach((img) => {
      img.addEventListener(
        "error",
        () => {
          img.src = "icons/CustomOpenAI.png";
        },
        { once: true }
      );
    });

    if (sameTab) {
      if (pane && prevPaneScroll) pane.scrollTop = prevPaneScroll;
      const newSvcList = root.querySelector(".svc-list");
      if (newSvcList && prevSvcListScroll) newSvcList.scrollTop = prevSvcListScroll;
      const newSvcDetail = root.querySelector(".svc-detail");
      if (newSvcDetail && prevSvcDetailScroll) newSvcDetail.scrollTop = prevSvcDetailScroll;
    }
  }
  render();
}
