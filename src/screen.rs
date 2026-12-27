//! The VDP's view of the world as TI BASIC uses it (graphics mode 1): a 32x24
//! grid of character codes, an 8x8 pattern for each of 256 codes, and one
//! foreground/background pair for each group of eight codes.

use crate::font;

pub const ROWS: usize = 24;
pub const COLS: usize = 32;
/// PRINT and INPUT use 28 columns, leaving two at each side.
pub const WIDTH: usize = 28;
pub const LEFT: usize = 2;

pub const CYAN: u8 = 8;
pub const LIGHT_GREEN: u8 = 4;

pub struct Screen {
    pub cells: [[u8; COLS]; ROWS],
    pub patterns: [[u8; 8]; 256],
    /// TI colors 1-16 per group of eight codes; 1 is transparent.
    pub colors: [(u8, u8); 32],
    pub backdrop: u8,
    pub cursor: Option<(usize, usize)>,
    /// PRINT column on the bottom row, 0..=WIDTH.
    pub col: usize,
    pub dirty: bool,
}

impl Screen {
    pub fn new() -> Screen {
        let mut s = Screen {
            cells: [[b' '; COLS]; ROWS],
            patterns: [[0; 8]; 256],
            colors: [(2, 1); 32],
            backdrop: CYAN,
            cursor: None,
            col: 0,
            dirty: true,
        };
        s.reset(CYAN);
        s
    }

    /// Restore the standard characters and colors. Codes 127-159 keep their
    /// definitions, as they do on the console.
    pub fn reset(&mut self, backdrop: u8) {
        for c in 0..127 {
            self.patterns[c] = font::standard(c);
        }
        self.colors = [(2, 1); 32];
        self.backdrop = backdrop;
        self.dirty = true;
    }

    pub fn clear(&mut self) {
        self.cells = [[b' '; COLS]; ROWS];
        self.col = 0;
        self.dirty = true;
    }

    pub fn scroll(&mut self) {
        self.cells.copy_within(1.., 0);
        self.cells[ROWS - 1] = [b' '; COLS];
        self.dirty = true;
    }

    pub fn print(&mut self, s: &[u8]) {
        for &c in s {
            self.put(c);
        }
    }

    pub fn println(&mut self, s: &str) {
        self.print(s.as_bytes());
        self.newline();
    }
}

/// Somewhere PRINT can write: the screen, or a file record.
pub trait Output {
    fn width(&self) -> usize;
    fn col(&self) -> usize;
    fn put(&mut self, c: u8);
    fn newline(&mut self);

    fn item(&mut self, s: &[u8]) {
        if self.col() > 0 && self.col() + s.len() > self.width() {
            self.newline();
        }
        for &c in s {
            self.put(c);
        }
    }

    fn pad_to(&mut self, col: usize) {
        while self.col() < col {
            self.put(b' ');
        }
    }

    fn tab(&mut self, n: i64) {
        let target = (n.max(1) - 1) as usize % self.width();
        if self.col() > target {
            self.newline();
        }
        self.pad_to(target);
    }

    fn zone(&mut self) {
        let next = (self.col() / 14 + 1) * 14;
        if next >= self.width() {
            self.newline();
        } else {
            self.pad_to(next);
        }
    }
}

impl Output for Screen {
    fn width(&self) -> usize {
        WIDTH
    }
    fn col(&self) -> usize {
        self.col
    }
    fn put(&mut self, c: u8) {
        if self.col == WIDTH {
            self.newline();
        }
        self.cells[ROWS - 1][LEFT + self.col] = c;
        self.col += 1;
        self.dirty = true;
    }
    fn newline(&mut self) {
        self.scroll();
        self.col = 0;
    }
}
