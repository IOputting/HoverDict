#!/usr/bin/env bash
# Build the Finder app alongside the legacy binary for existing updaters.
set -euo pipefail
[[ "$(uname -s)" == Darwin ]]
bin=$1
helper=$2
arch=$3
out=$4
version=$(awk -F '"' '/^version = "/ {print $2; exit}' Cargo.toml)
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]
app="$out/HoverDict.app"
[[ ! -e "$app" ]]
contents="$app/Contents"
mkdir -p "$contents/MacOS" "$contents/Helpers" "$contents/Resources"
install -m 755 "$bin" "$contents/MacOS/hoverdict"
install -m 755 "$helper" "$contents/Helpers/macos_ocr_helper"
for exe in "$contents/MacOS/hoverdict" "$contents/Helpers/macos_ocr_helper"; do
    lipo "$exe" -verify_arch "$arch"
done
cat > "$contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>io.github.hoverdict.macos</string>
<key>CFBundleName</key><string>HoverDict</string>
<key>CFBundleDisplayName</key><string>HoverDict</string>
<key>CFBundleExecutable</key><string>hoverdict</string>
<key>CFBundleIconFile</key><string>HoverDict.icns</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleShortVersionString</key><string>$version</string>
<key>CFBundleVersion</key><string>${GITHUB_RUN_NUMBER:-1}</string>
<key>NSHighResolutionCapable</key><true/>
<key>LSMinimumSystemVersion</key><string>12.0</string>
</dict></plist>
EOF
plutil -lint "$contents/Info.plist"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
icons="$tmp/HoverDict.iconset"
mkdir "$icons"
for size in 16 32 128 256 512; do
    for factor in 1 2; do
        suffix=""
        if [[ $factor == 2 ]]; then suffix=@2x; fi
        px=$((size * factor))
        sips -z "$px" "$px" crates/hoverdict-ui-slint/ui/icons/app-icon.png \
            --out "$icons/icon_${size}x${size}${suffix}.png" >/dev/null
    done
done
iconutil -c icns "$icons" -o "$contents/Resources/HoverDict.icns"

# CI uses ad hoc signatures unless a local Developer ID identity is configured.
sign=(--force --sign "${HOVERDICT_SIGN_IDENTITY:--}")
if [[ -n "${HOVERDICT_SIGN_IDENTITY:-}" ]]; then sign+=(--options runtime --timestamp); fi
codesign "${sign[@]}" "$contents/Helpers/macos_ocr_helper"
codesign "${sign[@]}" "$app"
codesign --verify --strict --deep "$app"
mkdir "$tmp/image"
ditto "$app" "$tmp/image/HoverDict.app"
ln -s /Applications "$tmp/image/Applications"
dmg="$(dirname "$out")/HoverDict-macos-$arch.dmg"
hdiutil create -volname HoverDict -srcfolder "$tmp/image" -format UDZO "$dmg"
hdiutil verify "$dmg"
