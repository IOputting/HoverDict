import { invoke, ROUTE, html, setHtml } from "./shared.js";

export async function mountSnip() {
  const parts = ROUTE.startsWith("snip-") ? ROUTE.split("-") : [];
  const monitorIdx = parts.length >= 2 ? Math.max(0, Number(parts[parts.length - 1]) || 0) : 0;
  const snipLabel = ROUTE.startsWith("snip-") ? ROUTE : "snip-0";
  const dataUrl = await invoke("get_snip_image", { index: monitorIdx });
  if (!dataUrl) {
    invoke("finish_snip", { index: monitorIdx, rect: null });
    return;
  }
  document.documentElement.style.cssText =
    "margin:0;padding:0;overflow:hidden;width:100vw;height:100vh;background:#000;";
  document.body.style.cssText =
    "margin:0;padding:0;overflow:hidden;width:100vw;height:100vh;cursor:crosshair;user-select:none;background:#000;";
  const root = document.getElementById("app");
  root.style.cssText = "width:100vw;height:100vh;margin:0;padding:0;overflow:hidden;position:relative;";
  setHtml(
    root,
    html`
      <canvas id="snip-cv" style="display:block;width:100vw;height:100vh;cursor:crosshair;"></canvas>
      <div id="snip-hint" style="position:fixed;top:16px;left:50%;transform:translateX(-50%);padding:6px 14px;border-radius:999px;background:rgba(15,23,42,0.78);color:#f8fafc;font-size:12px;letter-spacing:0.01em;pointer-events:none;box-shadow:0 4px 16px rgba(0,0,0,0.3);backdrop-filter:blur(6px);">拖拽框选区域，松开即识别 · 右键 / Esc 取消</div>
    `
  );

  const cv = document.getElementById("snip-cv");
  const hint = document.getElementById("snip-hint");
  const ctx = cv.getContext("2d");
  const img = new Image();
  let dragging = false;
  let shown = false;
  let sx = 0,
    sy = 0,
    cx = 0,
    cy = 0;

  function draw() {
    const w = cv.width,
      h = cv.height;
    if (!w || !h || !img.complete || !img.naturalWidth) return;
    ctx.imageSmoothingEnabled = true;
    ctx.imageSmoothingQuality = "high";
    ctx.clearRect(0, 0, w, h);
    ctx.drawImage(img, 0, 0, w, h);
    ctx.fillStyle = "rgba(0, 0, 0, 0.32)";
    ctx.fillRect(0, 0, w, h);
    if (dragging) {
      const rx = Math.min(sx, cx),
        ry = Math.min(sy, cy);
      const rw = Math.abs(cx - sx),
        rh = Math.abs(cy - sy);
      if (rw > 2 && rh > 2) {
        ctx.save();
        ctx.beginPath();
        ctx.rect(rx, ry, rw, rh);
        ctx.clip();
        ctx.drawImage(img, 0, 0, w, h);
        ctx.restore();

        const dpr = window.devicePixelRatio || 1;
        ctx.strokeStyle = "#3b82f6";
        ctx.lineWidth = Math.max(2, Math.round(2 * dpr));
        ctx.strokeRect(rx + 0.5, ry + 0.5, rw - 1, rh - 1);

        const label = `${Math.round(rw)} × ${Math.round(rh)}`;
        ctx.font = `${Math.round(12 * dpr)}px system-ui, -apple-system, sans-serif`;
        const tw = ctx.measureText(label).width;
        const padX = Math.round(8 * dpr);
        const bh = Math.round(22 * dpr);
        const bw = tw + padX * 2;
        const bx = Math.min(w - bw - 4, Math.max(4, rx));
        const by = ry >= bh + 6 ? ry - bh - 6 : ry + 6;
        ctx.fillStyle = "rgba(15, 23, 42, 0.82)";
        ctx.fillRect(bx, by, bw, bh);
        ctx.fillStyle = "#f8fafc";
        ctx.textBaseline = "middle";
        ctx.fillText(label, bx + padX, by + bh / 2);
      }
    }
  }

  function syncCanvasSize() {
    const dpr = window.devicePixelRatio || 1;
    const nw = Math.round((window.innerWidth || img.naturalWidth) * dpr);
    const nh = Math.round((window.innerHeight || img.naturalHeight) * dpr);
    if (nw > 0 && nh > 0 && (cv.width !== nw || cv.height !== nh)) {
      cv.width = nw;
      cv.height = nh;
    }
    draw();
  }

  img.onload = () => {
    syncCanvasSize();
    if (!shown) {
      shown = true;
      invoke("show_snip_window", { label: snipLabel }).catch(() => {});
      setTimeout(syncCanvasSize, 40);
      setTimeout(syncCanvasSize, 120);
    }
  };
  img.src = dataUrl;

  window.addEventListener("resize", syncCanvasSize);

  const toCanvas = (e) => {
    const r = cv.getBoundingClientRect();
    return [
      (e.clientX - r.left) * (cv.width / r.width),
      (e.clientY - r.top) * (cv.height / r.height),
    ];
  };

  let finished = false;
  let drawRaf = 0;
  const finishOnce = (rect) => {
    if (finished) return;
    finished = true;
    invoke("finish_snip", { index: monitorIdx, rect });
  };

  cv.addEventListener("mousedown", (e) => {
    if (e.button === 2) {
      finishOnce(null);
      return;
    }
    if (e.button !== 0) return;
    dragging = true;
    if (hint) hint.style.display = "none";
    [sx, sy] = toCanvas(e);
    [cx, cy] = [sx, sy];
    draw();
  });
  cv.addEventListener("mousemove", (e) => {
    if (!dragging) return;
    [cx, cy] = toCanvas(e);
    if (!drawRaf) {
      drawRaf = requestAnimationFrame(() => {
        drawRaf = 0;
        draw();
      });
    }
  });
  cv.addEventListener("mouseup", (e) => {
    if (!dragging || e.button !== 0) return;
    dragging = false;
    [cx, cy] = toCanvas(e);
    const x0 = Math.min(sx, cx) / cv.width;
    const y0 = Math.min(sy, cy) / cv.height;
    const x1 = Math.max(sx, cx) / cv.width;
    const y1 = Math.max(sy, cy) / cv.height;
    if (Math.abs(cx - sx) >= 8 && Math.abs(cy - sy) >= 8) {
      finishOnce([x0, y0, x1, y1]);
    } else {
      finishOnce(null);
    }
  });
  cv.addEventListener("contextmenu", (e) => {
    e.preventDefault();
    finishOnce(null);
  });
  window.addEventListener("keydown", (e) => {
    if (e.key === "Escape") finishOnce(null);
  });
}
