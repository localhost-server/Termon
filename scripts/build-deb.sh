#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
VERSION="${1:-0.1.0}"
OUT_DIR="$ROOT_DIR/dist-pkg"
OUT_DEB="$OUT_DIR/termon_${VERSION}_amd64.deb"

if [[ ! -x "$ROOT_DIR/target/release/termon" || ! -x "$ROOT_DIR/target/release/termond" ]]; then
  echo "Release binaries missing in target/release/. Build termon and termond first." >&2
  exit 1
fi

if ! grep -aFq "tauri://localhost" "$ROOT_DIR/target/release/termon"; then
  echo "Error: target/release/termon was built without --features custom-protocol (embedded frontend missing)." >&2
  exit 1
fi

mkdir -p "$OUT_DIR"
PKG_DIR="$(mktemp -d)"
trap 'rm -rf "$PKG_DIR"' EXIT
chmod 755 "$PKG_DIR"

install -dm755 \
  "$PKG_DIR/DEBIAN" \
  "$PKG_DIR/usr" \
  "$PKG_DIR/usr/bin" \
  "$PKG_DIR/usr/share" \
  "$PKG_DIR/usr/share/applications" \
  "$PKG_DIR/usr/share/pixmaps" \
  "$PKG_DIR/usr/share/icons" \
  "$PKG_DIR/usr/share/icons/hicolor" \
  "$PKG_DIR/usr/share/icons/hicolor/16x16/apps" \
  "$PKG_DIR/usr/share/icons/hicolor/32x32/apps" \
  "$PKG_DIR/usr/share/icons/hicolor/48x48/apps" \
  "$PKG_DIR/usr/share/icons/hicolor/64x64/apps" \
  "$PKG_DIR/usr/share/icons/hicolor/128x128/apps" \
  "$PKG_DIR/usr/share/icons/hicolor/256x256/apps" \
  "$PKG_DIR/usr/share/icons/hicolor/512x512/apps"

install -m755 "$ROOT_DIR/target/release/termon" "$PKG_DIR/usr/bin/termon"
install -m755 "$ROOT_DIR/target/release/termond" "$PKG_DIR/usr/bin/termond"
install -m644 "$ROOT_DIR/src-tauri/icons/16x16.png" "$PKG_DIR/usr/share/icons/hicolor/16x16/apps/termon.png"
install -m644 "$ROOT_DIR/src-tauri/icons/32x32.png" "$PKG_DIR/usr/share/icons/hicolor/32x32/apps/termon.png"
install -m644 "$ROOT_DIR/src-tauri/icons/48x48.png" "$PKG_DIR/usr/share/icons/hicolor/48x48/apps/termon.png"
install -m644 "$ROOT_DIR/src-tauri/icons/64x64.png" "$PKG_DIR/usr/share/icons/hicolor/64x64/apps/termon.png"
install -m644 "$ROOT_DIR/src-tauri/icons/128x128.png" "$PKG_DIR/usr/share/icons/hicolor/128x128/apps/termon.png"
install -m644 "$ROOT_DIR/src-tauri/icons/256x256.png" "$PKG_DIR/usr/share/icons/hicolor/256x256/apps/termon.png"
install -m644 "$ROOT_DIR/src-tauri/icons/512x512.png" "$PKG_DIR/usr/share/icons/hicolor/512x512/apps/termon.png"
install -m644 "$ROOT_DIR/src-tauri/icons/64x64.png" "$PKG_DIR/usr/share/pixmaps/termon.png"

cat << 'EOF' > "$PKG_DIR/usr/share/applications/termon.desktop"
[Desktop Entry]
Name=Termon
Comment=Fast browser-style terminal with session history, split lineage, and restore
TryExec=/usr/bin/termon
Exec=/usr/bin/termon
Icon=termon
Terminal=false
Type=Application
Categories=System;TerminalEmulator;
StartupWMClass=termon
X-ExecArg=-e
EOF
chmod 644 "$PKG_DIR/usr/share/applications/termon.desktop"

cat << EOF > "$PKG_DIR/DEBIAN/control"
Package: termon
Version: ${VERSION}
Section: utils
Priority: optional
Architecture: amd64
Maintainer: Termon <termon@localhost>
Depends: libwebkit2gtk-4.1-0, libgtk-3-0
Provides: x-terminal-emulator
Conflicts: termong
Replaces: termong
Description: Fast browser-style terminal with session history, splits, and restore
 Termon pairs a native Rust PTY & SQLite history daemon (termond) with a
 lightweight WebGL terminal UI supporting browser-style tabs, unified
 Ctrl+Shift+T restore, Anonymous mode, recursive splits, and Ctrl+H history.
EOF

cat << 'EOF' > "$PKG_DIR/DEBIAN/postinst"
#!/bin/sh
set -e
if [ "$1" = "configure" ]; then
  if command -v update-alternatives >/dev/null 2>&1; then
    update-alternatives --install /usr/bin/x-terminal-emulator x-terminal-emulator /usr/bin/termon 60
  fi
  if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -f -t /usr/share/icons/hicolor >/dev/null 2>&1 || true
  fi
fi
exit 0
EOF
chmod 755 "$PKG_DIR/DEBIAN/postinst"

cat << 'EOF' > "$PKG_DIR/DEBIAN/prerm"
#!/bin/sh
set -e
if [ "$1" = "remove" ] && command -v update-alternatives >/dev/null 2>&1; then
  update-alternatives --remove x-terminal-emulator /usr/bin/termon || true
fi
exit 0
EOF
chmod 755 "$PKG_DIR/DEBIAN/prerm"

dpkg-deb --build --root-owner-group "$PKG_DIR" "$OUT_DEB"
ls -lh "$OUT_DEB"
