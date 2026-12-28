#!/usr/bin/env bash
set -euo pipefail
version=$(awk -F '"' '/^\[workspace.package\]/ { pkg=1; next }
  /^\[/ { pkg=0 }
  pkg && /^version = "/ { print $2; exit }' Cargo.toml)
if [[ ! "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ || "${1:-}" != "v$version" ]]; then
  echo "Release tag '${1:-}' must match workspace version 'v$version' exactly." >&2
  exit 1
fi
