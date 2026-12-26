#!/usr/bin/env bash
# Run after quitting HoverDict. Preview by default.
set -euo pipefail
apply=0 data=0 credentials=0
for arg in "$@"; do
  case "$arg" in
    --apply) apply=1 ;;
    --dry-run) apply=0 ;;
    --purge-data) data=1 ;;
    --purge-credentials) credentials=1 ;;
    *) echo "Usage: uninstall.sh [--apply] [--purge-data] [--purge-credentials]" >&2; exit 2 ;;
  esac
done
[[ "$HOME" == /* && "$HOME" != / ]] || exit 2
dir="${HOVERDICT_INSTALL_DIR:-$HOME/.local/bin}"
if [[ -z "${HOVERDICT_INSTALL_DIR:-}" && -f "${BASH_SOURCE[0]:-}" ]]; then
  here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
  if [[ -f "$here/hoverdict" ]]; then dir="$here"; fi
fi
bin="$dir/hoverdict"
flag=--hoverdict-purge-referenced-credentials
if [[ "$dir" != /* || -L "$bin" || ! -f "$bin" || ! -x "$bin" ]] ||
   ! LC_ALL=C grep -aFq -- "$flag" "$bin"; then
  echo "Cannot identify a current HoverDict installation at $bin. Set HOVERDICT_INSTALL_DIR or inspect manually." >&2
  exit 1
fi
case "$(uname -s)" in
  Darwin)
    cfg="$HOME/Library/Application Support/HoverDict"
    cache="$HOME/Library/Caches/HoverDict"
    entries=("$HOME/Library/LaunchAgents/io.github.hoverdict.macos.plist") ;;
  Linux)
    base="${XDG_CONFIG_HOME:-$HOME/.config}"
    cfg="$base/hoverdict"
    cache="${XDG_CACHE_HOME:-$HOME/.cache}/hoverdict"
    entries=("$base/autostart/io.github.hoverdict.desktop" "$base/autostart/io.github.hoverdict.linux.desktop"
      "$HOME/.local/share/applications/io.github.hoverdict.desktop"
      "$HOME/.local/share/icons/hicolor/512x512/apps/io.github.hoverdict.png") ;;
  *) exit 2 ;;
esac
[[ "$cfg" == /* && "$cache" == /* ]] || exit 2
printf 'Program and launch entries (shared across installations)\n  %s\n' "$bin"
printf '  %s\n' "${entries[@]}"
if ((credentials)); then echo "Delete keyring accounts referenced in $cfg/config.json"; fi
if ((data)); then printf 'Delete user data and cache\n  %s\n  %s\n' "$cfg" "$cache"; fi
if ((!apply)); then echo "Preview only. Quit HoverDict and pass --apply to proceed."; exit 0; fi
if command -v pgrep >/dev/null && pgrep -u "$(id -u)" -x hoverdict >/dev/null; then
  echo "Quit HoverDict before uninstalling." >&2; exit 1
fi
if ((credentials)); then "$bin" "$flag" "$cfg/config.json"; fi
rm -f -- "${entries[@]}"
if ((data)); then rm -rf -- "$cfg" "$cache"; fi
rm -f -- "$bin"
echo "Removed the listed items. Check custom shortcuts and older installations separately."
