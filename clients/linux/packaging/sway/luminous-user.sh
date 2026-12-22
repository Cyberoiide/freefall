#!/bin/sh
# Fork (MYS-402): install xdg-desktop-portal-luminous for this user only (no
# root), so sway gets the RemoteDesktop portal Freefall's drive mode needs.
# Usage: luminous-user.sh PATH/TO/xdg-desktop-portal-luminous-*.pkg.tar.zst
# (build it with makepkg from the AUR package xdg-desktop-portal-luminous).
set -eu
PKG=$1
P=$HOME/.local/opt/luminous
PORTALS=$HOME/.local/share/xdg-desktop-portal/portals
mkdir -p "$P" "$PORTALS" "$HOME/.local/share/dbus-1/services" "$HOME/.config/systemd/user/xdg-desktop-portal.service.d"
tar -xf "$PKG" -C "$P" usr
# LUMIOUS_HEADLESS=1: shared-memory frames, which Freefall reads (it cannot
# read the DMA-BUFs luminous allocates without a modifier).
cat >"$HOME/.local/share/dbus-1/services/org.freedesktop.impl.portal.desktop.luminous.service" <<EOT
[D-BUS Service]
Name=org.freedesktop.impl.portal.desktop.luminous
Exec=/usr/bin/env LUMIOUS_HEADLESS=1 $P/usr/lib/xdg-desktop-portal-luminous
EOT
# xdg-desktop-portal reads portal files (and portals.conf) from one dir:
# the system ones plus luminous, with luminous for capture and remote input.
cp /usr/share/xdg-desktop-portal/portals/*.portal "$PORTALS/"
cp "$P/usr/share/xdg-desktop-portal/portals/luminous.portal" "$PORTALS/"
cat >"$PORTALS/sway-portals.conf" <<EOT
[preferred]
default=gtk
org.freedesktop.impl.portal.ScreenCast=luminous
org.freedesktop.impl.portal.Screenshot=luminous
org.freedesktop.impl.portal.RemoteDesktop=luminous
org.freedesktop.impl.portal.Inhibit=none
EOT
cat >"$HOME/.config/systemd/user/xdg-desktop-portal.service.d/freefall-luminous.conf" <<'EOT'
[Service]
Environment=XDG_DESKTOP_PORTAL_DIR=%h/.local/share/xdg-desktop-portal/portals
EOT
busctl --user call org.freedesktop.DBus /org/freedesktop/DBus org.freedesktop.DBus ReloadConfig
systemctl --user daemon-reload
systemctl --user restart xdg-desktop-portal
echo "luminous installed for $USER. Undo: rm the files above and systemctl --user restart xdg-desktop-portal"
