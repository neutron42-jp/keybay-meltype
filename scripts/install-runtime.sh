#!/usr/bin/env bash
set -euo pipefail

VERSION="v1.7.1"
TARGET_DIR="${MELTYPE_RUNTIME_DIR:-${XDG_DATA_HOME:-$HOME/.local/share}/keybay/meltype-runtime}"

arch="$(uname -m)"
case "$arch" in
  x86_64)  asset="Meltype-1.7.1-linux.zip" ;;
  aarch64) asset="Meltype-1.7.1-linux-arm64.zip" ;;
  *) echo "Unsupported architecture: $arch" >&2; exit 1 ;;
esac

url="https://github.com/yksr-melt/Meltype/releases/download/${VERSION}/${asset}"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

echo "Downloading Meltype ${VERSION} runtime (${asset})..."
curl -fsSL -o "$tmp/$asset" "$url"
unzip -q "$tmp/$asset" -d "$tmp/extract"

mkdir -p "$TARGET_DIR"
cp -a "$tmp/extract/Meltype-linux/libMeltypeNative.so" "$TARGET_DIR/"
cp -a "$tmp/extract/Meltype-linux/mozc" "$TARGET_DIR/"
if [ -d "$tmp/extract/Meltype-linux/zenzai" ]; then
  cp -a "$tmp/extract/Meltype-linux/zenzai" "$TARGET_DIR/"
fi
cp -a "$tmp/extract/Meltype-linux/LICENSE" "$tmp/extract/Meltype-linux/THIRD-PARTY-NOTICES.md" "$TARGET_DIR/" 2>/dev/null || true

echo "Meltype runtime installed to: $TARGET_DIR"
