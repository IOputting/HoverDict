#!/usr/bin/env bash
# Exercise the platform archive with no network, GUI prompts or writes to the user's HOME.
set -euo pipefail
archive=$1
export HOME
HOME=$(mktemp -d)
trap 'rm -rf "$HOME"' EXIT
export HOVERDICT_NO_LAUNCH=1
export HOVERDICT_INSTALL_DIR="$HOME/Test Apps"
export fixture="$PWD/dist"
export tag="v$(awk -F '"' '/^version = "/ {print $2; exit}' Cargo.toml)"
unset HOVERDICT_VERSION
mkdir "$HOME/bin"
cat > "$HOME/bin/curl" <<'MOCK'
#!/usr/bin/env bash
set -eu
for arg in "$@"; do
  case "$arg" in
    https://api.github.com/*/releases/latest) printf '{"tag_name":"%s"}\n' "$tag"; exit 0 ;;
    */releases/latest)
      [[ "${TEST_NO_REDIRECT:-0}" != 1 ]] || exit 22
      echo "https://github.com/IOputting/HoverDict/releases/tag/$tag"; exit 0 ;;
    */releases/download/"$tag"/*) asset=${arg##*/} ;;
  esac
done
cp "$fixture/$asset" "${!#}"
MOCK
chmod +x "$HOME/bin/curl"
export PATH="$HOME/bin:$PATH"
if [[ "$(uname -s)" == Linux ]]; then
  test "$archive" = "HoverDict-linux-x86_64.tar.gz"
  unset HOVERDICT_INSTALL_DIR XDG_CONFIG_HOME XDG_CACHE_HOME DBUS_SESSION_BUS_ADDRESS
  printf '#!/bin/sh\nexit 1\n' > "$HOME/bin/pkill"
  chmod +x "$HOME/bin/pkill"
  (cd dist && sha256sum "$archive" > SHA256SUMS.txt)
  TEST_NO_REDIRECT=1 bash scripts/install.sh
  bin="$HOME/.local/bin/hoverdict"
  entry="$HOME/.local/share/applications/io.github.hoverdict.desktop"
  test -x "$bin"
  cmp dist/HoverDict/hoverdict "$bin"
  grep -Fx "Exec=\"$bin\"" "$entry"
  test -s "$HOME/.local/share/icons/hicolor/512x512/apps/io.github.hoverdict.png"
  bash scripts/uninstall.sh --dry-run
  test -x "$bin"
  bash scripts/uninstall.sh --apply
  test ! -e "$bin"
  test ! -e "$entry"
  exit 0
fi
test "$archive" = "HoverDict-macos-$(uname -m).tar.gz"
# Reproduce the pre-bundle layout without fetching a public release.
(
  export fixture="$HOME/legacy" tag=v0.4.4
  unset HOVERDICT_INSTALL_DIR
  mkdir "$fixture"
  tar -czf "$fixture/$archive" -C dist HoverDict/hoverdict
  (cd "$fixture" && shasum -a 256 "$archive" > SHA256SUMS.txt)
  bash scripts/install.sh
  cmp "$HOME/.local/bin/hoverdict" dist/HoverDict/hoverdict
  test -x "$HOME/.local/bin/hoverdict"
  if tag=v999.0.0 bash scripts/install.sh; then echo "Accepted missing bundle"; exit 1; fi
  bash scripts/uninstall.sh --apply
  test ! -e "$HOME/.local/bin/hoverdict"
)
(cd dist && shasum -a 256 "$archive" > SHA256SUMS.txt)
bash scripts/install.sh
app="$HOVERDICT_INSTALL_DIR/HoverDict.app"
test -x "$app/Contents/Helpers/macos_ocr_helper"
test "$("$app/Contents/MacOS/hoverdict" --version)" = "HoverDict ${tag#v} $GITHUB_SHA"
HOVERDICT_VERSION="$tag" bash scripts/install.sh
# A different requested tag must fail even when the fixture checksum is valid.
if tag=v999.0.0 HOVERDICT_VERSION=v999.0.0 bash scripts/install.sh 2>"$HOME/version.log"; then
  echo "Accepted wrong bundle version"; exit 1
fi
grep -q 'does not match v999.0.0' "$HOME/version.log"
echo "bad  $archive" > dist/SHA256SUMS.txt
if bash scripts/install.sh 2>"$HOME/checksum.log"; then echo "Accepted bad checksum"; exit 1; fi
grep -q 'SHA-256 checksum mismatch' "$HOME/checksum.log"
codesign --verify --strict --deep "$app"
# The uninstaller next to a portable copy must not target a different installed app.
mkdir "$HOME/portable" "$HOME/Applications"
cp dist/HoverDict/hoverdict scripts/uninstall.sh "$HOME/portable/"
ditto "$app" "$HOME/Applications/HoverDict.app"
(unset HOVERDICT_INSTALL_DIR; bash "$HOME/portable/uninstall.sh" --apply)
test ! -e "$HOME/portable/hoverdict"
test -d "$HOME/Applications/HoverDict.app"
bash scripts/uninstall.sh --dry-run
test -d "$app"
bash scripts/uninstall.sh --apply
test ! -e "$app"
