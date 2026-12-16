#!/usr/bin/env bash
# One-click prebuilt installer for HoverDict (Linux x86_64 / macOS arm64 & x86_64)
set -euo pipefail

REPO="IOputting/HoverDict"
INSTALL_DIR="${HOVERDICT_INSTALL_DIR:-${HOME}/.local/bin}"
BIN_PATH="${INSTALL_DIR}/hoverdict"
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
  VERSION="$(curl -fsSL "https://api.github.com/repos/${REPO}/releases/latest" \
    | sed -n 's/.*"tag_name":[[:space:]]*"\([^"]*\)".*/\1/p' | head -n 1)"
  if [[ -z "${VERSION}" ]]; then
    echo "Failed to fetch latest release version from GitHub." >&2
    exit 1
  fi
fi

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
