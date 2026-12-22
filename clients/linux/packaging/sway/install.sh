#!/bin/sh
# Fork (MYS-402): build the Linux client and install the sway setup for this user.
set -eu
ROOT=$(cd "$(dirname "$0")/../../../.." && pwd)
cargo build --locked --release --manifest-path "$ROOT/clients/Cargo.toml" -p freefall-linux --features pipewire
install -Dm755 "$ROOT/clients/target/release/freefall-linux" "$HOME/.local/bin/freefall-linux"
install -Dm644 "$ROOT/clients/linux/packaging/sway/freefall-brain.service" "$HOME/.config/systemd/user/freefall-brain.service"
install -Dm644 "$ROOT/clients/linux/packaging/sway/freefall-client.service" "$HOME/.config/systemd/user/freefall-client.service"
install -Dm644 "$ROOT/clients/linux/packaging/sway/freefall-overlay.service" "$HOME/.config/systemd/user/freefall-overlay.service"
install -Dm755 "$ROOT/clients/linux/packaging/sway/freefall-overlay" "$HOME/.local/bin/freefall-overlay"
# The portal remembers "always allow" by app id, which needs a desktop file.
mkdir -p "$HOME/.local/share/applications"
# An absolute Exec: the portal finds the app only when its program exists.
sed "s|@BIN@|$HOME/.local/bin/freefall-linux|" "$ROOT/clients/linux/packaging/sway/ai.freefall.app.desktop" \
  >"$HOME/.local/share/applications/ai.freefall.app.desktop"
install -Dm644 "$ROOT/clients/linux/packaging/sway/freefall.sway" "$HOME/.config/sway/config.d/freefall"
systemctl --user daemon-reload
systemctl --user restart freefall-overlay.service freefall-brain.service freefall-client.service
swaymsg reload >/dev/null
echo "installed: press Super+Z and talk, it acts when you stop. Super+Escape stops. Logs: journalctl --user -fu freefall-client"
