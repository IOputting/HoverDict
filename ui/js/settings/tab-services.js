import { invoke, DEFAULT_PROMPT_HINT, html, setHtml } from "../shared.js";

async function tryFetchCustomIcon(ctx, sid, showFeedback = false) {
  const { cfg, state, iconDisplayMap, root, autoSave } = ctx;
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
      if (state.tab === "services") {
        const itemImg = root.querySelector(`.svc-item[data-sid="${CSS.escape(sid)}"] img`);
        if (itemImg) itemImg.src = iconDisplayMap[sid];
        if (sid === state.selectedSvc) {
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

export function renderServicesTab(pane, ctx) {
  const { cfg, state, catalogMap, iconDisplayMap, svcIcon, render, autoSave } = ctx;
  const selectedSvc = state.selectedSvc;
  const scfg = cfg.services[selectedSvc] || {};
  const meta = catalogMap.get(selectedSvc);
  const isBuiltin = !!scfg.builtin;
  const isAi = (meta && meta.is_ai) || !isBuiltin;
  const isDeepL = selectedSvc === "deepl";
  const isBing = selectedSvc === "bing" || selectedSvc === "bing_dict";
  const isKeyUndecryptable = (state.secretStatus?.undecryptable_services || []).includes(selectedSvc);
  const isPlaintextFallback = state.secretStatus?.backend === "plaintext_0600";
  const undecryptableBanner = isKeyUndecryptable
    ? html`<div class="form-row" style="align-items:center;gap:8px;padding:6px 10px;border-radius:6px;background:rgba(220,38,38,0.1);color:var(--danger);font-size:var(--fs-xs);">
        <span style="flex:1;">已保存的密钥无法在当前账户/环境下解密，修改其他设置时会保留原密文。请重新输入新密钥，或清除旧密钥。</span>
        <button class="btn btn-danger" id="svc-clear-key" style="padding:2px 8px;flex-shrink:0;">清除旧密钥</button>
      </div>`
    : isPlaintextFallback
      ? html`<div class="muted" style="font-size:var(--fs-xs);">当前系统钥匙串不可用，API Key 以本机 0600 权限未加密存储。</div>`
      : "";

  const listHtml = cfg.service_order.map((sid) => {
    const s = cfg.services[sid] || {};
    const ic = svcIcon(sid);
    return html`
      <div class="svc-item ${sid === selectedSvc ? "active" : ""}" data-sid="${sid}" role="button" tabindex="0" title="按住上下拖动可调整翻译显示与取词优先级顺序">
        <span class="svc-grip">⋮⋮</span>
        <img src="${ic}" data-fallback-icon="1" draggable="false" />
        <span class="svc-item-name">${s.name || sid}</span>
        <span class="svc-dot ${s.enabled ? (s.auto_translate === false ? "manual" : "on") : ""}" title="${s.enabled ? (s.auto_translate === false ? "已启用（点击展开再翻译）" : "已启用（自动翻译）") : "未启用"}"></span>
      </div>
    `;
  });

  setHtml(
    pane,
    html`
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
              <img src="${svcIcon(selectedSvc)}" data-fallback-icon="1" style="width:20px;height:20px;border-radius:4px;object-fit:contain;" />
              <span style="font-weight:700;font-size:var(--fs-lg);">${scfg.name || selectedSvc}</span>
            </div>
            <label class="check-row"><input type="checkbox" id="svc-en" ${scfg.enabled ? "checked" : ""} /> 启用此服务</label>
            <div class="sub-group ${scfg.enabled ? "" : "is-disabled"}" style="gap:7px;">
              <label class="check-row"><input type="checkbox" id="svc-auto" ${scfg.auto_translate !== false ? "checked" : ""} /> 自动翻译（关闭后折叠显示，点击卡片再触发翻译）</label>
              <div class="check-inline-group">
                <label class="check-row"><input type="checkbox" id="svc-word" ${scfg.query_word !== false ? "checked" : ""} /> 单词查询</label>
                <label class="check-row"><input type="checkbox" id="svc-sent" ${scfg.query_sentence !== false ? "checked" : ""} /> 句子 / 段落翻译</label>
              </div>
            </div>
            ${meta && meta.description ? html`<div class="muted">${meta.description}</div>` : ""}
            ${
              isDeepL
                ? html`
              <div class="form-row"><span class="form-label">Auth Key</span><input class="text-input" type="password" id="svc-key" value="${scfg.api_key}" placeholder="DeepL Auth Key（使用自建 DeepLX 可留空）" /></div>
              ${undecryptableBanner}
              <div class="form-row"><span class="form-label">接口地址</span><input class="text-input" id="svc-ep" value="${scfg.endpoint}" placeholder="留空自动识别官方 Free/Pro，或填 DeepLX 地址" /></div>
            `
                : isBing
                  ? html`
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
                    ? html`
              ${!isBuiltin ? html`<div class="form-row"><span class="form-label">名称</span><input class="text-input" id="svc-name" value="${scfg.name}" placeholder="例如 Groq / Kimi / 智谱 / OpenRouter" /></div>` : ""}
              <div class="form-row"><span class="form-label">接口地址</span><input class="text-input" id="svc-ep" value="${scfg.endpoint}" placeholder="https://api.openai.com/v1/chat/completions" /></div>
              <div class="form-row"><span class="form-label">API Key</span><input class="text-input" type="password" id="svc-key" value="${scfg.api_key}" placeholder="${selectedSvc === "ollama" ? "本地服务可留空" : "填入 API Key"}" /></div>
              ${undecryptableBanner}
              <div class="form-row"><span class="form-label">模型</span><input class="text-input" id="svc-model" value="${scfg.model}" placeholder="gpt-4o-mini / deepseek-chat" /></div>
              <div style="display:flex;flex-direction:column;gap:4px;">
                <span class="form-label" style="width:auto;">自定义 Prompt（可选）</span>
                <textarea class="prompt-input" id="svc-prompt" placeholder="${DEFAULT_PROMPT_HINT}">${scfg.prompt || ""}</textarea>
              </div>
            `
                    : ""
            }
            <div class="svc-action-bar">
              <button class="btn" id="svc-test">测试连接</button>
              ${!isBuiltin ? html`<button class="btn" id="svc-fetch-icon">获取图标</button>` : ""}
              ${!isBuiltin ? html`<button class="btn btn-danger" id="svc-del">删除</button>` : ""}
              <span class="svc-test-inline" id="svc-test-out"></span>
            </div>
          </div>
        </div>
      </div>
    `
  );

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
        state.selectedSvc = src;
        render();
        autoSave(true);
      } else if (!wasDragging) {
        state.selectedSvc = src;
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
          tryFetchCustomIcon(ctx, selectedSvc, false);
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
      document.getElementById("svc-fetch-icon").onclick = () => tryFetchCustomIcon(ctx, selectedSvc, true);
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
        state.selectedSvc = cfg.service_order[0] || "youdao";
        render();
        autoSave(true);
      };
    }
  }

  const clearKeyBtn = document.getElementById("svc-clear-key");
  if (clearKeyBtn) {
    clearKeyBtn.onclick = async () => {
      clearKeyBtn.disabled = true;
      try {
        const nextStatus = await invoke("clear_service_api_key", { serviceId: selectedSvc });
        scfg.api_key = "";
        if (nextStatus) state.secretStatus = nextStatus;
        render();
      } catch (err) {
        clearKeyBtn.disabled = false;
        const out = document.getElementById("svc-test-out");
        if (out) {
          out.style.color = "var(--danger)";
          out.textContent = "清除旧密钥失败：" + String(err);
        }
      }
    };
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
    state.selectedSvc = sid;
    render();
    autoSave(true);
  };

  const move = (d) => {
    const i = cfg.service_order.indexOf(state.selectedSvc);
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
      tryFetchCustomIcon(ctx, selectedSvc, false);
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
}
