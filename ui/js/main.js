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

async function boot() {
  try {
    const info = await invoke("get_theme");
    applyTheme(info);
  } catch {}
  listen("theme-changed", (e) => applyTheme(e.payload));

  if (ROUTE === "pop") return mountPop();
  if (ROUTE === "hover") return mountHover();
  if (ROUTE === "overlay") return mountOverlay();
  if (ROUTE === "settings") return mountSettings();
  if (ROUTE === "snip" || ROUTE.startsWith("snip-")) return mountSnip();
  return mountMini();
}

boot();
