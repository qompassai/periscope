//! The layout model: named overlay layers, anchors as layout objects in
//! cell geometry, z-order, multiple sprites, movement paths, and the
//! resize/scroll behaviour contract. Pure functions of (layout, tick,
//! events) — the same inputs always produce the same placements.

use crate::model::Travel;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct CellRect {
    pub row: i64,
    pub col: i64,
    pub rows: i64,
    pub cols: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnchorPoint {
    TopLeft,
    TopCenter,
    TopRight,
    CenterLeft,
    Center,
    CenterRight,
    BottomLeft,
    BottomCenter,
    BottomRight,
}

impl AnchorPoint {
    /// (vertical, horizontal) fractions: 0 = start edge, 1 = end edge.
    fn fractions(self) -> (i64, i64) {
        match self {
            AnchorPoint::TopLeft => (0, 0),
            AnchorPoint::TopCenter => (0, 1),
            AnchorPoint::TopRight => (0, 2),
            AnchorPoint::CenterLeft => (1, 0),
            AnchorPoint::Center => (1, 1),
            AnchorPoint::CenterRight => (1, 2),
            AnchorPoint::BottomLeft => (2, 0),
            AnchorPoint::BottomCenter => (2, 1),
            AnchorPoint::BottomRight => (2, 2),
        }
    }
}

/// An anchor is a layout object: a point of the viewport (or of a host
/// rectangle reported by the editor bridge — the float-anchor class),
/// plus the sprite's own anchor point and a cell offset. Placement is
/// derived from layout only; cursor state is never an input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnchorSpec {
    pub viewport_point: AnchorPoint,
    pub sprite_point: AnchorPoint,
    pub offset_row: i64,
    pub offset_col: i64,
}

impl AnchorSpec {
    pub fn bottom_right() -> Self {
        AnchorSpec {
            viewport_point: AnchorPoint::BottomRight,
            sprite_point: AnchorPoint::BottomRight,
            offset_row: -2,
            offset_col: -1,
        }
    }
}

/// Resolve an anchor against a host rectangle (the viewport, or a host
/// rect such as an editor float reported by the bridge).
pub fn resolve_anchor(
    host: CellRect,
    sprite_rows: i64,
    sprite_cols: i64,
    spec: AnchorSpec,
) -> CellRect {
    let (vv, vh) = spec.viewport_point.fractions();
    let (sv, sh) = spec.sprite_point.fractions();
    // anchor position inside host: fraction/2 along each axis
    let anchor_row = host.row + (host.rows * vv) / 2;
    let anchor_col = host.col + (host.cols * vh) / 2;
    let row = anchor_row - (sprite_rows * sv) / 2 + spec.offset_row;
    let col = anchor_col - (sprite_cols * sh) / 2 + spec.offset_col;
    CellRect {
        row,
        col,
        rows: sprite_rows,
        cols: sprite_cols,
    }
}

/// A movement path as a layout operation. `Corridor` is the walk-cycle
/// travel: a triangle wave across a corridor, flipping direction (and
/// therefore the direction clip) at each end — the same semantics as the
/// surface driver's `travel_at`, adopted so both implementations agree.
#[derive(Debug, Clone, PartialEq)]
pub enum Path {
    Fixed,
    Corridor(Travel),
}

/// Returns (pixel offset from the corridor start, direction) at a tick.
/// Direction: 0 = right, 1 = left. Pure and total.
///
/// `Travel`'s `cells_per_tick` / `every_n_ticks` are a *speed* — that
/// many cells per that many ticks — evaluated in pixel space:
/// `dist(tick) = tick * cells_per_tick * cell_w / every_n_ticks`
/// (integer division of the whole product, so the sub-cell remainder
/// distributes evenly and the position is a pure function of the tick
/// count, never of a wall clock). Before the stutter-motion cure
/// (2026-12-19) this evaluation was done in whole cells —
/// `floor(tick / every_n_ticks)` cells — so the displayed position was
/// a staircase with a one-cell tread; the cell trajectory and the
/// average speed are unchanged, the position between cell boundaries
/// is now carried by the placement's sub-cell pixel offset.
pub fn travel_at_px(travel: &Travel, sprite_cols: i64, tick: u64, cell_w: i64) -> (i64, usize) {
    let span_px = (travel.corridor_cols - sprite_cols).max(0) * cell_w.max(1);
    let start_px = travel.start_offset * cell_w.max(1);
    if span_px == 0 || travel.every_n_ticks == 0 {
        return (start_px, 0);
    }
    let cpt = travel.cells_per_tick.max(1);
    let dist = (tick as i64 * cpt * cell_w.max(1)) / travel.every_n_ticks as i64;
    let period = 2 * span_px;
    let phase = dist.rem_euclid(period);
    if phase <= span_px {
        (start_px + phase, 0)
    } else {
        (start_px + (period - phase), 1)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SpriteInstance {
    pub id: String,
    pub anchor: AnchorSpec,
    pub size_cells: (i64, i64), // (rows, cols)
    pub z: i64,
    pub path: Path,
    pub clip_right: String,
    pub clip_left: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Layer {
    pub name: String,
    pub z_base: i64,
    pub sprites: Vec<SpriteInstance>,
}

/// The whole overlay layout: named layers in z order over a viewport.
/// `origin_px` is a sub-cell shift applied to every placement's pixel
/// position — the channel by which a host anchor reported in
/// fractional cells (the editor float) reaches the layout without
/// being rounded to whole cells first.
#[derive(Debug, Clone, PartialEq)]
pub struct Layout {
    pub viewport: CellRect,
    pub layers: Vec<Layer>,
    pub origin_px: (i64, i64),
}

impl Default for Layout {
    fn default() -> Self {
        Layout {
            viewport: CellRect {
                row: 0,
                col: 0,
                rows: 0,
                cols: 0,
            },
            layers: Vec::new(),
            origin_px: (0, 0),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Placement {
    pub sprite_id: String,
    pub layer: String,
    /// The placement's cell: the cell its pixel position falls in.
    pub rect: CellRect,
    /// Sub-cell pixel offset of the sprite's top-left corner within
    /// `rect`'s top-left cell: `0 <= off_px.0 < cell_w`,
    /// `0 <= off_px.1 < cell_h`. Zero for a cell-aligned placement.
    /// The backend emits this as the protocol's `X=`/`Y=` keys.
    pub off_px: (i64, i64),
    pub z: i64,
    pub clip: String,
    pub direction: usize,
}

impl Layout {
    /// All placements at a tick, sorted by (z, sprite id) so the stream
    /// is deterministic regardless of insertion order. Positions are
    /// computed in pixel space (`cell_px` is the host's cell size) and
    /// split into the containing cell (`rect`) plus the sub-cell
    /// remainder (`off_px`) — travel therefore advances by pixels per
    /// tick, not by whole cells.
    pub fn placements_at(&self, tick: u64, cell_px: (i64, i64)) -> Vec<Placement> {
        let (cw, ch) = (cell_px.0.max(1), cell_px.1.max(1));
        let mut out = Vec::new();
        for layer in &self.layers {
            for s in &layer.sprites {
                let rect = resolve_anchor(self.viewport, s.size_cells.0, s.size_cells.1, s.anchor);
                // Absolute pixel position of the sprite's top-left.
                let mut px = rect.col * cw + self.origin_px.0;
                let py = rect.row * ch + self.origin_px.1;
                let (clip, direction) = match &s.path {
                    Path::Fixed => (s.clip_right.clone(), 0),
                    Path::Corridor(t) => {
                        let (off_px, dir) = travel_at_px(t, s.size_cells.1, tick, cw);
                        px += off_px;
                        (
                            if dir == 0 {
                                s.clip_right.clone()
                            } else {
                                s.clip_left.clone()
                            },
                            dir,
                        )
                    }
                };
                let mut rect = rect;
                rect.col = px.div_euclid(cw);
                rect.row = py.div_euclid(ch);
                out.push(Placement {
                    sprite_id: s.id.clone(),
                    layer: layer.name.clone(),
                    rect,
                    off_px: (px.rem_euclid(cw), py.rem_euclid(ch)),
                    z: layer.z_base + s.z,
                    clip,
                    direction,
                });
            }
        }
        out.sort_by(|a, b| (a.z, &a.sprite_id).cmp(&(b.z, &b.sprite_id)));
        out
    }

    /// Resize behaviour: the viewport changes; placements are re-derived
    /// from anchors (never carried as absolute positions), and sprites
    /// are clamped inside the new viewport.
    pub fn resized(&self, rows: i64, cols: i64) -> Layout {
        let mut l = self.clone();
        l.viewport.rows = rows;
        l.viewport.cols = cols;
        l
    }

    pub fn clamp(&self, p: &Placement) -> Placement {
        let mut p = p.clone();
        p.rect.row = p
            .rect
            .row
            .clamp(0, (self.viewport.rows - p.rect.rows).max(0));
        p.rect.col = p
            .rect
            .col
            .clamp(0, (self.viewport.cols - p.rect.cols).max(0));
        p
    }
}

/// Scroll behaviour contract (from the demo records): while the host is
/// actively scrolling, placements are withdrawn; on settle they are
/// re-issued at the anchor. Modelled as an explicit state the engine
/// consumes — no placement ops are emitted in `Scrolling`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollState {
    Settled,
    Scrolling,
}

/// Convenience: placements keyed by sprite id for diffing between ticks.
pub fn by_id(placements: &[Placement]) -> BTreeMap<&str, &Placement> {
    placements
        .iter()
        .map(|p| (p.sprite_id.as_str(), p))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout() -> Layout {
        Layout {
            viewport: CellRect {
                row: 0,
                col: 0,
                rows: 40,
                cols: 120,
            },
            origin_px: (0, 0),
            layers: vec![Layer {
                name: "sprites".into(),
                z_base: 5,
                sprites: vec![SpriteInstance {
                    id: "walker".into(),
                    anchor: AnchorSpec::bottom_right(),
                    size_cells: (16, 28),
                    z: 0,
                    path: Path::Corridor(Travel::default()),
                    clip_right: "walk_r".into(),
                    clip_left: "walk_l".into(),
                }],
            }],
        }
    }

    #[test]
    fn bottom_right_anchor_math() {
        let l = layout();
        let ps = l.placements_at(0, (10, 20));
        assert_eq!(ps.len(), 1);
        // viewport 40x120, sprite 16x28, offsets (-2,-1): row=40-16-2, col=120-28-1
        assert_eq!((ps[0].rect.row, ps[0].rect.col), (22, 91));
        assert_eq!(ps[0].off_px, (0, 0));
        assert_eq!(ps[0].clip, "walk_r");
    }

    #[test]
    fn corridor_travel_flips_direction() {
        let l = layout();
        // span = 40-28 = 12 cells = 120 px at 10 px cells; speed is
        // 1 cell per 2 ticks = 5 px/tick: tick 24 -> 120 px (the end)
        let end = l.placements_at(24, (10, 20));
        assert_eq!(end[0].direction, 0);
        let back = l.placements_at(26, (10, 20));
        assert_eq!(back[0].direction, 1);
        assert_eq!(back[0].clip, "walk_l");
        // twin-run determinism
        assert_eq!(
            l.placements_at(123, (10, 20)),
            l.placements_at(123, (10, 20))
        );
    }

    #[test]
    fn corridor_travel_advances_in_pixels_not_cells() {
        // The stutter-motion cure (2026-12-19): at 1 cell / 2 ticks and
        // 10 px cells the position must move 5 px EVERY tick — the
        // whole-cell position only changes every other tick, and the
        // sub-cell offset carries the motion in between. Before the
        // cure the offset was always (0,0) and the position teleported
        // one full cell every 200 ms.
        let l = layout();
        let base = l.placements_at(0, (10, 20))[0].rect.col;
        let t1 = &l.placements_at(1, (10, 20))[0];
        assert_eq!((t1.rect.col, t1.off_px), (base, (5, 0)));
        let t2 = &l.placements_at(2, (10, 20))[0];
        assert_eq!((t2.rect.col, t2.off_px), (base + 1, (0, 0)));
        let t3 = &l.placements_at(3, (10, 20))[0];
        assert_eq!((t3.rect.col, t3.off_px), (base + 1, (5, 0)));
    }

    #[test]
    fn resize_reanchors_and_clamps() {
        let l = layout().resized(20, 60);
        let ps = l.placements_at(0, (10, 20));
        let c = l.clamp(&ps[0]);
        assert!(c.rect.row + c.rect.rows <= 20);
        assert!(c.rect.col + c.rect.cols <= 60);
    }
}
