import { invoke, listen, esc, DEFAULT_PROMPT_HINT } from "./shared.js";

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
  const root = document.getElementById("app");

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
      const fetched = await invoke("fetch_service_icon", {
        endpoint: s.endpoint.trim(),
        name: s.name || "",
      });
      if (fetched && fetched.stored && cfg.services[sid]) {
        cfg.services[sid].icon_url = fetched.stored;
        iconDisplayMap[sid] = fetched.display || fetched.stored;
        autoSave(true);
        if (tab === "services") render();
        if (showFeedback) {
          const out2 = document.getElementById("svc-test-out");
          if (out2) {
            out2.style.color = "#22c55e";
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
      b.onclick = () => {
        tab = b.dataset.tab;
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
          <label class="check-row"><input type="checkbox" id="s-stop-tts" ${cfg.stop_tts_on_hide !== false ? "checked" : ""} /> 窗口失焦或关闭时自动停止朗读</label>
        </div>

        <div class="settings-section">
          <div class="section-title">结果显示</div>
          <label class="check-row"><input type="checkbox" id="s-hide-failed" ${cfg.hide_failed_services ? "checked" : ""} /> 自动隐藏出错或未收录词条的翻译服务</label>
          <label class="check-row"><input type="checkbox" id="s-prio-ready" ${cfg.prioritize_ready_results ? "checked" : ""} /> 优先展示先返回的结果（按默认优先级动态顶序）</label>
          <div class="muted">默认自动识别中英互译，支持在翻译窗口随时切换任意语种。</div>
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
      document.getElementById("s-stop-tts").onchange = (e) => {
        cfg.stop_tts_on_hide = e.target.checked;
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
              <img src="${esc(ic)}" onerror="this.src='icons/CustomOpenAI.png'" draggable="false" />
              <span>${esc(s.name || sid)}</span>
              <span class="svc-dot ${s.enabled ? "on" : ""}"></span>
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
                <img src="${esc(svcIcon(selectedSvc))}" onerror="this.src='icons/CustomOpenAI.png'" style="width:20px;height:20px;border-radius:4px;object-fit:contain;" />
                <span style="font-weight:700;font-size:var(--fs-lg);">${esc(scfg.name || selectedSvc)}</span>
              </div>
              <label class="check-row"><input type="checkbox" id="svc-en" ${scfg.enabled ? "checked" : ""} /> 启用此服务</label>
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
          document.getElementById("svc-del").onclick = () => {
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
            (r.translated_text && r.translated_text.trim()) || (r.parts && r.parts.length > 0)
          );
          if (r.error || !hasResult) {
            out.style.color = "var(--danger)";
            out.textContent = `失败：${r.error || "接口未返回有效翻译结果"}`;
          } else {
            const preview = (r.translated_text || "").trim() || r.parts[0]?.means?.[0] || "";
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
          ${hkDefs
            .map(
              ([k, lbl]) => `
            <div class="form-row">
              <span class="form-label">${lbl}</span>
              <input class="text-input" data-hk="${k}" value="${esc(cfg.hotkeys[k] || "")}" />
            </div>
          `
            )
            .join("")}
        </div>

        <div class="settings-section">
          <div class="section-title">划词与悬浮取词</div>
          <label class="check-row"><input type="checkbox" id="hk-pop" ${cfg.enable_mouse_selection_popup ? "checked" : ""} /> 划词或双击选中文字时弹出「译」图标</label>
          <div class="form-row">
            <span class="form-label">「译」图标自动隐去 (ms)</span>
            <input id="hk-pop-hide" type="number" min="500" max="15000" step="200" value="${cfg.pop_auto_hide_ms || 2000}" class="text-input" />
          </div>
          <label class="check-row"><input type="checkbox" id="hk-hov" ${cfg.enable_hover_lookup ? "checked" : ""} /> 鼠标悬停本地静默 OCR 取词</label>
          <label class="check-row"><input type="checkbox" id="hk-hov-spk" ${cfg.hover_auto_speak !== false ? "checked" : ""} /> 悬浮取词时自动朗读识别到的单词</label>
          <label class="check-row"><input type="checkbox" id="hk-hov-cache" ${cfg.keep_hover_cache ? "checked" : ""} /> 永久保留悬浮取词的单词翻译与音频缓存（不自动清理）</label>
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
              <option value="auto" ${!cfg.hover_service || cfg.hover_service === "auto" ? "selected" : ""}>自动（按服务列表首个启用）</option>
              ${cfg.service_order
                .map((sid) => {
                  const s = cfg.services[sid] || {};
                  return `<option value="${esc(sid)}" ${cfg.hover_service === sid ? "selected" : ""}>${esc(s.name || sid)}</option>`;
                })
                .join("")}
            </select>
          </div>
          <div class="form-row">
            <span class="form-label">鼠标悬停时长 (ms)</span>
            <input id="hk-delay" type="number" min="150" max="3000" step="50" value="${cfg.hover_lookup_delay_ms || 350}" class="text-input" />
          </div>
          <div class="form-row">
            <span class="form-label">悬浮卡片自动隐去 (ms)</span>
            <input id="hk-hov-hide" type="number" min="800" max="30000" step="200" value="${cfg.hover_auto_hide_ms || 3500}" class="text-input" />
          </div>
          <div class="muted">选择修饰键时仅单独按住且鼠标静止满该时长才触发（不误触 Ctrl+C 等组合键）；选择「无」则鼠标静止悬停即可自动取词。</div>
          ${
            canReauthScreencast
              ? `
          <div class="form-row" style="margin-top:4px;">
            <span class="form-label">Wayland 截屏授权</span>
            <div style="display:flex;align-items:center;gap:8px;flex:1;justify-content:flex-end;">
              <button class="btn" id="hk-reauth-sc">重新授权多屏静默截屏</button>
            </div>
          </div>
          <div class="muted" id="hk-reauth-msg">新增显示器或副屏无法取词/截图时，点此重新勾选所有显示器。</div>
          `
              : ""
          }
        </div>
      `;
      pane.querySelectorAll("input[data-hk]").forEach((el) => {
        el.oninput = () => {
          cfg.hotkeys[el.dataset.hk] = el.value.trim();
          autoSave(false);
        };
      });
      document.getElementById("hk-pop").onchange = (e) => {
        cfg.enable_mouse_selection_popup = e.target.checked;
        autoSave(true);
      };
      document.getElementById("hk-pop-hide").onchange = (e) => {
        const v = Number(e.target.value) || 2000;
        cfg.pop_auto_hide_ms = Math.max(500, Math.min(15000, v));
        autoSave(true);
      };
      document.getElementById("hk-hov").onchange = (e) => {
        cfg.enable_hover_lookup = e.target.checked;
        autoSave(true);
      };
      document.getElementById("hk-hov-spk").onchange = (e) => {
        cfg.hover_auto_speak = e.target.checked;
        autoSave(true);
      };
      document.getElementById("hk-hov-cache").onchange = (e) => {
        cfg.keep_hover_cache = e.target.checked;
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
        autoSave(true);
      };
      document.getElementById("hk-hov-hide").onchange = (e) => {
        const v = Number(e.target.value) || 3500;
        cfg.hover_auto_hide_ms = Math.max(800, Math.min(30000, v));
        autoSave(true);
      };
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
              msgEl.textContent = "✓ 多屏静默截屏授权成功";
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
          <label class="check-row"><input type="checkbox" id="s-auto-update" ${cfg.auto_update ? "checked" : ""} /> 启动时自动检查并静默更新到最新版本</label>
          <div class="muted">支持 SHA-256 校验；先检查是否有新版本，再一键下载替换并在重启后提示更新结果。</div>
        </div>

        <div class="settings-section">
          <div class="section-title">诊断日志</div>
          <label class="check-row"><input type="checkbox" id="s-debug-log" ${cfg.enable_debug_log ? "checked" : ""} /> 启用本地诊断日志（用于排查 OCR / 更新 / 接口问题）</label>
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
    }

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
