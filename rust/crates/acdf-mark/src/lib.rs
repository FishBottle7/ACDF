//! The ACDF mark, rasterised: a rounded accent tile carrying a white ring around
//! a white centre dot.
//!
//! The same figure appears in four places that used to have nothing in common —
//! the nav-rail badge, the window/taskbar icon, the notification-area icon and
//! `assets/icon.ico` — so it is drawn from geometry here instead of shipped as a
//! hand-made bitmap. Nothing can drift, and the mark stays crisp at every size
//! Windows asks for because each size is rasterised, never rescaled.
//!
//! Every `acdf-*` executable pulls this in from its build script, so the crate is
//! deliberately dependency-free.

use std::f32::consts::FRAC_1_SQRT_2;

/// Tile fill. `disk_watch_gui::theme::ACCENT` is derived from this constant so
/// the on-screen accent and the shipped icons cannot disagree.
pub const ACCENT_RGB: [u8; 3] = [43, 90, 224];

/// Tile fill while silent mode is on: desaturated, still obviously the same mark.
pub const MUTED_RGB: [u8; 3] = [124, 132, 145];

/// The sizes Windows actually asks for. 16/20/24/32 cover small icons from 100%
/// to 200% DPI, 48/64 the Explorer views, 128/256 the large views, the Start
/// menu and the Alt-Tab switcher.
pub const ICO_SIZES: &[u32] = &[16, 20, 24, 32, 48, 64, 128, 256];

const WHITE: [u8; 3] = [255, 255, 255];

/// Which variant of the mark to draw.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mark {
    /// Accent tile — the application icon.
    Normal,
    /// Grey tile crossed by a slash: silent mode, readable at 16 px in the tray.
    Muted,
}

/// Straight-alpha RGBA, row-major, `size` × `size`.
pub fn rgba(size: u32, mark: Mark) -> Vec<u8> {
    let s = size as f32;
    let half = s * 0.5;
    // Fractions of the side, matching the nav-rail badge. The floors keep the
    // ring and the dot from thinning away at 16 px, where 8% of the side is
    // barely one pixel.
    let tile = half - (s * 0.03).round();
    let corner = (s * 0.30).min(tile);
    let ring_r = s * 0.27;
    let ring_w = (s * 0.085).max(1.5) * 0.5;
    let dot_r = (s * 0.08).max(1.1);
    let slash_w = (s * 0.06).max(1.0);
    let fill = match mark {
        Mark::Normal => ACCENT_RGB,
        Mark::Muted => MUTED_RGB,
    };

    let mut out = vec![0u8; (size * size * 4) as usize];
    for y in 0..size {
        for x in 0..size {
            let px = x as f32 + 0.5 - half;
            let py = y as f32 + 0.5 - half;
            let tile_a = coverage(rounded_box(px, py, tile, corner));
            if tile_a <= 0.0 {
                continue;
            }
            let pixel = &mut out[((y * size + x) * 4) as usize..][..4];
            blend(pixel, fill, tile_a);
            // Lit top edge, faded out by the middle of the tile: the hard 50%
            // split the nav rail can afford reads as a seam at 16 px.
            let lift = 1.0 - (py + tile) / tile;
            blend(pixel, WHITE, 0.10 * lift.clamp(0.0, 1.0) * tile_a);

            let r = (px * px + py * py).sqrt();
            let ring = coverage((r - ring_r).abs() - ring_w);
            let dot = coverage(r - dot_r);
            blend(pixel, WHITE, ring.max(dot).min(tile_a));

            if mark == Mark::Muted {
                let slash = coverage((px + py).abs() * FRAC_1_SQRT_2 - slash_w * 0.5);
                blend(pixel, WHITE, slash.min(tile_a));
            }
        }
    }
    out
}

/// Signed distance, in pixels, to a rounded box centred on the origin.
fn rounded_box(px: f32, py: f32, half: f32, radius: f32) -> f32 {
    let qx = px.abs() - (half - radius);
    let qy = py.abs() - (half - radius);
    (qx.max(0.0) * qx.max(0.0) + qy.max(0.0) * qy.max(0.0)).sqrt() + qx.max(qy).min(0.0) - radius
}

/// One pixel of anti-aliasing across an edge.
fn coverage(distance: f32) -> f32 {
    (0.5 - distance).clamp(0.0, 1.0)
}

/// A multi-size `.ico`, one uncompressed 32-bit frame per requested size.
///
/// Hand-rolled so build scripts need no image crate; the frames are plain DIBs,
/// which every Windows shell since XP reads at any size up to 256 px.
pub fn ico(sizes: &[u32], mark: Mark) -> Vec<u8> {
    let frames: Vec<Vec<u8>> = sizes.iter().map(|&size| frame(size, mark)).collect();
    let mut out = Vec::new();
    out.extend_from_slice(&0u16.to_le_bytes()); // reserved
    out.extend_from_slice(&1u16.to_le_bytes()); // 1 = icon, 2 = cursor
    out.extend_from_slice(&(frames.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * frames.len() as u32;
    for (&size, data) in sizes.iter().zip(&frames) {
        // A single byte holds the side, with 0 standing in for 256.
        let side = if size >= 256 { 0 } else { size as u8 };
        out.extend_from_slice(&[side, side, 0, 0]); // side, side, palette, pad
        out.extend_from_slice(&1u16.to_le_bytes()); // colour planes
        out.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        offset += data.len() as u32;
    }
    for data in &frames {
        out.extend_from_slice(data);
    }
    out
}

/// One frame: `BITMAPINFOHEADER`, bottom-up BGRA rows, then the 1-bit AND mask.
/// The shell alpha-blends 32-bit frames and ignores the mask, but a frame whose
/// mask is missing or the wrong size is rejected outright.
fn frame(size: u32, mark: Mark) -> Vec<u8> {
    let pixels = rgba(size, mark);
    let mask_stride = (size as usize + 31) / 32 * 4;
    let mut out = Vec::with_capacity(40 + pixels.len() + mask_stride * size as usize);
    out.extend_from_slice(&40u32.to_le_bytes()); // biSize
    out.extend_from_slice(&size.to_le_bytes()); // biWidth
    out.extend_from_slice(&(size * 2).to_le_bytes()); // biHeight: colour + mask
    out.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    out.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
    out.extend_from_slice(&[0u8; 24]); // compression, sizes, palette counts
    for y in (0..size).rev() {
        for x in 0..size {
            let p = ((y * size + x) * 4) as usize;
            out.extend_from_slice(&[pixels[p + 2], pixels[p + 1], pixels[p], pixels[p + 3]]);
        }
    }
    for y in (0..size).rev() {
        let mut row = vec![0u8; mask_stride];
        for x in 0..size {
            if pixels[((y * size + x) * 4 + 3) as usize] == 0 {
                row[x as usize / 8] |= 0x80 >> (x % 8);
            }
        }
        out.extend_from_slice(&row);
    }
    out
}

/// Source-over compositing onto straight-alpha RGBA.
fn blend(pixel: &mut [u8], rgb: [u8; 3], alpha: f32) {
    let a = alpha.clamp(0.0, 1.0);
    if a <= 0.0 {
        return;
    }
    let da = pixel[3] as f32 / 255.0;
    let out_a = a + da * (1.0 - a);
    if out_a <= 0.0 {
        return;
    }
    for c in 0..3 {
        let src = rgb[c] as f32 * a;
        let dst = pixel[c] as f32 * da * (1.0 - a);
        pixel[c] = ((src + dst) / out_a).round().clamp(0.0, 255.0) as u8;
    }
    pixel[3] = (out_a * 255.0).round() as u8;
}
