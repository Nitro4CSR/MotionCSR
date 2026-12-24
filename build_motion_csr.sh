#!/bin/sh
# usage: sh build_motion_csr.sh [--desktop-entry]
#   --desktop-entry (Linux): also add Motion CSR to the application menu, so Wayland desktops
#                            show its icon in the dock / taskbar
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
cd "$ROOT/engine"
cargo build --release --locked -p csr2-core --bin csr2-optimize --bin motion-csr
cp "$ROOT/engine/target/release/motion-csr" "$ROOT/MotionCSR"
cp "$ROOT/engine/target/release/csr2-optimize" "$ROOT/optimize"
printf 'Built launcher and optimizer in %s\n' "$ROOT"
if [ "${1:-}" = "--desktop-entry" ] && [ "$(uname -s)" = "Linux" ]; then
    APPS="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
    mkdir -p "$APPS"
    cat > "$APPS/motion-csr.desktop" <<DESKTOP
[Desktop Entry]
Type=Application
Name=Motion CSR
Comment=CSR2 drag race optimizer
Exec="$ROOT/MotionCSR"
Path=$ROOT
Icon=$ROOT/app_icon.svg
Terminal=false
Categories=Game;Utility;
StartupWMClass=motion-csr
DESKTOP
    printf 'Added %s\n' "$APPS/motion-csr.desktop"
fi
