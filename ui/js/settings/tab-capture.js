import { invoke, html, setHtml } from "../shared.js";
import { getSelectionMode, renderHotkeyRow, bindHotkeyRecorders } from "./hotkey-recorder.js";

export function renderCaptureTab(pane, ctx) {
  const { cfg, state, canReauthScreencast, refreshRunningApps, render, autoSave } = ctx;
  if (!state.runningAppsLoaded) refreshRunningApps();
  const bl = Array.isArray(cfg.app_blacklist) ? cfg.app_blacklist : [];
  const availApps = state.runningApps.filter((a) => !bl.includes(a));
  const selMode = getSelectionMode(cfg);
  const popupOn = selMode === "popup" || selMode === "both";
  const hkOn = selMode === "hotkey" || selMode === "both";
  const modeDefs = [
    ["both", "图标 + 快捷键", "同时启用"],
    ["popup", "仅「译」图标", "选中即弹出"],
    ["hotkey", "仅快捷键", "选中后按键"],
    ["none", "关闭", "不启用划词"],
  ];
  const modeBadge = modeDefs.find(([k]) => k === selMode)?.[1] || "";

  setHtml(
    pane,
    html`
      <div class="settings-section">
        <div class="section-header">
          <div class="section-title">划词与双击取词</div>
          <span class="section-badge">${modeBadge}</span>
        </div>
        <div class="seg-group" id="sel-mode-group">
          ${modeDefs.map(
            ([k, title, sub]) => html`
              <button type="button" class="seg-btn ${selMode === k ? "active" : ""}" data-sel-mode="${k}">
                <span>${title}</span>
                <span class="seg-sub">${sub}</span>
              </button>
            `
          )}
        </div>
        <div class="sub-group ${hkOn ? "" : "is-disabled"}">
          ${renderHotkeyRow(cfg, "translate_selection", "划词翻译快捷键")}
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
                ${cfg.service_order.map((sid) => {
                  const s = cfg.services[sid] || {};
                  return html`<option value="${sid}" ${cfg.hover_service === sid ? "selected" : ""}>${s.name || sid}</option>`;
                })}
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
            ? html`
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
            <option value="">${state.runningAppsLoaded ? (availApps.length ? "选择运行中的应用加入黑名单…" : "暂无可添加的运行中应用") : "正在获取运行中的应用…"}</option>
            ${availApps.map((a) => html`<option value="${a}">${a}</option>`)}
          </select>
        </div>
        <div class="form-row">
          <input id="hk-bl-manual" class="text-input" placeholder="或手动输入程序名后回车（如 keepass、cs2）" />
          <button type="button" class="btn" id="hk-bl-add">添加</button>
        </div>
        ${
          bl.length
            ? html`<div class="chip-list">${bl.map(
                (a) =>
                  html`<span class="app-chip"><span>${a}</span><button type="button" data-bl-rm="${a}" title="移除">×</button></span>`
              )}</div>`
            : html`<div class="muted">未添加黑名单应用（前台命中时自动暂停划词与悬停取词）。</div>`
        }
      </div>
    `
  );

  pane.querySelectorAll("button[data-sel-mode]").forEach((btn) => {
    btn.onclick = () => {
      const m = btn.dataset.selMode;
      cfg.selection_trigger_mode = m;
      cfg.enable_mouse_selection_popup = m === "popup" || m === "both";
      render();
      autoSave(true);
    };
  });
  bindHotkeyRecorders(pane, ctx);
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
    state.runningAppsLoaded = false;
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
}
