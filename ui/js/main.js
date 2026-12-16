import { invoke, listen, ROUTE, applyTheme } from "./shared.js";
import { mountMini } from "./mini.js";
import { mountPop } from "./pop.js";
import { mountHover } from "./hover.js";
import { mountOverlay } from "./overlay.js";
import { mountSettings } from "./settings.js";
import { mountSnip } from "./snip.js";

if (["mini", "pop", "hover", "overlay"].includes(ROUTE)) {
  window.addEventListener(
    "pointerdown",
    () => {
      invoke("mark_internal_click", { label: ROUTE }).catch(() => {});
    },
    true
  );
}

// Disable default browser right-click menu across all windows except inside editable inputs or text selections
window.addEventListener("contextmenu", (ev) => {
  if (ev.defaultPrevented) return;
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

async function boot() {
  let themeMode = "auto";
  let lastFontSize = 14;
  const applyInfo = (info) => {
    if (!info) return;
    if (info.theme_mode) themeMode = info.theme_mode;
    if (info.font_size) lastFontSize = info.font_size;
    applyTheme(info);
  };
  try {
    const info = await invoke("get_theme");
    applyInfo(info);
  } catch {}
  listen("theme-changed", (e) => applyInfo(e.payload));

  // Follow live OS dark/light mode changes when user selected "auto" theme
  if (window.matchMedia) {
    const mq = window.matchMedia("(prefers-color-scheme: dark)");
    const onSchemeChange = (ev) => {
      if (themeMode === "auto") {
        applyTheme({ dark: !!ev.matches, font_size: lastFontSize });
      }
    };
    if (mq.addEventListener) mq.addEventListener("change", onSchemeChange);
    else if (mq.addListener) mq.addListener(onSchemeChange);
  }

  if (ROUTE === "pop") return mountPop();
  if (ROUTE === "hover") return mountHover();
  if (ROUTE === "overlay") return mountOverlay();
  if (ROUTE === "settings") return mountSettings();
  if (ROUTE === "snip" || ROUTE.startsWith("snip-")) return mountSnip();
  return mountMini();
}

boot();
