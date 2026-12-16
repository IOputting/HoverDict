#!/usr/bin/env bash
# One-click complete uninstaller for HoverDict (Linux & macOS)
# Removes binary, launcher/autostart entries, GNOME keybindings, config files, and all caches.
set -euo pipefail

OS="$(uname -s)"
INSTALL_DIR="${HOVERDICT_INSTALL_DIR:-${HOME}/.local/bin}"

echo "Stopping HoverDict..."
if [[ -x "${INSTALL_DIR}/hoverdict" ]]; then
  "${INSTALL_DIR}/hoverdict" --ctl quit >/dev/null 2>&1 || true
  sleep 0.3
fi
pkill -x hoverdict >/dev/null 2>&1 || true

echo "Removing binary..."
rm -f "${INSTALL_DIR}/hoverdict"

if [[ "${OS}" == "Linux" ]]; then
  CFG_BASE="${XDG_CONFIG_HOME:-${HOME}/.config}"
  CACHE_BASE="${XDG_CACHE_HOME:-${HOME}/.cache}"
  DATA_BASE="${XDG_DATA_HOME:-${HOME}/.local/share}"

  echo "Removing desktop entry, icon, and autostart..."
  rm -f "${HOME}/.local/share/applications/io.github.hoverdict.desktop" \
        "${HOME}/.local/share/applications/io.github.hoverdict.linux.desktop" \
        "${HOME}/.local/share/applications/io.github.easydict.linux.desktop" \
        "${HOME}/.local/share/icons/hicolor/512x512/apps/io.github.hoverdict.png" \
        "${HOME}/.local/share/icons/hicolor/512x512/apps/io.github.hoverdict.linux.png" \
        "${CFG_BASE}/autostart/io.github.hoverdict.desktop" \
        "${CFG_BASE}/autostart/io.github.hoverdict.linux.desktop"

  if command -v gsettings >/dev/null 2>&1; then
    SCHEMA="org.gnome.settings-daemon.plugins.media-keys"
    BASE="/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings"
    CUR="$(gsettings get "${SCHEMA}" custom-keybindings 2>/dev/null || true)"
    if [[ -n "${CUR}" && "${CUR}" == *"hoverdict-"* ]]; then
      FILTERED="$(python3 -c '
import ast, sys
try:
    items = ast.literal_eval(sys.argv[1])
except Exception:
    sys.exit(0)
kept = [p for p in items if "/hoverdict-" not in p]
print(kept)
' "${CUR}" 2>/dev/null || true)"
      if [[ -n "${FILTERED}" ]]; then
        gsettings set "${SCHEMA}" custom-keybindings "${FILTERED}" 2>/dev/null || true
      fi
      for act in toggle_mini translate_selection ocr_translate ocr_silent; do
        gsettings reset-recursively "${SCHEMA}.custom-keybinding:${BASE}/hoverdict-${act}/" 2>/dev/null || true
      done
    fi
  fi

  echo "Removing config and cache directories..."
  rm -rf "${CFG_BASE}/hoverdict" \
         "${CFG_BASE}/easydict-linux" \
         "${CFG_BASE}/HoverDict" \
         "${CACHE_BASE}/hoverdict" \
         "${CACHE_BASE}/easydict-linux" \
         "${CACHE_BASE}/HoverDict" \
         "${CACHE_BASE}/io.github.hoverdict" \
         "${CACHE_BASE}/io.github.hoverdict.linux" \
         "${DATA_BASE}/io.github.hoverdict" \
         "${DATA_BASE}/io.github.hoverdict.linux"

  if [[ -n "${XDG_RUNTIME_DIR:-}" ]]; then
    rm -f "${XDG_RUNTIME_DIR}/hoverdict.sock"
  fi
elif [[ "${OS}" == "Darwin" ]]; then
  echo "Removing LaunchAgent, config, and cache directories..."
  rm -f "${HOME}/Library/LaunchAgents/io.github.hoverdict.macos.plist"
  rm -rf "${HOME}/Library/Application Support/HoverDict" \
         "${HOME}/Library/Application Support/io.github.hoverdict" \
         "${HOME}/Library/Application Support/io.github.hoverdict.linux" \
         "${HOME}/Library/Caches/HoverDict" \
         "${HOME}/Library/Caches/io.github.hoverdict" \
         "${HOME}/Library/Caches/io.github.hoverdict.linux" \
         "${HOME}/Library/WebKit/io.github.hoverdict" \
         "${HOME}/Library/WebKit/io.github.hoverdict.linux"
fi

echo "Removing temporary files..."
rm -rf /tmp/hoverdict-*.sock /tmp/hd_*

echo ""
echo "HoverDict and all configuration/cache files have been completely removed."
