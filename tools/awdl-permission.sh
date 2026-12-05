#!/bin/sh
# Lets uulan turn AWDL (awdl0: AirDrop / AirPlay / Continuity) off while a session runs over
# Wi-Fi, and back on when it ends (host/Sources/UulanMac/Awdl.swift). Run once; asks for your
# password. It installs /etc/sudoers.d/uulan-awdl, which lets the current user run exactly
#   /sbin/ifconfig awdl0 down
#   /sbin/ifconfig awdl0 up
# as root without a password, and nothing else.
#
#   tools/awdl-permission.sh            install
#   tools/awdl-permission.sh --remove   remove it again (and turn AWDL back on)
set -eu
f=/etc/sudoers.d/uulan-awdl
user=$(id -un)

if [ "${1:-}" = "--remove" ]; then
  sudo rm -f "$f"
  sudo /sbin/ifconfig awdl0 up
  rm -f "$HOME/Library/Application Support/uulan/awdl-down"
  echo "removed $f; AWDL is on"
  exit 0
fi

tmp=$(mktemp)
trap 'rm -f "$tmp"' EXIT
printf '%s ALL=(root) NOPASSWD: /sbin/ifconfig awdl0 down, /sbin/ifconfig awdl0 up\n' "$user" >"$tmp"
sudo /usr/sbin/visudo -cf "$tmp" >/dev/null
sudo install -m 0440 -o root -g wheel "$tmp" "$f"

# Forget the password just typed, then check that the rule alone is enough.
sudo -k
if sudo -n /sbin/ifconfig awdl0 up 2>/dev/null; then
  echo "ok: uulan turns AWDL off during Wi-Fi sessions from now on (no restart needed)"
else
  echo "installed $f, but sudo still asks for a password: is /etc/sudoers missing '#includedir /private/etc/sudoers.d'?" >&2
  exit 1
fi
