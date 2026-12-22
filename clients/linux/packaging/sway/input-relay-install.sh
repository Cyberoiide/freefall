#!/bin/sh
# Fork (MYS-408): install the input relay, once, as root:
#   clients/linux/packaging/sway/install.sh        # builds it, as you
#   sudo clients/linux/packaging/sway/input-relay-install.sh
# Undo: sudo systemctl disable --now freefall-input.socket freefall-input.service
#       sudo rm /etc/systemd/system/freefall-input.* /usr/local/libexec/freefall-input-relay
set -eu
[ "$(id -u)" = 0 ] || { echo "run it with sudo" >&2; exit 1; }
USER_NAME=${SUDO_USER:?run it with sudo from your own account}
HERE=$(cd "$(dirname "$0")" && pwd)
BIN="$HERE/../../../target/release/freefall-input-relay"
[ -x "$BIN" ] || { echo "build it first (as you): install.sh or cargo build --release -p freefall-linux" >&2; exit 1; }
# Root-owned: a copy you could change would be a keylogger in the input group.
install -Dm755 -o root -g root "$BIN" /usr/local/libexec/freefall-input-relay
sed "s|@USER@|$USER_NAME|" "$HERE/freefall-input.socket" >/etc/systemd/system/freefall-input.socket
install -Dm644 "$HERE/freefall-input.service" /etc/systemd/system/freefall-input.service
systemctl daemon-reload
systemctl enable --now freefall-input.socket
systemctl try-restart freefall-input.service
echo "installed: /run/freefall-input.sock (only $USER_NAME). Restart freefall-client to use it."
