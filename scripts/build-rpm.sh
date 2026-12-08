#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

SKIP_BUILD=0
OFFLINE_FLAG=""
for arg in "$@"; do
  case "$arg" in
    --skip-build) SKIP_BUILD=1 ;;
    --offline) OFFLINE_FLAG="--offline" ;;
    *) echo "Unknown option: $arg" >&2; exit 2 ;;
  esac
done

VERSION="$(awk -F'"' '/^version =/{print $2; exit}' Cargo.toml || true)"
if [[ -z "$VERSION" ]]; then
  VERSION="0.1.0"
fi

if [[ "$SKIP_BUILD" -eq 0 ]]; then
  cargo build --release --bin auto-brightness $OFFLINE_FLAG
fi

BIN_PATH="$ROOT_DIR/target/release/auto-brightness"
if [[ ! -x "$BIN_PATH" ]]; then
  echo "Release binary not found at $BIN_PATH" >&2
  exit 1
fi

# rpmbuild fails internally if _topdir contains spaces (e.g. "Sourav Ghosh").
TOPDIR="$(mktemp -d /tmp/ab-rpmbuild-XXXXXX)"
trap 'rm -rf "$TOPDIR"' EXIT
mkdir -p "$TOPDIR"/{BUILD,BUILDROOT,RPMS,SOURCES,SPECS,SRPMS}

cp "$BIN_PATH" "$TOPDIR/SOURCES/auto-brightness"
cp "$ROOT_DIR/assets/io.autobrightness.app.desktop" "$TOPDIR/SOURCES/"
cp "$ROOT_DIR/assets/io.autobrightness.app.svg" "$TOPDIR/SOURCES/"
cp "$ROOT_DIR/assets/io.autobrightness.app.metainfo.xml" "$TOPDIR/SOURCES/"
cp "$ROOT_DIR/assets/45-auto-brightness-i2c.rules" "$TOPDIR/SOURCES/"
cp "$ROOT_DIR/assets/auto-brightness.service" "$TOPDIR/SOURCES/"
cp "$ROOT_DIR/README.md" "$TOPDIR/SOURCES/"
cp "$ROOT_DIR/packaging/rpm/auto-brightness.spec" "$TOPDIR/SPECS/"

rpmbuild -bb \
  --define "_topdir $TOPDIR" \
  --define "app_version $VERSION" \
  "$TOPDIR/SPECS/auto-brightness.spec"

mkdir -p "$ROOT_DIR/dist"
find "$TOPDIR/RPMS" -type f -name '*.rpm' -exec cp -v {} "$ROOT_DIR/dist/" \;
