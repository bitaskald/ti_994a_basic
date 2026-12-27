//! Pictures through the kitty graphics protocol. Each distinct combination of
//! pattern and colors is sent to the terminal once, as a small image, and then
//! placed in every character cell that shows it, as the VDP's tables work.

use crate::screen::{Screen, COLS, ROWS};
use crate::term::PALETTE;
use flate2::{write::ZlibEncoder, Compression};
use std::collections::HashMap;
use std::io::Write;

/// Ids count up from here, well away from ones other programs tend to pick.
const FIRST_ID: u32 = 0x7199_0000;

/// Tiles to keep before dropping unused ones. At most 768 are ever on screen,
/// so this only bounds what is kept in case it is wanted again.
const KEEP: usize = 2048;

/// Asks whether the protocol exists. Every terminal answers the trailing
/// device-attributes query, so its reply ends the wait either way.
pub const PROBE: &[u8] = b"\x1b_Gi=1905,a=q,t=d,f=24,s=1,v=1;AAAA\x1b\\\x1b[c";

pub fn probe_ok(reply: &[u8]) -> bool {
    reply.windows(12).any(|w| w == b"_Gi=1905;OK\x1b")
}

/// How the 32x24 tiles fill the window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layout {
    /// Side of a square tile in pixels: the largest that fits.
    pub tile: usize,
    /// Pixel position of the picture, and the size of a terminal cell.
    origin: (usize, usize),
    cell: (usize, usize),
}

/// None if a tile would have less than the TI's own 8x8 pixels, or the
/// terminal does not report its size in pixels.
pub fn layout(cells: (usize, usize), pixels: (usize, usize)) -> Option<Layout> {
    let cell = (pixels.0.checked_div(cells.0)?, pixels.1.checked_div(cells.1)?);
    let (w, h) = (cell.0 * cells.0, cell.1 * cells.1);
    let tile = (w / COLS).min(h / ROWS);
    let origin = ((w - tile * COLS) / 2, (h - tile * ROWS) / 2);
    (tile >= 8).then_some(Layout { tile, origin, cell })
}

/// A pattern with its foreground and background, as palette indexes.
type Look = ([u8; 8], u8, u8);

struct Tile {
    id: u32,
    /// How many character cells show it.
    uses: usize,
}

#[derive(Default)]
pub struct Graphics {
    layout: Option<Layout>,
    tiles: HashMap<Look, Tile>,
    /// What each character cell shows; empty before the first frame.
    shown: Vec<Look>,
    /// Ids below `FIRST_ID + issued` are in use unless listed in `free`.
    issued: u32,
    free: Vec<u32>,
}

impl Graphics {
    /// Forget everything, returning the codes that free it in the terminal.
    pub fn clear(&mut self) -> Vec<u8> {
        let mut o = Vec::new();
        for t in self.tiles.values() {
            free_image(&mut o, t.id);
        }
        *self = Graphics::default();
        o
    }

    pub fn is_blank(&self) -> bool {
        self.shown.is_empty()
    }

    /// Codes that bring the terminal up to date with the screen. `border` is
    /// the palette index that transparent pixels show.
    pub fn update(&mut self, s: &Screen, border: u8, layout: Layout) -> Vec<u8> {
        let mut o = if self.layout == Some(layout) { Vec::new() } else { self.clear() };
        self.layout = Some(layout);
        let solid = |c: u8| if c <= 1 { border } else { c };
        let mut shown = Vec::with_capacity(ROWS * COLS);
        for (i, &code) in s.cells.iter().flatten().enumerate() {
            let code = if s.cursor == Some((i / COLS, i % COLS)) { crate::font::CURSOR } else { code };
            let (fg, bg) = s.colors[code as usize / 8];
            let look = (s.patterns[code as usize], solid(fg), solid(bg));
            shown.push(look);
            let old = self.shown.get(i).copied();
            if old == Some(look) {
                continue;
            }
            if !self.tiles.contains_key(&look) {
                let id = self.free.pop().unwrap_or_else(|| {
                    self.issued += 1;
                    FIRST_ID + self.issued - 1
                });
                send_image(&mut o, id, &look, layout.tile);
                self.tiles.insert(look, Tile { id, uses: 0 });
            }
            if let Some(t) = self.tiles.get_mut(&look) {
                t.uses += 1;
                let x = layout.origin.0 + i % COLS * layout.tile;
                let y = layout.origin.1 + i / COLS * layout.tile;
                let (cw, ch) = layout.cell;
                o.extend(
                    format!(
                        "\x1b[{};{}H\x1b_Ga=p,i={},p={},X={},Y={},C=1,q=2\x1b\\",
                        y / ch + 1, x / cw + 1, t.id, i + 1, x % cw, y % ch
                    )
                    .bytes(),
                );
            }
            // Only now remove what was there, so the cell never shows through.
            if let Some(t) = old.and_then(|l| self.tiles.get_mut(&l)) {
                t.uses -= 1;
                o.extend(format!("\x1b_Ga=d,d=i,i={},p={},q=2\x1b\\", t.id, i + 1).bytes());
            }
        }
        self.shown = shown;
        if self.tiles.len() > KEEP {
            let free = &mut self.free;
            self.tiles.retain(|_, t| {
                if t.uses == 0 {
                    free_image(&mut o, t.id);
                    free.push(t.id);
                }
                t.uses > 0
            });
        }
        o
    }
}

fn free_image(o: &mut Vec<u8>, id: u32) {
    o.extend(format!("\x1b_Ga=d,d=I,i={id},q=2\x1b\\").bytes());
}

fn send_image(o: &mut Vec<u8>, id: u32, look: &Look, size: usize) {
    let mut z = ZlibEncoder::new(Vec::new(), Compression::fast());
    z.write_all(&draw(look, size)).expect("writing to memory");
    let data = base64(&z.finish().expect("writing to memory"));
    let mut head = format!("a=t,f=24,o=z,s={size},v={size},i={id},");
    // The protocol caps each escape code at 4096 bytes of payload.
    let mut chunks = data.chunks(4096).peekable();
    while let Some(c) = chunks.next() {
        let more = chunks.peek().is_some() as u8;
        o.extend(format!("\x1b_G{head}q=2,m={more};").bytes());
        o.extend(c);
        o.extend(b"\x1b\\");
        head.clear();
    }
}

/// RGB pixels of one tile. Where the size is not a multiple of eight, pixels
/// that straddle an edge blend both colors, keeping TI pixels equally large.
fn draw(&(pattern, fg, bg): &Look, size: usize) -> Vec<u8> {
    // Overlap of output pixel i with TI pixel t, in eighths of a pixel.
    let overlap = |i: usize, t: usize| ((i + 1) * 8).min((t + 1) * size).saturating_sub((i * 8).max(t * size));
    let mut out = Vec::with_capacity(size * size * 3);
    let (f, b) = (PALETTE[fg as usize], PALETTE[bg as usize]);
    for y in 0..size {
        for x in 0..size {
            let mut on = 0; // of 64
            for ty in y * 8 / size..=((y + 1) * 8 - 1) / size {
                for tx in x * 8 / size..=((x + 1) * 8 - 1) / size {
                    if pattern[ty] >> (7 - tx) & 1 == 1 {
                        on += overlap(y, ty) * overlap(x, tx);
                    }
                }
            }
            let mix = |f: u8, b: u8| ((f as usize * on + b as usize * (64 - on) + 32) / 64) as u8;
            out.extend([mix(f.0, b.0), mix(f.1, b.1), mix(f.2, b.2)]);
        }
    }
    out
}

fn base64(data: &[u8]) -> Vec<u8> {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Vec::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            out.push(if i <= c.len() { DIGITS[(n >> (18 - 6 * i) & 63) as usize] } else { b'=' });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn count(o: &[u8], s: &str) -> usize {
        o.windows(s.len()).filter(|w| *w == s.as_bytes()).count()
    }

    #[test]
    fn encoding() {
        for (a, b) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foob", "Zm9vYg==")] {
            assert_eq!(base64(a.as_bytes()), b.as_bytes());
        }
    }

    #[test]
    fn tiles_fill_the_window() {
        let l = layout((80, 24), (800, 480)).unwrap();
        assert_eq!((l.tile, l.origin, l.cell), (20, (80, 0), (10, 20)));
        assert_eq!(layout((20, 10), (200, 200)), None);
        assert_eq!(layout((80, 24), (0, 0)), None);
        assert_eq!(layout((0, 0), (0, 0)), None);
    }

    #[test]
    fn drawing() {
        let look = ([0x80, 0, 0, 0, 0, 0, 0, 0], 16, 2); // one white pixel on black
        assert_eq!(draw(&look, 8).iter().map(|&v| v as usize).sum::<usize>(), 3 * 255);
        let d = draw(&look, 12); // that pixel is now 1.5 across
        assert_eq!((d[0], d[3], d[12 * 3 + 3], d[6]), (255, 128, 64, 0));
    }

    #[test]
    fn images_are_reused_and_released() {
        let mut g = Graphics::default();
        let mut s = Screen::new();
        let l = layout((80, 24), (800, 480)).unwrap();
        let o = g.update(&s, 8, l);
        assert_eq!((count(&o, "a=t,"), count(&o, "a=p,")), (1, 768)); // one blank tile
        assert!(g.update(&s, 8, l).is_empty());
        s.cells[3][4..7].copy_from_slice(b"ABA");
        let o = g.update(&s, 8, l);
        assert_eq!((count(&o, "a=t,"), count(&o, "a=p,"), count(&o, "d=i,")), (2, 3, 3));
        s.cells[3][5] = b'A';
        assert_eq!(count(&g.update(&s, 8, l), "a=t,"), 0);
        // A program redefining characters forever must not grow the cache.
        for n in 0..10_000u64 {
            s.patterns[65] = n.to_be_bytes();
            g.update(&s, 8, l);
        }
        assert!(g.tiles.len() <= KEEP && g.issued as usize <= KEEP + 1);
        assert_eq!(g.tiles.values().map(|t| t.uses).sum::<usize>(), 768);
    }
}
