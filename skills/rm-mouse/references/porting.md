# Porting rm-mouse

Two axes of portability: which tablet the daemon runs on, and which OS the
host runs on. They're independent — the wire protocol doesn't change.

## reMarkable Paper Pro (aarch64)

Everything about the daemon's logic carries over; what changes is the
platform arithmetic and the calibration. Values below are the ones verified
on real hardware in the sibling project `rm-agent`.

**`struct input_event` size.** `timeval`'s two fields are `long`, so the
struct is 16 bytes on the rM2's 32-bit kernel and 24 on the Paper Pro's
64-bit one, with type/code/value at offsets 8/10/12 versus 16/18/20. The
daemon already picks between them on `target_pointer_width`, so this works
as soon as you build for `aarch64-unknown-linux-musl`.

**Device nodes.** rM2 is pen `event1`, touch `event2`. Paper Pro is pen
`event2` ("Elan marker input"), touch `event3` ("Elan touch input"). Confirm
on the device with `cat /proc/bus/input/devices` rather than trusting either
list — firmware updates have moved these before.

**Calibration.** The rM2's pen frame is rotated 90° from the screen and its
touch origin is the physical *bottom* left. The Paper Pro is the easy case:
pen axes map directly to screen axes, and touch uses the conventional
top-left origin.

|  | rM2 | Paper Pro |
| --- | --- | --- |
| pen max X / Y | 20966 / 15725 | 11180 / 15340 |
| touch max X / Y | 1403 / 1871 | 2064 / 2832 |
| screen px | 1404 x 1872 | 1632 x 2154 |
| pen -> screen | rotated: `fx = pen_y / maxY`, `fy = 1 - pen_x / maxX` | direct: `fx = pen_x / maxX`, `fy = pen_y / maxY` |
| touch Y origin | bottom (invert for screen) | top (no inversion) |

So `pen_to_frac` and `touch_delta_to_screen` in `src/lib.rs` need a
`cfg(target_pointer_width)` split like the ones in `rm-agent`'s `evdev.rs`,
and the unit tests should gain a Paper Pro case. The Paper Pro's pen axes
aren't quite isotropic (~4% difference between the two ratios), which matters
for absolute pen mapping but not for relative finger movement.

**Touch units are not screen pixels there.** On the rM2 the touch digitizer's
raw range is ~1:1 with screen pixels, so pointer gain and the tap-movement
threshold are effectively in pixels. On the Paper Pro the digitizer range is
larger than the screen, so `accel_gain` and `is_tap`'s 24-unit threshold both
want rescaling by roughly 1403/2064 to feel the same.

**Deployment.** `deploy/deploy.sh` hardcodes the armv7 target; parameterise it
or copy it. The systemd unit is identical.

## Linux host

`rm-mouse-host` is the only OS-specific part, and only in one place: turning
a `Msg` into an injected input event. On Linux the natural backend is
`uinput` — create a virtual pointer device once, then write `EV_REL`/`EV_KEY`/
`EV_ABS` events to it. That maps almost one-to-one onto the protocol:

| Msg | uinput |
| --- | --- |
| `Rel { dx, dy }` | `REL_X` / `REL_Y` |
| `Abs { x, y }` | `ABS_X` / `ABS_Y` on a device declaring absolute axes |
| `Button { right, down }` | `BTN_LEFT` / `BTN_RIGHT` |
| `Scroll { dx, dy }` | `REL_WHEEL` / `REL_HWHEEL` (or `REL_WHEEL_HI_RES`) |
| `Release` | button-up for anything held |

Two notes. A uinput device can declare relative *or* absolute axes cleanly but
mixing them confuses some compositors, so it's usually two virtual devices —
one pointer, one tablet — rather than one. And uinput needs write access to
`/dev/uinput`, which means a udev rule or running as root; the launchd-agent
equivalent is a systemd user unit plus that rule.

No Accessibility-permission equivalent exists, so the whole step-4 dance in
SKILL.md disappears. Wayland compositors that block synthetic input from
uinput don't exist — uinput is below the display server, which is exactly why
it's the right backend.

## Windows host

`SendInput` with `MOUSEEVENTF_MOVE` / `MOUSEEVENTF_ABSOLUTE` /
`MOUSEEVENTF_WHEEL` covers everything the protocol carries. Absolute
coordinates are normalised to 0..65535 across the virtual desktop, which is
closer to this protocol's `Abs` (already a 0..1 fraction) than macOS's
point-space is. No special permission is needed for same-desktop injection,
though UAC-elevated windows will ignore events from a non-elevated sender.

## What deliberately does not change

The daemon's gesture handling, grab behaviour, and trackpad emulation are
host-agnostic, and the protocol is text. If a port needs protocol changes,
that's a signal something host-specific leaked into the daemon — the daemon
should keep emitting "the pointer moved this much", never "click at this
screen coordinate".
