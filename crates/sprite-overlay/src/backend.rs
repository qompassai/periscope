//! Wire backends: op stream -> terminal bytes. The kitty-graphics
//! class (every terminal on the shared route) uses one graphics
//! protocol emission; the engine has already applied the class's
//! transmission strategy before ops reach this layer. The sixel
//! backend writes caller-supplied pre-encoded payloads (encoding
//! lives in the estate sixel tooling); the crate never encodes
//! sixel itself.
//!
//! Placement emission follows the proven v32 form: save cursor, CUP to
//! the placement cell, `a=p` with the source rectangle, restore cursor.
//! No `a=f` animation frames are ever emitted (they segfault the
//! nvim-hosted writer on this stack — defect record v3.1).

use crate::frontend::Frontend;
use crate::ops::Op;

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn base64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(B64[(n >> 18) as usize & 63] as char);
        out.push(B64[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            B64[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            B64[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// Render one op to wire bytes. `payloads` resolves image_id -> image
/// bytes for Transmit ops (the engine works in sizes; the runtime holds
/// the actual bytes). Sixel payloads are resolved the same way by rect
/// position in the stream — the runtime passes them positionally via
/// `sixel_payloads`.
pub fn render_op(
    frontend: Frontend,
    op: &Op,
    payloads: &dyn Fn(u32) -> Option<Vec<u8>>,
) -> Vec<u8> {
    match op {
        Op::Transmit { image_id, .. } => {
            let Some(data) = payloads(*image_id) else {
                return Vec::new();
            };
            transmit_bytes(frontend, *image_id, &data)
        }
        Op::Place {
            image_id,
            placement_id,
            rect,
            off_px,
            src_x_px,
            src_w_px,
            src_h_px,
            z,
        } => {
            // ESC 7 save, CUP (1-based), a=p, ESC 8 restore. The a=p
            // carries the display size in cells (c/r) and C=1 (the
            // placement does not move the cursor) — the surface
            // driver's proven separate-process form. Without c/r,
            // kitty displays the image at natural size: the whole
            // filmstrip across the screen (first cage gate,
            // 2026-12-19; the in-nvim v32 module's c/r-less form is
            // not equivalent from a separate process).
            // X/Y are the protocol's sub-cell pixel offsets within the
            // first cell (spec: "the offsets must be smaller than the
            // size of the cell" — the layout's euclid split guarantees
            // it). Emitted only when non-zero, so a cell-aligned
            // placement's bytes are identical to the pre-cure form.
            // This is the stutter-motion cure (2026-12-19): without
            // it, travel could only move in whole-cell teleports.
            let off = if *off_px != (0, 0) {
                format!(",X={},Y={}", off_px.0, off_px.1)
            } else {
                String::new()
            };
            format!(
                "\x1b7\x1b[{};{}H\x1b_Ga=p,i={image_id},p={placement_id},x={src_x_px},y=0,w={src_w_px},h={src_h_px},c={},r={}{off},z={z},C=1,q=2\x1b\\\x1b8",
                rect.row + 1,
                rect.col + 1,
                rect.cols,
                rect.rows
            )
            .into_bytes()
        }
        Op::DeletePlacement {
            image_id,
            placement_id,
        } => {
            // The delete MUST be image-scoped (d=i) narrowed by p=:
            // the placement-scoped form (d=p) is silently ignored by
            // kitty — proven in the cage, 2026-12-19 (the rig-motion
            // lane): after `a=d,d=p,i=77,p=1` the sprite's pixels were
            // all still on screen; after `a=d,d=i,i=77,p=1` they were
            // gone. The defect was invisible while clips never changed
            // mid-run; the first corridor direction flip (clip swap =
            // image swap) left a frozen sprite standing at the flip
            // point for the rest of the run. The surface lane's record
            // carried the same finding ("placement delete is d=i").
            format!("\x1b_Ga=d,d=i,i={image_id},p={placement_id},q=2\x1b\\").into_bytes()
        }
        Op::DeleteAll => "\x1b_Ga=d,d=A,q=2\x1b\\".to_string().into_bytes(),
        Op::SixelPlace { .. } | Op::Abstain { .. } => Vec::new(),
    }
}

fn transmit_bytes(frontend: Frontend, image_id: u32, data: &[u8]) -> Vec<u8> {
    let b64 = base64_encode(data);
    let chunk = frontend.chunk_chars();
    let mut out = Vec::with_capacity(b64.len() + 256);
    let mut pos = 0;
    let mut first = true;
    loop {
        let end = (pos + chunk).min(b64.len());
        let more = if end < b64.len() { 1 } else { 0 };
        if first {
            out.extend_from_slice(format!("\x1b_Ga=t,f=100,i={image_id},m={more},q=2;").as_bytes());
            first = false;
        } else {
            out.extend_from_slice(format!("\x1b_Gm={more},q=2;").as_bytes());
        }
        out.extend_from_slice(&b64.as_bytes()[pos..end]);
        out.extend_from_slice(b"\x1b\\");
        pos = end;
        if more == 0 {
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::CellRect;

    #[test]
    fn base64_vectors() {
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobarbaz"), "Zm9vYmFyYmF6");
    }

    #[test]
    fn place_op_uses_save_cup_restore() {
        let op = Op::Place {
            image_id: 77,
            placement_id: 1,
            rect: CellRect {
                row: 22,
                col: 91,
                rows: 16,
                cols: 28,
            },
            off_px: (0, 0),
            src_x_px: 280,
            src_w_px: 280,
            src_h_px: 356,
            z: 5,
        };
        let bytes = render_op(Frontend::KittyGraphics, &op, &|_| None);
        let s = String::from_utf8(bytes).unwrap();
        assert!(s.starts_with("\x1b7\x1b[23;92H"));
        assert!(s.contains("a=p,i=77"));
        assert!(s.ends_with("\x1b8"));
        // a cell-aligned placement carries no X/Y keys: its bytes are
        // the pre-cure form exactly
        assert!(!s.contains(",X="));
        // never emits kitty native animation frames
        assert!(!s.contains("a=f"));
    }

    #[test]
    fn place_op_emits_subcell_offsets() {
        // The stutter-motion cure (2026-12-19): a placement half a
        // cell into its travel must carry X=/Y= so the terminal can
        // render the position between cell boundaries.
        let op = Op::Place {
            image_id: 77,
            placement_id: 1,
            rect: CellRect {
                row: 22,
                col: 91,
                rows: 16,
                cols: 28,
            },
            off_px: (5, 0),
            src_x_px: 0,
            src_w_px: 280,
            src_h_px: 356,
            z: 5,
        };
        let bytes = render_op(Frontend::KittyGraphics, &op, &|_| None);
        let s = String::from_utf8(bytes).unwrap();
        assert!(s.contains(",X=5,Y=0"), "wire form: {s:?}");
        assert!(!s.contains("a=f"));
    }

    #[test]
    fn delete_placement_is_image_scoped() {
        // Regression (cage-proven, 2026-12-19): kitty silently
        // ignores the placement-scoped delete `a=d,d=p,...`; the
        // working form is image-scoped `d=i` narrowed by `p=`.
        let op = Op::DeletePlacement {
            image_id: 77,
            placement_id: 1,
        };
        let bytes = render_op(Frontend::KittyGraphics, &op, &|_| None);
        let s = String::from_utf8(bytes).unwrap();
        assert_eq!(s, "\x1b_Ga=d,d=i,i=77,p=1,q=2\x1b\\");
        assert!(!s.contains("d=p"));
    }

    #[test]
    fn transmit_is_chunked_apc() {
        let data = vec![9u8; 10_000];
        let op = Op::Transmit {
            image_id: 1,
            bytes: data.len(),
            chunks: 4,
            units: vec![data.len()],
        };
        let bytes = render_op(Frontend::KittyGraphics, &op, &|id| {
            if id == 1 { Some(data.clone()) } else { None }
        });
        let s = String::from_utf8(bytes).unwrap();
        assert!(s.starts_with("\x1b_Ga=t,f=100,i=1,m=1"));
        assert!(s.matches("\x1b_G").count() >= 2);
    }
}
