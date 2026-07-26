# rm-mouse

Lend an idle reMarkable 2 to the computer next to it: hold four fingers on
the glass for a second and the tablet becomes a graphics tablet and
trackpad — pen for absolute pointing, fingers for cursor, clicks and
scroll. Hold four fingers again and it goes back to being a notebook, with
xochitl none the wiser.

```
four fingers, 1 s  ->  mouse mode on
pen                ->  absolute pointer; tip = left click, eraser end = right click
one finger         ->  move; tap = click; tap-then-drag = drag
two fingers        ->  scroll; two-finger tap = right click
four fingers, 1 s  ->  mouse mode off
```

## Why there's a program on the computer too

The obvious implementation is a USB HID gadget: plug the tablet in, have it
enumerate as a mouse, done — no host software, works with any OS. The rM2's
kernel can't do it. Its USB gadget is configfs-based but built without the
HID function, and there are no loadable gadget modules on the device:

```
# mkdir /sys/kernel/config/usb_gadget/g_ether/functions/hid.usb0
mkdir: can't create directory ...: No such file or directory
# ls /lib/modules/5.4.70-v1.6.3-rm11x/kernel/drivers/usb/gadget/function/
(empty)
```

That leaves a custom kernel build (real work, and it would mean rebuilding
the USB gadget that also carries the device's network link) or sending
pointer events over the network. This repo does the latter: `rm-mouse-daemon`
on the tablet, `rm-mouse-host` on the Mac, newline-delimited ASCII in
between, so `nc <tablet> 9009` is a complete debugging tool.

The tablet is the server. It has a stable address; laptops don't. It also
means the daemon knows whether anyone is listening — mouse mode refuses to
engage with no host connected, so a stray four-finger touch can't leave the
digitizers grabbed with nowhere to send them. The same applies in reverse:
if the link drops mid-drag, the daemon releases the grab and tells the host
to drop any held button.

## As a skill

`skills/rm-mouse/` packages the install walkthrough, the troubleshooting
order, the tuning knobs, and the porting notes as a Claude skill, so an agent
can do the setup (including the Accessibility permission traps that make it
look broken) without rediscovering any of it.

## Install

On the tablet (needs the `rm` ssh alias, or pass a host):

```sh
sh deploy/deploy.sh          # cross-compiles, scps, installs the systemd unit
```

On the Mac:

```sh
cargo build --release --bin rm-mouse-host
./target/release/rm-mouse-host 10.0.0.166
```

macOS gates synthetic input behind Accessibility permission — grant it to
whatever launches `rm-mouse-host` (Terminal, iTerm, or a launchd job). The
binary checks at startup and says so rather than moving nothing.

## Testing without fingers

`tools/synth_touch.py` writes raw evdev byte streams that, fed to
`/dev/input/event2`, are indistinguishable from real finger reports, and
`tools/e2e_test.sh` plays a whole session through the live daemon and prints
what came out on the wire:

```sh
sh tools/e2e_test.sh rm 10.0.0.166
```

It uses `nc` rather than `rm-mouse-host` on purpose, so a test run can't
fling the real cursor around or click on whatever is under it.

This caught two bugs that hand-testing would have blamed on "the gesture is
finicky":

- **Fingers held perfectly still stop producing events.** The hold was
  originally timed inside the touch loop, which only wakes on incoming
  reports — so a motionless four-finger hold would wait forever. The timing
  now lives in a watchdog thread.
- **evdev only reports axes that changed.** A finger landing exactly where
  the previous finger in that slot was gets a tracking id and *no*
  coordinates, so counting "fingers we know the position of" undercounted,
  and seeding a new finger from the slot's stale position charged a tap with
  a phantom 100-unit jump and reclassified it as a drag.

## Calibration

The rM2's pen frame is rotated 90° from the screen, and its touch origin is
the *bottom* left; both are encoded in `src/lib.rs` (`pen_to_frac`,
`touch_delta_to_screen`) with unit tests, and match the values verified on
hardware in [`rm-agent`](../rm-agent).

## Known limits

- Absolute (pen) mode targets the main display and stretches the tablet's
  1404x1872 across it; relative (finger) mode can roam onto other displays.
- Nothing is drawn on the tablet's own screen to indicate mouse mode is on —
  the tell is that touching the glass no longer scrolls xochitl.
- xochitl's own sleep timer keeps running while mouse mode is on, since it
  sees no input; a long mouse-only session will eventually put the tablet to
  sleep.
