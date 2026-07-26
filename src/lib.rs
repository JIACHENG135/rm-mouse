//! Shared bits between the tablet daemon and the host helper: the
//! digitizer calibration for the reMarkable 2, the coordinate mapping that
//! falls out of it, and the wire protocol they speak.
//!
//! Deliberately dependency-free and platform-free so both sides link it and
//! `cargo test` exercises the geometry on the development machine.

/// TCP port the tablet daemon listens on. The tablet is the *server*: it
/// has a stable address (a DHCP reservation / `.local` name), the laptop
/// does not, and this way the daemon also knows whether anyone is
/// listening — mouse mode refuses to engage with no host connected, so a
/// stray four-finger touch can never grab the digitizers with nowhere for
/// the events to go.
pub const DEFAULT_PORT: u16 = 9009;

// ---------------------------------------------------------------------------
// reMarkable 2 digitizer calibration
//
// Values verified on real hardware in rm-agent (`src/evdev.rs`); repeated
// here rather than shared so this crate stays standalone.
// ---------------------------------------------------------------------------

/// Pen (`/dev/input/event1`) ABS_X range.
pub const PEN_MAX_X: f32 = 20966.0;
/// Pen ABS_Y range.
pub const PEN_MAX_Y: f32 = 15725.0;
/// Touch (`/dev/input/event2`) ABS_MT_POSITION_X range — 1:1 with screen px.
pub const TOUCH_MAX_X: f32 = 1403.0;
/// Touch ABS_MT_POSITION_Y range.
pub const TOUCH_MAX_Y: f32 = 1871.0;

/// Pen digitizer coordinates -> fraction of the screen, origin top-left.
///
/// On the rM2 the pen frame is rotated 90° from the screen frame: pen Y
/// increases left-to-right across the screen, and pen X increases from the
/// bottom of the screen upwards. (Same relationship rm-agent's
/// `corner_pen_center` encodes in the other direction.)
pub fn pen_to_frac(x: i32, y: i32) -> (f32, f32) {
    let fx = (y as f32 / PEN_MAX_Y).clamp(0.0, 1.0);
    let fy = (1.0 - x as f32 / PEN_MAX_X).clamp(0.0, 1.0);
    (fx, fy)
}

/// Touch-space delta -> screen-space delta.
///
/// Touch (0, 0) is the physical *bottom*-left of the screen, so Y is
/// inverted relative to the usual top-left screen origin; X already runs
/// the right way.
pub fn touch_delta_to_screen(dx: f32, dy: f32) -> (f32, f32) {
    (dx, -dy)
}

// ---------------------------------------------------------------------------
// Trackpad feel
//
// Pure functions, here rather than in the daemon so they're covered by
// `cargo test` on the development machine — the daemon's evdev code only
// compiles for the tablet.
// ---------------------------------------------------------------------------

/// Pointer acceleration: touch-units moved in one ~10 ms report frame ->
/// gain applied to that delta.
///
/// The tablet is 1404 units wide and a laptop display is wider still, so a
/// flat 1:1 mapping makes crossing the screen a two-swipe affair. A mild
/// linear ramp keeps slow movement precise (gain < 1) while letting a fast
/// flick cover the whole display.
pub fn accel_gain(speed: f32) -> f32 {
    (0.85 + speed * 0.30).clamp(0.85, 4.0)
}

/// Was a finger's lifetime a tap (a click) rather than a drag?
pub fn is_tap(held_ms: u128, moved: f32) -> bool {
    held_ms <= 250 && moved <= 24.0
}

// ---------------------------------------------------------------------------
// Wire protocol
//
// Newline-delimited ASCII. Binary would save maybe fifteen bytes an event
// on a link that carries a few KB/s; text means `nc rm 9009` is a complete
// debugging tool, which is worth more.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Msg {
    /// Absolute position, as a fraction (0..1) of the display. Pen mode.
    Abs { x: f32, y: f32 },
    /// Relative move in host pixels. Touch (trackpad) mode.
    Rel { dx: f32, dy: f32 },
    /// Button state change. `right = false` is the left button.
    Button { right: bool, down: bool },
    /// Scroll, in host pixels.
    Scroll { dx: f32, dy: f32 },
    /// Mouse mode ended (or the daemon is shutting down): drop everything
    /// held. Sent explicitly so a mid-drag exit can't leave the host stuck
    /// with a button down.
    Release,
    /// Keepalive, so a host that has silently gone away is noticed.
    Ping,
}

impl Msg {
    pub fn encode(&self) -> String {
        match *self {
            Msg::Abs { x, y } => format!("a {x:.5} {y:.5}\n"),
            Msg::Rel { dx, dy } => format!("r {dx:.3} {dy:.3}\n"),
            Msg::Button { right, down } => {
                format!("b {} {}\n", if right { "r" } else { "l" }, down as u8)
            }
            Msg::Scroll { dx, dy } => format!("s {dx:.3} {dy:.3}\n"),
            Msg::Release => "x\n".to_string(),
            Msg::Ping => "p\n".to_string(),
        }
    }

    pub fn parse(line: &str) -> Option<Msg> {
        let t: Vec<&str> = line.split_whitespace().collect();
        let num = |i: usize| -> Option<f32> { t.get(i)?.parse::<f32>().ok() };
        match *t.first()? {
            "a" => Some(Msg::Abs { x: num(1)?, y: num(2)? }),
            "r" => Some(Msg::Rel { dx: num(1)?, dy: num(2)? }),
            "s" => Some(Msg::Scroll { dx: num(1)?, dy: num(2)? }),
            "b" => Some(Msg::Button {
                right: *t.get(1)? == "r",
                down: *t.get(2)? == "1",
            }),
            "x" => Some(Msg::Release),
            "p" => Some(Msg::Ping),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(a: (f32, f32), b: (f32, f32)) {
        assert!(
            (a.0 - b.0).abs() < 1e-3 && (a.1 - b.1).abs() < 1e-3,
            "{a:?} != {b:?}"
        );
    }

    #[test]
    fn pen_corners_map_to_screen_corners() {
        // Pen origin (0,0) is the screen's bottom-left...
        approx(pen_to_frac(0, 0), (0.0, 1.0));
        // ...pen max X is the top edge, pen max Y the right edge.
        approx(pen_to_frac(PEN_MAX_X as i32, 0), (0.0, 0.0));
        approx(pen_to_frac(0, PEN_MAX_Y as i32), (1.0, 1.0));
        approx(
            pen_to_frac(PEN_MAX_X as i32, PEN_MAX_Y as i32),
            (1.0, 0.0),
        );
    }

    #[test]
    fn pen_out_of_range_is_clamped_not_wrapped() {
        approx(pen_to_frac(-500, -500), (0.0, 1.0));
        approx(pen_to_frac(999_999, 999_999), (1.0, 0.0));
    }

    #[test]
    fn touch_y_is_inverted_x_is_not() {
        assert_eq!(touch_delta_to_screen(10.0, 10.0), (10.0, -10.0));
    }

    #[test]
    fn slow_movement_is_damped_fast_movement_amplified() {
        assert!(accel_gain(0.2) < 1.0);
        assert!(accel_gain(8.0) > 2.0);
        // Bounded at both ends, so a jittery sensor reading can't fling the
        // cursor across the display.
        assert_eq!(accel_gain(-5.0), 0.85);
        assert_eq!(accel_gain(1000.0), 4.0);
    }

    #[test]
    fn taps_are_short_and_still() {
        assert!(is_tap(90, 3.0));
        assert!(!is_tap(900, 3.0), "long press is not a tap");
        assert!(!is_tap(90, 200.0), "a flick is not a tap");
    }

    #[test]
    fn protocol_round_trips() {
        for msg in [
            Msg::Abs { x: 0.25, y: 0.75 },
            Msg::Rel { dx: -3.5, dy: 2.0 },
            Msg::Button { right: true, down: true },
            Msg::Button { right: false, down: false },
            Msg::Scroll { dx: 0.0, dy: -12.0 },
            Msg::Release,
            Msg::Ping,
        ] {
            let line = msg.encode();
            assert!(line.ends_with('\n'));
            assert_eq!(Msg::parse(line.trim()), Some(msg), "round trip {msg:?}");
        }
    }

    #[test]
    fn garbage_parses_to_none_rather_than_panicking() {
        for line in ["", "z 1 2", "a", "a 1", "a x y", "b", "b l"] {
            assert_eq!(Msg::parse(line), None, "{line:?}");
        }
    }
}
