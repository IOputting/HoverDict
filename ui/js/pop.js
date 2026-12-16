import { invoke, listen, html, setHtml } from "./shared.js";

export function mountPop() {
  document.documentElement.classList.add("transparent-mode");
  document.body.classList.add("transparent-mode");
  setHtml(
    document.getElementById("app"),
    html`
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
    `
  );
  let timer = null;
  let autoHideMs = 2000;

  const syncPopCfg = () =>
    invoke("get_config")
      .then((c) => {
        if (c && c.pop_auto_hide_ms) {
          autoHideMs = Math.max(500, Math.min(15000, Number(c.pop_auto_hide_ms) || 2000));
        }
      })
      .catch(() => {});
  syncPopCfg();
  listen("theme-changed", syncPopCfg);

  const resetTimer = () => {
    clearTimeout(timer);
    timer = setTimeout(() => invoke("hide_window", { label: "pop" }), autoHideMs);
  };
  const btn = document.getElementById("pop-go");
  btn.onclick = () => {
    clearTimeout(timer);
    invoke("pop_button_clicked");
  };
  btn.onmouseenter = () => clearTimeout(timer);
  btn.onmouseleave = () => {
    timer = setTimeout(
      () => invoke("hide_window", { label: "pop" }),
      Math.min(autoHideMs, 1200)
    );
  };
  listen("pop-show", resetTimer);
  syncPopCfg().then(resetTimer);
}
