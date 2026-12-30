#!/usr/bin/env bash
# One-click prebuilt installer for HoverDict (Linux x86_64 / macOS arm64 & x86_64)
set -euo pipefail

REPO="IOputting/HoverDict"
INSTALL_DIR="${HOVERDICT_INSTALL_DIR:-${HOME}/.local/bin}"
VERSION="${HOVERDICT_VERSION:-}"

OS="$(uname -s)"
ARCH="$(uname -m)"

case "${OS}" in
  Linux)
    case "${ARCH}" in
      x86_64|amd64) ASSET="HoverDict-linux-x86_64.tar.gz" ;;
      *) echo "Unsupported Linux architecture: ${ARCH}" >&2; exit 1 ;;
    esac
    ;;
  Darwin)
    INSTALL_DIR="${HOVERDICT_INSTALL_DIR:-${HOME}/Applications}"
    case "${ARCH}" in
      arm64|aarch64) ASSET="HoverDict-macos-arm64.tar.gz" ;;
      x86_64) ASSET="HoverDict-macos-x86_64.tar.gz" ;;
      *) echo "Unsupported macOS architecture: ${ARCH}" >&2; exit 1 ;;
    esac
    ;;
  *)
    echo "Unsupported OS: ${OS}. For Windows, run scripts/install.ps1." >&2
    exit 1
    ;;
esac

if ! command -v curl >/dev/null 2>&1; then
  echo "Error: curl is required." >&2
  exit 1
fi

if [[ -z "${VERSION}" ]]; then
  echo "Checking latest HoverDict release..."
  # Resolve the public Latest redirect once. No unauthenticated API quota,
  # JSON parsing, or floating download URLs between the archive and checksum.
  prefix="https://github.com/${REPO}/releases/tag/"
  if latest="$(curl -fsSL --max-time 30 -o /dev/null -w '%{url_effective}' "https://github.com/${REPO}/releases/latest")" &&
     [[ "$latest" == "$prefix"* ]]; then
    VERSION="${latest#"$prefix"}"
  else
    # Keep the API path for networks where the releases page is blocked.
    release="$(curl -fsSL --max-time 30 "https://api.github.com/repos/${REPO}/releases/latest")"
    VERSION="$(printf '%s\n' "$release" | sed -n 's/.*"tag_name":[[:space:]]*"\([^"]*\)".*/\1/p' | sed -n '1p')"
  fi
else
  echo "Using pinned HOVERDICT_VERSION=$VERSION"
fi
[[ "$VERSION" =~ ^v[0-9]+\.[0-9]+\.[0-9]+([.-][A-Za-z0-9.-]+)?$ ]] || {
  echo "Unexpected release tag: $VERSION" >&2; exit 1
}
BIN_PATH="${INSTALL_DIR}/hoverdict"
echo "Target: $OS $ARCH, $INSTALL_DIR"

URL="https://github.com/${REPO}/releases/download/${VERSION}/${ASSET}"
TMP_DIR="$(mktemp -d)"
trap 'rm -rf "${TMP_DIR}"' EXIT

echo "Downloading HoverDict ${VERSION} (${ASSET})..."
curl -fL --progress-bar "${URL}" -o "${TMP_DIR}/${ASSET}"

SUM_URL="https://github.com/${REPO}/releases/download/${VERSION}/SHA256SUMS.txt"
echo "Verifying SHA-256 checksum..."
curl -fsSL "${SUM_URL}" -o "${TMP_DIR}/SHA256SUMS.txt"
EXPECTED_HASH="$(awk -v asset="${ASSET}" '$2 == asset || $2 == "*"asset { print tolower($1); exit }' "${TMP_DIR}/SHA256SUMS.txt")"
if [[ -z "${EXPECTED_HASH}" ]]; then
  echo "Error: SHA-256 entry for ${ASSET} not found in SHA256SUMS.txt." >&2
  exit 1
fi
if command -v sha256sum >/dev/null 2>&1; then
  ACTUAL_HASH="$(sha256sum "${TMP_DIR}/${ASSET}" | awk '{ print tolower($1) }')"
elif command -v shasum >/dev/null 2>&1; then
  ACTUAL_HASH="$(shasum -a 256 "${TMP_DIR}/${ASSET}" | awk '{ print tolower($1) }')"
else
  echo "Error: neither sha256sum nor shasum is installed." >&2
  exit 1
fi
if [[ "${ACTUAL_HASH}" != "${EXPECTED_HASH}" ]]; then
  echo "Error: SHA-256 checksum mismatch! Expected ${EXPECTED_HASH}, got ${ACTUAL_HASH}." >&2
  exit 1
fi

echo "Extracting..."
tar -xzf "${TMP_DIR}/${ASSET}" -C "${TMP_DIR}"

if [[ "$OS" == Darwin ]]; then
  src="$TMP_DIR/HoverDict/HoverDict.app"
  app="$INSTALL_DIR/HoverDict.app"
  # Latest remains v0.4.4 between merging the new installer and publishing
  # the first app bundle. Never treat a damaged new archive as a legacy one.
  if [[ ! -e "$src" && ! -L "$src" && "$VERSION" == v0.4.4 ]]; then
    legacy="$TMP_DIR/HoverDict/hoverdict"
    dir="${HOVERDICT_INSTALL_DIR:-$HOME/.local/bin}"
    dest="$dir/hoverdict"
    if [[ "$dir" != /* || "$dir" == / || -L "$dest" || ! -f "$legacy" || -L "$legacy" ||
          -e "$app" || -e /Applications/HoverDict.app || -e "$HOME/Applications/HoverDict.app" ]]; then
      echo "Cannot safely install standalone $VERSION alongside an app or at $dest." >&2
      exit 1
    fi
    if [[ -e "$dest" ]] && { [[ ! -f "$dest" ]] || ! LC_ALL=C grep -aFq -- '--hoverdict-purge-referenced-credentials' "$dest"; }; then
      echo "Unrecognized executable at $dest. Nothing changed." >&2
      exit 1
    fi
    if pgrep -u "$(id -u)" -x hoverdict >/dev/null; then
      echo "Quit HoverDict and retry." >&2
      exit 1
    fi
    mkdir -p "$dir"
    temp_bin=$(mktemp "$dir/.hoverdict.XXXXXXXX")
    trap 'rm -rf "$TMP_DIR"; rm -f "$temp_bin"' EXIT
    install -m 755 "$legacy" "$temp_bin"
    mv -f "$temp_bin" "$dest"
    echo "Installed $VERSION (standalone, no .app) at $dest"
    if [[ "${HOVERDICT_NO_LAUNCH:-0}" != 1 ]]; then
      "$dest" </dev/null >/dev/null 2>&1 &
    fi
    exit 0
  fi
  if [[ ! -x "$src/Contents/MacOS/hoverdict" || ! -x "$src/Contents/Helpers/macos_ocr_helper" ]]; then
    echo "Release $VERSION predates the Mac app bundle. Nothing was changed. Download manually: https://github.com/$REPO/releases/tag/$VERSION" >&2
    exit 1
  fi
  [[ "$INSTALL_DIR" == /* && ! -L "$app" ]] || { echo "Unsafe Mac installation path" >&2; exit 1; }
  mkdir -p "$INSTALL_DIR"
  replacing=0
  if [[ -e "$app" ]]; then
    id=$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$app/Contents/Info.plist")
    [[ "$id" == io.github.hoverdict.macos ]] || { echo "Unexpected application at $app" >&2; exit 1; }
    echo "Replacing $app ($(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$app/Contents/Info.plist"))"
    replacing=1
  fi
  if pgrep -u "$(id -u)" -x hoverdict >/dev/null; then
    echo "Quit all running copies of HoverDict and retry. No changes made." >&2
    exit 1
  fi
  stage=$(mktemp -d "$INSTALL_DIR/.hoverdict.XXXXXXXX")
  trap 'rm -rf "$TMP_DIR"; if [[ ! -e "$stage/previous.app" ]]; then rm -rf "$stage"; fi' EXIT
  ditto "$src" "$stage/HoverDict.app"
  codesign --verify --strict --deep "$stage/HoverDict.app"
  actual=$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$stage/HoverDict.app/Contents/Info.plist")
  [[ "v$actual" == "$VERSION" ]] || { echo "Bundle version $actual does not match $VERSION" >&2; exit 1; }
  if [[ -e "$app" ]]; then mv "$app" "$stage/previous.app"; fi
  if ! mv "$stage/HoverDict.app" "$app"; then
    if [[ -e "$stage/previous.app" ]]; then mv "$stage/previous.app" "$app"; fi
    exit 1
  fi
  echo "Installed HoverDict $VERSION at $app"
  if [[ "$replacing" == 1 && "${HOVERDICT_NO_LAUNCH:-0}" != 1 ]]; then
    for svc in Accessibility ScreenCapture ListenEvent; do
      /usr/bin/tccutil reset "$svc" io.github.hoverdict.macos >/dev/null 2>&1 || true
    done
    echo "Cleared stale macOS TCC permission entries from previous signature; please re-enable Accessibility and Screen Recording in System Settings."
  fi
  if [[ -x "$HOME/.local/bin/hoverdict" ]]; then echo "An older standalone copy still exists in ~/.local/bin. Use the app in Finder."; fi
  if [[ "${HOVERDICT_NO_LAUNCH:-0}" != 1 ]]; then
    if ! /usr/bin/open "$app"; then
      echo "Could not open $app. Check System Settings > Privacy & Security. Previous app (if present): $stage/previous.app" >&2
      exit 1
    fi
  fi
  rm -rf "$stage/previous.app"
  echo "Open Settings → 取词设置 to check Accessibility and Screen Recording permissions."
  exit 0
fi

SRC_BIN=""
if [[ -f "${TMP_DIR}/HoverDict/hoverdict" ]]; then
  SRC_BIN="${TMP_DIR}/HoverDict/hoverdict"
elif [[ -f "${TMP_DIR}/hoverdict" ]]; then
  SRC_BIN="${TMP_DIR}/hoverdict"
else
  echo "Error: hoverdict binary not found in archive." >&2
  exit 1
fi

# Stop any running HoverDict instance cleanly before replacing the binary
if [[ -x "${BIN_PATH}" ]]; then
  "${BIN_PATH}" --ctl quit >/dev/null 2>&1 || true
  sleep 0.3
fi
pkill -x hoverdict >/dev/null 2>&1 || true

mkdir -p "${INSTALL_DIR}"
install -m 755 "${SRC_BIN}" "${BIN_PATH}"
echo "Installed binary: ${BIN_PATH}"

if [[ "${OS}" == "Linux" ]]; then
  APP_DIR="${HOME}/.local/share/applications"
  ICON_DIR="${HOME}/.local/share/icons/hicolor/512x512/apps"
  mkdir -p "${APP_DIR}" "${ICON_DIR}"

  if [[ -f "${TMP_DIR}/HoverDict/hoverdict.png" ]]; then
    cp "${TMP_DIR}/HoverDict/hoverdict.png" "${ICON_DIR}/io.github.hoverdict.png"
    rm -f "${ICON_DIR}/io.github.hoverdict.linux.png"
  fi

  rm -f "${APP_DIR}/io.github.hoverdict.linux.desktop"
  cat > "${APP_DIR}/io.github.hoverdict.desktop" << EOF
[Desktop Entry]
Name=HoverDict
Comment=Hover OCR & selection translator
Exec="${BIN_PATH}"
Icon=io.github.hoverdict
Terminal=false
Type=Application
Categories=Utility;Office;Dictionary;
StartupWMClass=hoverdict
EOF
  echo "Installed desktop entry: ${APP_DIR}/io.github.hoverdict.desktop"
fi

case ":${PATH}:" in
  *":${INSTALL_DIR}:"*) ;;
  *)
    echo ""
    echo "Note: ${INSTALL_DIR} is not in your PATH."
    echo "Add this line to your shell profile (~/.bashrc or ~/.zshrc):"
    echo "  export PATH=\"${INSTALL_DIR}:\$PATH\""
    ;;
esac

echo ""
echo "Done! HoverDict ${VERSION} is installed. Launch with: ${BIN_PATH}"
