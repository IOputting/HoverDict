import { invoke, listen, SVG, esc, extractResultText, flashCopySuccess } from "./shared.js";

export function mountHover() {
  document.documentElement.classList.add("transparent-mode");
  document.body.classList.add("transparent-mode");
  const root = document.getElementById("app");
  let hovered = false;
  let hideTimer = null;
  let currentState = "";
  let autoHideMs = 3500;

  const syncHoverCfg = () =>
    invoke("get_config")
      .then((c) => {
        if (c && c.hover_auto_hide_ms) {
          autoHideMs = Math.max(800, Math.min(30000, Number(c.hover_auto_hide_ms) || 3500));
        }
      })
      .catch(() => {});
  syncHoverCfg();
  listen("theme-changed", syncHoverCfg);

  const scheduleAutoHide = (ms = autoHideMs) => {
    clearTimeout(hideTimer);
    hideTimer = setTimeout(() => {
      if (!hovered) invoke("hide_window", { label: "hover" });
    }, ms);
  };

  const fitHoverHeight = () => {
    requestAnimationFrame(() => {
      const card = root.querySelector(".hover-card");
      if (!card) return;
      const desired = Math.max(56, Math.min(320, Math.ceil(card.offsetHeight) + 8));
      invoke("resize_hover_height", { height: desired }).catch(() => {});
    });
  };

  const setHovered = (v) => {
    if (hovered === v) return;
    hovered = v;
    invoke("set_hover_card_hovered", { hovered: v }).catch(() => {});
  };

  root.onmouseover = (e) => {
    if (e.target && e.target.closest && e.target.closest(".hover-card")) {
      setHovered(true);
      if (currentState !== "loading") {
        clearTimeout(hideTimer);
      }
    } else if (hovered) {
      setHovered(false);
    }
  };
  root.onmouseleave = () => {
    setHovered(false);
    if (currentState === "focusing" || currentState === "loading" || currentState === "need_auth") return;
    scheduleAutoHide(Math.min(autoHideMs, 1200));
  };

  listen("hover-release", () => {
    if (currentState === "focusing" || currentState === "loading" || currentState === "need_auth") {
      return;
    }
    if (!hovered) {
      scheduleAutoHide(autoHideMs);
    }
  });

  const applyHoverState = (p) => {
    if (!p) return;
    currentState = p.state || "";
    clearTimeout(hideTimer);

    if (p.state === "focusing") {
      root.innerHTML = `
        <div class="hover-wrap">
          <div class="hover-card">
            <div class="focus-row">${SVG.reticle}<span class="muted">正在取词…</span></div>
          </div>
        </div>
      `;
      fitHoverHeight();
      return;
    }

    if (p.state === "need_auth") {
      const title = p.title || "需要一次静默截屏授权";
      const message = p.message || "悬浮取词通过本地 OCR 识别单词，多屏请在弹窗中勾选所有显示器，授权一次后永久记住。";
      root.innerHTML = `
        <div class="hover-wrap">
          <div class="hover-card">
            <div style="font-weight:600;font-size:var(--fs-sm);">${esc(title)}</div>
            <div class="muted">${esc(message)}</div>
            <div style="display:flex;justify-content:flex-end;gap:6px;margin-top:4px;">
              <button class="btn" id="auth-cancel">取消</button>
              <button class="btn btn-primary" id="auth-ok">立即授权</button>
            </div>
          </div>
        </div>
      `;
      document.getElementById("auth-cancel").onclick = () => invoke("hide_window", { label: "hover" });
      document.getElementById("auth-ok").onclick = () => invoke("authorize_screencast");
      fitHoverHeight();
      return;
    }

    if (p.state === "miss") {
      root.innerHTML = `
        <div class="hover-wrap">
          <div class="hover-card">
            <div class="focus-row">${SVG.fail}<span class="muted">${esc(p.message || "未识别到单词")}</span></div>
          </div>
        </div>
      `;
      fitHoverHeight();
      hideTimer = setTimeout(() => invoke("hide_window", { label: "hover" }), 1100);
      return;
    }

    if (p.state === "loading") {
      root.innerHTML = `
        <div class="hover-wrap">
          <div class="hover-card">
            <div class="hover-head"><span class="hover-word">${esc(p.word)}</span></div>
            <div class="muted">正在查询释义…</div>
          </div>
        </div>
      `;
      fitHoverHeight();
      hideTimer = setTimeout(() => {
        if (currentState === "loading") {
          currentState = "miss";
          root.innerHTML = `
            <div class="hover-wrap">
              <div class="hover-card">
                <div class="hover-head"><span class="hover-word">${esc(p.word)}</span></div>
                <div class="muted">查询超时，请重试</div>
              </div>
            </div>
          `;
          fitHoverHeight();
          hideTimer = setTimeout(() => invoke("hide_window", { label: "hover" }), 1400);
        }
      }, 12000);
      return;
    }

    if (p.state === "result") {
      const r = p.result || {};
      const phHtml = (r.phonetics || [])
        .slice(0, 2)
        .map((x) => `${x.accent ? x.accent + " " : ""}${x.text}`)
        .join("  ");
      let bodyHtml = "";
      if (r.error) {
        bodyHtml = `<span class="result-error">${esc(r.error)}</span>`;
      } else if (r.parts && r.parts.length) {
        const slicedParts = r.parts.slice(0, 3);
        const truncated = r.parts.length > 3 || slicedParts.some((pt) => (pt.means || []).length > 3);
        bodyHtml =
          slicedParts
            .map(
              (pt) =>
                `<div>${pt.pos ? `<span class="part-pos">${esc(pt.pos)}</span>` : ""}${esc(pt.means.slice(0, 3).join("；"))}${(pt.means || []).length > 3 ? "…" : ""}</div>`
            )
            .join("") + (truncated ? `<div class="muted" style="font-size:var(--fs-xxs);margin-top:2px;">更多释义可点击右上角展开</div>` : "");
      } else {
        bodyHtml = esc(r.translated_text || "(无结果)").replace(/\n/g, "<br>");
      }

      const audioUrl = (r.phonetics && r.phonetics.find((x) => x.audio_url)?.audio_url) || null;
      const correctedBadge = p.corrected_from
        ? `<span class="badge" title="已自动将 ${esc(p.corrected_from)} 纠错为 ${esc(p.word)}" style="font-size:var(--fs-xxs);padding:0 5px;">已纠错</span>`
        : "";
      root.innerHTML = `
        <div class="hover-wrap">
          <div class="hover-card">
            <div class="hover-head">
              <span class="hover-word editable" id="hv-word" title="点击可手动修改单词并回车重查">${esc(p.word)}</span>
              ${correctedBadge}
              ${r.service_name ? `<span class="muted" style="font-size:var(--fs-xxs);">${esc(r.service_name)}</span>` : ""}
              <div class="result-tools">
                <button class="icon-btn" id="hv-star" title="收藏到生词本">${SVG.star}</button>
                <button class="icon-btn" id="hv-spk" title="朗读 / 停止">${SVG.volume}</button>
                <button class="icon-btn" id="hv-cp" title="复制">${SVG.copy}</button>
                <button class="icon-btn" id="hv-open" title="在翻译窗口打开">${SVG.expand}</button>
                <button class="icon-btn" id="hv-x" title="关闭">${SVG.clear}</button>
              </div>
            </div>
            ${phHtml ? `<div class="muted">${esc(phHtml)}</div>` : ""}
            <div class="hover-body">${bodyHtml}</div>
          </div>
        </div>
      `;

      const wordEl = document.getElementById("hv-word");
      wordEl.onclick = () => {
        clearTimeout(hideTimer);
        setHovered(true);
        const inp = document.createElement("input");
        inp.className = "hover-word-edit";
        inp.value = p.word || "";
        inp.setAttribute("aria-label", "编辑查询单词");
        wordEl.replaceWith(inp);
        inp.focus();
        inp.select();
        const cancelEdit = () => {
          inp.replaceWith(wordEl);
        };
        inp.onkeydown = (ev) => {
          ev.stopPropagation();
          if (ev.key === "Enter") {
            const next = inp.value.trim();
            if (next && next !== p.word) {
              invoke("hover_lookup_word", { word: next }).catch(() => {});
            } else {
              cancelEdit();
            }
          } else if (ev.key === "Escape") {
            cancelEdit();
          }
        };
        inp.onblur = cancelEdit;
      };

      const starBtn = document.getElementById("hv-star");
      const updateStarUi = (saved) => {
        starBtn.innerHTML = saved ? SVG.starFilled : SVG.star;
        starBtn.classList.toggle("starred", !!saved);
        starBtn.title = saved ? "已收藏（点击取消）" : "收藏到生词本";
      };
      invoke("is_vocab_saved", { word: p.word })
        .then(updateStarUi)
        .catch(() => {});
      starBtn.onclick = () => {
        invoke("toggle_vocab", {
          word: p.word,
          phonetic: phHtml,
          meaning: extractResultText(r, ""),
          lang: r.detected_lang || "en",
          tags: [],
        })
          .then(updateStarUi)
          .catch(() => {});
      };

      document.getElementById("hv-spk").onclick = () =>
        invoke("speak_text", { text: p.word, lang: r.detected_lang || "en", audioUrl });
      const cpBtn = document.getElementById("hv-cp");
      cpBtn.onclick = () => {
        invoke("copy_text", { text: extractResultText(r, p.word) });
        flashCopySuccess(cpBtn);
      };
      document.getElementById("hv-open").onclick = () => {
        invoke("hide_window", { label: "hover" });
        invoke("open_window", { label: "mini", query: p.word });
      };
      document.getElementById("hv-x").onclick = () => invoke("hide_window", { label: "hover" });
      fitHoverHeight();
      if (!hovered) {
        scheduleAutoHide(autoHideMs);
      }
    }
  };

  listen("hover-state", (e) => applyHoverState(e.payload));
  invoke("get_hover_snapshot")
    .then((snap) => {
      if (snap) applyHoverState(snap);
    })
    .catch(() => {});

  window.addEventListener("keydown", (e) => {
    if (e.key === "Escape") {
      invoke("hide_window", { label: "hover" }).catch(() => {});
    }
  });
}
