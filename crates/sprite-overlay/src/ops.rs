//! The operation stream: the crate's only output. One text line per op,
//! canonical field order — the stream is the determinism surface
//! (twin runs must be byte-identical) and the backend contract.

use crate::layout::CellRect;
use crate::sha::sha256_hex;
use std::fmt::Write as _;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    /// Transmit image data once. `bytes` is the payload size, `chunks`
    /// the number of protocol chunks the backend will emit, `units` the
    /// transmission-plan split (front-end budget applied).
    Transmit {
        image_id: u32,
        bytes: usize,
        chunks: usize,
        units: Vec<usize>,
    },
    /// Placement-only update: no image data rides this op.
    Place {
        image_id: u32,
        placement_id: u32,
        rect: CellRect,
        /// Sub-cell pixel offset within `rect`'s top-left cell (the
        /// protocol's `X=`/`Y=` keys). Carried in the line form only
        /// when non-zero, so a cell-aligned placement's line is
        /// byte-identical to the pre-cure form.
        off_px: (i64, i64),
        src_x_px: u32,
        src_w_px: u32,
        src_h_px: u32,
        z: i64,
    },
    /// A sixel frame placement (foot class): payload is pre-encoded by
    /// the estate's sixel tooling; the op carries its size + hash.
    SixelPlace {
        rect: CellRect,
        bytes: usize,
        payload_sha256: String,
        z: i64,
    },
    /// Remove one placement of one image. Frame-set strategy: a
    /// placement that changes image must retire the old image's
    /// placement explicitly — ghostty keeps it alive otherwise
    /// (doubled frames at the first ghostty cage gate, 2026-12-19).
    /// Also the scroll-withdraw verb.
    DeletePlacement {
        image_id: u32,
        placement_id: u32,
    },
    DeleteAll,
    Abstain {
        reason: String,
    },
}

impl Op {
    pub fn line(&self) -> String {
        match self {
            Op::Transmit {
                image_id,
                bytes,
                chunks,
                units,
            } => {
                let units_s = units
                    .iter()
                    .map(|u| u.to_string())
                    .collect::<Vec<_>>()
                    .join("+");
                format!("TRANSMIT id={image_id} bytes={bytes} chunks={chunks} units={units_s}")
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
                let off = if *off_px != (0, 0) {
                    format!(" X={} Y={}", off_px.0, off_px.1)
                } else {
                    String::new()
                };
                format!(
                    "PLACE id={image_id} p={placement_id} row={} col={} rows={} cols={}{off} x={src_x_px} w={src_w_px} h={src_h_px} z={z}",
                    rect.row, rect.col, rect.rows, rect.cols
                )
            }
            Op::SixelPlace {
                rect,
                bytes,
                payload_sha256,
                z,
            } => format!(
                "SIXEL row={} col={} rows={} cols={} bytes={bytes} sha256={payload_sha256} z={z}",
                rect.row, rect.col, rect.rows, rect.cols
            ),
            Op::DeletePlacement {
                image_id,
                placement_id,
            } => {
                format!("DELETE_PLACEMENT id={image_id} p={placement_id}")
            }
            Op::DeleteAll => "DELETE_ALL".to_string(),
            Op::Abstain { reason } => format!("ABSTAIN reason={reason}"),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OpStream {
    pub ops: Vec<Op>,
}

impl OpStream {
    pub fn push(&mut self, op: Op) {
        self.ops.push(op);
    }
    pub fn extend(&mut self, other: OpStream) {
        self.ops.extend(other.ops);
    }
    /// Canonical text form: one line per op, trailing newline.
    pub fn text(&self) -> String {
        let mut s = String::new();
        for op in &self.ops {
            let _ = writeln!(s, "{}", op.line());
        }
        s
    }
    pub fn hash(&self) -> String {
        sha256_hex(self.text().as_bytes())
    }
    /// Total image-data bytes carried by the stream (the stutter metric:
    /// after the transmit prefix this must stay flat).
    pub fn image_bytes(&self) -> usize {
        self.ops
            .iter()
            .map(|op| match op {
                Op::Transmit { bytes, .. } => *bytes,
                Op::SixelPlace { bytes, .. } => *bytes,
                _ => 0,
            })
            .sum()
    }
}
