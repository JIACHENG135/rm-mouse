#!/bin/sh
# Install rm-mouse-host as a login-time launchd agent.
#
# Accessibility permission is granted to a *binary*, so the agent runs a
# copy at a stable path rather than out of target/release, which cargo is
# free to wipe. (Rebuilding still changes the binary's hash, so a fresh
# `cp` may mean re-ticking the box in System Settings.)
set -e
TABLET="${1:-10.0.0.166}"
BIN="$HOME/.local/bin/rm-mouse-host"
PLIST="$HOME/Library/LaunchAgents/com.rm-mouse.host.plist"
LABEL=com.rm-mouse.host

cd "$(dirname "$0")/.."
cargo build --release --bin rm-mouse-host
mkdir -p "$HOME/.local/bin"
cp target/release/rm-mouse-host "$BIN"

mkdir -p "$HOME/Library/LaunchAgents"
cat > "$PLIST" <<PLIST_EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>$LABEL</string>
  <key>ProgramArguments</key>
  <array>
    <string>$BIN</string>
    <string>$TABLET</string>
  </array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>StandardOutPath</key><string>/tmp/rm-mouse-host.log</string>
  <key>StandardErrorPath</key><string>/tmp/rm-mouse-host.log</string>
</dict>
</plist>
PLIST_EOF

launchctl bootout "gui/$(id -u)/$LABEL" 2>/dev/null || true
launchctl bootstrap "gui/$(id -u)" "$PLIST"
sleep 1
launchctl print "gui/$(id -u)/$LABEL" | grep -E "state|program =" || true

cat <<EOF

Installed. One manual step, once:

  System Settings > Privacy & Security > Accessibility > +
  press Cmd-Shift-G, paste:  $BIN

Then:  launchctl kickstart -k gui/$(id -u)/$LABEL
Log:   tail -f /tmp/rm-mouse-host.log
EOF
