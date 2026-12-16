import { html, setHtml } from "../shared.js";

export function renderGeneralTab(pane, ctx) {
  const { cfg, autoSave } = ctx;
  setHtml(
    pane,
    html`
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
    `
  );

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

  const checkBindings = [
    ["s-autostart", "auto_start"],
    ["s-hidden", "start_hidden"],
    ["s-auto-hide", "mini_auto_hide"],
    ["s-follow-cursor", "mini_follow_cursor"],
    ["s-stop-tts", "stop_tts_on_hide"],
    ["s-unwrap", "auto_remove_line_breaks"],
    ["s-split-id", "auto_split_code_identifier"],
    ["s-auto-copy", "auto_copy_translation"],
    ["s-hide-failed", "hide_failed_services"],
    ["s-prio-ready", "prioritize_ready_results"],
  ];
  for (const [id, key] of checkBindings) {
    document.getElementById(id).onchange = (e) => {
      cfg[key] = e.target.checked;
      autoSave(true);
    };
  }
}
