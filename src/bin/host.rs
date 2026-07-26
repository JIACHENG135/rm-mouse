//! rm-mouse-host — runs on the Mac.
//!
//! Connects to the tablet, reads the pointer stream, and replays it through
//! CoreGraphics as if it came from a real mouse. Reconnects on its own, so
//! it can be left running (or launchd'd) and the tablet picks up wherever
//! the Wi-Fi left off.
//!
//! Posting synthetic input needs Accessibility permission for whatever
//! launches this — Terminal, iTerm, or the launchd job.

fn main() {
    #[cfg(target_os = "macos")]
    host::run();
    #[cfg(not(target_os = "macos"))]
    {
        eprintln!("rm-mouse-host is macOS-only");
        std::process::exit(1);
    }
}

#[cfg(target_os = "macos")]
mod host {
    use core_graphics::display::CGDisplay;
    use core_graphics::event::{
        CGEvent, CGEventTapLocation, CGEventType, CGMouseButton, EventField, ScrollEventUnit,
    };
    use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
    use core_graphics::geometry::CGPoint;
    use rm_mouse::{Msg, DEFAULT_PORT};
    use std::io::{BufRead, BufReader};
    use std::net::TcpStream;
    use std::time::{Duration, Instant};

    // macOS 10.15+ gates synthetic event posting behind Accessibility.
    // Checking up front turns "the cursor mysteriously doesn't move" into a
    // sentence telling you which checkbox to tick.
    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn CGPreflightPostEventAccess() -> bool;
        fn CGRequestPostEventAccess() -> bool;
    }

    /// Two clicks closer together than this, and closer than a few pixels,
    /// are a double click — the click-state field is what makes Finder
    /// open things and text fields select words.
    const DOUBLE_CLICK: Duration = Duration::from_millis(400);
    const DOUBLE_CLICK_SLOP: f64 = 6.0;

    struct Pointer {
        src: CGEventSource,
        x: f64,
        y: f64,
        left: bool,
        right: bool,
        last_click: Option<(Instant, f64, f64, bool)>,
        click_state: i64,
        last_post: Instant,
    }

    /// Union of every active display, so relative movement can roam onto a
    /// second monitor instead of stopping at the main display's edge.
    fn desktop_bounds() -> (f64, f64, f64, f64) {
        let mut r = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        if let Ok(ids) = CGDisplay::active_displays() {
            for id in ids {
                let b = CGDisplay::new(id).bounds();
                r.0 = r.0.min(b.origin.x);
                r.1 = r.1.min(b.origin.y);
                r.2 = r.2.max(b.origin.x + b.size.width);
                r.3 = r.3.max(b.origin.y + b.size.height);
            }
        }
        if r.0 > r.2 {
            let b = CGDisplay::main().bounds();
            return (b.origin.x, b.origin.y, b.size.width, b.size.height);
        }
        r
    }

    impl Pointer {
        fn new() -> Option<Pointer> {
            let src = CGEventSource::new(CGEventSourceStateID::HIDSystemState).ok()?;
            let here = CGEvent::new(src.clone()).ok()?.location();
            Some(Pointer {
                src,
                x: here.x,
                y: here.y,
                left: false,
                right: false,
                last_click: None,
                click_state: 1,
                last_post: Instant::now(),
            })
        }

        /// Adopt wherever the cursor actually is, if it has been long
        /// enough that something else could have moved it.
        ///
        /// Relative moves are applied to a position this program tracks
        /// itself, and the real mouse or trackpad moves the cursor without
        /// telling us — so after any pause, the first touch on the tablet
        /// would otherwise teleport the cursor back to wherever the tablet
        /// last left it. During a continuous drag the check costs nothing.
        fn sync_if_stale(&mut self) {
            if self.last_post.elapsed() < Duration::from_millis(150) {
                return;
            }
            if let Ok(ev) = CGEvent::new(self.src.clone()) {
                let p = ev.location();
                self.x = p.x;
                self.y = p.y;
            }
        }

        fn post(&self, ty: CGEventType, button: CGMouseButton) {
            if let Ok(ev) = CGEvent::new_mouse_event(
                self.src.clone(),
                ty,
                CGPoint::new(self.x, self.y),
                button,
            ) {
                if matches!(
                    ty,
                    CGEventType::LeftMouseDown
                        | CGEventType::LeftMouseUp
                        | CGEventType::RightMouseDown
                        | CGEventType::RightMouseUp
                ) {
                    ev.set_integer_value_field(
                        EventField::MOUSE_EVENT_CLICK_STATE,
                        self.click_state,
                    );
                }
                ev.post(CGEventTapLocation::HID);
            }
        }

        fn moved(&self) {
            let ty = if self.left {
                CGEventType::LeftMouseDragged
            } else if self.right {
                CGEventType::RightMouseDragged
            } else {
                CGEventType::MouseMoved
            };
            let button = if self.right {
                CGMouseButton::Right
            } else {
                CGMouseButton::Left
            };
            self.post(ty, button);
        }

        fn move_to(&mut self, x: f64, y: f64) {
            let (x0, y0, x1, y1) = desktop_bounds();
            self.x = x.clamp(x0, x1 - 1.0);
            self.y = y.clamp(y0, y1 - 1.0);
            self.moved();
            self.last_post = Instant::now();
        }

        /// Relative move: the delta applies to wherever the cursor is now,
        /// not to wherever this program last put it.
        fn move_by(&mut self, dx: f64, dy: f64) {
            self.sync_if_stale();
            self.move_to(self.x + dx, self.y + dy);
        }

        fn button(&mut self, right: bool, down: bool) {
            self.sync_if_stale();
            if down {
                // Repeat clicks in the same spot escalate the click count.
                self.click_state = match self.last_click {
                    Some((t, x, y, r))
                        if r == right
                            && t.elapsed() <= DOUBLE_CLICK
                            && (x - self.x).abs() <= DOUBLE_CLICK_SLOP
                            && (y - self.y).abs() <= DOUBLE_CLICK_SLOP =>
                    {
                        (self.click_state + 1).min(3)
                    }
                    _ => 1,
                };
                self.last_click = Some((Instant::now(), self.x, self.y, right));
            }
            if right {
                self.right = down;
                self.post(
                    if down { CGEventType::RightMouseDown } else { CGEventType::RightMouseUp },
                    CGMouseButton::Right,
                );
            } else {
                self.left = down;
                self.post(
                    if down { CGEventType::LeftMouseDown } else { CGEventType::LeftMouseUp },
                    CGMouseButton::Left,
                );
            }
            self.last_post = Instant::now();
        }

        fn scroll(&self, dx: f32, dy: f32) {
            if let Ok(ev) = CGEvent::new_scroll_event(
                self.src.clone(),
                ScrollEventUnit::PIXEL,
                2,
                dy.round() as i32,
                dx.round() as i32,
                0,
            ) {
                ev.post(CGEventTapLocation::HID);
            }
        }

        /// Whatever is held, let go of it — used when mouse mode ends or
        /// the link drops, so a dropped packet can't strand a button down.
        fn release_all(&mut self) {
            if self.left {
                self.button(false, false);
            }
            if self.right {
                self.button(true, false);
            }
        }
    }

    /// Reading the cursor position needs no permission, unlike moving it —
    /// which makes `--where` a way to confirm the tablet is actually
    /// driving the pointer without having to watch the screen.
    fn print_position() {
        match CGEventSource::new(CGEventSourceStateID::HIDSystemState)
            .ok()
            .and_then(|s| CGEvent::new(s).ok())
        {
            Some(ev) => {
                let p = ev.location();
                println!("{} {}", p.x, p.y);
            }
            None => {
                eprintln!("could not read the cursor position");
                std::process::exit(1);
            }
        }
    }

    fn addr() -> String {
        let a = std::env::args().nth(1).unwrap_or_else(|| {
            std::env::var("RM_MOUSE_HOST").unwrap_or_else(|_| "10.0.0.166".to_string())
        });
        if a.contains(':') {
            a
        } else {
            format!("{a}:{DEFAULT_PORT}")
        }
    }

    pub fn run() {
        if std::env::args().any(|a| a == "--where") {
            print_position();
            return;
        }
        unsafe {
            if !CGPreflightPostEventAccess() {
                eprintln!("rm-mouse-host needs Accessibility permission to move the cursor.");
                eprintln!("System Settings > Privacy & Security > Accessibility, then restart it.");
                eprintln!("The permission belongs to whatever launched this: the launchd agent");
                eprintln!("grants {:?}, a shell session grants the terminal app.",
                    std::env::current_exe().unwrap_or_default());
                CGRequestPostEventAccess();
            }
        }
        let addr = addr();
        let mut p = match Pointer::new() {
            Some(p) => p,
            None => {
                eprintln!("could not create a CoreGraphics event source");
                std::process::exit(1);
            }
        };
        eprintln!("rm-mouse-host: connecting to {addr}");
        loop {
            match TcpStream::connect(&addr) {
                Ok(s) => {
                    let _ = s.set_nodelay(true);
                    // A tablet that has gone to sleep or off Wi-Fi stops
                    // sending its 2 s keepalive; time out rather than
                    // blocking forever on a dead socket.
                    let _ = s.set_read_timeout(Some(Duration::from_secs(10)));
                    eprintln!("connected — four-finger hold on the tablet to take the cursor");
                    session(&mut p, s);
                    p.release_all();
                    eprintln!("disconnected; retrying");
                }
                Err(e) => eprintln!("connect {addr}: {e}"),
            }
            std::thread::sleep(Duration::from_secs(2));
        }
    }

    fn session(p: &mut Pointer, s: TcpStream) {
        for line in BufReader::new(s).lines() {
            let Ok(line) = line else { return };
            let Some(msg) = Msg::parse(&line) else { continue };
            match msg {
                Msg::Abs { x, y } => {
                    // Absolute (pen) mode targets the main display only —
                    // stretching a 1404x1872 tablet across a multi-monitor
                    // desktop makes every pen position wildly imprecise.
                    let b = CGDisplay::main().bounds();
                    p.move_to(
                        b.origin.x + x as f64 * b.size.width,
                        b.origin.y + y as f64 * b.size.height,
                    );
                }
                Msg::Rel { dx, dy } => p.move_by(dx as f64, dy as f64),
                Msg::Button { right, down } => p.button(right, down),
                Msg::Scroll { dx, dy } => p.scroll(dx, dy),
                Msg::Release => p.release_all(),
                Msg::Ping => {}
            }
        }
    }
}
