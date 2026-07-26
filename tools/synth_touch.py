#!/usr/bin/env python3
"""Generate raw evdev byte streams for the rM2 touchscreen.

Writing these to /dev/input/event2 on the tablet makes the kernel deliver
them exactly like real finger reports, which is what lets the whole daemon
be tested end to end without anyone touching the glass.

Usage: synth_touch.py OUTDIR
"""
import struct
import sys
import os

EV_SYN, EV_ABS = 0, 3
SYN_REPORT = 0
ABS_MT_SLOT, ABS_MT_POSITION_X, ABS_MT_POSITION_Y, ABS_MT_TRACKING_ID = 47, 53, 54, 57


def ev(t, c, v):
    # struct input_event on the rM2's 32-bit kernel: two 4-byte timeval
    # longs, u16 type, u16 code, i32 value = 16 bytes. Timestamps of zero
    # are fine; the kernel restamps injected events.
    return struct.pack("<iiHHi", 0, 0, t, c, v)


def syn():
    return ev(EV_SYN, SYN_REPORT, 0)


def down(slot, tid, x, y):
    return (
        ev(EV_ABS, ABS_MT_SLOT, slot)
        + ev(EV_ABS, ABS_MT_TRACKING_ID, tid)
        + ev(EV_ABS, ABS_MT_POSITION_X, x)
        + ev(EV_ABS, ABS_MT_POSITION_Y, y)
    )


def move(slot, x, y):
    return (
        ev(EV_ABS, ABS_MT_SLOT, slot)
        + ev(EV_ABS, ABS_MT_POSITION_X, x)
        + ev(EV_ABS, ABS_MT_POSITION_Y, y)
    )


def up(slot):
    return ev(EV_ABS, ABS_MT_SLOT, slot) + ev(EV_ABS, ABS_MT_TRACKING_ID, -1)


def main():
    outdir = sys.argv[1]
    os.makedirs(outdir, exist_ok=True)
    files = {}

    # Four fingers arriving together, then held (the daemon's watchdog does
    # the timing, so no filler frames are needed), then all four lifted.
    files["four_down.bin"] = b"".join(down(s, 100 + s, 300 + s * 200, 900) for s in range(4)) + syn()
    files["four_up.bin"] = b"".join(up(s) for s in range(4)) + syn()

    # One finger dragging right and up the glass: +20 x, +10 y per frame.
    # Touch Y grows towards the *top* of the screen, so this should come out
    # as cursor right-and-up on the host.
    drag = down(0, 200, 400, 800) + syn()
    for i in range(1, 11):
        drag += move(0, 400 + 20 * i, 800 + 10 * i) + syn()
    drag += up(0) + syn()
    files["drag.bin"] = drag

    # The same drag in reverse, starting where the first one ended. Playing
    # the two back to back should return the cursor exactly where it began,
    # which is a check on the whole path — accel curve, sign conventions,
    # and the host's position tracking — that needs no reference point.
    back = down(0, 201, 600, 900) + syn()
    for i in range(1, 11):
        back += move(0, 600 - 20 * i, 900 - 10 * i) + syn()
    back += up(0) + syn()
    files["drag_back.bin"] = back

    # A quick, still touch: one left click.
    files["tap.bin"] = down(0, 300, 700, 900) + syn() + up(0) + syn()

    # Two fingers moving together: scroll, not pointer movement.
    two = down(0, 400, 600, 900) + down(1, 401, 800, 900) + syn()
    for i in range(1, 9):
        two += move(0, 600, 900 - 15 * i) + move(1, 800, 900 - 15 * i) + syn()
    two += up(0) + up(1) + syn()
    files["scroll.bin"] = two

    for name, blob in files.items():
        path = os.path.join(outdir, name)
        with open(path, "wb") as f:
            f.write(blob)
        print(f"{path} ({len(blob)} bytes)")


if __name__ == "__main__":
    main()
