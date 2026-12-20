import { invoke, listen, SVG, flashCopySuccess, html, raw, setHtml } from "./shared.js";

export function mountOverlay() {
  document.documentElement.classList.add("transparent-mode");
  document.body.classList.add("transparent-mode");
  const root = document.getElementById("app");

  let pinned = false;
  let lastOriginal = "";
  let blockTexts = [];
  let currentSeq = 0;

  function fitBlockFont(blockEl, textEl) {
    if (!blockEl || !textEl) return;
    const h = blockEl.clientHeight;
    const w = blockEl.clientWidth;
    if (h <= 0 || w <= 0) return;

    const estLines = Math.max(1, Number(blockEl.dataset.lines) || 1);
    const singleLine = estLines === 1 && h < 54;
    blockEl.style.alignItems = singleLine ? "center" : "flex-start";

    // Estimate natural starting font size from original line height (supports headings up to 36px)
    const lineH = h / estLines;
    let hi = Math.min(36, Math.max(11, Math.round(lineH * 0.72 * 2) / 2));
    let lo = 8.5;
    const maxH = Math.max(10, h - 2);
    const maxW = Math.max(16, w - 4);

    textEl.style.fontSize = `${hi}px`;
    if (textEl.scrollHeight <= maxH && textEl.scrollWidth <= maxW) {
      return;
    }

    // Binary search for the largest font size that fits both height and width cleanly
    let best = lo;
    for (let iter = 0; iter < 9; iter++) {
      const mid = Math.round(((lo + hi) / 2) * 2) / 2;
      textEl.style.fontSize = `${mid}px`;
      if (textEl.scrollHeight <= maxH && textEl.scrollWidth <= maxW) {
        best = mid;
        lo = mid + 0.5;
      } else {
        hi = mid - 0.5;
      }
      if (lo > hi) break;
    }
    textEl.style.fontSize = `${best}px`;
  }

  function refitAllBlocks() {
    root.querySelectorAll(".overlay-block").forEach((blockEl) => {
      const idx = blockEl.getAttribute("data-bidx");
      const textEl = root.querySelector(`.overlay-block-text[data-btxt="${idx}"]`);
      if (textEl) fitBlockFont(blockEl, textEl);
    });
  }
  window.addEventListener("resize", () => requestAnimationFrame(refitAllBlocks));

  function closeOverlay() {
    pinned = false;
    invoke("set_overlay_pinned", { pinned: false }).catch(() => {});
    invoke("hide_window", { label: "overlay" }).catch(() => {});
  }

  function getAllTranslatedText() {
    return blockTexts.filter((t) => t && t.trim()).join("\n");
  }

  function applyOverlayState(p) {
    if (!p || p.state !== "blocks") return;

    pinned = false;
    currentSeq = Number(p.seq) || 0;
    lastOriginal = p.original || "";
    const blocks = Array.isArray(p.blocks) ? p.blocks : [];
    blockTexts = new Array(blocks.length).fill("");
    const dark = !!p.dark;
    const content = p.content || { x: 0, y: 0, w: 0, h: 0 };
    const toolsPos = ["top", "bottom", "inside"].includes(p.tools_pos) ? p.tools_pos : "inside";
    const borderColor = dark ? "rgba(255,255,255,0.16)" : "rgba(15,23,42,0.14)";
    const toolsBg = dark ? "rgba(15,23,42,0.92)" : "rgba(255,255,255,0.96)";
    const toolsFg = dark ? "#f1f5f9" : "#0f172a";

    const blocksHtml = blocks.map(
      (b, i) => html`
        <div
          class="overlay-block"
          data-bidx="${i}"
          data-lines="${Math.max(1, Number(b.lines) || 1)}"
          title="${b.original || ""}"
          style="left:${(b.x * 100).toFixed(3)}%;top:${(b.y * 100).toFixed(3)}%;width:${(b.w * 100).toFixed(3)}%;height:${(b.h * 100).toFixed(3)}%;background:${b.bg || "#ffffff"};color:${b.fg || "#0f172a"};"
        >
          <div class="overlay-block-text" data-btxt="${i}"><span class="overlay-dot">…</span></div>
        </div>
      `
    );

    const contentStyle =
      content.w > 1.5 && content.h > 1.5
        ? `left:${content.x.toFixed(2)}px;top:${content.y.toFixed(2)}px;width:${content.w.toFixed(2)}px;height:${content.h.toFixed(2)}px;`
        : `left:${(content.x * 100).toFixed(4)}%;top:${(content.y * 100).toFixed(4)}%;width:${(content.w * 100).toFixed(4)}%;height:${(content.h * 100).toFixed(4)}%;`;

    setHtml(
      root,
      html`
        <div class="overlay-stage tools-${toolsPos}" id="ov-stage" tabindex="-1" style="outline:none;" title="右键关闭 · 悬停显示工具栏 · 按住眼睛或空格隐藏译文看原文">
          <div class="overlay-content" style="${contentStyle}">
            ${blocksHtml}
          </div>
          <div class="overlay-tools" style="background:${toolsBg};color:${toolsFg};border-color:${borderColor};">
            <button class="icon-btn" id="ov-peek" title="按住完全隐藏译文与工具栏以查看原文 (空格)">${raw(SVG.eye)}</button>
            <button class="icon-btn" id="ov-copy" title="复制全部译文">${raw(SVG.copy)}</button>
            <button class="icon-btn" id="ov-open" title="在翻译窗口打开">${raw(SVG.expand)}</button>
            <button class="icon-btn" id="ov-pin" title="固定贴片">${raw(SVG.pin)}</button>
            <button class="icon-btn" id="ov-close" title="关闭 (右键 / Esc)">${raw(SVG.clear)}</button>
          </div>
        </div>
      `
    );

    const stage = document.getElementById("ov-stage");
    const toolsEl = stage.querySelector(".overlay-tools");
    stage.oncontextmenu = (ev) => {
      ev.preventDefault();
      closeOverlay();
    };
    // Only reveal the corner toolbar when the cursor moves near it; keep hidden while reading.
    stage.onmousemove = (ev) => {
      if (!toolsEl) return;
      const r = toolsEl.getBoundingClientRect();
      const pad = 26;
      const near =
        ev.clientX >= r.left - pad &&
        ev.clientX <= r.right + pad &&
        ev.clientY >= r.top - pad &&
        ev.clientY <= r.bottom + pad;
      stage.classList.toggle("tools-visible", near);
    };
    stage.onmouseleave = () => {
      stage.classList.remove("tools-visible");
    };

    const peekBtn = document.getElementById("ov-peek");
    const setPeek = (on) => stage.classList.toggle("peeking", on);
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
      const txt = getAllTranslatedText();
      if (!txt) return;
      invoke("copy_text", { text: txt });
      flashCopySuccess(copyBtn);
    };

    document.getElementById("ov-open").onclick = async (ev) => {
      ev.stopPropagation();
      const q = lastOriginal || getAllTranslatedText();
      if (q) {
        try {
          await invoke("open_window", { label: "mini", query: q });
        } catch {
          // still close overlay below
        }
      }
      closeOverlay();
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
    window.focus();
    stage.focus({ preventScroll: true });
  }

  function applyBlockUpdate(p) {
    if (!p) return;
    if (currentSeq && p.seq && Number(p.seq) !== currentSeq) return;
    const idx = Number(p.idx);
    if (!Number.isInteger(idx) || idx < 0 || idx >= blockTexts.length) return;
    const blockEl = root.querySelector(`.overlay-block[data-bidx="${idx}"]`);
    const textEl = root.querySelector(`.overlay-block-text[data-btxt="${idx}"]`);
    if (!blockEl || !textEl) return;
    const text = p.text || "";
    blockTexts[idx] = p.error ? "" : text;
    if (p.error && !text) {
      setHtml(textEl, html`<span class="result-error">${p.error}</span>`);
    } else {
      textEl.textContent = text;
    }
    requestAnimationFrame(() => fitBlockFont(blockEl, textEl));
  }

  listen("overlay-state", (e) => applyOverlayState(e.payload));
  listen("overlay-block-update", (e) => applyBlockUpdate(e.payload));

  invoke("get_overlay_snapshot")
    .then((snap) => {
      if (!snap || !snap.state) return;
      applyOverlayState(snap.state);
      if (Array.isArray(snap.updates)) {
        for (const u of snap.updates) applyBlockUpdate(u);
      }
    })
    .catch(() => {});

  listen("overlay-peek", (e) => {
    const stage = document.getElementById("ov-stage");
    if (stage) stage.classList.toggle("peeking", !!e.payload);
  });

  window.addEventListener("keydown", (e) => {
    if (e.key === "Escape") {
      closeOverlay();
    } else if (e.code === "Space" && !e.repeat) {
      const stage = document.getElementById("ov-stage");
      if (stage) {
        e.preventDefault();
        stage.classList.add("peeking");
      }
    }
  });
  window.addEventListener("keyup", (e) => {
    if (e.code === "Space") {
      const stage = document.getElementById("ov-stage");
      if (stage) stage.classList.remove("peeking");
    }
  });
}
