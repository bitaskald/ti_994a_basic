//! A picture of the screen as a PNG file, for `--screenshot`.

use crate::interp::Frame;
use crate::screen::{COLS, ROWS};
use crate::term::PALETTE;
use std::path::Path;

/// TI color 1 is transparent: the backdrop shows through it.
const TRANSPARENT: u8 = 1;

/// The frame as RGBA bytes, row by row, each TI pixel `scale` across and
/// down. With `clear`, pixels where the backdrop shows are fully transparent
/// instead of painted in its color. None if the picture is too large to hold.
pub fn pixels(f: &Frame, scale: usize, clear: bool) -> Option<(Vec<u8>, usize, usize)> {
    let w = (COLS * 8).checked_mul(scale)?;
    let h = (ROWS * 8).checked_mul(scale)?;
    let bytes = w.checked_mul(h)?.checked_mul(4)?;
    let mut px = Vec::new();
    px.try_reserve_exact(bytes).ok()?;
    for y in 0..h {
        for x in 0..w {
            let (sx, sy) = (x / scale, y / scale);
            let code = f.cells[sy / 8][sx / 8] as usize;
            let (fg, bg) = f.colors[code / 8];
            let lit = f.patterns[code][sy % 8] >> (7 - sx % 8) & 1 == 1;
            let color = if lit { fg } else { bg };
            let through = color == TRANSPARENT;
            let (r, g, b) = PALETTE[if through { f.backdrop } else { color } as usize];
            px.extend_from_slice(&[r, g, b, if through && clear { 0 } else { 255 }]);
        }
    }
    Some((px, w, h))
}

pub fn save(f: &Frame, path: &Path, scale: usize, clear: bool) -> Result<(), String> {
    let name = path.display();
    let too_large = || format!("{name}: --scale makes the picture too large");
    let (px, w, h) = pixels(f, scale, clear).ok_or_else(too_large)?;
    let (Ok(w), Ok(h)) = (u32::try_from(w), u32::try_from(h)) else { return Err(too_large()) };
    image::save_buffer_with_format(path, &px, w, h, image::ColorType::Rgba8, image::ImageFormat::Png)
        .map_err(|e| format!("{name}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame() -> Frame {
        let mut f = Frame { cells: [[b' '; COLS]; ROWS], patterns: [[0; 8]; 256], colors: [(2, 1); 32], backdrop: 16 };
        f.patterns[65] = [0x80, 0, 0, 0, 0, 0, 0, 0x01];
        f.cells[0][0] = 65;
        f.cells[1][2] = 72; // another color set than 65's
        f.patterns[72] = [0xFF; 8];
        f.colors[72 / 8] = (7, 5);
        f
    }

    #[test]
    fn colors_scale_and_backdrop() {
        let (px, w, h) = pixels(&frame(), 2, false).unwrap();
        assert_eq!((w, h, px.len()), (512, 384, 512 * 384 * 4));
        let at = |x: usize, y: usize| &px[(y * w + x) * 4..][..4];
        // A lit pixel covers scale x scale; black on a white backdrop.
        assert_eq!((at(0, 0), at(1, 1), at(2, 0)), (&[0, 0, 0, 255][..], &[0, 0, 0, 255][..], &[255, 255, 255, 255][..]));
        assert_eq!(at(15, 15), &[0, 0, 0, 255]);
        // Its set's own colors, where they are not transparent.
        let (r, g, b) = PALETTE[7];
        assert_eq!(at(2 * 16 + 3, 16 + 3), &[r, g, b, 255]);
    }

    #[test]
    fn the_backdrop_can_be_left_out() {
        let (px, w, _) = pixels(&frame(), 1, true).unwrap();
        let at = |x: usize, y: usize| &px[(y * w + x) * 4..][..4];
        assert_eq!((at(0, 0)[3], at(1, 0)[3], at(100, 100)[3]), (255, 0, 0));
        // An opaque background color stays, though it is not lit.
        let mut f = frame();
        f.patterns[72] = [0; 8];
        let (px, w, _) = pixels(&f, 1, true).unwrap();
        assert_eq!(px[(8 * w + 16) * 4 + 3], 255);
    }

    #[test]
    fn an_impossible_size_is_refused() {
        assert!(pixels(&frame(), usize::MAX / 8, false).is_none());
        assert!(save(&frame(), Path::new("unused.png"), usize::MAX / 8, false).is_err());
    }
}
