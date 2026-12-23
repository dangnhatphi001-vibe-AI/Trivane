#!/usr/bin/env bash
# Trivane .deb builder (personal install build).
#
# Layout inside the package:
#   /usr/bin/shadowbrowser                 wrapper (sets SHADOW_ROOT)
#   /usr/lib/shadowbrowser/shadowbrowser   real binary
#   /usr/lib/shadowbrowser/engines/servo/  Servo runtime (bundled)
#   /usr/lib/shadowbrowser/dist/cef/       CEF helper + runtime symlinks
#   /usr/lib/shadowbrowser/engines/chromium -> existing CEF runtime on
#       this machine (symlink, avoids duplicating ~1.6 GiB; override the
#       target with SHADOW_DEB_CEF_LINK=/path/to/engines/chromium, or set
#       SHADOW_DEB_CEF_LINK=none to ship without CEF)
#   WebKitGTK comes from the system (Depends).
#
# Usage: scripts/build-deb.sh [--out DIR]
# Requires: target/release/shadowbrowser, dist/cef/shadow-cef,
#           engines/servo/servo/servoshell, dpkg-deb.
set -euo pipefail
cd "$(dirname "$0")/.."
ROOT=$PWD
out_dir="dist/packages"
[ "${1:-}" = "--out" ] && { out_dir=$2; }
version=$(grep -m1 '^version' Cargo.toml | sed 's/.*"\(.*\)".*/\1/')
arch=$(dpkg --print-architecture)
bin="target/release/shadowbrowser"
helper="dist/cef/shadow-cef"
servo="engines/servo/servo"
cef_link="${SHADOW_DEB_CEF_LINK:-$ROOT/engines/chromium}"
# Fail closed: symlink targets are baked into the .deb, so a relative or
# build-machine path silently ships a package whose CEF links break on
# the install machine. Cross-building for PhiShadow's PC must pass
# SHADOW_DEB_CEF_LINK=/home/dang-nhat-phi/rescue-hdd-20261107/Project/ShadowBrowser/engines/chromium
case "$cef_link" in
  none) ;;
  /*) ;;
  *) echo "build-deb: SHADOW_DEB_CEF_LINK must be an absolute path or 'none' (got: $cef_link)" >&2; exit 1 ;;
esac
for f in "$bin" "$helper" "$servo/servoshell"; do
  [ -x "$f" ] || { echo "build-deb: missing $f" >&2; exit 1; }
done
mkdir -p "$out_dir"
stage=$(mktemp -d "$ROOT/target/deb-stage.XXXXXX")
cleanup() { rm -rf "$stage"; }
trap cleanup EXIT
app="$stage/usr/lib/shadowbrowser"
mkdir -p "$app/engines/servo" "$app/dist/cef" "$stage/usr/bin" \
  "$stage/usr/share/applications" "$stage/usr/share/icons/hicolor/256x256/apps" \
  "$stage/DEBIAN"
chmod 755 "$stage" "$stage/DEBIAN"  # dpkg-deb rejects 770 (umask 0007)
install -m755 "$bin" "$app/shadowbrowser"
strip "$app/shadowbrowser" 2>/dev/null || true
cp -a "$servo" "$app/engines/servo/servo"
install -m755 "$helper" "$app/dist/cef/shadow-cef"
# CEF runtime symlinks next to helper (flat layout), pointing at the
# existing runtime tree so libcef.so is not duplicated in the package.
if [ "$cef_link" != "none" ]; then
  # Symlinks may point at a path that only exists on the install
  # machine (cross-built .deb): list files from the local tree when
  # present, but always write the target path into the links.
  ln -s "$cef_link" "$app/engines/chromium"
  local_dist=$(ls -d "$ROOT/engines/chromium"/cef_binary_* 2>/dev/null | head -1 || true)
  if [ -z "$local_dist" ]; then
    echo "build-deb: no local engines/chromium/cef_binary_* tree to enumerate CEF runtime files; refusing to ship a .deb without per-file CEF symlinks (set SHADOW_DEB_CEF_LINK=none to ship without CEF)" >&2
    exit 1
  fi
  if [ -n "$local_dist" ]; then
    dist_name=$(basename "$local_dist")
    for f in "$local_dist"/Release/* "$local_dist"/Resources/*; do
      [ -e "$f" ] || continue
      sub=$(basename "$(dirname "$f")")
      ln -s "$cef_link/$dist_name/$sub/$(basename "$f")" \
        "$app/dist/cef/$(basename "$f")" 2>/dev/null || true
    done
  fi
fi
cat > "$stage/usr/bin/shadowbrowser" <<'EOF'
#!/bin/sh
export SHADOW_ROOT="${SHADOW_ROOT:-/usr/lib/shadowbrowser}"
exec /usr/lib/shadowbrowser/shadowbrowser "$@"
EOF
chmod 755 "$stage/usr/bin/shadowbrowser"
cat > "$stage/usr/share/applications/shadowbrowser.desktop" <<'EOF'
[Desktop Entry]
Type=Application
Name=Trivane
GenericName=Web Browser
Comment=Hybrid multi-engine browser (Servo, WebKitGTK, Chromium/CEF)
Exec=shadowbrowser %U
Icon=shadowbrowser
Terminal=false
Categories=Network;WebBrowser;
MimeType=text/html;x-scheme-handler/http;x-scheme-handler/https;
Keywords=Trivane;browser;web;servo;webkit;chromium;
StartupWMClass=shadowbrowser
EOF
# Official logo (three-layer mark, chosen 2026-12-23): ship every hicolor
# size from assets/icons so grid/dock stay sharp at any scale.
if [ -d "$ROOT/assets/icons/hicolor" ]; then
  for icon in "$ROOT"/assets/icons/hicolor/*/apps/shadowbrowser.png; do
    [ -f "$icon" ] || continue
    size=$(basename "$(dirname "$(dirname "$icon")")")
    install -Dm644 "$icon" "$stage/usr/share/icons/hicolor/$size/apps/shadowbrowser.png"
  done
fi
[ -f "$stage/usr/share/icons/hicolor/256x256/apps/shadowbrowser.png" ] || \
  sed -i 's/^Icon=.*/Icon=web-browser/' "$stage/usr/share/applications/shadowbrowser.desktop"
# umask 0007 on the build machine makes heredoc/python files 660, which
# hides the app from GNOME's grid (user cannot read the .desktop file).
chmod 644 "$stage/usr/share/applications/shadowbrowser.desktop"
find "$stage/usr/share/icons" -name 'shadowbrowser.png' -exec chmod 644 {} + 2>/dev/null || true
find "$stage/usr" -type d -exec chmod 755 {} +
installed_kb=$(du -sk "$stage/usr" | cut -f1)
cat > "$stage/DEBIAN/control" <<EOF
Package: shadowbrowser
Version: $version
Section: web
Priority: optional
Architecture: $arch
Maintainer: PhiShadow <dangnhatphi001@gmail.com>
Installed-Size: $installed_kb
Depends: libgtk-3-0t64 | libgtk-3-0, libwebkit2gtk-4.1-0, libjavascriptcoregtk-4.1-0, libsoup-3.0-0, libglib2.0-0t64 | libglib2.0-0, libc6, libgcc-s1, libstdc++6
Description: Trivane hybrid multi-engine browser
 Rust browser shell that routes pages to the lightest engine that works:
 Servo for light pages, WebKitGTK for regular pages and Chromium/CEF for
 heavy or compatibility-critical pages. Chromium tabs share one engine,
 background tabs sleep, renderer count is capped.
EOF
deb="$out_dir/shadowbrowser_${version}_${arch}.deb"
dpkg-deb --root-owner-group -Zxz -z6 --build "$stage" "$deb"
ls -lh "$deb"
sha256sum "$deb"
dpkg-deb -I "$deb" | head -20
