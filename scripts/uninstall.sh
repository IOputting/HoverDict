#!/usr/bin/env bash
# Run after quitting HoverDict. Preview by default.
set -euo pipefail
apply=0 data=0 credentials=0 preview=0
for arg in "$@"; do
  case "$arg" in
    --apply) apply=1 ;;
    --dry-run) preview=1 ;;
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
bundle=""
if [[ "$(uname -s)" == Darwin ]]; then
  if [[ -z "${HOVERDICT_INSTALL_DIR:-}" ]]; then
    if [[ -n "${here:-}" && ( -f "$here/hoverdict" || -d "$here/HoverDict.app" ) ]]; then
      dir="$here"
    elif [[ -d "$HOME/Applications/HoverDict.app" && -d /Applications/HoverDict.app ]]; then
      echo "Multiple Mac installations found. Set HOVERDICT_INSTALL_DIR to the intended Applications directory." >&2
      exit 1
    elif [[ -d "$HOME/Applications/HoverDict.app" ]]; then
      dir="$HOME/Applications"
    elif [[ -d "/Applications/HoverDict.app" ]]; then
      dir="/Applications"
    fi
  fi
  bin="$dir/hoverdict"
  if [[ -d "$dir/HoverDict.app" ]]; then
    bundle="$dir/HoverDict.app"
    [[ ! -L "$bundle" && "$dir" == /* && "$dir" != / ]] || exit 1
    [[ "$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$bundle/Contents/Info.plist")" == io.github.hoverdict.macos ]] || exit 1
    bin="$bundle/Contents/MacOS/hoverdict"
  fi
fi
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
printf 'Program and launch entries\n  %s\n' "${bundle:-$bin}"
printf '  %s\n' "${entries[@]}"
if [[ "$(uname -s)" == Linux ]]; then echo "Check GNOME shortcuts targeting $bin for removal"; fi
if ((credentials)); then echo "Delete keyring accounts referenced in $cfg/config.json"; fi
if ((data)); then printf 'Delete user data and cache\n  %s\n  %s\n' "$cfg" "$cache"; fi
if ((!apply || preview)); then echo "Preview only. Quit HoverDict and pass --apply to proceed."; exit 0; fi
if command -v pgrep >/dev/null && pgrep -u "$(id -u)" -x hoverdict >/dev/null; then
  echo "Quit HoverDict before uninstalling." >&2; exit 1
fi
if ((credentials)); then "$bin" "$flag" "$cfg/config.json"; fi
# Remove only the known GNOME actions that still point at this exact executable.
if [[ "$(uname -s)" == Linux && -n "${DBUS_SESSION_BUS_ADDRESS:-}" ]] &&
   command -v gsettings >/dev/null && command -v python3 >/dev/null; then
  python3 - "$bin" <<'PY'
import ast, subprocess, sys
schema = "org.gnome.settings-daemon.plugins.media-keys"
base = "/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings"
def read(key, name):
    raw = subprocess.check_output(["gsettings","get",key,name], text=True).strip()
    return [] if raw == "@as []" else ast.literal_eval(raw)
try:
    paths = read(schema, "custom-keybindings")
    remove = {}
    for action in ("toggle_mini", "translate_selection", "ocr_translate", "ocr_silent"):
        path = f"{base}/hoverdict-{action}/"
        if path not in paths:
            continue
        key = f"{schema}.custom-keybinding:{path}"
        if read(key,"command") in (f"{sys.argv[1]} --ctl {action}", f'"{sys.argv[1]}" --ctl {action}'):
            remove[path] = key
    if remove:
        subprocess.run(["gsettings","set",schema,"custom-keybindings",
                        repr([p for p in paths if p not in remove])], check=True)
        for key in remove.values():
            subprocess.run(["gsettings","reset-recursively",key], check=True)
except (subprocess.CalledProcessError, ValueError, SyntaxError):
    print("Check GNOME shortcuts manually.", file=sys.stderr)
PY
fi
if [[ "$(uname -s)" == Darwin && -f "${entries[0]}" ]]; then
  target=$(/usr/libexec/PlistBuddy -c 'Print :ProgramArguments:0' "${entries[0]}" 2>/dev/null || true)
  if [[ "$target" == "$bin" ]]; then rm -f -- "${entries[0]}"; fi
else
  rm -f -- "${entries[@]}"
fi
if ((data)); then rm -rf -- "$cfg" "$cache"; fi
if [[ -n "$bundle" ]]; then
  rm -rf -- "$bundle"
else
  rm -f -- "$bin"
fi
echo "Removed the listed items. Check custom shortcuts and older installations separately."
