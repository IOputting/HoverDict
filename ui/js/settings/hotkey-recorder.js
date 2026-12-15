import { invoke, esc } from "../shared.js";

export function getSelectionMode(cfg) {
  if (["hotkey", "popup", "both", "none"].includes(cfg.selection_trigger_mode)) {
    return cfg.selection_trigger_mode;
  }
  return cfg.enable_mouse_selection_popup ? "both" : "hotkey";
}

export function setRecording(flag) {
  invoke("set_hotkey_recording", { recording: !!flag }).catch(() => {});
}

export function modKeyName(ev) {
  if (ev.key === "Control") return "Ctrl";
  if (ev.key === "Alt") return "Alt";
  if (ev.key === "Shift") return "Shift";
  if (ev.key === "Meta") return "Super";
  return null;
}

export function formatKeyEvent(ev) {
  const modOnly = new Set(["Control", "Shift", "Alt", "Meta"]);
  if (modOnly.has(ev.key)) return null;
  let main = "";
  const code = ev.code || "";
  if (/^Key[A-Z]$/.test(code)) {
    main = code.slice(3);
  } else if (/^Digit[0-9]$/.test(code)) {
    main = code.slice(5);
  } else if (/^F([1-9]|1[0-2])$/.test(code)) {
    main = code;
  } else if (code === "Space") {
    main = "Space";
  } else if (code === "Tab") {
    main = "Tab";
  } else if (code === "Enter") {
    main = "Enter";
  } else if (/^[a-zA-Z0-9]$/.test(ev.key)) {
    main = ev.key.toUpperCase();
  } else {
    return null;
  }
  const parts = [];
  if (ev.ctrlKey) parts.push("Ctrl");
  if (ev.altKey) parts.push("Alt");
  if (ev.shiftKey) parts.push("Shift");
  if (ev.metaKey) parts.push("Super");
  // Require at least one modifier for non-function keys to avoid blocking normal typing
  if (parts.length === 0 && !/^F([1-9]|1[0-2])$/.test(main)) {
    return null;
  }
  parts.push(main);
  return parts.join("+");
}

export function renderHotkeyRow(cfg, k, lbl, extraHint = "") {
  return `
    <div class="form-row">
      <span class="form-label">${lbl}</span>
      <div class="hk-box">
        <input class="text-input hk-input" data-hk="${k}" value="${esc(cfg.hotkeys[k] || "")}" readonly placeholder="点击录入快捷键" title="点击后直接按下组合键录入，按 Backspace 清空" />
        <button type="button" class="hk-clear" data-hk-clear="${k}" title="清空快捷键">×</button>
      </div>
    </div>
    ${extraHint}
  `;
}

export function bindHotkeyRecorders(container, ctx) {
  const { cfg, autoSave } = ctx;
  container.querySelectorAll("input[data-hk]").forEach((el) => {
    const hkKey = el.dataset.hk;
    const allowSingleMod = hkKey === "translate_selection";
    let pendingSingleMod = null;

    el.addEventListener("focus", () => {
      pendingSingleMod = null;
      setRecording(true);
      el.classList.add("recording");
      el.value = "";
      el.placeholder = allowSingleMod
        ? "请按下单键(如 Ctrl)或组合键 (Esc 取消)"
        : "请按下快捷键 (Esc 取消)";
    });
    el.addEventListener("blur", () => {
      pendingSingleMod = null;
      setRecording(false);
      el.classList.remove("recording");
      el.placeholder = "点击录入快捷键";
      el.value = cfg.hotkeys[hkKey] || "";
    });
    el.addEventListener("keydown", (ev) => {
      ev.preventDefault();
      ev.stopPropagation();
      if (ev.key === "Escape") {
        pendingSingleMod = null;
        el.blur();
        return;
      }
      if (
        (ev.key === "Backspace" || ev.key === "Delete") &&
        !ev.ctrlKey &&
        !ev.altKey &&
        !ev.shiftKey &&
        !ev.metaKey
      ) {
        pendingSingleMod = null;
        cfg.hotkeys[hkKey] = "";
        el.value = "";
        autoSave(true);
        el.blur();
        return;
      }
      const mName = modKeyName(ev);
      if (mName) {
        if (allowSingleMod) {
          const activeCount = [ev.ctrlKey, ev.altKey, ev.shiftKey, ev.metaKey].filter(Boolean).length;
          if (activeCount === 1) {
            pendingSingleMod = mName;
            el.value = `${mName}（松开确认，或继续按键组合）`;
          } else {
            pendingSingleMod = null;
            el.value = "";
          }
        }
        return;
      }
      pendingSingleMod = null;
      const spec = formatKeyEvent(ev);
      if (spec) {
        cfg.hotkeys[hkKey] = spec;
        el.value = spec;
        autoSave(true);
        el.blur();
      }
    });
    el.addEventListener("keyup", (ev) => {
      if (!allowSingleMod || !pendingSingleMod) return;
      const mName = modKeyName(ev);
      if (mName && mName === pendingSingleMod) {
        ev.preventDefault();
        ev.stopPropagation();
        const chosen = pendingSingleMod;
        pendingSingleMod = null;
        cfg.hotkeys[hkKey] = chosen;
        el.value = chosen;
        autoSave(true);
        el.blur();
      }
    });
  });

  container.querySelectorAll("button[data-hk-clear]").forEach((btn) => {
    btn.onclick = () => {
      const hkKey = btn.dataset.hkClear;
      cfg.hotkeys[hkKey] = "";
      const inp = container.querySelector(`input[data-hk="${hkKey}"]`);
      if (inp) inp.value = "";
      autoSave(true);
    };
  });
}
