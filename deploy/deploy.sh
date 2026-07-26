#!/bin/sh
# Cross-compile the daemon and install it on the tablet as a systemd
# service. Host defaults to the `rm` ssh alias.
set -e
HOST="${1:-rm}"
BIN=target/armv7-unknown-linux-musleabihf/release/rm-mouse-daemon

cd "$(dirname "$0")/.."
cargo build --release --bin rm-mouse-daemon --target armv7-unknown-linux-musleabihf

# Stop first: scp onto a running binary fails with ETXTBSY.
ssh "root@$HOST" 'systemctl stop rm-mouse 2>/dev/null; true'
scp "$BIN" "root@$HOST:/home/root/rm-mouse-daemon"
scp deploy/rm-mouse.service "root@$HOST:/etc/systemd/system/rm-mouse.service"
ssh "root@$HOST" 'systemctl daemon-reload && systemctl enable --now rm-mouse && sleep 1 && systemctl --no-pager status rm-mouse | head -n 12'

echo
echo "Daemon running. On this machine:  cargo run --release --bin rm-mouse-host -- <tablet-ip>"
