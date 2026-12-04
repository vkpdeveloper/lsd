//! Sixel pictures, for Windows Terminal (1.22 and later). A picture gets a
//! palette of up to 256 colors of its own, then goes out six pixel rows at a
//! time. Like iTerm2's, it is drawn at the cursor, so callers place the
//! cursor and save and restore it around the picture.

use std::path::Path;

use color_quant::NeuQuant;
use image::RgbaImage;
use image::imageops::FilterType;

/// Appends the picture in `file`, scaled to fit `width` x `height` pixels.
/// None when it can't be read.
pub fn image(out: &mut Vec<u8>, file: &Path, width: u32, height: u32) -> Option<()> {
    let img = image::open(file).ok()?;
    encode(
        out,
        &img.resize(width, height, FilterType::Triangle).into_rgba8(),
    );
    Some(())
}

/// Pixels at least this opaque are drawn. The rest show what is behind.
const OPAQUE: u8 = 128;

fn encode(out: &mut Vec<u8>, img: &RgbaImage) {
    let (w, h) = img.dimensions();
    // `1` in the middle leaves pixels nobody draws as they were.
    out.extend_from_slice(format!("\x1bP0;1;0q\"1;1;{w};{h}").as_bytes());
    // Only the pixels drawn choose the palette.
    let drawn: Vec<u8> = img
        .pixels()
        .filter(|p| p[3] >= OPAQUE)
        .flat_map(|p| [p[0], p[1], p[2], 255])
        .collect();
    if !drawn.is_empty() {
        let palette = NeuQuant::new(10, 256, &drawn);
        for (i, rgb) in palette.color_map_rgb().chunks(3).enumerate() {
            // Sixel colors are percentages.
            let pct = |v: u8| (u32::from(v) * 100 + 127) / 255;
            let (r, g, b) = (pct(rgb[0]), pct(rgb[1]), pct(rgb[2]));
            out.extend_from_slice(format!("#{i};2;{r};{g};{b}").as_bytes());
        }
        let colors: Vec<Option<u8>> = img
            .pixels()
            .map(|p| (p[3] >= OPAQUE).then(|| palette.index_of(&[p[0], p[1], p[2], 255]) as u8))
            .collect();
        bands(out, &colors, w as usize);
    }
    out.extend_from_slice(b"\x1b\\");
}

/// The pixels, six rows at a time: each color in a band is a row of sixel
/// characters, one bit per pixel row, drawn over the same band.
fn bands(out: &mut Vec<u8>, colors: &[Option<u8>], w: usize) {
    // bits[color * w + x]: which of the band's six rows have `color` at x.
    let mut bits = vec![0u8; 256 * w];
    let mut seen = [false; 256];
    let mut used = Vec::with_capacity(256);
    for (n, band) in colors.chunks(6 * w).enumerate() {
        if n > 0 {
            out.push(b'-');
        }
        for (i, color) in band.iter().enumerate() {
            let Some(c) = color.map(usize::from) else {
                continue;
            };
            if !seen[c] {
                seen[c] = true;
                used.push(c);
            }
            bits[c * w + i % w] |= 1 << (i / w);
        }
        for (k, &c) in used.iter().enumerate() {
            if k > 0 {
                // Back to the band's start, for the next color.
                out.push(b'$');
            }
            out.extend_from_slice(format!("#{c}").as_bytes());
            let row = &mut bits[c * w..(c + 1) * w];
            let end = row.iter().rposition(|&b| b != 0).map_or(0, |x| x + 1);
            runs(out, &row[..end]);
            row.fill(0);
            seen[c] = false;
        }
        used.clear();
    }
}

/// One color's row, with runs of four or more written as `!count`.
fn runs(out: &mut Vec<u8>, row: &[u8]) {
    let mut x = 0;
    while x < row.len() {
        let b = row[x];
        let n = row[x..].iter().take_while(|&&o| o == b).count();
        let ch = b'?' + b;
        if n >= 4 {
            out.extend_from_slice(format!("!{n}").as_bytes());
            out.push(ch);
        } else {
            out.extend(std::iter::repeat_n(ch, n));
        }
        x += n;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_bands_of_six_rows() {
        // 2 x 7 in color 0, but for a see-through pixel at the top right, and
        // color 1 in the row below the first band.
        let mut colors = vec![Some(0); 14];
        colors[1] = None;
        colors[12] = Some(1);
        colors[13] = Some(1);
        let mut out = Vec::new();
        bands(&mut out, &colors, 2);
        // All six rows at x 0 (`~`), all but the top at x 1 (`}`), then the
        // top row of the next band (`@`).
        assert_eq!(String::from_utf8(out).unwrap(), "#0~}-#1@@");

        // Two colors in a band, the second from the band's start again.
        let mut out = Vec::new();
        bands(&mut out, &[Some(3), Some(5)], 2);
        assert_eq!(String::from_utf8(out).unwrap(), "#3@$#5?@");
    }

    #[test]
    fn a_picture_brings_its_palette() {
        let img = RgbaImage::from_pixel(4, 4, image::Rgba([255, 0, 0, 255]));
        let mut out = Vec::new();
        encode(&mut out, &img);
        let text = String::from_utf8(out).unwrap();
        assert!(text.starts_with("\x1bP0;1;0q\"1;1;4;4#0;2;"), "{text}");
        assert!(
            text.contains(";2;100;0;0#"),
            "red is in the palette: {text}"
        );
        assert!(
            text.ends_with("!4N\x1b\\"),
            "four columns of four rows: {text}"
        );
    }

    #[test]
    fn long_runs_are_counted() {
        let mut out = Vec::new();
        runs(&mut out, &[63, 63, 63, 63, 63, 1, 1, 0]);
        assert_eq!(out, b"!5~@@?");
    }

    #[test]
    fn a_see_through_picture_has_no_colors() {
        let mut out = Vec::new();
        encode(&mut out, &RgbaImage::new(3, 3));
        assert_eq!(out, b"\x1bP0;1;0q\"1;1;3;3\x1b\\");
    }
}
