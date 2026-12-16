import { invoke, html, setHtml } from "../shared.js";

export function renderNetworkTab(pane, ctx) {
  const { cfg, state, appVersion, render, autoSave } = ctx;
  const kb = state.logInfo.size_bytes
    ? `${Math.max(1, Math.round(state.logInfo.size_bytes / 1024))} KB`
    : "0 KB";

  setHtml(
    pane,
    html`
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
            ? html`
        <div class="form-row">
          <span class="form-label">代理地址</span>
          <input id="s-proxy-url" class="text-input" value="${cfg.proxy_url || ""}" placeholder="http://127.0.0.1:7890 或 socks5://127.0.0.1:1080" />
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
            <span style="font-weight:600;">${appVersion ? `v${appVersion}` : "未知"}</span>
            <button class="btn" id="s-check-btn" ${state.checkingUpdate || state.applyingUpdate ? "disabled" : ""}>${state.checkingUpdate ? "检查中…" : "检查更新"}</button>
            ${state.availableUpdate ? html`<button class="btn btn-primary" id="s-apply-btn" ${state.applyingUpdate ? "disabled" : ""}>${state.applyingUpdate ? "下载更新中…" : `一键更新到 v${state.availableUpdate.latest_version}`}</button>` : ""}
          </div>
        </div>
        ${state.updateMsg ? html`<div class="muted" style="${state.updateMsgColor ? `color:${state.updateMsgColor};font-weight:500;` : ""}">${state.updateMsg}</div>` : ""}
        <label class="check-row"><input type="checkbox" id="s-auto-update" ${cfg.auto_update ? "checked" : ""} /> 启动时自动检查并静默更新</label>
      </div>

      <div class="settings-section">
        <div class="section-title">诊断日志</div>
        <label class="check-row"><input type="checkbox" id="s-debug-log" ${cfg.enable_debug_log ? "checked" : ""} /> 启用本地诊断日志</label>
        <div class="form-row">
          <span class="muted" style="flex:1;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;" title="${state.logInfo.path}">${state.logInfo.path} (${kb})</span>
          <button class="btn" id="s-copy-log-path">复制路径</button>
          <button class="btn" id="s-clear-log">清空</button>
        </div>
        ${state.logMsg ? html`<div class="muted">${state.logMsg}</div>` : ""}
      </div>
    `
  );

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
    if (state.logInfo.path) {
      invoke("copy_text", { text: state.logInfo.path });
      state.logMsg = "✓ 已复制日志文件路径";
      render();
    }
  };
  document.getElementById("s-clear-log").onclick = async () => {
    try {
      await invoke("clear_log");
      state.logInfo = await invoke("get_log_info").catch(() => ({ ...state.logInfo, size_bytes: 0 }));
      state.logMsg = "✓ 已清空诊断日志";
    } catch (err) {
      state.logMsg = String(err || "清空失败");
    }
    render();
  };
  document.getElementById("s-check-btn").onclick = async () => {
    if (state.checkingUpdate || state.applyingUpdate) return;
    state.checkingUpdate = true;
    state.availableUpdate = null;
    state.updateMsg = "正在向 GitHub Releases 检查更新…";
    state.updateMsgColor = "";
    render();
    try {
      const res = await invoke("check_update");
      if (res.has_update) {
        state.availableUpdate = res;
        state.updateMsg = res.message || `发现新版本 v${res.latest_version}`;
        state.updateMsgColor = "var(--accent)";
      } else {
        state.updateMsg = res.message || `当前已是最新版本 (v${appVersion})`;
        state.updateMsgColor = "#22c55e";
      }
    } catch (err) {
      state.updateMsg = String(err || "检查更新失败");
      state.updateMsgColor = "var(--danger)";
    } finally {
      state.checkingUpdate = false;
      render();
    }
  };
  const applyBtn = document.getElementById("s-apply-btn");
  if (applyBtn) {
    applyBtn.onclick = async () => {
      if (state.applyingUpdate || state.checkingUpdate) return;
      state.applyingUpdate = true;
      state.updateMsg = `正在下载 v${state.availableUpdate?.latest_version || ""} 并校验替换…`;
      state.updateMsgColor = "";
      render();
      try {
        const res = await invoke("apply_update");
        state.updateMsg = res.message || "正在重启完成更新…";
        state.updateMsgColor = "#22c55e";
      } catch (err) {
        state.updateMsg = String(err || "更新失败");
        state.updateMsgColor = "var(--danger)";
        state.applyingUpdate = false;
        render();
      }
    };
  }
}
