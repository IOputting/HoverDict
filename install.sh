#!/usr/bin/env bash
# Zero-relogin installer for HoverDict (Rust + Tauri v2)
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BIN_PATH="${ROOT_DIR}/src-tauri/target/release/hoverdict"

echo "Building HoverDict release binary..."
(cd "${ROOT_DIR}/src-tauri" && cargo build --release)

mkdir -p "${HOME}/.local/bin" \
         "${HOME}/.local/share/applications" \
         "${HOME}/.local/share/icons/hicolor/512x512/apps"

# Clean up old Easydict launcher/symlinks if present
rm -f "${HOME}/.local/share/applications/io.github.easydict.linux.desktop" \
      "${HOME}/.local/bin/easydict" \
      "${HOME}/.local/bin/easydict-ctl"

ln -sf "${BIN_PATH}" "${HOME}/.local/bin/hoverdict"
cp "${ROOT_DIR}/src-tauri/icons/icon.png" "${HOME}/.local/share/icons/hicolor/512x512/apps/io.github.hoverdict.linux.png"

cat > "${HOME}/.local/share/applications/io.github.hoverdict.linux.desktop" << EOF
[Desktop Entry]
Name=HoverDict
Comment=Fast, minimalist hover OCR & selection translator for Linux (Wayland & X11)
Exec=${HOME}/.local/bin/hoverdict
Icon=io.github.hoverdict.linux
Terminal=false
Type=Application
Categories=Utility;Office;Dictionary;
StartupWMClass=hoverdict
EOF

echo "✓ Installed binary symlink: ~/.local/bin/hoverdict"
echo "✓ Installed desktop entry: ~/.local/share/applications/io.github.hoverdict.linux.desktop"

# Sync GNOME global shortcuts immediately (zero relogin)
if command -v gsettings >/dev/null 2>&1 && [[ "${XDG_CURRENT_DESKTOP:-}" == *GNOME* ]]; then
  SCHEMA="org.gnome.settings-daemon.plugins.media-keys"
  BASE="/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings"
  declare -A KEYS=(
    [toggle-mini]="<Control><Alt>t"
    [translate-selection]="<Control><Alt>d"
    [ocr-translate]="<Control><Alt>s"
    [ocr-silent]="<Control><Alt><Shift>s"
  )
  PATHS=""
  for act in "${!KEYS[@]}"; do
    p="${BASE}/hoverdict-${act//-/_}/"
    gsettings set "${SCHEMA}.custom-keybinding:${p}" name "HoverDict: ${act}"
    gsettings set "${SCHEMA}.custom-keybinding:${p}" command "${HOME}/.local/bin/hoverdict --ctl ${act}"
    gsettings set "${SCHEMA}.custom-keybinding:${p}" binding "${KEYS[$act]}"
    PATHS+="'${p}', "
  done
  gsettings set "${SCHEMA}" custom-keybindings "[${PATHS%, }]"
  echo "✓ Synced 4 GNOME shortcuts (active immediately, no relogin)"
fi

echo ""
echo "Done! Launch with: hoverdict"
