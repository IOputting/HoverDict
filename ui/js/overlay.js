import { invoke, listen, SVG, esc } from "./shared.js";

export function mountOverlay() {
  document.documentElement.classList.add("transparent-mode");
  document.body.classList.add("transparent-mode");
  const root = document.getElementById("app");

  let pinned = false;
  let lastText = "";
  let lastOriginal = "";

  function fitFontSize(box, textEl) {
    if (!box || !textEl) return;
    let size = 16;
    textEl.style.fontSize = `${size}px`;
    const maxH = box.clientHeight - 10;
    while (size > 11 && textEl.scrollHeight > maxH) {
      size -= 1;
      textEl.style.fontSize = `${size}px`;
    }
  }

  function closeOverlay() {
    pinned = false;
    invoke("set_overlay_pinned", { pinned: false }).catch(() => {});
    invoke("hide_window", { label: "overlay" }).catch(() => {});
  }

  listen("overlay-state", (e) => {
    const p = e.payload || {};
    const bg = p.bg || "#ffffff";
    const fg = p.fg || "#0f172a";
    const borderColor = p.dark ? "rgba(255,255,255,0.16)" : "rgba(15,23,42,0.14)";
    const toolsBg = p.dark ? "rgba(15,23,42,0.88)" : "rgba(255,255,255,0.92)";
    if (p.original != null) lastOriginal = p.original;
    if (p.text != null) lastText = p.text;

    if (p.state === "loading") {
      pinned = false;
      root.innerHTML = `
        <div class="overlay-box" id="ov-box" style="background:${esc(bg)};color:${esc(fg)};border-color:${borderColor};">
          <div class="overlay-loading">${SVG.reticle}<span>翻译中…</span></div>
        </div>
      `;
      const box = document.getElementById("ov-box");
      if (box) {
        box.oncontextmenu = (ev) => {
          ev.preventDefault();
          closeOverlay();
        };
      }
      return;
    }

    if (p.state === "result") {
      root.innerHTML = `
        <div class="overlay-box" id="ov-box" style="background:${esc(bg)};color:${esc(fg)};border-color:${borderColor};" title="右键关闭 · 悬停右上角可透视原文/复制/固定">
          <div class="overlay-tools" style="background:${toolsBg};border-color:${borderColor};">
            <button class="icon-btn" id="ov-peek" title="按住透视原文">${SVG.eye}</button>
            <button class="icon-btn" id="ov-copy" title="复制译文">${SVG.copy}</button>
            <button class="icon-btn" id="ov-open" title="在翻译窗口打开">${SVG.expand}</button>
            <button class="icon-btn ${pinned ? "active" : ""}" id="ov-pin" title="固定贴片">${SVG.pin}</button>
            <button class="icon-btn" id="ov-close" title="关闭 (右键 / Esc)">${SVG.clear}</button>
          </div>
          <div class="overlay-text" id="ov-text">${esc(p.text || "")}</div>
        </div>
      `;

      const box = document.getElementById("ov-box");
      const textEl = document.getElementById("ov-text");
      requestAnimationFrame(() => fitFontSize(box, textEl));

      box.oncontextmenu = (ev) => {
        ev.preventDefault();
        closeOverlay();
      };

      const peekBtn = document.getElementById("ov-peek");
      const setPeek = (on) => {
        box.style.opacity = on ? "0.12" : "1";
      };
      peekBtn.onpointerdown = (ev) => {
        ev.stopPropagation();
        setPeek(true);
        peekBtn.setPointerCapture(ev.pointerId);
      };
      peekBtn.onpointerup = () => setPeek(false);
      peekBtn.onpointercancel = () => setPeek(false);

      const copyBtn = document.getElementById("ov-copy");
      copyBtn.onclick = (ev) => {
        ev.stopPropagation();
        if (!lastText) return;
        invoke("copy_text", { text: lastText });
        copyBtn.innerHTML = SVG.check;
        copyBtn.style.color = "#22c55e";
        setTimeout(() => {
          copyBtn.innerHTML = SVG.copy;
          copyBtn.style.color = "";
        }, 1100);
      };

      document.getElementById("ov-open").onclick = (ev) => {
        ev.stopPropagation();
        const q = lastOriginal || lastText;
        closeOverlay();
        if (q) invoke("open_window", { label: "mini", query: q });
      };

      const pinBtn = document.getElementById("ov-pin");
      pinBtn.onclick = (ev) => {
        ev.stopPropagation();
        pinned = !pinned;
        pinBtn.classList.toggle("active", pinned);
        invoke("set_overlay_pinned", { pinned }).catch(() => {});
      };

      document.getElementById("ov-close").onclick = (ev) => {
        ev.stopPropagation();
        closeOverlay();
      };
    }
  });
}
