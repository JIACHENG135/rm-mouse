#!/bin/sh
# End-to-end test against the real tablet, with no human fingers involved:
# synthesise touch reports into /dev/input/event2, capture what the daemon
# emits on the wire with nc, and print it for inspection.
#
# Deliberately uses nc rather than rm-mouse-host so the test can't fling the
# real cursor around or click on whatever happens to be under it.
set -e
HOST="${1:-rm}"
IP="${2:-10.0.0.166}"
OUT=$(mktemp -d)

python3 "$(dirname "$0")/synth_touch.py" "$OUT" >/dev/null
scp -q "$OUT"/*.bin "root@$HOST:/tmp/"

CAP=$(mktemp)
nc "$IP" 9009 > "$CAP" &
NC_PID=$!
sleep 1

play() { ssh "root@$HOST" "cat /tmp/$1 > /dev/input/event2"; }

echo "--- four-finger hold: expect mouse mode ON"
play four_down.bin
sleep 2
play four_up.bin
sleep 0.5

echo "--- one finger dragging right/up: expect 'r' (relative move) lines"
play drag.bin
sleep 0.5

echo "--- quick tap: expect 'b l 1' then 'b l 0'"
play tap.bin
sleep 0.5

echo "--- two fingers sliding down: expect 's' (scroll) lines"
play scroll.bin
sleep 0.5

echo "--- four-finger hold again: expect mouse mode OFF"
play four_down.bin
sleep 2
play four_up.bin
sleep 0.5

kill $NC_PID 2>/dev/null || true
echo
echo "=== wire capture (pings elided) ==="
grep -v '^p$' "$CAP" | head -n 60
echo "=== daemon log ==="
ssh "root@$HOST" 'journalctl -u rm-mouse -n 12 --no-pager | tail -n 8'
rm -rf "$OUT"
