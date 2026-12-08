#!/usr/bin/env bash
set -euo pipefail

REQUESTED_VERSION="${1:-${MELTYPE_VERSION:-latest}}"
TARGET_DIR="${MELTYPE_RUNTIME_DIR:-${XDG_DATA_HOME:-$HOME/.local/share}/keybay/meltype-runtime}"
REPO_URL="https://github.com/yksr-melt/Meltype"

resolve_tag() {
  local req="$1"
  if [ "$req" != "latest" ]; then
    case "$req" in
      v*) printf '%s\n' "$req" ;;
      *)  printf 'v%s\n' "$req" ;;
    esac
    return 0
  fi

  local final_url
  final_url="$(curl -fsSLI -o /dev/null -w '%{url_effective}' "${REPO_URL}/releases/latest" || true)"
  if [ -n "$final_url" ] && [[ "$final_url" == *"/releases/tag/"* ]]; then
    printf '%s\n' "${final_url##*/releases/tag/}"
    return 0
  fi

  curl -fsSL "https://api.github.com/repos/yksr-melt/Meltype/releases/latest" \
    | sed -n 's/.*"tag_name":[[:space:]]*"\([^"]*\)".*/\1/p' \
    | head -n1
}

VERSION="$(resolve_tag "$REQUESTED_VERSION")"
if [ -z "$VERSION" ]; then
  echo "Failed to resolve Meltype release version for '$REQUESTED_VERSION'" >&2
  exit 1
fi
VER_NO_V="${VERSION#v}"

arch="$(uname -m)"
case "$arch" in
  x86_64)  asset="Meltype-${VER_NO_V}-linux.zip" ;;
  aarch64) asset="Meltype-${VER_NO_V}-linux-arm64.zip" ;;
  *) echo "Unsupported architecture: $arch" >&2; exit 1 ;;
esac

url="${REPO_URL}/releases/download/${VERSION}/${asset}"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

echo "Downloading Meltype ${VERSION} runtime (${asset})..."
curl -fsSL -o "$tmp/$asset" "$url"
unzip -q "$tmp/$asset" -d "$tmp/extract"

src_dir="$tmp/extract/Meltype-linux"
if [ ! -f "$src_dir/libMeltypeNative.so" ]; then
  echo "Unexpected archive layout: $src_dir/libMeltypeNative.so missing" >&2
  exit 1
fi

stage="$(mktemp -d "${TARGET_DIR}.staging.XXXXXX")"
trap 'rm -rf "$tmp" "$stage"' EXIT
mkdir -p "$(dirname "$TARGET_DIR")"

cp -a "$src_dir/libMeltypeNative.so" "$stage/"
if [ -d "$src_dir/mozc" ]; then
  cp -a "$src_dir/mozc" "$stage/"
fi
if [ -d "$src_dir/zenzai" ]; then
  cp -a "$src_dir/zenzai" "$stage/"
fi
cp -a "$src_dir/LICENSE" "$src_dir/THIRD-PARTY-NOTICES.md" "$stage/" 2>/dev/null || true
printf '%s\n' "$VERSION" > "$stage/.meltype-version"
chmod 0755 "$stage"

if [ -e "$TARGET_DIR" ]; then
  backup="${TARGET_DIR}.old.$$"
  mv "$TARGET_DIR" "$backup"
  mv "$stage" "$TARGET_DIR"
  rm -rf "$backup"
else
  mv "$stage" "$TARGET_DIR"
fi

echo "Meltype ${VERSION} runtime installed to: $TARGET_DIR"
