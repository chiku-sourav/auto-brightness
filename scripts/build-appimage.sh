#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

SKIP_BUILD=0
OFFLINE_FLAG=""
APPIMAGETOOL_BIN="${APPIMAGETOOL:-appimagetool}"
for arg in "$@"; do
  case "$arg" in
    --skip-build) SKIP_BUILD=1 ;;
    --offline) OFFLINE_FLAG="--offline" ;;
    *) echo "Unknown option: $arg" >&2; exit 2 ;;
  esac
done

ARCH="$(uname -m)"
if [[ "$SKIP_BUILD" -eq 0 ]]; then
  cargo build --release --bin auto-brightness $OFFLINE_FLAG
fi

BIN_PATH="$ROOT_DIR/target/release/auto-brightness"
if [[ ! -x "$BIN_PATH" ]]; then
  echo "Release binary not found at $BIN_PATH" >&2
  exit 1
fi

APPDIR="$ROOT_DIR/target/AppDir"
rm -rf "$APPDIR"
mkdir -p \
  "$APPDIR/usr/bin" \
  "$APPDIR/usr/share/applications" \
  "$APPDIR/usr/share/icons/hicolor/scalable/apps" \
  "$APPDIR/usr/share/metainfo"

cp "$BIN_PATH" "$APPDIR/usr/bin/auto-brightness"
strip "$APPDIR/usr/bin/auto-brightness" || true

cp "$ROOT_DIR/assets/io.autobrightness.app.desktop" "$APPDIR/usr/share/applications/io.autobrightness.app.desktop"
cp "$ROOT_DIR/assets/io.autobrightness.app.svg" "$APPDIR/usr/share/icons/hicolor/scalable/apps/io.autobrightness.app.svg"
cp "$ROOT_DIR/assets/io.autobrightness.app.metainfo.xml" "$APPDIR/usr/share/metainfo/io.autobrightness.app.metainfo.xml"

cp "$ROOT_DIR/assets/io.autobrightness.app.desktop" "$APPDIR/io.autobrightness.app.desktop"
cp "$ROOT_DIR/assets/io.autobrightness.app.svg" "$APPDIR/io.autobrightness.app.svg"
ln -sf io.autobrightness.app.svg "$APPDIR/.DirIcon"

cat > "$APPDIR/AppRun" <<'EOF'
#!/usr/bin/env bash
HERE="$(dirname "$(readlink -f "${0}")")"
export PATH="${HERE}/usr/bin:${PATH}"
exec "${HERE}/usr/bin/auto-brightness" "$@"
EOF
chmod +x "$APPDIR/AppRun"

if command -v desktop-file-validate >/dev/null 2>&1; then
  desktop-file-validate "$APPDIR/io.autobrightness.app.desktop"
fi
if command -v appstreamcli >/dev/null 2>&1; then
  appstreamcli validate --no-net "$APPDIR/usr/share/metainfo/io.autobrightness.app.metainfo.xml"
fi

mkdir -p "$ROOT_DIR/dist"
OUT_PATH="$ROOT_DIR/dist/Auto-Brightness-${ARCH}.AppImage"
rm -f "$OUT_PATH"

export ARCH
export APPIMAGE_EXTRACT_AND_RUN=1
"$APPIMAGETOOL_BIN" --no-appstream "$APPDIR" "$OUT_PATH"
chmod +x "$OUT_PATH"
echo "Built AppImage: $OUT_PATH"
