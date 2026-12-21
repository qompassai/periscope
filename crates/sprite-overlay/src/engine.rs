//! The overlay engine: (character, layout, front-end, tick, events) ->
//! minimal operation stream. Transmit-once, placement-only afterwards —
//! the stutter cure as a structural property, not a discipline.
//!
//! The engine owns image-id allocation and the transmitted set; a tick
//! that would re-transmit an already-transmitted image emits nothing
//! for it. Scroll state withdraws placements; settle re-issues them.
//!
//! **One clock (cure #3, EVALUATOR-SPEC D-09/D-10).** The engine's
//! tick is the evaluator's 60 Hz stepping tick (`crate::program`).
//! Two derived clocks hang off it, both pure functions of the tick
//! count: the placed clip frame is floor(phase_frames(tick)) at the
//! clip's own rate, and the layout is evaluated at the travel tick
//! — how many `travel.tick_ms` intervals have elapsed — so travel
//! keeps its authored speed whatever the stepping rate is.
//! `travel.tick_ms` is a travel parameter, never the animation
//! clock.

use crate::frontend::{Frontend, Strategy, check_frame_set, strategy_for, transmission_plan};
use crate::layout::{Layout, ScrollState};
use crate::model::{Character, Clip};
use crate::ops::{Op, OpStream};
use crate::program::clip_phase_frames;
use std::collections::BTreeMap;

/// The layout (travel) tick at stepping tick `tick`: the number of
/// whole `tick_ms` intervals elapsed at 60 Hz — tick·50/(3·tick_ms)
/// in exact integer form. A zero tick_ms leaves the tick unchanged.
fn layout_tick(tick: u64, tick_ms: u64) -> u64 {
    if tick_ms == 0 {
        return tick;
    }
    ((tick as u128 * 50) / (3 * tick_ms as u128)) as u64
}

#[derive(Debug, Clone)]
pub struct ClipAssets {
    /// Filmstrip payload (frames side by side) — kitty strategy.
    pub strip: Vec<u8>,
    /// Per-frame payloads — the frame-set and sixel strategies.
    pub frames: Vec<Vec<u8>>,
}

#[derive(Debug, Clone)]
pub struct EngineConfig {
    pub frontend: Frontend,
    /// Cell pixel size, from the host probe (bridge-reported).
    pub cell_px: (u32, u32),
}

struct ClipRuntime {
    image_ids: Vec<u32>, // filmstrip: [strip id]; frameset/sixel: per-frame ids
}

/// What the engine last placed for a sprite: (image id, placement id,
/// cell row, cell col, sub-cell pixel offset, clip frame). The offset
/// is part of the state because a placement that only moves within
/// its cell is still a new placement (the stutter-motion cure).
type PlacedState = (u32, u32, i64, i64, (i64, i64), usize);

pub struct Engine {
    cfg: EngineConfig,
    character: Character,
    layout: Layout,
    assets: BTreeMap<String, ClipAssets>,
    /// Transmitted clips, by clip name. A clip transmits exactly once
    /// per engine lifetime and stays resident; direction flips swap
    /// which resident clip is placed, never re-transmit.
    runtime: BTreeMap<String, ClipRuntime>,
    payloads: BTreeMap<u32, Vec<u8>>,
    next_image_id: u32,
    placed: BTreeMap<String, PlacedState>,
    scroll: ScrollState,
    started: bool,
}

impl Engine {
    pub fn new(
        cfg: EngineConfig,
        character: Character,
        layout: Layout,
        assets: BTreeMap<String, ClipAssets>,
    ) -> Result<Engine, String> {
        // Front-end budget gate, up front: a frame-set front-end with
        // an oversize frame is refused before any byte is emitted.
        if strategy_for(cfg.frontend) == Strategy::FrameSet {
            for (clip, a) in &assets {
                let sizes: Vec<usize> = a.frames.iter().map(|f| f.len()).collect();
                check_frame_set(cfg.frontend, &sizes).map_err(|e| format!("clip '{clip}': {e}"))?;
            }
        }
        Ok(Engine {
            cfg,
            character,
            layout,
            assets,
            runtime: BTreeMap::new(),
            payloads: BTreeMap::new(),
            next_image_id: 77,
            placed: BTreeMap::new(),
            scroll: ScrollState::Settled,
            started: false,
        })
    }

    pub fn set_scroll(&mut self, state: ScrollState) {
        self.scroll = state;
    }

    /// The payload the backend should transmit for an image id (the
    /// engine allocated the id and holds the bytes; ops carry sizes).
    pub fn payload(&self, image_id: u32) -> Option<Vec<u8>> {
        self.payloads.get(&image_id).cloned()
    }

    pub fn set_layout(&mut self, layout: Layout) {
        self.layout = layout;
    }

    fn alloc_id(&mut self) -> u32 {
        let id = self.next_image_id;
        self.next_image_id += 1;
        id
    }

    fn clip(&self, name: &str) -> Option<&Clip> {
        self.character.clips.iter().find(|c| c.name == name)
    }

    fn transmit_ops(&mut self, clip_name: &str) -> Result<Vec<Op>, String> {
        let strategy = strategy_for(self.cfg.frontend);
        let assets = self
            .assets
            .get(clip_name)
            .ok_or_else(|| format!("no assets for clip '{clip_name}'"))?
            .clone();
        let mut ops = Vec::new();
        let mut ids = Vec::new();
        match strategy {
            Strategy::Filmstrip => {
                let id = self.alloc_id();
                let units = transmission_plan(self.cfg.frontend, assets.strip.len());
                let chunks = (assets.strip.len() * 4)
                    .div_ceil(3)
                    .div_ceil(self.cfg.frontend.chunk_chars());
                ops.push(Op::Transmit {
                    image_id: id,
                    bytes: assets.strip.len(),
                    chunks,
                    units,
                });
                self.payloads.insert(id, assets.strip.clone());
                ids.push(id);
            }
            Strategy::FrameSet | Strategy::SixelFrames => {
                for frame in &assets.frames {
                    let id = self.alloc_id();
                    let units = transmission_plan(self.cfg.frontend, frame.len());
                    let chunks = (frame.len() * 4)
                        .div_ceil(3)
                        .div_ceil(self.cfg.frontend.chunk_chars());
                    ops.push(Op::Transmit {
                        image_id: id,
                        bytes: frame.len(),
                        chunks,
                        units,
                    });
                    self.payloads.insert(id, frame.clone());
                    ids.push(id);
                }
            }
        }
        self.runtime
            .insert(clip_name.to_string(), ClipRuntime { image_ids: ids });
        Ok(ops)
    }

    /// One tick of decisions. Deterministic in (tick, layout, scroll).
    pub fn tick(&mut self, tick: u64) -> Result<OpStream, String> {
        let mut stream = OpStream::default();
        if self.scroll == ScrollState::Scrolling {
            // Withdraw placements while scrolling; emit nothing else.
            if !self.placed.is_empty() {
                for (image_id, placement_id) in self.placed.values().map(|v| (v.0, v.1)) {
                    stream.push(Op::DeletePlacement {
                        image_id,
                        placement_id,
                    });
                }
                self.placed.clear();
            }
            return Ok(stream);
        }
        let placements = self.layout.placements_at(
            layout_tick(tick, self.character.travel.tick_ms),
            (self.cfg.cell_px.0 as i64, self.cfg.cell_px.1 as i64),
        );
        for p in &placements {
            let p = self.layout.clamp(p);
            let clip = self
                .clip(&p.clip)
                .ok_or_else(|| format!("layout names unknown clip '{}'", p.clip))?
                .clone();
            if !self.runtime.contains_key(&p.clip) {
                for op in self.transmit_ops(&p.clip)? {
                    stream.push(op);
                }
            }
            let rt = self.runtime.get(&p.clip).unwrap();
            // The clip frame at this stepping tick, at the clip's
            // own rate (D-10): the frame is floor(phase) over the
            // clip's loop — a 100 ms clip advances every 6 ticks, a
            // 30 fps clip every 2, independent of the travel cadence.
            let frame_idx = (clip_phase_frames(&clip, tick).floor() as u64
                % clip.frames.max(1) as u64) as usize;
            let strategy = strategy_for(self.cfg.frontend);
            let (image_id, src_x) = match strategy {
                Strategy::Filmstrip => (rt.image_ids[0], frame_idx as u32 * clip.frame_px.0),
                Strategy::FrameSet | Strategy::SixelFrames => {
                    (rt.image_ids[frame_idx.min(rt.image_ids.len() - 1)], 0)
                }
            };
            let prev = self.placed.get(&p.sprite_id).copied();
            let changed = match prev {
                Some((img, _, row, col, off, fr)) => {
                    img != image_id
                        || row != p.rect.row
                        || col != p.rect.col
                        || off != p.off_px
                        || fr != frame_idx
                }
                None => true,
            };
            if changed || !self.started {
                // A placement that changes image (frame-set strategy)
                // retires the old image's placement first: ghostty
                // keeps the old placement alive otherwise (doubled
                // frames at the first ghostty cage gate, 2026-12-19).
                if let Some((old_img, pid, _, _, _, _)) = prev
                    && old_img != image_id
                {
                    stream.push(Op::DeletePlacement {
                        image_id: old_img,
                        placement_id: pid,
                    });
                }
                stream.push(Op::Place {
                    image_id,
                    placement_id: 1,
                    rect: p.rect,
                    off_px: p.off_px,
                    src_x_px: src_x,
                    src_w_px: clip.frame_px.0,
                    src_h_px: clip.frame_px.1,
                    z: p.z,
                });
                self.placed.insert(
                    p.sprite_id.clone(),
                    (image_id, 1, p.rect.row, p.rect.col, p.off_px, frame_idx),
                );
            }
        }
        self.started = true;
        Ok(stream)
    }

    /// Teardown: exactly one DeleteAll, placements forgotten.
    pub fn stop(&mut self) -> OpStream {
        let mut stream = OpStream::default();
        if !self.placed.is_empty() || !self.runtime.is_empty() {
            stream.push(Op::DeleteAll);
        }
        self.placed.clear();
        self.runtime.clear();
        self.started = false;
        stream
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::CellRect;
    use crate::layout::{AnchorSpec, Layer, Layout, Path, SpriteInstance};
    use crate::model::{Character, Clip};

    fn fixture(frontend: Frontend) -> Engine {
        let mut ch = Character::new("walker");
        for name in ["walk_r", "walk_l"] {
            ch.clips.push(Clip::new(
                name,
                100,
                8,
                &format!("{name}.png"),
                (280, 356),
                vec![],
            ));
        }
        let layout = Layout {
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
                    path: Path::Corridor(crate::model::Travel::default()),
                    clip_right: "walk_r".into(),
                    clip_left: "walk_l".into(),
                }],
            }],
        };
        let mut assets = BTreeMap::new();
        for name in ["walk_r", "walk_l"] {
            assets.insert(
                name.to_string(),
                ClipAssets {
                    strip: vec![7u8; 500_000],
                    frames: (0..8).map(|_| vec![3u8; 60_000]).collect(),
                },
            );
        }
        Engine::new(
            EngineConfig {
                frontend,
                cell_px: (10, 20),
            },
            ch,
            layout,
            assets,
        )
        .unwrap()
    }

    fn run_ticks(e: &mut Engine, n: u64) -> OpStream {
        let mut all = OpStream::default();
        for t in 0..n {
            all.extend(e.tick(t).unwrap());
        }
        all
    }

    #[test]
    fn kitty_twin_run_byte_identical() {
        let a = run_ticks(&mut fixture(Frontend::KittyGraphics), 200);
        let b = run_ticks(&mut fixture(Frontend::KittyGraphics), 200);
        assert_eq!(a.text(), b.text());
        assert_eq!(a.hash(), b.hash());
    }

    #[test]
    fn kitty_transmits_once_then_placement_only() {
        let s = run_ticks(&mut fixture(Frontend::KittyGraphics), 200);
        let transmits = s
            .ops
            .iter()
            .filter(|o| matches!(o, Op::Transmit { .. }))
            .count();
        // two clips (walk_r out, walk_l back) = two filmstrip transmits, total
        assert_eq!(transmits, 2);
        assert_eq!(s.image_bytes(), 1_000_000);
    }

    #[test]
    fn shared_route_filmstrip_units_within_budget() {
        // The shared route rides the filmstrip; the invariant is
        // per transmission UNIT (the backend chunks to the plan),
        // never an oversize single unit.
        let s = run_ticks(&mut fixture(Frontend::KittyGraphics), 50);
        let mut saw_transmit = false;
        for op in &s.ops {
            if let Op::Transmit { bytes, units, .. } = op {
                saw_transmit = true;
                assert!(
                    units
                        .iter()
                        .all(|u| *u <= Frontend::KittyGraphics.max_single_image_bytes())
                );
                assert_eq!(units.iter().sum::<usize>(), *bytes);
            }
        }
        assert!(saw_transmit);
    }

    #[test]
    fn scroll_withdraws_and_settle_replaces() {
        let mut e = fixture(Frontend::KittyGraphics);
        let _ = e.tick(0).unwrap();
        e.set_scroll(ScrollState::Scrolling);
        let s = e.tick(1).unwrap();
        assert!(
            s.ops
                .iter()
                .all(|o| matches!(o, Op::DeletePlacement { .. }))
        );
        e.set_scroll(ScrollState::Settled);
        let s2 = e.tick(2).unwrap();
        assert!(s2.ops.iter().any(|o| matches!(o, Op::Place { .. })));
    }
}
