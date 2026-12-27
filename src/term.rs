//! The host terminal: raw mode, sizing, suspension, keyboard, and drawing.

use crate::graphics::{self, Graphics};
use crate::screen::{Screen, COLS, ROWS};
use std::collections::VecDeque;
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// 256x192 pixels at 2x4 pixels per braille cell.
pub const W: usize = COLS * 4;
pub const H: usize = ROWS * 2;

pub const PALETTE: [(u8, u8, u8); 17] = [
    (0, 0, 0), (0, 0, 0), (0, 0, 0), (33, 200, 66), (94, 220, 120), (84, 85, 237), (125, 118, 252),
    (212, 82, 77), (66, 235, 245), (252, 85, 84), (255, 121, 120), (212, 193, 84), (230, 206, 128),
    (33, 176, 59), (201, 91, 186), (204, 204, 204), (255, 255, 255),
];

const FRAME: Duration = Duration::from_millis(16);
/// Without key-release reports, a key counts as held this long per byte seen.
const LEGACY_HOLD: Duration = Duration::from_millis(120);

/// Editing keys that have no TI key code.
pub const BACKSPACE: u16 = 300;
pub const HOME: u16 = 301;
pub const END: u16 = 302;
pub const TAB: u16 = 303;

/// Ctrl-Z, in the TI's numbering of control keys.
const SUSPEND_KEY: u16 = 154;

static WINCH: AtomicBool = AtomicBool::new(false);
static HANGUP: AtomicBool = AtomicBool::new(false);
static INTERRUPT: AtomicBool = AtomicBool::new(false);
static SUSPEND: AtomicBool = AtomicBool::new(false);
static CONTINUED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(sig: libc::c_int) {
    match sig {
        libc::SIGWINCH => &WINCH,
        libc::SIGINT => &INTERRUPT,
        libc::SIGTSTP => &SUSPEND,
        libc::SIGCONT => &CONTINUED,
        _ => &HANGUP,
    }
    .store(true, Relaxed);
}

fn handle(sig: libc::c_int) {
    unsafe {
        libc::signal(sig, on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t);
    }
}

struct Held {
    id: (u32, u8),
    code: u16,
    until: Option<Instant>,
}

#[derive(Clone, Copy, PartialEq)]
struct Cell {
    dots: u8,
    fg: u8,
    bg: u8,
}

pub struct Term {
    saved: libc::termios,
    original: (usize, usize),
    resized: bool,
    size: (usize, usize),
    /// Present when drawing with kitty graphics instead of braille.
    graphics: Option<Graphics>,
    truecolor: bool,
    /// What the terminal shows now; empty forces a full repaint.
    shown: Vec<Cell>,
    border: u8,
    last_frame: Instant,
    /// Shortest time between frames; grows if drawing one is slow.
    interval: Duration,
    raw: Vec<u8>,
    raw_since: Instant,
    releases: bool,
    held: Vec<Held>,
    tapped: Option<u16>,
    reported: Option<u16>,
    pub queue: VecDeque<u16>,
    pub brk: bool,
    pub quit: bool,
}

fn write_all(s: &[u8]) {
    let mut o = io::stdout().lock();
    if o.write_all(s).and_then(|_| o.flush()).is_err() {
        HANGUP.store(true, Relaxed);
    }
}

fn window_size() -> (usize, usize) {
    unsafe {
        let mut w: libc::winsize = std::mem::zeroed();
        libc::ioctl(1, libc::TIOCGWINSZ, &mut w);
        (w.ws_col as usize, w.ws_row as usize)
    }
}

fn window_pixels() -> (usize, usize) {
    unsafe {
        let mut w: libc::winsize = std::mem::zeroed();
        libc::ioctl(1, libc::TIOCGWINSZ, &mut w);
        (w.ws_xpixel as usize, w.ws_ypixel as usize)
    }
}

/// Send a query that ends in a device-attributes request and collect input up
/// to that reply, or until the terminal has clearly ignored it.
fn converse(query: &[u8]) -> Vec<u8> {
    write_all(query);
    let mut got = Vec::new();
    let deadline = Instant::now() + Duration::from_millis(1000);
    loop {
        let left = deadline.saturating_duration_since(Instant::now()).as_millis() as i32;
        let mut p = libc::pollfd { fd: 0, events: libc::POLLIN, revents: 0 };
        if left == 0 || HANGUP.load(Relaxed) {
            return got;
        }
        if unsafe { libc::poll(&mut p, 1, left) } <= 0 {
            continue; // timed out or interrupted; the deadline decides
        }
        let mut c = 0u8;
        if unsafe { libc::read(0, (&mut c as *mut u8).cast(), 1) } != 1 {
            return got;
        }
        got.push(c);
        // ESC [ ? digits and semicolons, then c
        if c == b'c' {
            let body = got[..got.len() - 1].iter().rposition(|c| !matches!(c, b'0'..=b'9' | b';'));
            if body.is_some_and(|i| got[..=i].ends_with(b"\x1b[?")) {
                return got;
            }
        }
    }
}

fn set_raw(saved: &libc::termios) {
    unsafe {
        let mut raw = *saved;
        libc::cfmakeraw(&mut raw);
        // From the background this stops us until "fg", whose SIGCONT then
        // interrupts the call before it has done anything.
        while libc::tcsetattr(0, libc::TCSANOW, &raw) != 0
            && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted
        {}
    }
}

/// Alternate screen, hidden cursor, and kitty's keyboard protocol (with key
/// releases) where it exists; the query tells us if it does.
const ENTER: &[u8] = b"\x1b[?1049h\x1b[?25l\x1b[>27u\x1b[?u";
const LEAVE: &str = "\x1b[<u\x1b[0m\x1b[?25h\x1b[?1049l";

/// Ask for a size and wait briefly for it. xterm's sequence covers most
/// terminals; kitty only resizes through its remote control protocol.
fn request_size(w: usize, h: usize) -> (usize, usize) {
    let mut s = format!("\x1b[8;{h};{w}t");
    if std::env::var_os("KITTY_WINDOW_ID").is_some() {
        s.push_str(&format!(
            "\x1bP@kitty-cmd{{\"cmd\":\"resize-os-window\",\"version\":[0,26,0],\"no_response\":true,\
             \"payload\":{{\"width\":{w},\"height\":{h},\"unit\":\"cells\",\"action\":\"resize\",\
             \"self\":true,\"incremental\":false}}}}\x1b\\"
        ));
    }
    write_all(s.as_bytes());
    let deadline = Instant::now() + Duration::from_millis(700);
    while window_size() != (w, h) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    window_size()
}

fn fits((w, h): (usize, usize)) -> bool {
    w >= W && h >= H
}

/// Get a window that braille fits in, or explain why not.
fn size_for_braille(original: (usize, usize)) -> Result<(usize, usize), String> {
    let mut size = original;
    if size != (W, H) {
        size = request_size(W, H);
        if !fits(size) && fits(original) {
            size = request_size(original.0, original.1);
        }
    }
    if fits(size) {
        return Ok(size);
    }
    if size != original {
        request_size(original.0, original.1);
    }
    let hint = if std::env::var_os("KITTY_WINDOW_ID").is_some() {
        "\nkitty resizes on request only with \"allow_remote_control yes\" in kitty.conf;\n\
         or use --kitty, which fits the picture to the window."
    } else {
        ""
    };
    Err(format!(
        "the terminal is {}x{} but the TI screen needs {W}x{H}, and it could not be \
         resized.\nEnlarge the window or use a smaller font, then try again.{hint}",
        size.0, size.1
    ))
}

impl Term {
    /// Take over the terminal, drawing with kitty graphics or else braille.
    pub fn open(graphics: bool) -> Result<Term, String> {
        let mut saved: libc::termios;
        unsafe {
            if libc::isatty(0) == 0 || libc::isatty(1) == 0 {
                return Err("standard input and output must be a terminal".into());
            }
            saved = std::mem::zeroed();
            if libc::tcgetattr(0, &mut saved) != 0 {
                return Err(io::Error::last_os_error().to_string());
            }
        }
        set_raw(&saved);
        let original = window_size();
        let ready = if !graphics {
            size_for_braille(original)
        } else if !graphics::probe_ok(&converse(graphics::PROBE)) {
            Err("this terminal does not offer kitty graphics (tmux and screen hide them); \
                 try without --kitty".into())
        } else if graphics::layout(original, window_pixels()).is_none() {
            Err(match window_pixels() {
                (0, _) | (_, 0) => "the terminal does not report its size in pixels; try without --kitty".into(),
                (w, h) => format!("the window is {w}x{h} pixels but the TI screen needs 256x192; enlarge it"),
            })
        } else {
            Ok(original)
        };
        let size = ready.inspect_err(|_| unsafe {
            libc::tcsetattr(0, libc::TCSAFLUSH, &saved);
        })?;
        for sig in [libc::SIGWINCH, libc::SIGTERM, libc::SIGHUP, libc::SIGINT, libc::SIGTSTP, libc::SIGCONT] {
            handle(sig);
        }
        let hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            write_all(LEAVE.as_bytes());
            hook(info);
        }));
        write_all(ENTER);
        let truecolor = std::env::var("COLORTERM").is_ok_and(|v| v == "truecolor" || v == "24bit");
        let now = Instant::now();
        Ok(Term {
            saved,
            original,
            resized: size != original,
            size,
            graphics: graphics.then(Graphics::default),
            truecolor,
            shown: Vec::new(),
            border: 0,
            last_frame: now - FRAME,
            interval: FRAME,
            raw: Vec::new(),
            raw_since: now,
            releases: false,
            held: Vec::new(),
            tapped: None,
            reported: None,
            queue: VecDeque::new(),
            brk: false,
            quit: false,
        })
    }

    /// Hand the terminal back exactly as it was found.
    fn leave(&mut self) {
        if !HANGUP.load(Relaxed) {
            let mut last = self.graphics.as_mut().map(Graphics::clear).unwrap_or_default();
            last.extend(LEAVE.bytes());
            last.extend(b"\x1b[c");
            // Collecting the reply also swallows anything still in flight, such
            // as the release of the key that got us here, which the shell
            // would otherwise echo as garbage.
            converse(&last);
            if self.resized {
                request_size(self.original.0, self.original.1);
            }
        }
        unsafe {
            libc::tcsetattr(0, libc::TCSAFLUSH, &self.saved);
        }
    }

    /// Ctrl-Z: stop like any other job, and pick up again when continued.
    fn suspend(&mut self) {
        self.leave();
        unsafe {
            // The whole job stops, as when the terminal itself handles Ctrl-Z,
            // so that wrappers such as "cargo run" stop with us.
            libc::signal(libc::SIGTSTP, libc::SIG_DFL);
            libc::kill(0, libc::SIGTSTP);
        }
        // Continued. If in the background, setting the mode stops us again
        // before anything is drawn over the shell.
        set_raw(&self.saved);
        handle(libc::SIGTSTP);
        self.original = window_size();
        if self.resized && !fits(self.original) {
            request_size(W, H);
        }
        self.resized &= window_size() != self.original;
        write_all(ENTER);
        self.refresh();
    }

    /// Forget keys and screen contents that may be out of date.
    fn refresh(&mut self) {
        SUSPEND.store(false, Relaxed);
        CONTINUED.store(false, Relaxed);
        WINCH.store(true, Relaxed); // measure and repaint
        self.raw.clear();
        self.held.clear();
        self.releases = false;
        self.forget_keys();
    }

    // ---- display ----

    pub fn render_if_due(&mut self, s: &mut Screen) {
        if WINCH.swap(false, Relaxed) {
            self.size = window_size();
            self.shown.clear();
            if let Some(g) = &mut self.graphics {
                write_all(&g.clear());
            }
            s.dirty = true;
        }
        if s.dirty && self.last_frame.elapsed() >= self.interval {
            s.dirty = false;
            let start = Instant::now();
            if self.graphics.is_some() {
                self.render_graphics(s);
            } else {
                self.render_braille(s);
            }
            // Leave most of the time to BASIC even if drawing is slow.
            self.last_frame = Instant::now();
            self.interval = FRAME.max((self.last_frame - start) * 4);
        }
    }

    fn render_graphics(&mut self, s: &Screen) {
        let Some(mut g) = self.graphics.take() else { return };
        let mut o = b"\x1b[?2026h".to_vec();
        if let Some(layout) = graphics::layout(self.size, window_pixels()) {
            let border = if s.backdrop <= 1 { 2 } else { s.backdrop };
            if g.is_blank() || border != self.border {
                self.color(&mut o, 48, border);
                for y in 0..self.size.1 {
                    o.extend(format!("\x1b[{};1H", y + 1).bytes());
                    o.resize(o.len() + self.size.0, b' ');
                }
                self.border = border;
            }
            o.extend(g.update(s, border, layout));
        } else {
            o.extend(g.clear());
            o.extend(b"\x1b[0m\x1b[2J\x1b[HEnlarge the window");
        }
        o.extend(b"\x1b[?2026l");
        self.graphics = Some(g);
        write_all(&o);
    }

    fn render_braille(&mut self, s: &Screen) {
        let mut o: Vec<u8> = Vec::new();
        if !fits(self.size) {
            self.shown.clear();
            let (w, h) = self.size;
            write_all(format!("\x1b[0m\x1b[2J\x1b[HEnlarge the window to {W}x{H} (now {w}x{h})").as_bytes());
            return;
        }
        let solid = |c: u8, under: u8| if c <= 1 { under } else { c };
        let border = solid(s.backdrop, 2);
        let mut cells = Vec::with_capacity(W * H);
        for y in 0..H {
            for x in 0..W {
                let (row, col) = (y / 2, x / 4);
                let ch = if s.cursor == Some((row, col)) { crate::font::CURSOR } else { s.cells[row][col] };
                let (fg, bg) = s.colors[ch as usize / 8];
                let pat = &s.patterns[ch as usize][(y % 2) * 4..][..4];
                let shift = 6 - 2 * (x % 4);
                let mut dots = 0;
                // Braille dot bits, by row: left column then right.
                for (p, (l, r)) in pat.iter().zip([(0, 3), (1, 4), (2, 5), (6, 7)]) {
                    let two = p >> shift;
                    dots |= (two >> 1 & 1) << l | (two & 1) << r;
                }
                cells.push(Cell { dots, fg: solid(fg, border), bg: solid(bg, border) });
            }
        }
        let (left, top) = ((self.size.0 - W) / 2, (self.size.1 - H) / 2);
        o.extend(b"\x1b[?2026h");
        let full = self.shown.len() != cells.len();
        if full || border != self.border {
            // The TI's border shows the backdrop color, so the margin does too.
            // Fill explicitly: not every terminal erases with the background.
            self.color(&mut o, 48, border);
            for y in 0..self.size.1 {
                let inside = y >= top && y < top + H;
                let right = self.size.0 - W - left;
                for (x, n) in if inside { [(0, left), (left + W, right)] } else { [(0, self.size.0), (0, 0)] } {
                    if n > 0 {
                        o.extend(format!("\x1b[{};{}H", y + 1, x + 1).bytes());
                        o.resize(o.len() + n, b' ');
                    }
                }
            }
        }
        let mut pen: Option<(u8, u8)> = None;
        let mut at = None;
        for (i, c) in cells.iter().enumerate() {
            if !full && self.shown[i] == *c {
                continue;
            }
            if at != Some(i) || i % W == 0 {
                o.extend(format!("\x1b[{};{}H", top + i / W + 1, left + i % W + 1).bytes());
            }
            if pen.map(|p| p.0) != Some(c.fg) {
                self.color(&mut o, 38, c.fg);
            }
            if pen.map(|p| p.1) != Some(c.bg) {
                self.color(&mut o, 48, c.bg);
            }
            pen = Some((c.fg, c.bg));
            let g = char::from_u32(0x2800 + c.dots as u32).unwrap_or(' ');
            o.extend(g.encode_utf8(&mut [0; 4]).bytes());
            at = Some(i + 1);
        }
        o.extend(b"\x1b[?2026l");
        self.shown = cells;
        self.border = border;
        write_all(&o);
    }

    fn color(&self, o: &mut Vec<u8>, plane: u8, c: u8) {
        let (r, g, b) = PALETTE[c as usize];
        if self.truecolor {
            o.extend(format!("\x1b[{plane};2;{r};{g};{b}m").bytes());
        } else {
            let q = |v: u8| if v < 48 { 0 } else if v < 115 { 1 } else { (v as u32 - 35) / 40 };
            o.extend(format!("\x1b[{plane};5;{}m", 16 + 36 * q(r) + 6 * q(g) + q(b)).bytes());
        }
    }

    // ---- keyboard ----

    /// Wait up to `wait` for input and digest it. Keys are queued for the line
    /// editor only when `enqueue` is set; a running program polls instead.
    pub fn pump(&mut self, wait: Duration, enqueue: bool) {
        if HANGUP.load(Relaxed) {
            self.quit = true;
            return;
        }
        if CONTINUED.load(Relaxed) {
            // Stopped and continued behind our back (kill -STOP): the shell
            // may have changed anything, so set it all up afresh.
            set_raw(&self.saved);
            write_all(b"\x1b[<u");
            write_all(ENTER);
            self.refresh();
        }
        let mut wait = wait.as_millis().min(1000) as i32;
        loop {
            let mut p = libc::pollfd { fd: 0, events: libc::POLLIN, revents: 0 };
            if unsafe { libc::poll(&mut p, 1, wait) } <= 0 {
                break;
            }
            wait = 0;
            let mut chunk = [0u8; 4096]; // a read granule only; the loop drains everything
            let n = unsafe { libc::read(0, chunk.as_mut_ptr().cast(), chunk.len()) };
            if n > 0 {
                self.raw.extend(&chunk[..n as usize]);
                self.raw_since = Instant::now();
            } else if n == 0 || io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                self.quit = true;
                return;
            }
        }
        let buf = std::mem::take(&mut self.raw);
        let mut i = 0;
        while i < buf.len() {
            match self.decode(&buf[i..], enqueue) {
                Some(n) => i += n,
                None if self.raw_since.elapsed() > Duration::from_millis(30) => {
                    // Nothing followed: a lone Esc is a key, the rest is noise.
                    if buf.len() - i == 1 {
                        self.press((27, 0), 15, false, false, enqueue);
                    }
                    i = buf.len();
                }
                None => break,
            }
        }
        self.raw = buf[i..].to_vec();
        let now = Instant::now();
        self.held.retain(|h| h.until.is_none_or(|t| t > now));
        self.brk |= INTERRUPT.swap(false, Relaxed);
        if SUSPEND.swap(false, Relaxed) {
            self.suspend();
        }
    }

    /// Decode one key from `b`; None means the sequence is incomplete.
    fn decode(&mut self, b: &[u8], enqueue: bool) -> Option<usize> {
        if b[0] != 27 {
            let code = match b[0] {
                3 => 2,
                10 | 13 => 13,
                9 => TAB,
                8 | 127 => BACKSPACE,
                c @ 1..=26 => 128 + c as u16,
                c @ 32..=126 => c as u16,
                _ => return Some(1),
            };
            self.press((b[0] as u32, 0), code, false, false, enqueue);
            return Some(1);
        }
        match *b.get(1)? {
            b'O' => {
                self.functional(*b.get(2)?, 1, 1, false, enqueue);
                Some(3)
            }
            b'[' => {
                let len = 2 + b[2..].iter().position(|c| (0x40..=0x7e).contains(c))?;
                let body = String::from_utf8_lossy(&b[2..len]).into_owned();
                let fin = b[len];
                if let Some(flags) = body.strip_prefix('?') {
                    if fin == b'u' {
                        self.releases = flags.parse::<u32>().unwrap_or(0) & 2 != 0;
                    }
                    return Some(len + 1);
                }
                let mut parts = body.split(';').map(|p| {
                    let mut v = p.split(':').map(|n| n.parse::<u32>().ok());
                    (v.next().flatten(), v.next().flatten())
                });
                let num = parts.next().and_then(|p| p.0).unwrap_or(1);
                let (mods, event) = parts.next().unwrap_or((None, None));
                let (mods, event) = (mods.unwrap_or(1).max(1) - 1, event.unwrap_or(1));
                let text = parts.next().and_then(|p| p.0);
                if fin != b'u' {
                    self.functional(fin, num, event, true, enqueue);
                    return Some(len + 1);
                }
                let code = match num {
                    27 => 15,
                    13 | 57414 => 13,
                    9 => TAB,
                    127 => BACKSPACE,
                    _ if mods & 0b111010 != 0 => 0, // alt, super, hyper, meta
                    99 if mods & 4 != 0 => 2,
                    97..=122 if mods & 4 != 0 => 128 + num as u16 - 96,
                    97..=122 if mods & 1 != 0 && text.is_none() => num as u16 - 32,
                    _ => match text.unwrap_or(num) {
                        t @ 32..=126 => t as u16,
                        _ => 0,
                    },
                };
                if event == 3 {
                    self.held.retain(|h| h.id != (num, b'u'));
                } else if code != 0 {
                    self.press((num, b'u'), code, event == 2, true, enqueue);
                }
                Some(len + 1)
            }
            // A late graphics or other string reply: skip to its terminator.
            b'_' | b'P' | b']' => Some(b.windows(2).position(|w| w == b"\x1b\\")? + 2),
            _ => Some(2), // Alt+key: no TI equivalent
        }
    }

    fn functional(&mut self, fin: u8, num: u32, event: u32, csi: bool, enqueue: bool) {
        let code = match (fin, num) {
            (b'A', _) => 11,
            (b'B', _) => 10,
            (b'C', _) => 9,
            (b'D', _) => 8,
            (b'H', _) | (b'~', 1 | 7) => HOME,
            (b'F', _) | (b'~', 4 | 8) => END,
            // F1-F10 stand for FCTN 1-0, by the legends on the TI's overlay.
            (b'~', 3 | 11) | (b'P', _) => 3,
            (b'~', 2 | 12) | (b'Q', _) => 4,
            (b'~', 13) | (b'R', _) => 7,
            (b'~', 14) | (b'S', _) => 2,
            (b'~', 15) => 14,
            (b'~', 17) => 12,
            (b'~', 18) => 1,
            (b'~', 19) => 6,
            (b'~', 20) => 15,
            (b'~', 21) => 188,
            _ => return,
        };
        if event == 3 {
            self.held.retain(|h| h.id != (num, fin));
        } else {
            self.press((num, fin), code, event == 2, csi, enqueue);
        }
    }

    fn press(&mut self, id: (u32, u8), code: u16, repeat: bool, csi: bool, enqueue: bool) {
        if code == 2 {
            self.brk = true;
            return;
        }
        if code == SUSPEND_KEY {
            if !repeat {
                SUSPEND.store(true, Relaxed);
            }
            return;
        }
        if enqueue {
            self.queue.push_back(code);
        }
        let until = if csi && self.releases { None } else { Some(Instant::now() + LEGACY_HOLD) };
        if let Some(h) = self.held.iter_mut().find(|h| h.id == id) {
            h.until = until;
            if repeat || until.is_some() {
                return;
            }
            h.code = code;
        } else {
            self.held.push(Held { id, code, until });
        }
        if !repeat && !enqueue {
            self.tapped = Some(code);
        }
    }

    pub fn forget_keys(&mut self) {
        self.tapped = None;
        self.reported = None;
        self.brk = false;
    }

    /// CALL KEY: the key code, and whether it is newly pressed.
    pub fn key(&mut self) -> Option<(u16, bool)> {
        if let Some(k) = self.tapped.take() {
            self.reported = Some(k);
            return Some((k, true));
        }
        let now = self.held.last().map(|h| h.code);
        let new = now != self.reported;
        self.reported = now;
        now.map(|k| (k, new))
    }

    pub fn holding(&self, code: u16) -> bool {
        self.held.iter().any(|h| h.code == code) || self.tapped == Some(code)
    }
}

impl Drop for Term {
    fn drop(&mut self) {
        self.leave();
    }
}
