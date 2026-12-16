import { invoke, listen, SVG, html, raw, setHtml } from "./shared.js";
import { setRecording } from "./settings/hotkey-recorder.js";
import { renderGeneralTab } from "./settings/tab-general.js";
import { renderServicesTab } from "./settings/tab-services.js";
import { renderCaptureTab } from "./settings/tab-capture.js";
import { renderHotkeysTab } from "./settings/tab-hotkeys.js";
import { renderNetworkTab } from "./settings/tab-network.js";
import {
  createReviewController,
  patchVocabListInPlace,
  renderVocabTab,
} from "./settings/tab-vocab.js";

const NAV_ITEMS = [
  ["general", "常规", SVG.settings],
  [
    "services",
    "翻译服务",
    `<svg viewBox="0 0 24 24"><path d="m5 8 6 6"/><path d="m4 14 6-6 2-3"/><path d="M2 5h12"/><path d="M7 2h1"/><path d="m22 22-5-10-5 10"/><path d="M14 18h6"/></svg>`,
  ],
  [
    "capture",
    "取词设置",
    `<svg viewBox="0 0 24 24"><path d="M3 7V5a2 2 0 0 1 2-2h2"/><path d="M17 3h2a2 2 0 0 1 2 2v2"/><path d="M21 17v2a2 2 0 0 1-2 2h-2"/><path d="M7 21H5a2 2 0 0 1-2-2v-2"/><circle cx="12" cy="12" r="2"/></svg>`,
  ],
  [
    "hotkeys",
    "快捷键",
    `<svg viewBox="0 0 24 24"><rect x="2" y="4" width="20" height="16" rx="2"/><path d="M6 8h.01"/><path d="M10 8h.01"/><path d="M14 8h.01"/><path d="M18 8h.01"/><path d="M8 12h.01"/><path d="M12 12h.01"/><path d="M16 12h.01"/><path d="M7 16h10"/></svg>`,
  ],
  ["vocab", "生词与历史", SVG.book],
  [
    "network",
    "网络与关于",
    `<svg viewBox="0 0 24 24"><circle cx="12" cy="12" r="10"/><path d="M2 12h20"/><path d="M12 2a15.3 15.3 0 0 1 4 10 15.3 15.3 0 0 1-4 10 15.3 15.3 0 0 1-4-10 15.3 15.3 0 0 1 4-10z"/></svg>`,
  ],
];

const TAB_RENDERERS = {
  general: renderGeneralTab,
  services: renderServicesTab,
  capture: renderCaptureTab,
  hotkeys: renderHotkeysTab,
  vocab: renderVocabTab,
  network: renderNetworkTab,
};

export async function mountSettings() {
  const [
    cfg,
    appVersion,
    justUpdated,
    catalogList,
    resolvedIcons,
    initialLogInfo,
    canReauthScreencast,
    initialSecretStatus,
  ] = await Promise.all([
    invoke("get_config"),
    invoke("get_app_version").catch(() => ""),
    invoke("take_just_updated").catch(() => null),
    invoke("get_service_catalog").catch(() => []),
    invoke("resolve_service_icons").catch(() => ({})),
    invoke("get_log_info").catch(() => ({ path: "", size_bytes: 0 })),
    invoke("can_reauth_screencast").catch(() => false),
    invoke("get_secret_status").catch(() => ({ backend: "", undecryptable_services: [] })),
  ]);

  const catalogMap = new Map((catalogList || []).map((m) => [m.id, m]));
  const iconDisplayMap = { ...(resolvedIcons || {}) };
  const root = document.getElementById("app");

  const state = {
    tab: justUpdated ? "network" : "general",
    selectedSvc: cfg.service_order[0] || "youdao",
    logInfo: initialLogInfo || { path: "", size_bytes: 0 },
    secretStatus: initialSecretStatus || { backend: "", undecryptable_services: [] },
    checkingUpdate: false,
    applyingUpdate: false,
    availableUpdate: null,
    updateMsg: justUpdated ? `✓ 已成功更新至 v${justUpdated}` : "",
    updateMsgColor: justUpdated ? "#22c55e" : "",
    logMsg: "",
    saveStatusText: "所有更改自动保存并即时生效",
    saveStatusColor: "",
    lastSavedHotkeys: { ...(cfg.hotkeys || {}) },
    runningApps: [],
    runningAppsLoaded: false,
    vocabItems: [],
    historyItems: [],
    vocabSubTab: "vocab",
    vocabSearch: "",
    vocabMsg: "",
    reviewQueue: [],
    reviewTotal: 0,
    reviewMastered: 0,
    reviewAgainCount: 0,
    reviewWeakWords: new Set(),
    reviewRevealed: false,
    reviewScope: "all",
    reviewOrder: "weakest",
    reviewMode: "en2zh",
    reviewAutoSpeak: (() => {
      try {
        return localStorage.getItem("hd_review_auto_speak") !== "0";
      } catch {
        return true;
      }
    })(),
  };

  let saveTimer = null;
  let lastRenderedTab = null;

  // Mount static shell once so nav & footer are never torn down on pane re-renders
  setHtml(
    root,
    html`
      <div class="settings-wrap">
        <div class="settings-body">
          <div class="settings-nav">
            ${NAV_ITEMS.map(
              ([id, label, icon]) =>
                html`<button class="nav-item" data-tab="${id}">${raw(icon)}<span>${label}</span></button>`
            )}
          </div>
          <div class="settings-pane" id="pane"></div>
        </div>
        <div class="settings-footer">
          <span class="muted" id="save-status" role="status" aria-live="polite"></span>
        </div>
      </div>
    `
  );

  const pane = document.getElementById("pane");
  const navButtons = Array.from(root.querySelectorAll(".nav-item"));

  function applySaveStatusEl() {
    const st = document.getElementById("save-status");
    if (!st) return;
    st.style.color = state.saveStatusColor;
    st.textContent = state.saveStatusText;
  }

  function svcIcon(sid) {
    if (iconDisplayMap[sid]) return iconDisplayMap[sid];
    const meta = catalogMap.get(sid);
    if (meta && meta.icon) return meta.icon;
    return "icons/CustomOpenAI.png";
  }

  async function persistNow() {
    try {
      const res = await invoke("save_config", { newCfg: cfg });
      if (!res.ok) {
        cfg.hotkeys = { ...state.lastSavedHotkeys };
        state.saveStatusColor = "var(--danger)";
        state.saveStatusText = "快捷键冲突（已恢复原快捷键）：" + res.conflicts.join("；");
        if (state.tab === "hotkeys") render();
        else applySaveStatusEl();
      } else {
        state.lastSavedHotkeys = { ...(cfg.hotkeys || {}) };
        state.saveStatusColor = "var(--success, #16a34a)";
        state.saveStatusText = "✓ 已自动保存并生效";
        applySaveStatusEl();
        invoke("get_secret_status")
          .then((st) => {
            if (!st) return;
            const prevCount = (state.secretStatus?.undecryptable_services || []).length;
            const nextCount = (st.undecryptable_services || []).length;
            state.secretStatus = st;
            if (state.tab === "services" && prevCount !== nextCount) render();
          })
          .catch(() => {});
      }
    } catch (err) {
      state.saveStatusColor = "var(--danger)";
      state.saveStatusText = "保存失败：" + String(err);
      applySaveStatusEl();
    }
  }

  function autoSave(immediate = true) {
    clearTimeout(saveTimer);
    if (immediate) {
      persistNow();
    } else {
      saveTimer = setTimeout(persistNow, 350);
    }
  }

  function refreshRunningApps() {
    invoke("list_running_apps")
      .then((apps) => {
        state.runningApps = Array.isArray(apps) ? apps : [];
        state.runningAppsLoaded = true;
        if (state.tab === "capture") render();
      })
      .catch(() => {
        state.runningAppsLoaded = true;
      });
  }

  const review = createReviewController(state, () => render());

  const ctx = {
    cfg,
    state,
    appVersion,
    canReauthScreencast,
    catalogMap,
    iconDisplayMap,
    root,
    svcIcon,
    autoSave,
    refreshRunningApps,
    review,
    render: () => render(),
  };

  function render() {
    const sameTab = lastRenderedTab === state.tab;
    const prevPaneScroll = sameTab ? pane.scrollTop : 0;
    const prevSvcListScroll = sameTab ? pane.querySelector(".svc-list")?.scrollTop || 0 : 0;
    const prevSvcDetailScroll = sameTab ? pane.querySelector(".svc-detail")?.scrollTop || 0 : 0;
    lastRenderedTab = state.tab;

    for (const btn of navButtons) {
      btn.classList.toggle("active", btn.dataset.tab === state.tab);
    }
    applySaveStatusEl();

    const renderer = TAB_RENDERERS[state.tab];
    if (renderer) renderer(pane, ctx);

    pane.querySelectorAll("img[data-fallback-icon]").forEach((img) => {
      img.addEventListener(
        "error",
        () => {
          img.src = "icons/CustomOpenAI.png";
        },
        { once: true }
      );
    });

    if (sameTab) {
      if (prevPaneScroll) pane.scrollTop = prevPaneScroll;
      const newSvcList = pane.querySelector(".svc-list");
      if (newSvcList && prevSvcListScroll) newSvcList.scrollTop = prevSvcListScroll;
      const newSvcDetail = pane.querySelector(".svc-detail");
      if (newSvcDetail && prevSvcDetailScroll) newSvcDetail.scrollTop = prevSvcDetailScroll;
    } else {
      pane.scrollTop = 0;
    }
  }

  function refreshVocabData() {
    Promise.all([
      invoke("get_vocab").catch(() => []),
      invoke("get_query_history").catch(() => []),
    ]).then(([v, h]) => {
      const prevKeys = new Set(state.vocabItems.map((x) => (x.word || "").toLowerCase()));
      state.vocabItems = Array.isArray(v) ? v : [];
      state.historyItems = Array.isArray(h) ? h : [];

      review.syncAfterVocabRefresh(prevKeys);

      if (state.tab === "vocab") {
        if (state.vocabSubTab !== "review" && patchVocabListInPlace(pane, state)) {
          return;
        }
        render();
      }
    });
  }

  for (const btn of navButtons) {
    btn.onclick = () => {
      setRecording(false);
      state.tab = btn.dataset.tab;
      if (state.tab === "vocab") {
        refreshVocabData();
      }
      render();
    };
  }

  // Disable default browser right-click menu in settings except inside editable inputs or text selections
  window.addEventListener("contextmenu", (ev) => {
    const target = ev.target;
    if (
      target instanceof Element &&
      target.closest("input:not([readonly]):not([type='checkbox']):not([type='range']), textarea")
    ) {
      return;
    }
    const sel = window.getSelection?.()?.toString?.() || "";
    if (sel.trim().length > 0) return;
    ev.preventDefault();
  });

  window.addEventListener("blur", () => setRecording(false));
  window.addEventListener("focus", () => {
    if (state.tab === "vocab") refreshVocabData();
  });

  window.addEventListener("keydown", (ev) => {
    if (state.tab !== "vocab" || state.vocabSubTab !== "review" || !state.reviewQueue.length) return;
    const tag = document.activeElement?.tagName;
    if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") return;
    if (ev.key === " " || ev.code === "Space") {
      ev.preventDefault();
      review.revealReviewCard();
    } else if (ev.key === "r" || ev.key === "R") {
      ev.preventDefault();
      review.speakReviewCard(state.reviewQueue[0]);
    } else if (ev.key === "s" || ev.key === "S") {
      ev.preventDefault();
      review.skipReviewCard();
    } else if (state.reviewRevealed && (ev.key === "1" || ev.key === "ArrowLeft")) {
      ev.preventDefault();
      review.markReviewAgain();
    } else if (state.reviewRevealed && (ev.key === "2" || ev.key === "ArrowRight" || ev.key === "Enter")) {
      ev.preventDefault();
      review.markReviewKnow();
    }
  });

  listen("vocab-updated", () => refreshVocabData());
  listen("history-updated", () => refreshVocabData());
  listen("updated-notice", (e) => {
    const ver = e.payload || appVersion;
    state.tab = "network";
    state.availableUpdate = null;
    state.updateMsg = `✓ 已成功更新至 v${ver}`;
    state.updateMsgColor = "#22c55e";
    render();
  });

  refreshVocabData();
  render();
}
