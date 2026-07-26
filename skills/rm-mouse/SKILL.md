---
name: rm-mouse
description: Install, debug, tune, or port rm-mouse — the project that turns an idle reMarkable tablet into a mouse, trackpad, and pen tablet for a nearby computer. Use this skill whenever someone wants to use a reMarkable (rM2 or Paper Pro) as a mouse, trackpad, graphics tablet, or input device for their laptop; whenever they mention rm-mouse, rm-mouse-daemon, or rm-mouse-host; and whenever they are debugging a reMarkable that isn't moving the cursor, a four-finger gesture that won't trigger, a daemon that won't connect, or pointer/scroll behaviour that feels wrong. Also use it for any work involving reading the reMarkable's pen or touch digitizers over evdev, since the calibration and the kernel's reporting quirks are documented here.
---

# rm-mouse

Turns an idle reMarkable into a pointing device for the computer next to it.
Hold four fingers on the glass for a second and the tablet's digitizers are
taken over: the pen becomes an absolute pointer, fingers become a trackpad.
Hold four fingers again and the tablet goes back to being a notebook.

Source: https://github.com/JIACHENG135/rm-mouse

## How it fits together

```
tablet                                   host (macOS)
------                                   ------------
/dev/input/event1 (pen)   ─┐
/dev/input/event2 (touch) ─┴─ rm-mouse-daemon ──TCP 9009──> rm-mouse-host ──> CGEvent
                              EVIOCGRAB while active        newline ASCII
```

The tablet is the **server**; the host connects to it. Two consequences worth
remembering when debugging:

- Mouse mode refuses to engage unless a host is connected, so a stray
  four-finger touch can never leave the digitizers grabbed with nowhere to
  send events.
- The daemon serves **one client at a time** — a new connection silently
  displaces the old one. Stop the host agent before attaching `nc` by hand.

The wire protocol is newline-delimited ASCII (`a` absolute, `r` relative,
`b` button, `s` scroll, `x` release-all, `p` keepalive), which makes
`nc <tablet-ip> 9009` a complete debugging tool.

### Why there is host software at all

The obvious design — the tablet enumerating as a USB HID mouse, no host
software, any OS — is not available on the rM2. Its kernel's USB gadget is
configfs-based but built without the HID function, and there are no loadable
gadget modules on the device. Verify before promising anyone otherwise:

```sh
ssh root@rm 'mkdir /sys/kernel/config/usb_gadget/g_ether/functions/hid.usb0'
# mkdir: can't create directory ...: No such file or directory   <- no HID function
ssh root@rm 'ls /lib/modules/$(uname -r)/kernel/drivers/usb/gadget/function/'
# empty                                                          <- nothing to load
```

Getting HID would mean building a custom kernel, which also means rebuilding
the USB gadget that carries the device's network link. That trade is why this
project goes over the network instead.

## Installing on a fresh machine

Work through these in order; each depends on the one before.

**1. Cross-compile toolchain and ssh access.**

```sh
brew install messense/macos-cross-toolchains/armv7-unknown-linux-musleabihf
rustup target add armv7-unknown-linux-musleabihf
```

The tablet needs an ssh alias. rM2 over Wi-Fi (`~/.ssh/config`):

```
Host rm
    HostName 10.0.0.166      # Settings > Help > Copyright and licenses
    User root
```

Confirm `ssh root@rm uname -a` works before continuing — everything downstream
assumes it does.

**2. Tablet daemon.**

```sh
sh deploy/deploy.sh rm
```

Cross-compiles, stops any running copy (scp onto a running binary fails with
ETXTBSY), copies the binary and the systemd unit, enables it. Confirm with
`ssh root@rm systemctl is-active rm-mouse`.

**3. Host agent.**

```sh
sh deploy/install-host.sh 10.0.0.166
```

Installs a copy at `~/.local/bin/rm-mouse-host` and a launchd agent that runs
it at login and restarts it if it dies. It logs to `/tmp/rm-mouse-host.log`.

**4. Accessibility permission — the part that surprises people.**

macOS grants synthetic-input permission to the *binary that launched*, and
this is where installs usually stall:

- Grant it to `~/.local/bin/rm-mouse-host` (System Settings > Privacy &
  Security > Accessibility > `+`, then Cmd-Shift-G and paste the path). The
  launchd agent is its own responsible process, so the entry is the binary
  itself.
- Running it from a terminal instead grants the *terminal app*, not the
  binary — a different entry.
- A process spawned by some other app (an agent runner, an IDE, a plugin
  helper) inherits that app's identity. Granting the parent app may not be
  enough if the spawner is a helper bundle, and it needs the app restarted.
  When in doubt, use the launchd agent — it sidesteps the whole question.
- **Rebuilding the binary invalidates the grant**, because the permission is
  keyed to the executable's hash. After copying a new build over the old one,
  remove the entry and re-add it. Batch code changes so this only happens
  once.

The binary reports its own permission state at startup: if the log says it
needs Accessibility, the grant hasn't taken effect yet, no matter what the
System Settings checkbox looks like.

**5. Confirm it works** with the no-hands test below before handing it over.

## Using it

```
four fingers held 1 s  ->  mouse mode on  (log line: "mouse mode ON")
pen                    ->  absolute pointer; tip = left click, eraser end = right
one finger             ->  move; tap = click; tap-then-drag = drag
two fingers            ->  scroll; two-finger tap = right click
four fingers held 1 s  ->  mouse mode off, digitizers handed back to xochitl
```

## Debugging without touching the tablet

`tools/synth_touch.py` writes raw evdev byte streams that, fed into
`/dev/input/event2`, are indistinguishable from real finger reports.
`tools/e2e_test.sh` plays a whole session through the live daemon and prints
what came out on the wire:

```sh
sh tools/e2e_test.sh rm 10.0.0.166
```

It attaches with `nc` rather than the real host on purpose, so a test run
can't fling the cursor or click on whatever is underneath it. Expect ten
`r 80.000 -40.000` lines, a `b l 1`/`b l 0` pair, eight `s 0.000 15.000`
lines, an `x`, and `mouse mode ON`/`OFF` in the daemon log.

To verify the *host* half — that events become real cursor movement — play
`drag.bin` and then `drag_back.bin` around `rm-mouse-host --where`, which
prints the cursor position and needs no permission. A round trip should end
where it started; if it doesn't, note that hitting a display edge clamps the
outbound leg and the return leg then undershoots by the clamped amount.

## Troubleshooting, in the order worth checking

1. **Daemon alive?** `ssh root@rm systemctl is-active rm-mouse`, then
   `journalctl -u rm-mouse -n 20 --no-pager`.
2. **Host connected?** `tail /tmp/rm-mouse-host.log` — you want a `connected`
   line and no Accessibility complaint. `No route to host` usually means the
   tablet went to sleep; it reconnects on its own within a couple of seconds
   of the tablet waking.
3. **Gesture not engaging?** Check for `four-finger hold ignored: no host
   connected` in the daemon log — mouse mode requires a live host by design.
4. **Events on the wire?** Stop the host agent
   (`launchctl bootout gui/$(id -u)/com.rm-mouse.host`), attach
   `nc <tablet-ip> 9009`, and touch the tablet. Remember one client at a time.
5. **Wire looks right but the cursor doesn't move?** Accessibility. Compare
   `rm-mouse-host --where` before and after an injected drag.
6. **Cursor jumps to a stale spot?** The host resyncs from the real cursor
   position after 150 ms of inactivity; if this regresses, look at
   `sync_if_stale`.

## Tuning

All the feel knobs are on the tablet side, which is convenient: changing them
needs no permission dance, just `sh deploy/deploy.sh rm`.

| Want | Change | Where |
| --- | --- | --- |
| Pointer faster/slower | `accel_gain` (`0.85 + speed * 0.30`, capped at 4.0) | `src/lib.rs` |
| Reverse scroll direction | `SCROLL_GAIN` sign | `src/bin/daemon.rs` |
| Longer/shorter hold to toggle | `GESTURE_HOLD` | `src/bin/daemon.rs` |
| Three fingers instead of four | `GESTURE_FINGERS` (three collides with xochitl's own gesture) | `src/bin/daemon.rs` |
| Tap sensitivity | `is_tap` (250 ms, 24 units) | `src/lib.rs` |
| Tap-to-drag window | `DRAG_WINDOW` | `src/bin/daemon.rs` |

`cargo test` covers the geometry and the feel functions on the development
machine, since the daemon itself only compiles for the tablet.

## Two evdev traps this project already fell into

Both cost real debugging time and will bite anything else that reads these
digitizers:

- **Still fingers produce no events.** Timing a hold inside the read loop
  never fires if the fingers don't move, because the loop only wakes on
  incoming reports. The hold is timed by a separate watchdog thread against a
  shared "when did we first see enough fingers" timestamp.
- **evdev only reports axes that changed.** MT slot state persists, so a
  finger landing exactly where the previous finger in that slot was gets a
  tracking id and *no* coordinates. Count fingers by tracking id, not by
  "fingers we have positions for", seed a new finger from the slot's last
  known position, and re-anchor it on its first real report — otherwise a tap
  is charged with a phantom jump and reclassified as a drag.

## Porting to other hardware

Read `references/porting.md` for the Paper Pro (aarch64, different
calibration, different `input_event` size) and for Linux/Windows hosts, which
need a different event-injection backend but no protocol changes.
