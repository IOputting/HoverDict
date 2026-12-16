import { invoke, SVG, html, raw, setHtml } from "../shared.js";

function linesWithBreaks(text) {
  return String(text || "")
    .split("\n")
    .map((line, idx) => (idx === 0 ? html`${line}` : html`<br>${line}`));
}

export function createReviewController(state, render) {
  function speakReviewCard(card) {
    if (!card || !card.word) return;
    invoke("speak_text", { text: card.word, lang: card.lang || "en", audioUrl: null }).catch(() => {});
  }

  function startReviewSession(onlyWeakSet = null) {
    let pool = [...state.vocabItems];
    if (onlyWeakSet && onlyWeakSet.size > 0) {
      pool = pool.filter((v) => onlyWeakSet.has((v.word || "").toLowerCase()));
    } else if (state.reviewScope === "unmastered") {
      pool = pool.filter((v) => (v.review_count || 0) < 3);
    }
    if (state.reviewOrder === "random") {
      for (let i = pool.length - 1; i > 0; i -= 1) {
        const j = Math.floor(Math.random() * (i + 1));
        [pool[i], pool[j]] = [pool[j], pool[i]];
      }
    } else {
      pool.sort(
        (a, b) => (a.review_count || 0) - (b.review_count || 0) || (a.updated_at || 0) - (b.updated_at || 0)
      );
    }
    state.reviewQueue = pool;
    state.reviewTotal = state.reviewQueue.length;
    state.reviewMastered = 0;
    state.reviewAgainCount = 0;
    state.reviewWeakWords = new Set();
    state.reviewRevealed = false;
  }

  function revealReviewCard() {
    const cur = state.reviewQueue[0];
    if (!cur) return;
    if (!state.reviewRevealed) {
      state.reviewRevealed = true;
      render();
      if (state.reviewAutoSpeak) speakReviewCard(cur);
    } else {
      speakReviewCard(cur);
    }
  }

  function markReviewAgain() {
    const cur = state.reviewQueue.shift();
    if (!cur) return;
    state.reviewAgainCount += 1;
    state.reviewWeakWords.add((cur.word || "").toLowerCase());
    const insertAt = Math.min(state.reviewQueue.length, 3);
    state.reviewQueue.splice(insertAt, 0, cur);
    state.reviewRevealed = false;
    render();
  }

  function markReviewKnow() {
    const cur = state.reviewQueue.shift();
    if (!cur) return;
    state.reviewMastered += 1;
    state.reviewRevealed = false;
    render();
    invoke("bump_vocab_review", { word: cur.word })
      .then((list) => {
        if (Array.isArray(list)) state.vocabItems = list;
      })
      .catch(() => {});
  }

  function skipReviewCard() {
    if (state.reviewQueue.length <= 1) return;
    const cur = state.reviewQueue.shift();
    if (cur) state.reviewQueue.push(cur);
    state.reviewRevealed = false;
    render();
  }

  function syncAfterVocabRefresh(prevKeys) {
    if (state.reviewTotal > 0 || state.reviewQueue.length > 0) {
      const latestMap = new Map(state.vocabItems.map((x) => [(x.word || "").toLowerCase(), x]));
      const nextQueue = [];
      const queuedKeys = new Set();
      for (const item of state.reviewQueue) {
        const k = (item.word || "").toLowerCase();
        const fresh = latestMap.get(k);
        if (fresh) {
          nextQueue.push(fresh);
          queuedKeys.add(k);
        }
      }
      for (const item of state.vocabItems) {
        const k = (item.word || "").toLowerCase();
        if (!prevKeys.has(k) && !queuedKeys.has(k)) {
          if (state.reviewScope !== "unmastered" || (item.review_count || 0) < 3) {
            nextQueue.push(item);
            state.reviewTotal += 1;
          }
        }
      }
      state.reviewQueue = nextQueue;
      if (state.reviewTotal < state.reviewMastered + state.reviewQueue.length) {
        state.reviewTotal = state.reviewMastered + state.reviewQueue.length;
      }
    } else if (state.vocabSubTab === "review" && state.vocabItems.length > 0) {
      startReviewSession();
    }
  }

  return {
    speakReviewCard,
    startReviewSession,
    revealReviewCard,
    markReviewAgain,
    markReviewKnow,
    skipReviewCard,
    syncAfterVocabRefresh,
  };
}

function buildVocabListHtml(state) {
  const q = state.vocabSearch.trim().toLowerCase();
  if (state.vocabSubTab === "vocab") {
    const filteredVocab = state.vocabItems.filter(
      (v) =>
        !q ||
        (v.word || "").toLowerCase().includes(q) ||
        (v.meaning || "").toLowerCase().includes(q)
    );
    if (!filteredVocab.length) {
      return html`<div class="muted" style="padding:14px 0;text-align:center;">暂无收藏生词，可在悬停卡片或主翻译窗点击 ★ 收藏</div>`;
    }
    return html`${filteredVocab.map(
      (v) => html`
        <div class="vocab-item">
          <div class="vocab-main">
            <div class="vocab-head">
              <button class="link-btn vocab-word" data-open="${v.word}">${v.word}</button>
              ${v.phonetic ? html`<span class="muted">${v.phonetic}</span>` : ""}
              <span class="badge" style="font-size:var(--fs-xxs);">复习 ${v.review_count || 0}</span>
            </div>
            <div class="vocab-meaning">${v.meaning || "(无释义)"}</div>
          </div>
          <div class="vocab-actions">
            <button class="btn" data-rev="${v.word}" style="padding:2px 7px;font-size:var(--fs-xxs);">+1 复习</button>
            <button class="btn" data-del="${v.word}" style="padding:2px 7px;font-size:var(--fs-xxs);">删除</button>
          </div>
        </div>`
    )}`;
  }

  const filteredHistory = state.historyItems.filter(
    (h) =>
      !q ||
      (h.text || "").toLowerCase().includes(q) ||
      (h.summary || "").toLowerCase().includes(q)
  );
  if (!filteredHistory.length) {
    return html`<div class="muted" style="padding:14px 0;text-align:center;">暂无持久化查词历史</div>`;
  }
  return html`${filteredHistory.map(
    (h) => html`
      <div class="vocab-item">
        <div class="vocab-main">
          <div class="vocab-head">
            <button class="link-btn vocab-word" data-open="${h.text}">${h.text.slice(0, 60)}${h.text.length > 60 ? "…" : ""}</button>
          </div>
          <div class="vocab-meaning">${h.summary || ""}</div>
        </div>
      </div>`
  )}`;
}

function bindVocabListActions(listEl, state, updateListInPlace) {
  listEl.querySelectorAll("button[data-open]").forEach((btn) => {
    btn.onclick = () => invoke("open_window", { label: "mini", query: btn.dataset.open });
  });
  listEl.querySelectorAll("button[data-rev]").forEach((btn) => {
    btn.onclick = async () => {
      state.vocabItems = await invoke("bump_vocab_review", { word: btn.dataset.rev }).catch(
        () => state.vocabItems
      );
      updateListInPlace();
    };
  });
  listEl.querySelectorAll("button[data-del]").forEach((btn) => {
    btn.onclick = async () => {
      state.vocabItems = await invoke("delete_vocab", { word: btn.dataset.del }).catch(
        () => state.vocabItems
      );
      updateListInPlace();
    };
  });
}

export function patchVocabListInPlace(pane, state) {
  const tabVocab = pane.querySelector("#vb-tab-vocab");
  if (tabVocab) tabVocab.textContent = `生词本 (${state.vocabItems.length})`;
  const tabHist = pane.querySelector("#vb-tab-hist");
  if (tabHist) tabHist.textContent = `历史记录 (${state.historyItems.length})`;

  const listEl = pane.querySelector("#vb-list");
  if (!listEl) return false;
  setHtml(listEl, buildVocabListHtml(state));
  bindVocabListActions(listEl, state, () => patchVocabListInPlace(pane, state));
  return true;
}

export function renderVocabTab(pane, ctx) {
  const { state, review, render } = ctx;
  const curCard = state.vocabSubTab === "review" ? state.reviewQueue[0] || null : null;
  const unmasteredCount = state.vocabItems.filter((v) => (v.review_count || 0) < 3).length;
  const progressPct =
    state.reviewTotal > 0 ? Math.min(100, Math.round((state.reviewMastered / state.reviewTotal) * 100)) : 0;

  const reviewControlsHtml = html`
    <div class="flashcard-toolbar">
      <select id="vb-rev-scope" class="select select-compact" title="复习范围">
        <option value="all" ${state.reviewScope === "all" ? "selected" : ""}>全部生词 (${state.vocabItems.length})</option>
        <option value="unmastered" ${state.reviewScope === "unmastered" ? "selected" : ""}>未熟练 &lt;3次 (${unmasteredCount})</option>
      </select>
      <select id="vb-rev-order" class="select select-compact" title="出题顺序">
        <option value="weakest" ${state.reviewOrder === "weakest" ? "selected" : ""}>薄弱优先</option>
        <option value="random" ${state.reviewOrder === "random" ? "selected" : ""}>随机乱序</option>
      </select>
      <select id="vb-rev-mode" class="select select-compact" title="记忆方向">
        <option value="en2zh" ${state.reviewMode === "en2zh" ? "selected" : ""}>看词想义</option>
        <option value="zh2en" ${state.reviewMode === "zh2en" ? "selected" : ""}>看义想词</option>
      </select>
      <label class="check-row" style="font-size:var(--fs-xs);margin-left:auto;gap:5px;">
        <input type="checkbox" id="vb-rev-autospk" ${state.reviewAutoSpeak ? "checked" : ""} /> 揭晓朗读
      </label>
    </div>
  `;

  setHtml(
    pane,
    html`
      <div class="settings-section">
        <div class="section-header">
          <div class="section-title">生词本与查词历史</div>
          <div style="display:flex;gap:6px;">
            <button class="btn ${state.vocabSubTab === "vocab" ? "btn-primary" : ""}" id="vb-tab-vocab" style="padding:3px 10px;">生词本 (${state.vocabItems.length})</button>
            <button class="btn ${state.vocabSubTab === "review" ? "btn-primary" : ""}" id="vb-tab-review" style="padding:3px 10px;">刷词复习</button>
            <button class="btn ${state.vocabSubTab === "history" ? "btn-primary" : ""}" id="vb-tab-hist" style="padding:3px 10px;">历史记录 (${state.historyItems.length})</button>
          </div>
        </div>
        ${
          state.vocabSubTab === "review"
            ? !state.vocabItems.length
              ? html`<div class="muted" style="padding:36px 0;text-align:center;">生词本为空，先在悬停卡片或主翻译窗点击 ★ 收藏单词后再开始刷词</div>`
              : html`${reviewControlsHtml}
                ${
                  !curCard
                    ? state.reviewTotal === 0 && state.reviewScope === "unmastered"
                      ? html`<div class="flashcard-done">
                           <div class="flashcard-done-title">✨ 所有生词均已复习 3 次以上</div>
                           <div class="muted">可切换为「全部生词」继续巩固复习</div>
                           <button class="btn btn-primary" id="vb-rev-all">复习全部生词</button>
                         </div>`
                      : html`<div class="flashcard-done">
                           <div class="flashcard-done-title">🎉 本轮 ${state.reviewTotal} 个生词已全部复习完成</div>
                           <div class="muted">本轮标记不熟 ${state.reviewAgainCount} 次（涉及 ${state.reviewWeakWords.size} 个词）</div>
                           <div style="display:flex;gap:8px;margin-top:4px;">
                             ${
                               state.reviewWeakWords.size > 0
                                 ? html`<button class="btn btn-primary" id="vb-rev-weak">重刷不熟词 (${state.reviewWeakWords.size})</button>`
                                 : ""
                             }
                             <button class="btn ${state.reviewWeakWords.size > 0 ? "" : "btn-primary"}" id="vb-rev-restart">再来一轮</button>
                           </div>
                         </div>`
                    : html`<div class="flashcard-wrap">
                         <div class="flashcard-progress" title="本轮进度 ${progressPct}%">
                           <div class="flashcard-progress-bar" style="width:${progressPct}%;"></div>
                         </div>
                         <div class="flashcard-meta">
                           <span class="muted">进度 ${Math.min(state.reviewMastered + 1, state.reviewTotal)} / ${state.reviewTotal} · 剩余 ${state.reviewQueue.length} 张 · 已复习 ${curCard.review_count || 0} 次</span>
                           <div style="display:flex;gap:4px;align-items:center;">
                             <button class="icon-btn" id="vb-rev-spk" title="朗读 (R)">${raw(SVG.volume)}</button>
                             <button class="icon-btn" id="vb-rev-open" title="在主翻译窗查看完整释义与例句">${raw(SVG.expand)}</button>
                             ${state.reviewQueue.length > 1 ? html`<button class="btn" id="vb-rev-skip" style="padding:2px 8px;font-size:var(--fs-xxs);" title="跳过到队尾 (S)">跳过</button>` : ""}
                             <button class="btn" id="vb-rev-restart" style="padding:2px 8px;font-size:var(--fs-xxs);">重来</button>
                           </div>
                         </div>
                         <div class="flashcard-box ${state.reviewRevealed ? "is-revealed" : "is-clickable"}" id="vb-rev-card">
                           ${
                             state.reviewMode === "zh2en"
                               ? html`<div class="flashcard-prompt">${linesWithBreaks(curCard.meaning || "(暂无释义)")}</div>
                                  ${
                                    state.reviewRevealed
                                      ? html`<div class="flashcard-meaning">
                                           <div class="flashcard-word">${curCard.word}</div>
                                           ${curCard.phonetic ? html`<div class="muted" style="font-size:var(--fs-sm);margin-top:4px;">${curCard.phonetic}</div>` : ""}
                                         </div>`
                                      : html`<button class="btn btn-primary" id="vb-rev-show" style="margin-top:10px;">显示单词并朗读 (Space)</button>`
                                  }`
                               : html`<div class="flashcard-word">${curCard.word}</div>
                                  ${curCard.phonetic ? html`<div class="muted" style="font-size:var(--fs-sm);">${curCard.phonetic}</div>` : ""}
                                  ${
                                    state.reviewRevealed
                                      ? html`<div class="flashcard-meaning">${linesWithBreaks(curCard.meaning || "(暂无释义)")}</div>`
                                      : html`<button class="btn btn-primary" id="vb-rev-show" style="margin-top:10px;">显示释义并朗读 (Space)</button>`
                                  }`
                           }
                         </div>
                         ${
                           state.reviewRevealed
                             ? html`<div class="flashcard-actions">
                                  <button class="btn" id="vb-rev-again">不熟，稍后重来 (1 / ←)</button>
                                  <button class="btn btn-primary" id="vb-rev-know">记住了 +1 (2 / → / Enter)</button>
                                </div>`
                             : html`<div class="muted" style="text-align:center;">Space 揭晓并朗读 · R 重听 · S 跳过 · 1/← 不熟 · 2/→/Enter 记住了</div>`
                         }
                       </div>`
                }`
            : html`<div class="form-row">
                <input class="text-input" id="vb-search" value="${state.vocabSearch}" placeholder="搜索单词、释义或历史记录…" />
                ${
                  state.vocabSubTab === "vocab"
                    ? html`<button class="btn" id="vb-exp-anki" title="复制并下载 Anki TSV">导出 Anki</button>
                       <button class="btn" id="vb-exp-csv" title="复制并下载 CSV">CSV</button>
                       <button class="btn" id="vb-exp-md" title="复制并下载 Markdown">MD</button>`
                    : html`<button class="btn" id="vb-clear-hist">清空历史</button>`
                }
              </div>
              <div class="muted" id="vb-msg" style="color:var(--accent);${state.vocabMsg ? "" : "display:none;"}">${state.vocabMsg}</div>
              <div class="vocab-list" id="vb-list"></div>`
        }
      </div>
    `
  );

  document.getElementById("vb-tab-vocab").onclick = () => {
    state.vocabSubTab = "vocab";
    state.vocabMsg = "";
    render();
  };
  document.getElementById("vb-tab-review").onclick = () => {
    state.vocabSubTab = "review";
    state.vocabMsg = "";
    if (!state.reviewQueue.length && state.vocabItems.length) {
      review.startReviewSession();
    }
    render();
  };
  document.getElementById("vb-tab-hist").onclick = () => {
    state.vocabSubTab = "history";
    state.vocabMsg = "";
    render();
  };

  if (state.vocabSubTab === "review") {
    const selRevScope = document.getElementById("vb-rev-scope");
    if (selRevScope) {
      selRevScope.onchange = (e) => {
        state.reviewScope = e.target.value;
        e.target.blur();
        review.startReviewSession();
        render();
      };
    }
    const selRevOrder = document.getElementById("vb-rev-order");
    if (selRevOrder) {
      selRevOrder.onchange = (e) => {
        state.reviewOrder = e.target.value;
        e.target.blur();
        review.startReviewSession();
        render();
      };
    }
    const selRevMode = document.getElementById("vb-rev-mode");
    if (selRevMode) {
      selRevMode.onchange = (e) => {
        state.reviewMode = e.target.value;
        e.target.blur();
        state.reviewRevealed = false;
        render();
      };
    }
    const chkRevAutoSpk = document.getElementById("vb-rev-autospk");
    if (chkRevAutoSpk) {
      chkRevAutoSpk.onchange = (e) => {
        state.reviewAutoSpeak = e.target.checked;
        e.target.blur();
        try {
          localStorage.setItem("hd_review_auto_speak", state.reviewAutoSpeak ? "1" : "0");
        } catch {}
      };
    }
    const btnRevAll = document.getElementById("vb-rev-all");
    if (btnRevAll) {
      btnRevAll.onclick = () => {
        state.reviewScope = "all";
        review.startReviewSession();
        render();
      };
    }
    const btnRevWeak = document.getElementById("vb-rev-weak");
    if (btnRevWeak) {
      btnRevWeak.onclick = () => {
        review.startReviewSession(new Set(state.reviewWeakWords));
        render();
      };
    }
    const btnRevRestart = document.getElementById("vb-rev-restart");
    if (btnRevRestart) {
      btnRevRestart.onclick = (e) => {
        e.currentTarget.blur();
        review.startReviewSession();
        render();
      };
    }
    const btnRevSpk = document.getElementById("vb-rev-spk");
    if (btnRevSpk && curCard) {
      btnRevSpk.onclick = (e) => {
        e.currentTarget.blur();
        review.speakReviewCard(curCard);
      };
    }
    const btnRevOpen = document.getElementById("vb-rev-open");
    if (btnRevOpen && curCard) {
      btnRevOpen.onclick = (e) => {
        e.currentTarget.blur();
        invoke("open_window", { label: "mini", query: curCard.word });
      };
    }
    const btnRevSkip = document.getElementById("vb-rev-skip");
    if (btnRevSkip) {
      btnRevSkip.onclick = (e) => {
        e.currentTarget.blur();
        review.skipReviewCard();
      };
    }
    const cardEl = document.getElementById("vb-rev-card");
    if (cardEl && !state.reviewRevealed) {
      cardEl.onclick = (e) => {
        if (e.target.closest("button")) return;
        review.revealReviewCard();
      };
    }
    const btnRevShow = document.getElementById("vb-rev-show");
    if (btnRevShow) {
      btnRevShow.onclick = (e) => {
        e.currentTarget.blur();
        review.revealReviewCard();
      };
    }
    const btnRevAgain = document.getElementById("vb-rev-again");
    if (btnRevAgain) {
      btnRevAgain.onclick = (e) => {
        e.currentTarget.blur();
        review.markReviewAgain();
      };
    }
    const btnRevKnow = document.getElementById("vb-rev-know");
    if (btnRevKnow) {
      btnRevKnow.onclick = (e) => {
        e.currentTarget.blur();
        review.markReviewKnow();
      };
    }
    return;
  }

  // Initial list populate + in-place search updates (never destroys #vb-search focus/IME)
  patchVocabListInPlace(pane, state);

  const searchEl = document.getElementById("vb-search");
  if (searchEl) {
    searchEl.oninput = () => {
      state.vocabSearch = searchEl.value;
      patchVocabListInPlace(pane, state);
    };
  }

  const setVocabMsg = (msg) => {
    state.vocabMsg = msg;
    const msgEl = document.getElementById("vb-msg");
    if (msgEl) {
      msgEl.textContent = msg;
      msgEl.style.display = msg ? "" : "none";
    }
  };

  const doExport = async (fmt, ext, mime) => {
    if (!state.vocabItems.length) {
      setVocabMsg("生词本为空，暂无可导出内容");
      return;
    }
    try {
      const content = await invoke("export_vocab", { format: fmt });
      await invoke("copy_text", { text: content }).catch(() => {});
      const blob = new Blob([content], { type: mime });
      const url = URL.createObjectURL(blob);
      const a = document.createElement("a");
      a.href = url;
      a.download = `hoverdict-vocab.${ext}`;
      a.click();
      setTimeout(() => URL.revokeObjectURL(url), 1000);
      setVocabMsg(`✓ 已导出 ${state.vocabItems.length} 条生词（${ext.toUpperCase()}）并复制到剪贴板`);
    } catch (err) {
      setVocabMsg(`导出失败：${err}`);
    }
  };

  const btnAnki = document.getElementById("vb-exp-anki");
  if (btnAnki) btnAnki.onclick = () => doExport("anki", "tsv", "text/tab-separated-values;charset=utf-8");
  const btnCsv = document.getElementById("vb-exp-csv");
  if (btnCsv) btnCsv.onclick = () => doExport("csv", "csv", "text/csv;charset=utf-8");
  const btnMd = document.getElementById("vb-exp-md");
  if (btnMd) btnMd.onclick = () => doExport("markdown", "md", "text/markdown;charset=utf-8");

  const btnClearHist = document.getElementById("vb-clear-hist");
  if (btnClearHist) {
    btnClearHist.onclick = async () => {
      await invoke("clear_query_history").catch(() => {});
      state.historyItems = [];
      setVocabMsg("✓ 已清空查词历史");
      patchVocabListInPlace(pane, state);
    };
  }
}
