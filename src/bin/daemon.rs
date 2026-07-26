//! rm-mouse-daemon — runs on the reMarkable 2.
//!
//! Reads the pen and touch digitizers directly, and while "mouse mode" is
//! on, takes exclusive ownership of them (EVIOCGRAB, so xochitl sees
//! nothing and no stray ink is drawn) and streams pointer events to a
//! connected host.
//!
//!   four fingers held 1 s  ->  mouse mode on
//!   pen                    ->  absolute pointer, tip = left, eraser = right
//!   one finger             ->  trackpad: move, tap = click, tap-drag = drag
//!   two fingers            ->  scroll; two-finger tap = right click
//!   four fingers held 1 s  ->  mouse mode off, digitizers handed back
//!
//! Mouse mode only engages when a host is connected, so a stray four-finger
//! touch can never leave the tablet with its input grabbed and nowhere to
//! send it.

fn main() {
    #[cfg(target_os = "linux")]
    if let Err(e) = tablet::run() {
        eprintln!("rm-mouse-daemon: {e}");
        std::process::exit(1);
    }
    #[cfg(not(target_os = "linux"))]
    {
        eprintln!("rm-mouse-daemon runs on the tablet; build with --target armv7-unknown-linux-musleabihf");
        std::process::exit(1);
    }
}

#[cfg(target_os = "linux")]
mod tablet {
    use rm_mouse::*;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::os::unix::io::{FromRawFd, RawFd};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    const PEN_DEV: &str = "/dev/input/event1";
    const TOUCH_DEV: &str = "/dev/input/event2";

    // `struct input_event` is 16 bytes on the rM2's 32-bit kernel (two
    // 4-byte timeval longs, then u16 type, u16 code, i32 value) and 24 on a
    // 64-bit one. Same reasoning as rm-agent's evdev.rs.
    #[cfg(target_pointer_width = "32")]
    const EVENT_SIZE: usize = 16;
    #[cfg(target_pointer_width = "32")]
    const OFF: usize = 8;
    #[cfg(target_pointer_width = "64")]
    const EVENT_SIZE: usize = 24;
    #[cfg(target_pointer_width = "64")]
    const OFF: usize = 16;

    const EV_SYN: u16 = 0;
    const EV_KEY: u16 = 1;
    const EV_ABS: u16 = 3;

    const ABS_X: u16 = 0;
    const ABS_Y: u16 = 1;
    const ABS_MT_SLOT: u16 = 47;
    const ABS_MT_POSITION_X: u16 = 53;
    const ABS_MT_POSITION_Y: u16 = 54;
    const ABS_MT_TRACKING_ID: u16 = 57;

    const BTN_TOOL_RUBBER: u16 = 321;
    const BTN_TOUCH: u16 = 330;

    // _IOW('E', 0x90, int) — exclusive grab.
    const EVIOCGRAB: u64 = 0x4004_4590;

    /// Fingers, and how long they must be held, to toggle mouse mode.
    /// Four rather than three because xochitl already uses a three-finger
    /// gesture (see rm-agent's three_finger_translate.qmd).
    const GESTURE_FINGERS: usize = 4;
    const GESTURE_HOLD: Duration = Duration::from_millis(1000);

    /// A tap that starts again this soon after the last one becomes a drag
    /// (macOS "tap to drag").
    const DRAG_WINDOW: Duration = Duration::from_millis(300);

    const SCROLL_GAIN: f32 = 1.0;
    const MAX_SLOTS: usize = 32;

    struct State {
        active: AtomicBool,
        connected: AtomicBool,
        pen_fd: RawFd,
        touch_fd: RawFd,
        /// When the touch thread first saw enough fingers for the toggle
        /// gesture, cleared when it stops seeing them.
        ///
        /// The hold is timed by a separate watchdog rather than inside the
        /// touch loop because that loop only wakes on incoming events: four
        /// fingers held *perfectly* still produce no reports, and the
        /// gesture would silently never fire.
        gesture_start: Mutex<Option<Instant>>,
        /// Set once a hold has toggled the mode, cleared when every finger
        /// is off the glass — so one hold is one toggle, not a stream.
        gesture_fired: AtomicBool,
    }

    fn set_grab(fd: RawFd, on: bool) {
        let arg: libc::c_int = on as libc::c_int;
        let rc = unsafe { libc::ioctl(fd, EVIOCGRAB as _, arg) };
        if rc != 0 {
            eprintln!("EVIOCGRAB({on}) on fd {fd} failed: {}", std::io::Error::last_os_error());
        }
    }

    /// Flip mouse mode. Grabbing is what makes this safe to leave running:
    /// while off, both digitizers behave exactly as they normally do.
    fn set_active(st: &State, on: bool, tx: &Sender<Msg>) {
        if st.active.swap(on, Ordering::SeqCst) == on {
            return;
        }
        if !on {
            // Release before ungrabbing, so a mode flip mid-drag can't
            // leave the host holding a button forever.
            let _ = tx.send(Msg::Release);
        }
        set_grab(st.pen_fd, on);
        set_grab(st.touch_fd, on);
        eprintln!("mouse mode {}", if on { "ON" } else { "OFF" });
    }

    fn parse_event(buf: &[u8]) -> (u16, u16, i32) {
        let typ = u16::from_le_bytes([buf[OFF], buf[OFF + 1]]);
        let code = u16::from_le_bytes([buf[OFF + 2], buf[OFF + 3]]);
        let value = i32::from_le_bytes([buf[OFF + 4], buf[OFF + 5], buf[OFF + 6], buf[OFF + 7]]);
        (typ, code, value)
    }

    fn open_ro(path: &str) -> std::io::Result<RawFd> {
        let c = std::ffi::CString::new(path).unwrap();
        let fd = unsafe { libc::open(c.as_ptr(), libc::O_RDONLY) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(fd)
    }

    pub fn run() -> std::io::Result<()> {
        let port: u16 = std::env::var("RM_MOUSE_PORT")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(DEFAULT_PORT);

        let pen_fd = open_ro(PEN_DEV)?;
        let touch_fd = open_ro(TOUCH_DEV)?;
        let st = Arc::new(State {
            active: AtomicBool::new(false),
            connected: AtomicBool::new(false),
            pen_fd,
            touch_fd,
            gesture_start: Mutex::new(None),
            gesture_fired: AtomicBool::new(false),
        });

        let (tx, rx) = channel::<Msg>();
        let (conn_tx, conn_rx) = channel::<TcpStream>();

        {
            let st = st.clone();
            let tx = tx.clone();
            std::thread::spawn(move || writer(rx, conn_rx, st, tx));
        }
        {
            let st = st.clone();
            let tx = tx.clone();
            std::thread::spawn(move || pen_loop(pen_fd, st, tx));
        }
        {
            let st = st.clone();
            let tx = tx.clone();
            std::thread::spawn(move || touch_loop(touch_fd, st, tx));
        }
        {
            let st = st.clone();
            let tx = tx.clone();
            std::thread::spawn(move || gesture_watchdog(st, tx));
        }

        let listener = TcpListener::bind(("0.0.0.0", port))?;
        eprintln!("rm-mouse-daemon listening on 0.0.0.0:{port}");
        for stream in listener.incoming() {
            match stream {
                Ok(s) => {
                    let _ = s.set_nodelay(true);
                    eprintln!("host connected: {:?}", s.peer_addr());
                    if conn_tx.send(s).is_err() {
                        break;
                    }
                }
                Err(e) => eprintln!("accept: {e}"),
            }
        }
        Ok(())
    }

    /// Owns the socket. Input threads never touch it — they just push
    /// messages, so a slow or dead host can't stall digitizer reads.
    fn writer(rx: Receiver<Msg>, conn_rx: Receiver<TcpStream>, st: Arc<State>, tx: Sender<Msg>) {
        let mut conn: Option<TcpStream> = None;
        let mut last_ping = Instant::now();
        loop {
            if let Ok(s) = conn_rx.try_recv() {
                conn = Some(s);
                st.connected.store(true, Ordering::SeqCst);
            }
            let msg = match rx.recv_timeout(Duration::from_millis(250)) {
                Ok(m) => Some(m),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            };
            let mut out = String::new();
            if let Some(m) = msg {
                out.push_str(&m.encode());
            }
            if last_ping.elapsed() >= Duration::from_secs(2) {
                last_ping = Instant::now();
                out.push_str(&Msg::Ping.encode());
            }
            if out.is_empty() {
                continue;
            }
            if let Some(c) = conn.as_mut() {
                if c.write_all(out.as_bytes()).is_err() {
                    eprintln!("host disconnected");
                    conn = None;
                    st.connected.store(false, Ordering::SeqCst);
                    // Never leave the tablet grabbed with no host: dropping
                    // the link drops mouse mode.
                    set_active(&st, false, &tx);
                }
            }
        }
    }

    /// Times the four-finger hold. Separate from the touch loop on purpose:
    /// see `State::gesture_start`.
    fn gesture_watchdog(st: Arc<State>, tx: Sender<Msg>) {
        loop {
            std::thread::sleep(Duration::from_millis(100));
            if st.gesture_fired.load(Ordering::SeqCst) {
                continue;
            }
            let due = matches!(*st.gesture_start.lock().unwrap(), Some(t) if t.elapsed() >= GESTURE_HOLD);
            if !due {
                continue;
            }
            st.gesture_fired.store(true, Ordering::SeqCst);
            let on = !st.active.load(Ordering::SeqCst);
            if on && !st.connected.load(Ordering::SeqCst) {
                eprintln!("four-finger hold ignored: no host connected");
                continue;
            }
            set_active(&st, on, &tx);
        }
    }

    /// Pen: absolute positioning. Hovering moves the cursor, the tip is the
    /// left button, and flipping the pen over (the eraser tool reports as a
    /// different BTN_TOOL) gives the right button.
    fn pen_loop(fd: RawFd, st: Arc<State>, tx: Sender<Msg>) {
        let mut f = unsafe { std::fs::File::from_raw_fd(fd) };
        let mut buf = [0u8; EVENT_SIZE];
        let (mut x, mut y) = (0i32, 0i32);
        let (mut have_x, mut have_y) = (false, false);
        let mut eraser = false;
        let mut moved = false;
        loop {
            if f.read_exact(&mut buf).is_err() {
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
            let (typ, code, value) = parse_event(&buf);
            match (typ, code) {
                (EV_ABS, ABS_X) => {
                    x = value;
                    have_x = true;
                    moved = true;
                }
                (EV_ABS, ABS_Y) => {
                    y = value;
                    have_y = true;
                    moved = true;
                }
                (EV_KEY, BTN_TOOL_RUBBER) => eraser = value == 1,
                (EV_KEY, BTN_TOUCH) => {
                    if st.active.load(Ordering::SeqCst) {
                        let _ = tx.send(Msg::Button { right: eraser, down: value == 1 });
                    }
                }
                (EV_SYN, _) => {
                    if moved && have_x && have_y && st.active.load(Ordering::SeqCst) {
                        let (fx, fy) = pen_to_frac(x, y);
                        let _ = tx.send(Msg::Abs { x: fx, y: fy });
                    }
                    moved = false;
                }
                _ => {}
            }
        }
    }

    #[derive(Clone, Copy)]
    struct Finger {
        x: f32,
        y: f32,
        px: f32,
        py: f32,
        start: (f32, f32),
        down_at: Instant,
        moved: f32,
        fresh: bool,
    }

    /// Touch: gesture detection (always on) plus trackpad emulation (only
    /// while mouse mode is).
    fn touch_loop(fd: RawFd, st: Arc<State>, tx: Sender<Msg>) {
        let mut f = unsafe { std::fs::File::from_raw_fd(fd) };
        let mut buf = [0u8; EVENT_SIZE];
        let mut slots: [Option<Finger>; MAX_SLOTS] = [None; MAX_SLOTS];
        let mut slot = 0usize;

        let mut last_tap: Option<Instant> = None;
        let mut dragging = false;
        let mut pending_up: Vec<Finger> = Vec::new();
        // Last reported position per slot, kept across finger lifetimes.
        // evdev only reports an axis when its value *changes*, and MT slot
        // state persists, so a finger landing on the same spot the previous
        // one in that slot occupied produces a tracking id and nothing else.
        let mut last_pos: [(f32, f32); MAX_SLOTS] = [(f32::NAN, f32::NAN); MAX_SLOTS];

        loop {
            if f.read_exact(&mut buf).is_err() {
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
            let (typ, code, value) = parse_event(&buf);
            match (typ, code) {
                (EV_ABS, ABS_MT_SLOT) => slot = (value.max(0) as usize).min(MAX_SLOTS - 1),
                (EV_ABS, ABS_MT_TRACKING_ID) => {
                    if value < 0 {
                        if let Some(fng) = slots[slot].take() {
                            pending_up.push(fng);
                        }
                    } else {
                        let (x, y) = last_pos[slot];
                        slots[slot] = Some(Finger {
                            x,
                            y,
                            px: x,
                            py: y,
                            start: (x, y),
                            down_at: Instant::now(),
                            moved: 0.0,
                            fresh: true,
                        });
                    }
                }
                (EV_ABS, ABS_MT_POSITION_X) => {
                    last_pos[slot].0 = value as f32;
                    if let Some(fng) = slots[slot].as_mut() {
                        fng.x = value as f32;
                    }
                }
                (EV_ABS, ABS_MT_POSITION_Y) => {
                    last_pos[slot].1 = value as f32;
                    if let Some(fng) = slots[slot].as_mut() {
                        fng.y = value as f32;
                    }
                }
                (EV_SYN, _) => {
                    frame(&st, &tx, &mut slots, &mut pending_up, &mut last_tap, &mut dragging);
                }
                _ => {}
            }
        }
    }

    fn frame(
        st: &State,
        tx: &Sender<Msg>,
        slots: &mut [Option<Finger>; MAX_SLOTS],
        pending_up: &mut Vec<Finger>,
        last_tap: &mut Option<Instant>,
        dragging: &mut bool,
    ) {
        let now = Instant::now();
        // A slot that has a tracking id but no coordinates yet isn't a
        // finger we can reason about, so seed its origin on the first frame
        // that carries a position.
        for fng in slots.iter_mut().flatten() {
            if fng.start.0.is_nan() && !fng.x.is_nan() && !fng.y.is_nan() {
                fng.start = (fng.x, fng.y);
                fng.px = fng.x;
                fng.py = fng.y;
            }
        }
        // "Live" means we can do arithmetic on it: a slot can hold a finger
        // whose position is still unknown on one or both axes (evdev only
        // reports axes that changed), and a half-known finger must not
        // reach the delta math — NaN propagates straight onto the wire.
        let live: Vec<Finger> = slots
            .iter()
            .flatten()
            .filter(|f| f.x.is_finite() && f.y.is_finite() && f.px.is_finite() && f.py.is_finite())
            .copied()
            .collect();
        let n = live.len();
        // Fingers the kernel has given a tracking id, whether or not we've
        // seen coordinates for them yet. The toggle gesture counts these —
        // it doesn't care where the fingers are, and a finger with no
        // position report is still a finger.
        let n_down = slots.iter().filter(|s| s.is_some()).count();

        // ---- mode toggle -------------------------------------------------
        // Only the *arming* happens here; gesture_watchdog does the timing,
        // because still fingers stop producing frames to time against.
        {
            let mut g = st.gesture_start.lock().unwrap();
            match (n_down >= GESTURE_FINGERS, *g) {
                (true, None) => *g = Some(now),
                (false, Some(_)) => *g = None,
                _ => {}
            }
        }
        if slots.iter().all(|s| s.is_none()) {
            st.gesture_fired.store(false, Ordering::SeqCst);
        }
        let gesture_fired = st.gesture_fired.load(Ordering::SeqCst);

        let active = st.active.load(Ordering::SeqCst);
        if !active {
            // Mode can be switched off from under this thread (watchdog, or
            // the host going away mid-drag).
            *dragging = false;
        }

        // ---- trackpad ----------------------------------------------------
        // Skip entirely while the toggle gesture is in play, so the fingers
        // that switched modes don't also click something.
        if active && !gesture_fired {
            // Keyed on fingers *down* rather than fingers we have positions
            // for, so a coordinate-less finger can't silently turn a
            // two-finger scroll into a one-finger cursor jump.
            match n_down {
                1 if n == 1 => {
                    let fng = live[0];
                    let (dx, dy) = touch_delta_to_screen(fng.x - fng.px, fng.y - fng.py);
                    if !fng.fresh && (dx != 0.0 || dy != 0.0) {
                        let g = accel_gain((dx * dx + dy * dy).sqrt());
                        let _ = tx.send(Msg::Rel { dx: dx * g, dy: dy * g });
                    }
                }
                2 => {
                    let mut sx = 0.0;
                    let mut sy = 0.0;
                    let mut k = 0.0;
                    for fng in &live {
                        if !fng.fresh {
                            sx += fng.x - fng.px;
                            sy += fng.y - fng.py;
                            k += 1.0;
                        }
                    }
                    if k > 0.0 {
                        let (dx, dy) = touch_delta_to_screen(sx / k, sy / k);
                        if dx != 0.0 || dy != 0.0 {
                            let _ = tx.send(Msg::Scroll {
                                dx: dx * SCROLL_GAIN,
                                dy: dy * SCROLL_GAIN,
                            });
                        }
                    }
                }
                _ => {}
            }
        }

        // ---- lifts: taps, clicks, end-of-drag ----------------------------
        for fng in pending_up.drain(..) {
            if !active || gesture_fired {
                continue;
            }
            if *dragging {
                *dragging = false;
                let _ = tx.send(Msg::Button { right: false, down: false });
                continue;
            }
            let tap = is_tap(now.duration_since(fng.down_at).as_millis(), fng.moved);
            if !tap {
                continue;
            }
            // Another finger still down at the moment of the lift => that
            // was a two-finger tap, i.e. a right click.
            let right = n_down >= 1;
            let _ = tx.send(Msg::Button { right, down: true });
            let _ = tx.send(Msg::Button { right, down: false });
            if !right {
                *last_tap = Some(now);
            }
        }

        // ---- tap-to-drag -------------------------------------------------
        if active && !gesture_fired && !*dragging && n_down == 1 && live.first().is_some_and(|f| f.fresh) {
            if let Some(t) = *last_tap {
                if now.duration_since(t) <= DRAG_WINDOW {
                    *dragging = true;
                    *last_tap = None;
                    let _ = tx.send(Msg::Button { right: false, down: true });
                }
            }
        }

        // ---- roll state forward -----------------------------------------
        for fng in slots.iter_mut().flatten() {
            if !(fng.x.is_finite() && fng.y.is_finite()) {
                continue;
            }
            if fng.fresh {
                // First frame with real coordinates. Anchor here and count
                // no movement: the seed came from wherever the *previous*
                // finger in this slot was last seen, and charging a tap
                // with that jump would classify it as a drag.
                fng.start = (fng.x, fng.y);
                fng.fresh = false;
            } else {
                fng.moved += ((fng.x - fng.px).powi(2) + (fng.y - fng.py).powi(2)).sqrt();
            }
            fng.px = fng.x;
            fng.py = fng.y;
        }
    }
}
