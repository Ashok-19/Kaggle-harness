#!/usr/bin/env bash
# Build the kaggle-harness .deb: `hk` and `hk-app` at the same version, the desktop entry, the
# hicolor icons (+ SVG) and the systemd user unit templates (installed, never enabled; no
# postinst, no autostart). Output: target/debian/kaggle-harness_<version>_<arch>.deb.
#
#   packaging/build-deb.sh            # cargo build --release, then package
#   NO_BUILD=1 packaging/build-deb.sh # package the binaries already in target/release
#
# Needs dpkg-deb (and dpkg-shlibdeps for Depends); ffmpeg with librsvg only to re-render the
# PNG icons when the SVG changed. Installs nothing.
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"
PKG=kaggle-harness
ver() { sed -n 's/^version *= *"\(.*\)"/\1/p' "$1" | head -1; }
V_HK=$(ver crates/harnessd/Cargo.toml)
V_APP=$(ver crates/hk-app/Cargo.toml)
[ "$V_HK" = "$V_APP" ] || { echo "version mismatch: hk $V_HK, hk-app $V_APP (they ship together)"; exit 1; }
VERSION=$V_HK
ARCH=$(dpkg --print-architecture)
OUT=$ROOT/target/debian
STAGE=$OUT/stage/${PKG}_${VERSION}_${ARCH}
DEB=$OUT/${PKG}_${VERSION}_${ARCH}.deb

BIN=$ROOT/target/release
if [ -z "${NO_BUILD:-}" ]; then
  # No build paths in the shipped binaries (the last matching prefix wins: the checkout last): remap them (panic locations, debug info) and mark
  # the build as packaged (no source checkout baked in for `hk service upgrade`). A separate
  # target dir keeps these flags from invalidating the normal release build.
  export CARGO_TARGET_DIR=$ROOT/target/pkg
  export RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$HOME=/home/build --remap-path-prefix=$ROOT=/src --cfg hk_packaged"
  cargo build --release -p harnessd -p hk-app
  BIN=$CARGO_TARGET_DIR/release
fi
for b in hk hk-app; do [ -x "$BIN/$b" ] || { echo "missing $BIN/$b"; exit 1; }; done

# Icons: re-render the PNGs from the SVG when it is newer (ffmpeg's librsvg decoder).
ICONS=packaging/icons
if command -v ffmpeg >/dev/null && [ "$ICONS/kaggle-harness.svg" -nt "$ICONS/hicolor/256x256/apps/kaggle-harness.png" ]; then
  for s in 16 24 32 48 64 128 256 512; do
    mkdir -p "$ICONS/hicolor/${s}x${s}/apps"
    ffmpeg -loglevel error -y -width $s -height $s -i "$ICONS/kaggle-harness.svg" -frames:v 1 "$ICONS/hicolor/${s}x${s}/apps/kaggle-harness.png"
  done
  cp "$ICONS/kaggle-harness.svg" "$ICONS/hicolor/scalable/apps/kaggle-harness.svg"
fi

rm -rf "$STAGE"
install -d "$STAGE/DEBIAN" "$STAGE/usr/bin" "$STAGE/usr/share/applications" "$STAGE/usr/lib/systemd/user" "$STAGE/usr/share/doc/$PKG" "$STAGE/usr/share/icons"
install -m 0755 "$BIN/hk" "$BIN/hk-app" "$STAGE/usr/bin/"
strip --strip-unneeded "$STAGE/usr/bin/hk" "$STAGE/usr/bin/hk-app"
install -m 0644 packaging/kaggle-harness.desktop "$STAGE/usr/share/applications/"
cp -r "$ICONS/hicolor" "$STAGE/usr/share/icons/"
find "$STAGE/usr/share/icons" -type d -exec chmod 0755 {} + ; find "$STAGE/usr/share/icons" -type f -exec chmod 0644 {} +
# Templates only: no [Install] section, so they cannot be enabled; no maintainer scripts.
install -m 0644 packaging/systemd/hk.service packaging/systemd/hk-alert.service "$STAGE/usr/lib/systemd/user/"
install -m 0644 docs/install.md "$STAGE/usr/share/doc/$PKG/install.md"
install -m 0644 packaging/copyright "$STAGE/usr/share/doc/$PKG/copyright"
install -m 0644 NOTICE "$STAGE/usr/share/doc/$PKG/NOTICE"
# hk-app embeds Inter, Inter Tab, JetBrains Mono (OFL 1.1) and Lucide (ISC): ship their notices.
install -d "$STAGE/usr/share/doc/$PKG/fonts"
install -m 0644 crates/hk-app/assets/fonts/SOURCES.md crates/hk-app/assets/fonts/*-OFL.txt crates/hk-app/assets/fonts/Lucide-LICENSE.txt "$STAGE/usr/share/doc/$PKG/fonts/"
printf '%s (%s) unstable; urgency=low\n\n  * Local build of the Kaggle harness (hk %s, hk-app %s).\n\n -- Kaggle Harness <noreply@example.org>  %s\n' \
  "$PKG" "$VERSION" "$VERSION" "$VERSION" "$(date -R)" | gzip -9n > "$STAGE/usr/share/doc/$PKG/changelog.gz"
chmod 0644 "$STAGE/usr/share/doc/$PKG/changelog.gz"

# Depends from the binaries' shared libraries (dpkg-shlibdeps wants a debian/control).
DEPENDS="libc6"
if command -v dpkg-shlibdeps >/dev/null; then
  T=$(mktemp -d)
  mkdir -p "$T/debian"
  printf 'Source: %s\n\nPackage: %s\nArchitecture: any\n' "$PKG" "$PKG" > "$T/debian/control"
  if D=$(cd "$T" && dpkg-shlibdeps -O "$STAGE/usr/bin/hk" "$STAGE/usr/bin/hk-app" 2>/dev/null); then
    DEPENDS=$(echo "$D" | sed -n 's/^shlibs:Depends=//p')
  fi
  rm -rf "$T"
fi
SIZE=$(du -sk --exclude=DEBIAN "$STAGE" | cut -f1)
cat > "$STAGE/DEBIAN/control" <<CTRL
Package: $PKG
Version: $VERSION
Section: science
Priority: optional
Architecture: $ARCH
Maintainer: Kaggle Harness <noreply@example.org>
Installed-Size: $SIZE
Depends: $DEPENDS
Recommends: libvulkan1, mesa-vulkan-drivers, xdg-utils
Suggests: python3
Homepage: https://www.kaggle.com/
Description: Kaggle competition harness: supervisor (hk) and desktop app (hk-app)
 hk runs the competition loop as a systemd user service that never starts on
 its own (hk start / hk stop). hk-app is the desktop app that talks to it over
 its control socket. The package ships both binaries at the same version, a
 desktop entry (no autostart), icons, and the user unit templates, which are
 never enabled.
CTRL
chmod 0644 "$STAGE/DEBIAN/control"
mkdir -p "$OUT"
dpkg-deb --root-owner-group -Zxz --build "$STAGE" "$DEB" >/dev/null
echo "$DEB"
