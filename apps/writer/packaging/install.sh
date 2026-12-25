#!/usr/bin/env bash
# User-level installer for Sanxiu on Linux (Ubuntu 24.04+ & Omarchy / Arch).
# Installs into ~/.local/lib/sanxiu/daily/ so Sanxiu's built-in updater can
# atomically upgrade and roll back without sudo or manual uninstallation.
set -euo pipefail

REPO="${SANXIU_REPO:-kiscad/Sanxiu}"
VERSION="${SANXIU_VERSION:-latest}"
ARCH="$(uname -m)"

if [ "$(uname -s)" != "Linux" ]; then
  echo "Error: install.sh is for Linux. On macOS, download the DMG from GitHub Releases." >&2
  exit 1
fi

if [ "$ARCH" != "x86_64" ]; then
  echo "Error: unsupported Linux architecture: $ARCH (expected x86_64)" >&2
  exit 1
fi

for cmd in curl tar sha256sum python3; do
  if ! command -v "$cmd" >/dev/null 2>&1; then
    echo "Error: required command not found: $cmd" >&2
    exit 1
  fi
done

if [ "$VERSION" = "latest" ]; then
  MANIFEST_URL="https://github.com/${REPO}/releases/latest/download/latest.json"
else
  TAG="${VERSION#v}"
  MANIFEST_URL="https://github.com/${REPO}/releases/download/v${TAG}/latest.json"
fi

TMP="$(mktemp -d "${TMPDIR:-/tmp}/sanxiu-install.XXXXXX")"
trap 'rm -rf "$TMP"' EXIT

echo "Fetching release metadata from ${MANIFEST_URL}..."
curl -fsSL "$MANIFEST_URL" -o "$TMP/latest.json"

read -r REL_VERSION ASSET_URL ASSET_SHA256 < <(
  python3 - "$TMP/latest.json" <<'PY'
import json, sys
data = json.load(open(sys.argv[1]))
target = data["targets"]["x86_64-unknown-linux-gnu"]
print(data["version"], target["url"], target["sha256"])
PY
)

echo "Downloading Sanxiu v${REL_VERSION} (linux-x86_64)..."
ARCHIVE="$TMP/sanxiu.tar.gz"
curl -fL --progress-bar "$ASSET_URL" -o "$ARCHIVE"

ACTUAL_SHA="$(sha256sum "$ARCHIVE" | awk '{print $1}')"
if [ "$ACTUAL_SHA" != "$ASSET_SHA256" ]; then
  echo "Error: SHA-256 mismatch for downloaded archive!" >&2
  echo "  expected: $ASSET_SHA256" >&2
  echo "  actual:   $ACTUAL_SHA" >&2
  exit 1
fi

EXTRACT="$TMP/extract"
mkdir -p "$EXTRACT"
tar -xzf "$ARCHIVE" -C "$EXTRACT"

HOME_DIR="$HOME"
DATA_DIR="${XDG_DATA_HOME:-$HOME_DIR/.local/share}"
ROOT="$HOME_DIR/.local/lib/sanxiu/daily"
VERSIONS="$ROOT/versions"
BIN_DIR="$HOME_DIR/.local/bin"
APP_ID="io.github.kiscad.Sanxiu"

mkdir -p -m 700 "$ROOT" "$VERSIONS"
mkdir -p "$BIN_DIR" "$DATA_DIR/applications" \
  "$DATA_DIR/icons/hicolor/scalable/apps" \
  "$DATA_DIR/icons/hicolor/128x128/apps" \
  "$DATA_DIR/icons/hicolor/512x512/apps"

WRITER_SHA="$(sha256sum "$EXTRACT/writer" | awk '{print $1}')"
DEST="$VERSIONS/$WRITER_SHA"

if [ ! -d "$DEST" ]; then
  STAGE="$ROOT/.stage-$$"
  rm -rf "$STAGE"
  mkdir -p "$STAGE"
  cp -p "$EXTRACT/writer" "$STAGE/writer"
  chmod 755 "$STAGE/writer"
  cp -p "$EXTRACT/release.json" "$STAGE/release.json"
  cp -p "$EXTRACT/sanxiu.svg" "$STAGE/sanxiu.svg"
  cp -p "$EXTRACT/sanxiu-128.png" "$STAGE/sanxiu-128.png"
  cp -p "$EXTRACT/sanxiu-512.png" "$STAGE/sanxiu-512.png"

  python3 - "$EXTRACT/${APP_ID}.desktop" "$STAGE/launcher.desktop" "$BIN_DIR/writer" "$APP_ID" <<'PY'
import re, sys
src, dst, bin_path, app_id = sys.argv[1:5]
text = open(src, "r", encoding="utf-8").read()
escaped = re.sub(r'(["`$\\])', r'\\\1', bin_path)
exec_val = '"' + escaped.replace("\\", "\\\\").replace("%", "%%") + '"'
text = re.sub(r"(?m)^Exec=.*$", lambda _: f"Exec={exec_val}", text)
text = re.sub(r"(?m)^Icon=.*$", f"Icon={app_id}", text)
open(dst, "w", encoding="utf-8").write(text)
PY

  (
    cd "$STAGE"
    sha256sum launcher.desktop release.json sanxiu-128.png sanxiu-512.png sanxiu.svg writer \
      | sort -k2 > SHA256SUMS
  )
  mv "$STAGE" "$DEST"
fi

# Atomic symlink switch preserving previous version for rollback
if [ -L "$ROOT/current" ]; then
  OLD_TARGET="$(readlink "$ROOT/current")"
  if [ "$OLD_TARGET" != "versions/$WRITER_SHA" ]; then
    ln -sfn "$OLD_TARGET" "$ROOT/.previous.tmp"
    mv -Tf "$ROOT/.previous.tmp" "$ROOT/previous"
  fi
fi

ln -sfn "versions/$WRITER_SHA" "$ROOT/.current.tmp"
mv -Tf "$ROOT/.current.tmp" "$ROOT/current"

ln -sfn "$ROOT/current/writer" "$BIN_DIR/writer"
ln -sfn "$ROOT/current/launcher.desktop" "$DATA_DIR/applications/${APP_ID}.desktop"
ln -sfn "$ROOT/current/sanxiu.svg" "$DATA_DIR/icons/hicolor/scalable/apps/${APP_ID}.svg"
ln -sfn "$ROOT/current/sanxiu-128.png" "$DATA_DIR/icons/hicolor/128x128/apps/${APP_ID}.png"
ln -sfn "$ROOT/current/sanxiu-512.png" "$DATA_DIR/icons/hicolor/512x512/apps/${APP_ID}.png"

if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database "$DATA_DIR/applications" >/dev/null 2>&1 || true
fi

echo ""
echo "Sanxiu v${REL_VERSION} installed successfully!"
"$BIN_DIR/writer" --version

case ":$PATH:" in
  *":$BIN_DIR:"*) ;;
  *)
    echo ""
    echo "Note: $BIN_DIR is not in your PATH. Add this to your shell config:"
    echo "  export PATH=\"\$HOME/.local/bin:\$PATH\""
    ;;
esac
