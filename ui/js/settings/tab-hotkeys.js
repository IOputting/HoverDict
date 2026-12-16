import { html, setHtml } from "../shared.js";
import { getSelectionMode, renderHotkeyRow, bindHotkeyRecorders } from "./hotkey-recorder.js";

export function renderHotkeysTab(pane, ctx) {
  const { cfg, state, render, autoSave } = ctx;
  const selMode = getSelectionMode(cfg);
  const selHkOn = selMode === "hotkey" || selMode === "both";
  const hkDefs = [
    ["toggle_mini", "显示 / 隐藏翻译窗口"],
    ["translate_selection", "划词与双击翻译"],
    ["ocr_translate", "OCR 截图翻译"],
    ["ocr_silent", "静默 OCR 仅复制"],
  ];

  setHtml(
    pane,
    html`
      <div class="settings-section">
        <div class="section-header">
          <div class="section-title">全局快捷键</div>
          <button type="button" class="link-btn" id="hk-reset-defaults">恢复推荐预设</button>
        </div>
        ${hkDefs.map(([k, lbl]) => {
          const extra =
            k === "translate_selection" && !selHkOn
              ? html`<div class="muted">当前划词触发方式未启用快捷键，可前往 <button type="button" class="link-btn" id="jump-capture">取词设置</button> 开启。</div>`
              : "";
          return renderHotkeyRow(cfg, k, lbl, extra);
        })}
        <div class="muted">点击输入框按键录入（录入时自动暂停取词）；「划词与双击翻译」支持单修饰键（如 Ctrl）。</div>
      </div>
    `
  );

  bindHotkeyRecorders(pane, ctx);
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
      state.tab = "capture";
      render();
    };
  }
}
