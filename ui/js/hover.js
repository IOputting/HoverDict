import { invoke, listen, SVG, extractResultText, html, raw, setHtml } from "./shared.js";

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
      setHtml(
        root,
        html`
          <div class="hover-wrap">
            <div class="hover-card">
              <div class="focus-row">${raw(SVG.reticle)}<span class="muted">正在取词…</span></div>
            </div>
          </div>
        `
      );
      fitHoverHeight();
      return;
    }

    if (p.state === "need_auth") {
      const title = p.title || "需要一次静默截屏授权";
      const message = p.message || "悬浮取词通过本地 OCR 识别单词，多屏请在弹窗中勾选所有显示器，授权一次后永久记住。";
      setHtml(
        root,
        html`
          <div class="hover-wrap">
            <div class="hover-card">
              <div style="font-weight:600;font-size:var(--fs-sm);">${title}</div>
              <div class="muted">${message}</div>
              <div style="display:flex;justify-content:flex-end;gap:6px;margin-top:4px;">
                <button class="btn" id="auth-cancel">取消</button>
                <button class="btn btn-primary" id="auth-ok">立即授权</button>
              </div>
            </div>
          </div>
        `
      );
      document.getElementById("auth-cancel").onclick = () => invoke("hide_window", { label: "hover" });
      document.getElementById("auth-ok").onclick = () => invoke("authorize_screencast");
      fitHoverHeight();
      return;
    }

    if (p.state === "miss") {
      setHtml(
        root,
        html`
          <div class="hover-wrap">
            <div class="hover-card">
              <div class="focus-row">${raw(SVG.fail)}<span class="muted">${p.message || "未识别到单词"}</span></div>
            </div>
          </div>
        `
      );
      fitHoverHeight();
      hideTimer = setTimeout(() => invoke("hide_window", { label: "hover" }), 1100);
      return;
    }

    if (p.state === "loading") {
      setHtml(
        root,
        html`
          <div class="hover-wrap">
            <div class="hover-card">
              <div class="hover-head"><span class="hover-word">${p.word}</span></div>
              <div class="muted">正在查询释义…</div>
            </div>
          </div>
        `
      );
      fitHoverHeight();
      hideTimer = setTimeout(() => {
        if (currentState === "loading") {
          currentState = "miss";
          setHtml(
            root,
            html`
              <div class="hover-wrap">
                <div class="hover-card">
                  <div class="hover-head"><span class="hover-word">${p.word}</span></div>
                  <div class="muted">查询超时，请重试</div>
                </div>
              </div>
            `
          );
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
      let bodyHtml;
      if (r.error) {
        bodyHtml = html`<span class="result-error">${r.error}</span>`;
      } else if (r.parts && r.parts.length) {
        const slicedParts = r.parts.slice(0, 3);
        const truncated = r.parts.length > 3 || slicedParts.some((pt) => (pt.means || []).length > 3);
        bodyHtml = html`${slicedParts.map(
          (pt) =>
            html`<div>${pt.pos ? html`<span class="part-pos">${pt.pos}</span>` : ""}${pt.means.slice(0, 3).join("；")}${(pt.means || []).length > 3 ? "…" : ""}</div>`
        )}${truncated ? html`<div class="muted" style="font-size:var(--fs-xxs);margin-top:2px;">更多释义可点击右上角展开</div>` : ""}`;
      } else {
        const lines = String(r.translated_text || "(无结果)").split("\n");
        bodyHtml = lines.map((line, idx) => (idx === 0 ? html`${line}` : html`<br>${line}`));
      }

      const audioUrl = (r.phonetics && r.phonetics.find((x) => x.audio_url)?.audio_url) || null;
      const correctedBadge = p.corrected_from
        ? html`<span class="badge" title="已自动将 ${p.corrected_from} 纠错为 ${p.word}" style="font-size:var(--fs-xxs);padding:0 5px;">已纠错</span>`
        : "";
      const metaRow =
        correctedBadge || r.service_name
          ? html`<div class="hover-meta">${correctedBadge}${r.service_name ? html`<span class="muted" style="font-size:var(--fs-xxs);">${r.service_name}</span>` : ""}</div>`
          : "";
      setHtml(
        root,
        html`
          <div class="hover-wrap">
            <div class="hover-card">
              <div class="hover-head">
                <span class="hover-word editable" id="hv-word" title="点击可手动修改单词并回车重查">${p.word}</span>
                <div class="result-tools">
                  <button class="icon-btn" id="hv-star" title="收藏到生词本">${raw(SVG.star)}</button>
                  <button class="icon-btn" id="hv-spk" title="朗读 / 停止">${raw(SVG.volume)}</button>
                  <button class="icon-btn" id="hv-open" title="在翻译窗口打开">${raw(SVG.expand)}</button>
                  <button class="icon-btn" id="hv-x" title="关闭">${raw(SVG.clear)}</button>
                </div>
              </div>
              ${metaRow}
              ${phHtml ? html`<div class="muted">${phHtml}</div>` : ""}
              <div class="hover-body">${bodyHtml}</div>
            </div>
          </div>
        `
      );

      const getCaretOffsetInElement = (el, clientX, clientY) => {
        const len = (el?.textContent || "").length;
        if (!el || (clientX === 0 && clientY === 0)) return len;
        let node = null;
        let offset = 0;
        if (typeof document.caretRangeFromPoint === "function") {
          const range = document.caretRangeFromPoint(clientX, clientY);
          if (range) {
            node = range.startContainer;
            offset = range.startOffset;
          }
        } else if (typeof document.caretPositionFromPoint === "function") {
          const pos = document.caretPositionFromPoint(clientX, clientY);
          if (pos) {
            node = pos.offsetNode;
            offset = pos.offset;
          }
        }
        if (!node || !el.contains(node)) return len;
        let total = 0;
        const walker = document.createTreeWalker(el, NodeFilter.SHOW_TEXT);
        let cur;
        while ((cur = walker.nextNode())) {
          if (cur === node) {
            return Math.max(0, Math.min(len, total + offset));
          }
          total += (cur.textContent || "").length;
        }
        return len;
      };

      const wordEl = document.getElementById("hv-word");
      wordEl.onclick = (clickEv) => {
        const caretPos = getCaretOffsetInElement(wordEl, clickEv.clientX, clickEv.clientY);
        clearTimeout(hideTimer);
        setHovered(true);
        const inp = document.createElement("input");
        inp.className = "hover-word-edit";
        inp.value = p.word || "";
        inp.setAttribute("aria-label", "编辑查询单词");
        wordEl.replaceWith(inp);
        inp.focus();
        const clampedPos = Math.max(0, Math.min(inp.value.length, caretPos));
        try {
          inp.setSelectionRange(clampedPos, clampedPos);
        } catch {
          // ignore if selection range is unavailable
        }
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
        setHtml(starBtn, raw(saved ? SVG.starFilled : SVG.star));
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
      document.getElementById("hv-open").onclick = async () => {
        try {
          await invoke("open_window", { label: "mini", query: p.word });
        } catch {
          // still hide hover popup below
        }
        invoke("hide_window", { label: "hover" }).catch(() => {});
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
