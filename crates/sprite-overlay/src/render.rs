//! The compositor: evaluated rig poses -> dense frame images.
//!
//! This is the Maji_Iki A-1 mechanism in the crate: the compiler
//! composites the named parts per tick into dense frames, which the
//! engine then transmits once and places per tick like any other
//! frame set. The terminals' graphics protocols cannot rotate an
//! image, so part rotation lives here, in the compile step — the
//! wire never sees it.
//!
//! Rasterisation is deterministic: inverse mapping through each
//! part's world transform, nearest texel, source-over in z order,
//! fixed rounding. The same (character, sheet, phase) always yields
//! the same frame bytes (D-1397).

use crate::model::{Character, Outfit};
use crate::rig::{PartPose, World, solve, world_point};
use std::collections::BTreeMap;
use std::io::Cursor;

#[derive(Debug, Clone, PartialEq)]
pub struct RgbaImage {
    pub w: u32,
    pub h: u32,
    /// RGBA8, row-major, top-left origin.
    pub px: Vec<u8>,
}

impl RgbaImage {
    pub fn new(w: u32, h: u32) -> RgbaImage {
        RgbaImage {
            w,
            h,
            px: vec![0; (w * h * 4) as usize],
        }
    }
    pub fn texel(&self, x: i64, y: i64) -> Option<[u8; 4]> {
        if x < 0 || y < 0 || x >= self.w as i64 || y >= self.h as i64 {
            return None;
        }
        let i = ((y as u32 * self.w + x as u32) * 4) as usize;
        Some([self.px[i], self.px[i + 1], self.px[i + 2], self.px[i + 3]])
    }
}

/// Decode a PNG (the part sheet) to RGBA8.
pub fn decode_png(bytes: &[u8]) -> Result<RgbaImage, String> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder
        .read_info()
        .map_err(|e| format!("png decode: {e}"))?;
    let mut buf = vec![
        0u8;
        reader
            .output_buffer_size()
            .ok_or("png: no output buffer size")?
    ];
    let info = reader
        .next_frame(&mut buf)
        .map_err(|e| format!("png decode frame: {e}"))?;
    let (w, h) = (info.width, info.height);
    let raw = &buf[..info.buffer_size()];
    let mut px = Vec::with_capacity((w * h * 4) as usize);
    match info.color_type {
        png::ColorType::Rgba => px.extend_from_slice(raw),
        png::ColorType::Rgb => {
            for c in raw.as_chunks::<3>().0 {
                px.extend_from_slice(&[c[0], c[1], c[2], 255]);
            }
        }
        png::ColorType::Grayscale => {
            for g in raw {
                px.extend_from_slice(&[*g, *g, *g, 255]);
            }
        }
        png::ColorType::GrayscaleAlpha => {
            for c in raw.as_chunks::<2>().0 {
                px.extend_from_slice(&[c[0], c[0], c[0], c[1]]);
            }
        }
        other => return Err(format!("png: unsupported expanded color type {other:?}")),
    }
    Ok(RgbaImage { w, h, px })
}

/// Encode an RGBA8 image as PNG bytes. Deterministic for the same
/// input (the encoder's output is a pure function of the pixels).
pub fn encode_png(img: &RgbaImage) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, img.w, img.h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().map_err(|e| format!("png encode: {e}"))?;
        writer
            .write_image_data(&img.px)
            .map_err(|e| format!("png encode data: {e}"))?;
    }
    Ok(out)
}

/// Mirror an image horizontally (the direction-flip bake: a profile
/// character's leftward clip is its rightward clip mirrored).
pub fn flip_horizontal(img: &RgbaImage) -> RgbaImage {
    let mut out = RgbaImage::new(img.w, img.h);
    for y in 0..img.h {
        for x in 0..img.w {
            let si = ((y * img.w + (img.w - 1 - x)) * 4) as usize;
            let di = ((y * img.w + x) * 4) as usize;
            out.px[di..di + 4].copy_from_slice(&img.px[si..si + 4]);
        }
    }
    out
}

fn over(dst: &mut [u8], src: [u8; 4]) {
    let sa = src[3] as f64 / 255.0;
    if sa <= 0.0 {
        return;
    }
    if sa >= 1.0 {
        dst[..4].copy_from_slice(&src);
        return;
    }
    let da = dst[3] as f64 / 255.0;
    let oa = sa + da * (1.0 - sa);
    for c in 0..3 {
        let v = (src[c] as f64 * sa + dst[c] as f64 * da * (1.0 - sa)) / oa.max(1e-9);
        dst[c] = v.round().clamp(0.0, 255.0) as u8;
    }
    dst[3] = (oa * 255.0).round().clamp(0.0, 255.0) as u8;
}

/// Render one frame: composite every visible part (in the outfit,
/// when one is named) at its evaluated pose into a canvas-sized
/// image. Parts paint in (z, name) order — later paints over
/// earlier, matching the model's draw-order rule.
pub fn render_frame(
    ch: &Character,
    sheet: &RgbaImage,
    pose: &BTreeMap<String, PartPose>,
    outfit: Option<&Outfit>,
) -> RgbaImage {
    let worlds = solve(ch, pose);
    render_with_worlds(ch, sheet, pose, &worlds, outfit)
}

pub fn render_with_worlds(
    ch: &Character,
    sheet: &RgbaImage,
    pose: &BTreeMap<String, PartPose>,
    worlds: &BTreeMap<String, World>,
    outfit: Option<&Outfit>,
) -> RgbaImage {
    let (cw, chh) = (ch.cell_px.0 as f64, ch.cell_px.1 as f64);
    let mut canvas = RgbaImage::new(ch.canvas_px.0, ch.canvas_px.1);
    let mut parts: Vec<&crate::model::Part> = ch
        .parts
        .iter()
        .filter(|p| {
            p.visible
                && outfit
                    .map(|o| o.parts.is_empty() || o.parts.iter().any(|n| n == &p.name))
                    .unwrap_or(true)
        })
        .collect();
    parts.sort_by(|a, b| (a.z, &a.name).cmp(&(b.z, &b.name)));
    for part in parts {
        let Some(pp) = pose.get(&part.name) else {
            continue;
        };
        let Some(w) = worlds.get(&part.name) else {
            continue;
        };
        let src_ox = pp.cell.0 as f64 * cw;
        let src_oy = pp.cell.1 as f64 * chh;
        // Destination bounding box: the cell's four corners through
        // the world transform, clamped to the canvas.
        let corners = [
            world_point(w, part, (0.0, 0.0)),
            world_point(w, part, (cw, 0.0)),
            world_point(w, part, (0.0, chh)),
            world_point(w, part, (cw, chh)),
        ];
        let (mut x0, mut y0) = (f64::INFINITY, f64::INFINITY);
        let (mut x1, mut y1) = (f64::NEG_INFINITY, f64::NEG_INFINITY);
        for (cx, cy) in corners {
            x0 = x0.min(cx);
            y0 = y0.min(cy);
            x1 = x1.max(cx);
            y1 = y1.max(cy);
        }
        let ix0 = (x0.floor() as i64).max(0);
        let iy0 = (y0.floor() as i64).max(0);
        let ix1 = (x1.ceil() as i64).min(canvas.w as i64);
        let iy1 = (y1.ceil() as i64).min(canvas.h as i64);
        if ix1 <= ix0 || iy1 <= iy0 || w.scale == 0.0 {
            continue;
        }
        let (cos, sin) = (w.rot.cos(), w.rot.sin());
        // A mirrored world (the flipY post-pass) negates the local
        // y on the way back through the inverse map.
        let sign = if w.mirrored { -1.0 } else { 1.0 };
        for y in iy0..iy1 {
            for x in ix0..ix1 {
                // Inverse map the destination pixel centre through
                // the world transform into cell-local coordinates.
                let dx = (x as f64 + 0.5 - w.pos.0) / w.scale;
                let dy = (y as f64 + 0.5 - w.pos.1) / w.scale;
                let lx = part.pivot.0 as f64 + dx * cos + dy * sin;
                let ly = part.pivot.1 as f64 + sign * (-dx * sin + dy * cos);
                if lx < 0.0 || ly < 0.0 || lx >= cw || ly >= chh {
                    continue;
                }
                let sx = src_ox as i64 + lx.floor() as i64;
                let sy = src_oy as i64 + ly.floor() as i64;
                if let Some(texel) = sheet.texel(sx, sy)
                    && texel[3] > 0
                {
                    let di = ((y as u32 * canvas.w + x as u32) * 4) as usize;
                    over(&mut canvas.px[di..di + 4], texel);
                }
            }
        }
    }
    canvas
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Character, Clip, Part};
    use crate::rig::{Transform, evaluate};

    fn tiny_sheet() -> RgbaImage {
        // 2x1 cells of 8x8: cell 0 solid red, cell 1 solid blue.
        let mut img = RgbaImage::new(16, 8);
        for y in 0..8 {
            for x in 0..16 {
                let i = ((y * 16 + x) * 4) as usize;
                if x < 8 {
                    img.px[i..i + 4].copy_from_slice(&[255, 0, 0, 255]);
                } else {
                    img.px[i..i + 4].copy_from_slice(&[0, 0, 255, 255]);
                }
            }
        }
        img
    }

    fn tiny_character() -> Character {
        let mut ch = Character::new("tiny");
        ch.canvas_px = (16, 16);
        ch.cell_px = (8, 8);
        ch.sheet_cols = 2;
        ch.parts.push(Part {
            name: "arm".into(),
            cell: (0, 0),
            at: (1, 0),
            pivot: (4, 0),
            z: 0,
            color: 0,
            visible: true,
            parent: None,
        });
        ch.clips
            .push(Clip::new("swing", 33, 12, "swing.png", (16, 16), vec![]));
        ch
    }

    #[test]
    fn png_roundtrip_is_byte_stable() {
        let img = tiny_sheet();
        let a = encode_png(&img).unwrap();
        let b = encode_png(&img).unwrap();
        assert_eq!(a, b);
        let back = decode_png(&a).unwrap();
        assert_eq!(back, img);
    }

    #[test]
    fn bind_pose_renders_the_part_at_its_cell() {
        let ch = tiny_character();
        let pose = evaluate(&ch, &ch.clips[0], 0.0);
        let frame = render_frame(&ch, &tiny_sheet(), &pose, None);
        // Part cell sits at (8, 0): red fills x 8..16, y 0..8.
        assert_eq!(frame.texel(10, 4), Some([255, 0, 0, 255]));
        assert_eq!(frame.texel(2, 4), Some([0, 0, 0, 0]));
    }

    #[test]
    fn rotation_moves_pixels_off_the_bind_rect() {
        let ch = tiny_character();
        let mut pose = evaluate(&ch, &ch.clips[0], 0.0);
        // Rotate the arm 180 degrees about its pivot (12, 0): the
        // red cell must swing to x 4..12 below/above the pivot row.
        pose.get_mut("arm").unwrap().transform = Transform {
            rot: std::f64::consts::PI,
            ..Transform::IDENTITY
        };
        let frame = render_frame(&ch, &tiny_sheet(), &pose, None);
        // A point that was at bind (15, 0) maps to (9, 0)-ish region;
        // the bind rect's far corner (8..16, 0..8) is no longer all red:
        let red_at_bind_far = frame.texel(15, 7);
        assert_ne!(red_at_bind_far, Some([255, 0, 0, 255]));
    }

    #[test]
    fn twin_render_is_byte_identical() {
        let ch = tiny_character();
        let pose = evaluate(&ch, &ch.clips[0], 3.25);
        let a = encode_png(&render_frame(&ch, &tiny_sheet(), &pose, None)).unwrap();
        let b = encode_png(&render_frame(&ch, &tiny_sheet(), &pose, None)).unwrap();
        assert_eq!(a, b);
    }

    #[test]
    fn flip_mirrors_columns() {
        let img = tiny_sheet();
        let f = flip_horizontal(&img);
        assert_eq!(f.texel(0, 0), Some([0, 0, 255, 255]));
        assert_eq!(f.texel(15, 0), Some([255, 0, 0, 255]));
        assert_eq!(flip_horizontal(&f), img);
    }
}
