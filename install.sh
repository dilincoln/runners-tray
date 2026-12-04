#!/usr/bin/env bash
# Builds the release binary, installs it to ~/.local/bin and registers it to start
# with the desktop session.
set -euo pipefail
cd "$(dirname "$0")"

cargo build --release
install -Dm755 target/release/runners-tray "$HOME/.local/bin/runners-tray"
install -Dm644 packaging/runners-tray.desktop "$HOME/.local/share/applications/runners-tray.desktop"
install -Dm644 packaging/runners-tray.desktop "$HOME/.config/autostart/runners-tray.desktop"

echo "Installed to ~/.local/bin/runners-tray (autostart enabled)."
