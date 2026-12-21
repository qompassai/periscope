//! The character model: part rig, palette, outfits, clips — and the frozen
//! export (`sprite-character/1`). Creator output and runtime input are the
//! same artefact: `export()` produces canonical JSON plus a SHA-256 freeze
//! over the document without the freeze block; `verify_freeze` re-derives it.
//!
//! ## Channel mapping (the reduced planar profile)
//!
//! This format is a *reduction* of the two source systems' key spaces,
//! and the reduction is stated here so an importer can be checked
//! against it (EVALUATOR-SPEC D-11):
//!
//! - A Maji_Iki key is (Vector3 pos, Euler3, Vector3 scale). It maps
//!   to the crate key `[dx, dy, rot, scale]` as: pos.x → dx, pos.y →
//!   dy (pos.z is dropped — the crate is planar); Euler z → rot
//!   (a key with non-zero Euler x or y is **un-mappable** and an
//!   importer must reject it); scale.x → scale, only when
//!   scale.x == scale.y (the crate's scale is uniform; unequal x/y
//!   is un-mappable and must be rejected; scale.z is dropped).
//! - An OpenSprite pose is a 21–25 channel vector over named joints.
//!   It maps to this format as one transform track per named part:
//!   channels 0/1 (x/y) → (dx, dy), the rotation channels → rot, the
//!   scale channels → the uniform scale under the same equality
//!   rule, and the cel channel → the stepped `cells` override.
//!   Channels with no planar analogue (z position, x/y rotation,
//!   per-axis scale) are un-mappable under this profile.
//! - The crate's own hierarchy rule differs from both sources and is
//!   stated plainly: forward kinematics propagates a parent's scale
//!   *multiplicatively* down the bind hierarchy (`crate::rig::solve`).
//!   Neither source does this; it is the crate's rule, not theirs.
//!
//! ## The rate pair (EVALUATOR-SPEC §4.1)
//!
//! The evaluator's clocks are deterministic functions of an integer
//! tick count: **stepping at 60 Hz, presentation at 30 Hz** (every
//! second tick is presented). A clip authored at F frames/second has,
//! at tick n, phase_frames = n·F/60. This crate states phase in exact
//! rational form — (n · 50) / (3 · frame_ms) frames when the clip
//! carries no explicit `fps`, n·fps/60 when it does — so every clip
//! rate is freezable under the spec's rational-phase alternative;
//! `frame_ms == 0` and `fps == 0` are rejected. Bake/export sample
//! whole presented frames only; fractional phases exist between them
//! (see `crate::program`).

use crate::json::Json;
use crate::sha::sha256_hex;
use std::collections::BTreeMap;

pub const FORMAT: &str = "sprite-character/1";
/// sprite-character/2 (2026-12-19, the rig-motion cure): adds the
/// bind hierarchy (`Part::parent`) and keyframed part-transform clip
/// layers (`interp: "hermite"` — fractional evaluation with monotone
/// Hermite interpolation of the transform channels, stepped sheet-cell
/// overrides). A character that uses neither exports as /1, byte for
/// byte as before; /2 is emitted only when a v2 feature is present.
/// The evaluator for v2 layers is `crate::rig`.
pub const FORMAT_V2: &str = "sprite-character/2";
/// sprite-character/3 (2026-12-19, the evaluator-conformance cure):
/// adds the EVALUATOR-SPEC surfaces — per-layer sampler selection
/// (`sampler`: "fb-hermite" | "maji-ease") and wrap mode (`wrap`:
/// "loop" | "one-shot" | "open"), per-key ease data (`eases`), clip
/// event tracks (`events`), reaction-programme fields, the face-swing
/// damping stage (`face_damp`, `damp_parts`), the flipY post-pass
/// (`flip_y`), guide channels (`guides`), the boy rig profile
/// (`rig_profile: "maji-boy"` with `boy_step` / `boy_base_scale`),
/// and an explicit clip rate (`fps`). Every v3 field serialises only
/// when non-default, so a character using none of them exports as /1
/// or /2 byte-identically to before. The evaluator is `crate::rig`
/// (single-clip stages) and `crate::program` (the tick programme:
/// events, reaction clips, the 60 Hz stepping clock).
pub const FORMAT_V3: &str = "sprite-character/3";
/// The sprite class discipline: palettes run 48 colours up to the full
/// 256-entry class ceiling. More than 256 is a hard error; fewer than 48
/// is allowed (small props) but reported by `validate` as a note.
pub const PALETTE_MAX: usize = 256;
pub const PALETTE_CLASS_MIN: usize = 48;

#[derive(Debug, Clone, PartialEq)]
pub struct Part {
    pub name: String,
    /// Cell (column, row) of this part within the part sheet.
    pub cell: (i64, i64),
    /// Cell (column, row) the part occupies in the composed character, in
    /// sheet-cell units relative to the character origin.
    pub at: (i64, i64),
    /// Pivot in pixels within the part cell.
    pub pivot: (i64, i64),
    /// Draw order; higher draws later (on top).
    pub z: i64,
    /// Palette index used for this part in creator previews.
    pub color: usize,
    pub visible: bool,
    /// Bind hierarchy (sprite-character/2): the part this part hangs
    /// from. A child's pivot follows its parent's evaluated transform
    /// (forward kinematics over the bind offsets); `None` = root part.
    pub parent: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Outfit {
    pub name: String,
    /// Part names visible in this outfit (empty = all parts).
    pub parts: Vec<String>,
    /// Palette swaps: palette index -> replacement index.
    pub swaps: BTreeMap<usize, usize>,
}

/// One keyed value for one part in one keyframe.
///
/// `Offset` is the sprite-character/1 form: a whole-cell (dx, dy)
/// offset, evaluated stepped (latest key at or before the tick).
/// `Transform` is the sprite-character/2 form: a keyframed part
/// transform in fixed point — `[dx, dy]` in milli-pixels, `rot` in
/// milli-radians, `scale` in milli (1000 = 1.0) — evaluated
/// fractionally by `crate::rig` (monotone Hermite between keys).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PartKey {
    Offset(i64, i64),
    Transform([i64; 4]),
}

/// One keyframe's per-part keyed values, keyed by part name.
pub type KeyMap = BTreeMap<String, PartKey>;

/// One keyframe's per-part sheet-cell overrides, keyed by part name.
pub type CellMap = BTreeMap<String, (i64, i64)>;

#[derive(Debug, Clone, PartialEq)]
pub struct ClipLayer {
    /// "absolute" replaces the base pose offsets; "additive" adds to them
    /// (the estate clip model: absolute + additive layers).
    pub kind: String,
    /// Evaluation mode for `keys`: "step" (the /1 semantics — latest
    /// key at or before the tick, whole-cell offsets) or "hermite"
    /// (/2 — transform channels interpolated fractionally between
    /// keys; see `crate::rig`). The sheet-cell channel (`cells`)
    /// steps under both modes, never interpolates.
    pub interp: String,
    /// Per-part keyed values keyed by part name, per keyframe tick.
    /// Ticks are in the clip's frame units (frame index at the clip's
    /// baked rate); hermite keys are usually sparse against that rate.
    pub keys: Vec<(u64, KeyMap)>,
    /// Stepped sheet-cell overrides, per keyframe tick: part name ->
    /// sheet cell (column, row). The latest entry at or before the
    /// phase wins; overrides from later layers win over earlier ones
    /// (the Maji_Iki A-5 rule: clip UV cells are stepped overrides).
    pub cells: Vec<(u64, CellMap)>,
    /// Sampler family for transform tracks (sprite-character/3):
    /// "fb-hermite" (the Fritsch–Butland monotone Hermite) or
    /// "maji-ease" (the Maji_Iki FROM-key ease family, evaluated
    /// unclamped — authored overshoot is content). One layer never
    /// mixes families. Serialised only when not "fb-hermite".
    pub sampler: String,
    /// Wrap mode for transform tracks (sprite-character/3): "loop"
    /// (periodic), "one-shot" (clamp to the key range, then evaluate
    /// by the looping evaluator — holds both ends), or "open"
    /// (endpoint tangents forced to 0, clamped outside the range —
    /// the OpenSprite `curveValue` form). Serialised only when not
    /// "loop". The cel channel always steps with the looping
    /// fallback regardless of this field.
    pub wrap_mode: String,
    /// Per-key ease data for "maji-ease" layers, per keyframe tick:
    /// part name -> [ease, easeBack] in milli (ease ∈ [0, 1000],
    /// easeBack ∈ [0, 2000]). The ease stored on a key governs the
    /// segment *starting* at that key (FROM-key semantics). A key
    /// with no entry uses the source defaults: ease 1.0, easeBack 0.
    /// Serialised only when non-empty.
    pub eases: Vec<(u64, BTreeMap<String, [i64; 2]>)>,
}

impl ClipLayer {
    pub fn step(kind: &str, keys: Vec<(u64, KeyMap)>) -> Self {
        ClipLayer {
            kind: kind.to_string(),
            interp: "step".to_string(),
            keys,
            cells: Vec::new(),
            sampler: "fb-hermite".to_string(),
            wrap_mode: "loop".to_string(),
            eases: Vec::new(),
        }
    }
    pub fn hermite(kind: &str, keys: Vec<(u64, KeyMap)>) -> Self {
        ClipLayer {
            kind: kind.to_string(),
            interp: "hermite".to_string(),
            keys,
            cells: Vec::new(),
            sampler: "fb-hermite".to_string(),
            wrap_mode: "loop".to_string(),
            eases: Vec::new(),
        }
    }
    /// A hermite layer sampled with the Maji_Iki ease family.
    pub fn maji_ease(kind: &str, keys: Vec<(u64, KeyMap)>) -> Self {
        let mut l = ClipLayer::hermite(kind, keys);
        l.sampler = "maji-ease".to_string();
        l
    }
}

/// One event key on a clip's event track (sprite-character/3,
/// EVALUATOR-SPEC §6). Events fire when the phase interval crossed
/// since the previous tick contains the key's phase, on the key's
/// clock stream; a discontinuity (frame gap, rig out of view)
/// re-bases the registers and fires nothing. The interpreted kind is
/// "clip" (start the reaction clip named by `name`); every other
/// kind is programme data carried verbatim (voice, se, impact, …).
#[derive(Debug, Clone, PartialEq)]
pub struct ClipEvent {
    /// Key position in the clip's frame units (its phase is
    /// tick / frames on the event's clock stream).
    pub tick: u64,
    pub kind: String,
    /// Payload: for kind "clip", the reaction clip's name; otherwise
    /// an opaque label.
    pub name: String,
    /// Clock stream: "female" (the base clip's phase), "boy-vaginal"
    /// or "boy-oral" (the attached boy clip's phase streams).
    /// Serialised only when not "female".
    pub clock: String,
}

/// One guide channel (sprite-character/3, EVALUATOR-SPEC §5 stage 5):
/// an open [time, value] curve over one channel of one part. At
/// evaluation the part's channel value is pulled toward the curve:
/// `out = center + allowance·tanh(error/allowance)`, with the error
/// wrapped for the rotation channel; allowance 0 hard-pins the
/// channel to the curve. A part with no guide on a channel is
/// on-curve by definition (no correction).
#[derive(Debug, Clone, PartialEq)]
pub struct Guide {
    pub part: String,
    /// Channel: 0 = dx, 1 = dy (linear), 2 = rot (wrapped).
    pub channel: u8,
    /// Clamp allowance in the channel's milli-units (milli-pixels
    /// for dx/dy, milli-radians for rot). 0 = hard pin.
    pub allowance_milli: i64,
    /// (time, value) keys: time in milli-frames, value in the
    /// channel's milli-units. Times strictly increasing.
    pub keys: Vec<(i64, i64)>,
}

/// The Maji_Iki boy profile's default counter advance: 2.5 counter
/// units per 60 Hz tick (EVALUATOR-SPEC §4.2).
pub const BOY_STEP_DEFAULT_MILLI: i64 = 2500;
/// The boy profile's default base scale divisor (1.0).
pub const BOY_BASE_SCALE_DEFAULT_MILLI: i64 = 1000;

#[derive(Debug, Clone, PartialEq)]
pub struct Clip {
    pub name: String,
    pub frame_ms: u64,
    pub frames: u32,
    /// Filmstrip image file (frames laid side by side), relative to spec.
    pub strip_file: String,
    pub frame_px: (u32, u32),
    pub layers: Vec<ClipLayer>,
    /// Explicit clip rate in frames/second (sprite-character/3).
    /// When absent the rate derives from `frame_ms` (1000/frame_ms).
    /// Either way the stepping layer states phase in exact rational
    /// form (see the module docs). Serialised only when present.
    pub fps: Option<u32>,
    /// flipY post-pass (sprite-character/3, EVALUATOR-SPEC §5 stage
    /// 6): when set, the root parts' local scale-y is negated *after*
    /// every layer and clip has composed — additive contributions
    /// included. In this crate's planar reduction the negation is
    /// carried as a mirror flag on the root's world transform and
    /// propagates through forward kinematics. Serialised only when
    /// true.
    pub flip_y: bool,
    /// Face-swing damping (sprite-character/3, EVALUATOR-SPEC §5
    /// stage 3): 0..=1000 milli. When > 0, the parts named in
    /// `damp_parts` are blended toward their own phase-0 evaluation
    /// by this factor, after the base (absolute) layers and before
    /// additive layers compose: factor 1000 = the parts sit at their
    /// phase-0 pose at every phase. Serialised only when non-zero.
    pub face_damp_milli: i64,
    /// The parts the damping stage acts on (the Maji_Iki profile
    /// names its three: T_POS, T_FBODYU, T_FHEAD2 — here they are
    /// data, named per clip). Serialised only when non-empty.
    pub damp_parts: Vec<String>,
    /// Rig profile: "generic" (default) or "maji-boy"
    /// (sprite-character/3, EVALUATOR-SPEC §3.5/§3.6 — the
    /// key-count-gated sin_se fallback, the −0.25-period phase
    /// offset, and the truncated channel set). Serialised only when
    /// not "generic".
    pub rig_profile: String,
    /// Boy profile: counter advance per 60 Hz tick, milli-units
    /// (default 2500 = 2.5). Serialised only when non-default.
    pub boy_step_milli: i64,
    /// Boy profile: base scale the keyed positions divide by, milli
    /// (default 1000 = 1.0). Serialised only when non-default.
    pub boy_base_scale_milli: i64,
    /// Event track (sprite-character/3). Serialised only when
    /// non-empty.
    pub events: Vec<ClipEvent>,
    /// Guide channels (sprite-character/3). Serialised only when
    /// non-empty.
    pub guides: Vec<Guide>,
}

impl Clip {
    /// A clip with every sprite-character/3 field at its default.
    pub fn new(
        name: &str,
        frame_ms: u64,
        frames: u32,
        strip_file: &str,
        frame_px: (u32, u32),
        layers: Vec<ClipLayer>,
    ) -> Self {
        Clip {
            name: name.to_string(),
            frame_ms,
            frames,
            strip_file: strip_file.to_string(),
            frame_px,
            layers,
            fps: None,
            flip_y: false,
            face_damp_milli: 0,
            damp_parts: Vec::new(),
            rig_profile: "generic".to_string(),
            boy_step_milli: BOY_STEP_DEFAULT_MILLI,
            boy_base_scale_milli: BOY_BASE_SCALE_DEFAULT_MILLI,
            events: Vec::new(),
            guides: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Travel {
    pub tick_ms: u64,
    /// Speed, with `every_n_ticks`: that many cells per that many
    /// ticks, evaluated in pixel space by the layout (since the
    /// stutter-motion cure, 2026-12-19 — it was previously a whole-
    /// cell step count, which made travel a staircase). The document
    /// form is unchanged; only the evaluation is.
    pub cells_per_tick: i64,
    pub every_n_ticks: u64,
    pub corridor_cols: i64,
    pub start_offset: i64,
}

impl Default for Travel {
    fn default() -> Self {
        Travel {
            tick_ms: 100,
            cells_per_tick: 1,
            every_n_ticks: 2,
            corridor_cols: 40,
            start_offset: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Character {
    pub name: String,
    pub canvas_px: (u32, u32),
    pub sheet_file: String,
    pub cell_px: (u32, u32),
    pub sheet_cols: u32,
    pub palette: Vec<[u8; 3]>,
    pub parts: Vec<Part>,
    pub outfits: Vec<Outfit>,
    pub clips: Vec<Clip>,
    pub travel: Travel,
}

impl Character {
    pub fn new(name: &str) -> Self {
        Character {
            name: name.to_string(),
            canvas_px: (280, 356),
            sheet_file: "sheet.png".to_string(),
            cell_px: (64, 64),
            sheet_cols: 8,
            palette: default_palette(),
            parts: Vec::new(),
            outfits: vec![Outfit {
                name: "default".into(),
                parts: Vec::new(),
                swaps: BTreeMap::new(),
            }],
            clips: Vec::new(),
            travel: Travel::default(),
        }
    }

    pub fn part(&self, name: &str) -> Option<&Part> {
        self.parts.iter().find(|p| p.name == name)
    }

    /// True when the character uses any sprite-character/2 feature
    /// (bind hierarchy, hermite layers, cell overrides). Only then
    /// does the export carry the /2 format string; a /1 character
    /// exports byte-identically to before.
    pub fn uses_v2(&self) -> bool {
        self.parts.iter().any(|p| p.parent.is_some())
            || self.clips.iter().any(|c| {
                c.layers
                    .iter()
                    .any(|l| l.interp == "hermite" || !l.cells.is_empty())
            })
    }

    /// True when the character uses any sprite-character/3 feature.
    /// Only then does the export carry the /3 format string; every
    /// v3 field serialises only when non-default, so a character
    /// using none of them exports byte-identically as /1 or /2.
    pub fn uses_v3(&self) -> bool {
        self.clips.iter().any(|c| {
            c.fps.is_some()
                || c.flip_y
                || c.face_damp_milli != 0
                || !c.damp_parts.is_empty()
                || c.rig_profile != "generic"
                || c.boy_step_milli != BOY_STEP_DEFAULT_MILLI
                || c.boy_base_scale_milli != BOY_BASE_SCALE_DEFAULT_MILLI
                || !c.events.is_empty()
                || !c.guides.is_empty()
                || c.layers.iter().any(|l| {
                    l.sampler != "fb-hermite" || l.wrap_mode != "loop" || !l.eases.is_empty()
                })
        })
    }

    /// Validation with the class discipline. Errors are hard failures;
    /// notes are advisory (returned alongside an Ok).
    pub fn validate(&self) -> Result<Vec<String>, Vec<String>> {
        let mut errors = Vec::new();
        let mut notes = Vec::new();
        if self.palette.len() > PALETTE_MAX {
            errors.push(format!(
                "palette has {} entries; the class ceiling is {PALETTE_MAX}",
                self.palette.len()
            ));
        }
        if self.palette.len() < PALETTE_CLASS_MIN {
            notes.push(format!(
                "palette has {} entries; the class floor is {PALETTE_CLASS_MIN} (small-prop exception)",
                self.palette.len()
            ));
        }
        let mut names = std::collections::BTreeSet::new();
        for p in &self.parts {
            if !names.insert(&p.name) {
                errors.push(format!("duplicate part name '{}'", p.name));
            }
            if p.color >= self.palette.len() {
                errors.push(format!(
                    "part '{}' color index {} outside palette",
                    p.name, p.color
                ));
            }
        }
        for o in &self.outfits {
            for n in &o.parts {
                if self.part(n).is_none() {
                    errors.push(format!("outfit '{}' names unknown part '{n}'", o.name));
                }
            }
            for (from, to) in &o.swaps {
                if *from >= self.palette.len() || *to >= self.palette.len() {
                    errors.push(format!(
                        "outfit '{}' swap {from}->{to} outside palette",
                        o.name
                    ));
                }
            }
        }
        for p in &self.parts {
            if let Some(parent) = &p.parent {
                if self.part(parent).is_none() {
                    errors.push(format!("part '{}' names unknown parent '{parent}'", p.name));
                }
                if parent == &p.name {
                    errors.push(format!("part '{}' is its own parent", p.name));
                }
            }
        }
        // The bind hierarchy must be acyclic: walk each part's
        // ancestor chain; a repeat means a cycle.
        for p in &self.parts {
            let mut seen = std::collections::BTreeSet::new();
            let mut cur = p;
            while let Some(parent) = &cur.parent {
                if !seen.insert(parent.clone()) {
                    errors.push(format!(
                        "part '{}' has a cyclic bind hierarchy at '{parent}'",
                        p.name
                    ));
                    break;
                }
                match self.part(parent) {
                    Some(next) => cur = next,
                    None => break,
                }
            }
        }
        for c in &self.clips {
            if c.frames == 0 {
                errors.push(format!("clip '{}' has zero frames", c.name));
            }
            if c.frame_ms == 0 {
                errors.push(format!(
                    "clip '{}' has frame_ms 0; the stepping layer divides by it",
                    c.name
                ));
            }
            if let Some(fps) = c.fps
                && fps == 0
            {
                errors.push(format!("clip '{}' has fps 0", c.name));
            }
            if !(0..=1000).contains(&c.face_damp_milli) {
                errors.push(format!(
                    "clip '{}' face_damp {} outside 0..=1000 milli",
                    c.name, c.face_damp_milli
                ));
            }
            for n in &c.damp_parts {
                if self.part(n).is_none() {
                    errors.push(format!(
                        "clip '{}' damp part names unknown part '{n}'",
                        c.name
                    ));
                }
            }
            if c.rig_profile != "generic" && c.rig_profile != "maji-boy" {
                errors.push(format!(
                    "clip '{}' rig_profile '{}' is not generic|maji-boy",
                    c.name, c.rig_profile
                ));
            }
            if c.boy_step_milli <= 0 {
                errors.push(format!("clip '{}' boy_step must be positive", c.name));
            }
            if c.boy_base_scale_milli <= 0 {
                errors.push(format!("clip '{}' boy_base_scale must be positive", c.name));
            }
            for ev in &c.events {
                if ev.clock != "female" && ev.clock != "boy-vaginal" && ev.clock != "boy-oral" {
                    errors.push(format!(
                        "clip '{}' event clock '{}' is not female|boy-vaginal|boy-oral",
                        c.name, ev.clock
                    ));
                }
                if ev.clock == "female" && ev.tick >= c.frames as u64 {
                    // Female-clock keys are phases of this clip. (Boy-
                    // clock keys are phases of the attached boy clip,
                    // whose length this clip cannot know; the player
                    // resolves them against the boy clip at runtime.)
                    errors.push(format!(
                        "clip '{}' event tick {} outside the clip's {} frames",
                        c.name, ev.tick, c.frames
                    ));
                }
                if ev.kind == "clip" {
                    match self.clips.iter().find(|r| r.name == ev.name) {
                        None => errors.push(format!(
                            "clip '{}' clip-event names unknown clip '{}'",
                            c.name, ev.name
                        )),
                        Some(r) if r.layers.iter().any(|l| l.kind != "additive") => {
                            errors.push(format!(
                                "clip '{}' clip-event target '{}' has a non-additive layer; reaction clips compose additively",
                                c.name, ev.name
                            ))
                        }
                        _ => {}
                    }
                }
            }
            for g in &c.guides {
                if self.part(&g.part).is_none() {
                    errors.push(format!(
                        "clip '{}' guide names unknown part '{}'",
                        c.name, g.part
                    ));
                }
                if g.channel > 2 {
                    errors.push(format!(
                        "clip '{}' guide channel {} is not 0(dx)|1(dy)|2(rot)",
                        c.name, g.channel
                    ));
                }
                if g.allowance_milli < 0 {
                    errors.push(format!("clip '{}' guide allowance is negative", c.name));
                }
                if g.keys.is_empty() {
                    errors.push(format!(
                        "clip '{}' guide on '{}' has no keys",
                        c.name, g.part
                    ));
                }
                for w in g.keys.windows(2) {
                    if w[1].0 <= w[0].0 {
                        errors.push(format!(
                            "clip '{}' guide on '{}' has duplicate or unsorted key times",
                            c.name, g.part
                        ));
                    }
                }
            }
            for layer in &c.layers {
                if layer.kind != "absolute" && layer.kind != "additive" {
                    errors.push(format!(
                        "clip '{}' layer kind '{}' is not absolute|additive",
                        c.name, layer.kind
                    ));
                }
                if layer.interp != "step" && layer.interp != "hermite" {
                    errors.push(format!(
                        "clip '{}' layer interp '{}' is not step|hermite",
                        c.name, layer.interp
                    ));
                }
                if layer.sampler != "fb-hermite" && layer.sampler != "maji-ease" {
                    errors.push(format!(
                        "clip '{}' layer sampler '{}' is not fb-hermite|maji-ease",
                        c.name, layer.sampler
                    ));
                }
                if layer.wrap_mode != "loop"
                    && layer.wrap_mode != "one-shot"
                    && layer.wrap_mode != "open"
                {
                    errors.push(format!(
                        "clip '{}' layer wrap '{}' is not loop|one-shot|open",
                        c.name, layer.wrap_mode
                    ));
                }
                if layer.interp == "step"
                    && (layer.sampler != "fb-hermite"
                        || layer.wrap_mode != "loop"
                        || !layer.eases.is_empty())
                {
                    errors.push(format!(
                        "clip '{}' step layer carries sampler/wrap/ease data; those belong to hermite layers",
                        c.name
                    ));
                }
                // Ease data: ticks must be key ticks of the layer,
                // parts must exist, values in the source ranges
                // (ease [0,1], easeBack [0,2], in milli).
                for (tick, parts) in &layer.eases {
                    if !layer.keys.iter().any(|(kt, _)| kt == tick) {
                        errors.push(format!(
                            "clip '{}' ease tick {tick} is not a key tick of its layer",
                            c.name
                        ));
                    }
                    for (n, e) in parts {
                        if self.part(n).is_none() {
                            errors.push(format!("clip '{}' ease names unknown part '{n}'", c.name));
                        }
                        if !(0..=1000).contains(&e[0]) || !(0..=2000).contains(&e[1]) {
                            errors.push(format!(
                                "clip '{}' ease for '{n}' [{}, {}] outside ease 0..=1000 / easeBack 0..=2000 milli",
                                c.name, e[0], e[1]
                            ));
                        }
                    }
                }
                if layer.interp == "hermite" {
                    // Hermite tracks are sampled as a function: key
                    // ticks must be strictly increasing. A keyed scale
                    // in an *absolute* layer is a pose value and must
                    // stay positive (a zero or negative scale has no
                    // rasterisable meaning); in an *additive* layer
                    // the scale key is a deviation authored around 0
                    // (the Maji_Iki form — EVALUATOR-SPEC D-02), so
                    // zero and negative deviations are legitimate.
                    // The maji-ease sampler is unclamped at evaluation
                    // time regardless: overshoot past a key is
                    // authored content, not a validation concern.
                    for w in layer.keys.windows(2) {
                        if w[1].0 <= w[0].0 {
                            errors.push(format!(
                                "clip '{}' hermite layer has duplicate or unsorted key ticks {} then {}",
                                c.name, w[0].0, w[1].0
                            ));
                        }
                    }
                    for w in layer.cells.windows(2) {
                        if w[1].0 <= w[0].0 {
                            errors.push(format!(
                                "clip '{}' layer has duplicate or unsorted cell ticks {} then {}",
                                c.name, w[0].0, w[1].0
                            ));
                        }
                    }
                    for (_, keys) in &layer.keys {
                        for (n, v) in keys {
                            match v {
                                PartKey::Transform(t) if t[3] <= 0 && layer.kind == "absolute" => {
                                    errors.push(format!(
                                        "clip '{}' key for '{n}' has non-positive scale {}",
                                        c.name, t[3]
                                    ));
                                }
                                PartKey::Offset(..) => {
                                    errors.push(format!(
                                        "clip '{}' hermite layer keys '{n}' with a whole-cell offset; hermite layers key transforms",
                                        c.name
                                    ));
                                }
                                _ => {}
                            }
                        }
                    }
                } else {
                    for (_, keys) in &layer.keys {
                        for (n, v) in keys {
                            if matches!(v, PartKey::Transform(_)) {
                                errors.push(format!(
                                    "clip '{}' step layer keys '{n}' with a transform; transforms belong to hermite layers",
                                    c.name
                                ));
                            }
                        }
                    }
                }
                for (_, keys) in &layer.keys {
                    for n in keys.keys() {
                        if self.part(n).is_none() {
                            errors.push(format!("clip '{}' key names unknown part '{n}'", c.name));
                        }
                    }
                }
                for (_, cells) in &layer.cells {
                    for n in cells.keys() {
                        if self.part(n).is_none() {
                            errors.push(format!(
                                "clip '{}' cell override names unknown part '{n}'",
                                c.name
                            ));
                        }
                    }
                }
            }
        }
        if errors.is_empty() {
            Ok(notes)
        } else {
            Err(errors)
        }
    }

    fn to_json(&self) -> Json {
        let mut root = BTreeMap::new();
        root.insert(
            "format".into(),
            Json::Str(
                if self.uses_v3() {
                    FORMAT_V3
                } else if self.uses_v2() {
                    FORMAT_V2
                } else {
                    FORMAT
                }
                .into(),
            ),
        );
        root.insert("name".into(), Json::Str(self.name.clone()));
        root.insert(
            "canvas_px".into(),
            Json::Arr(vec![
                Json::Int(self.canvas_px.0 as i64),
                Json::Int(self.canvas_px.1 as i64),
            ]),
        );
        let mut sheet = BTreeMap::new();
        sheet.insert("file".into(), Json::Str(self.sheet_file.clone()));
        sheet.insert(
            "cell_px".into(),
            Json::Arr(vec![
                Json::Int(self.cell_px.0 as i64),
                Json::Int(self.cell_px.1 as i64),
            ]),
        );
        sheet.insert("cols".into(), Json::Int(self.sheet_cols as i64));
        root.insert("sheet".into(), Json::Obj(sheet));
        root.insert(
            "palette".into(),
            Json::Arr(
                self.palette
                    .iter()
                    .map(|c| {
                        Json::Arr(vec![
                            Json::Int(c[0] as i64),
                            Json::Int(c[1] as i64),
                            Json::Int(c[2] as i64),
                        ])
                    })
                    .collect(),
            ),
        );
        root.insert(
            "parts".into(),
            Json::Arr(
                self.parts
                    .iter()
                    .map(|p| {
                        let mut m = BTreeMap::new();
                        m.insert("name".into(), Json::Str(p.name.clone()));
                        m.insert(
                            "cell".into(),
                            Json::Arr(vec![Json::Int(p.cell.0), Json::Int(p.cell.1)]),
                        );
                        m.insert(
                            "at".into(),
                            Json::Arr(vec![Json::Int(p.at.0), Json::Int(p.at.1)]),
                        );
                        m.insert(
                            "pivot".into(),
                            Json::Arr(vec![Json::Int(p.pivot.0), Json::Int(p.pivot.1)]),
                        );
                        m.insert("z".into(), Json::Int(p.z));
                        m.insert("color".into(), Json::Int(p.color as i64));
                        m.insert("visible".into(), Json::Bool(p.visible));
                        if let Some(parent) = &p.parent {
                            m.insert("parent".into(), Json::Str(parent.clone()));
                        }
                        Json::Obj(m)
                    })
                    .collect(),
            ),
        );
        root.insert(
            "outfits".into(),
            Json::Arr(
                self.outfits
                    .iter()
                    .map(|o| {
                        let mut m = BTreeMap::new();
                        m.insert("name".into(), Json::Str(o.name.clone()));
                        m.insert(
                            "parts".into(),
                            Json::Arr(o.parts.iter().map(|n| Json::Str(n.clone())).collect()),
                        );
                        let mut swaps = BTreeMap::new();
                        for (k, v) in &o.swaps {
                            swaps.insert(k.to_string(), Json::Int(*v as i64));
                        }
                        m.insert("swaps".into(), Json::Obj(swaps));
                        Json::Obj(m)
                    })
                    .collect(),
            ),
        );
        root.insert(
            "clips".into(),
            Json::Arr(
                self.clips
                    .iter()
                    .map(|c| {
                        let mut m = BTreeMap::new();
                        m.insert("name".into(), Json::Str(c.name.clone()));
                        m.insert("frame_ms".into(), Json::Int(c.frame_ms as i64));
                        m.insert("frames".into(), Json::Int(c.frames as i64));
                        m.insert("strip_file".into(), Json::Str(c.strip_file.clone()));
                        m.insert(
                            "frame_px".into(),
                            Json::Arr(vec![
                                Json::Int(c.frame_px.0 as i64),
                                Json::Int(c.frame_px.1 as i64),
                            ]),
                        );
                        if let Some(fps) = c.fps {
                            m.insert("fps".into(), Json::Int(fps as i64));
                        }
                        if c.flip_y {
                            m.insert("flip_y".into(), Json::Bool(true));
                        }
                        if c.face_damp_milli != 0 {
                            m.insert("face_damp".into(), Json::Int(c.face_damp_milli));
                        }
                        if !c.damp_parts.is_empty() {
                            m.insert(
                                "damp_parts".into(),
                                Json::Arr(
                                    c.damp_parts.iter().map(|n| Json::Str(n.clone())).collect(),
                                ),
                            );
                        }
                        if c.rig_profile != "generic" {
                            m.insert("rig_profile".into(), Json::Str(c.rig_profile.clone()));
                        }
                        if c.boy_step_milli != BOY_STEP_DEFAULT_MILLI {
                            m.insert("boy_step".into(), Json::Int(c.boy_step_milli));
                        }
                        if c.boy_base_scale_milli != BOY_BASE_SCALE_DEFAULT_MILLI {
                            m.insert("boy_base_scale".into(), Json::Int(c.boy_base_scale_milli));
                        }
                        if !c.events.is_empty() {
                            m.insert(
                                "events".into(),
                                Json::Arr(
                                    c.events
                                        .iter()
                                        .map(|ev| {
                                            let mut em = BTreeMap::new();
                                            em.insert("tick".into(), Json::Int(ev.tick as i64));
                                            em.insert("kind".into(), Json::Str(ev.kind.clone()));
                                            em.insert("name".into(), Json::Str(ev.name.clone()));
                                            if ev.clock != "female" {
                                                em.insert(
                                                    "clock".into(),
                                                    Json::Str(ev.clock.clone()),
                                                );
                                            }
                                            Json::Obj(em)
                                        })
                                        .collect(),
                                ),
                            );
                        }
                        if !c.guides.is_empty() {
                            m.insert(
                                "guides".into(),
                                Json::Arr(
                                    c.guides
                                        .iter()
                                        .map(|g| {
                                            let mut gm = BTreeMap::new();
                                            gm.insert("part".into(), Json::Str(g.part.clone()));
                                            gm.insert(
                                                "channel".into(),
                                                Json::Int(g.channel as i64),
                                            );
                                            gm.insert(
                                                "allowance".into(),
                                                Json::Int(g.allowance_milli),
                                            );
                                            gm.insert(
                                                "keys".into(),
                                                Json::Arr(
                                                    g.keys
                                                        .iter()
                                                        .map(|(t, v)| {
                                                            Json::Arr(vec![
                                                                Json::Int(*t),
                                                                Json::Int(*v),
                                                            ])
                                                        })
                                                        .collect(),
                                                ),
                                            );
                                            Json::Obj(gm)
                                        })
                                        .collect(),
                                ),
                            );
                        }
                        m.insert(
                            "layers".into(),
                            Json::Arr(
                                c.layers
                                    .iter()
                                    .map(|l| {
                                        let mut lm = BTreeMap::new();
                                        lm.insert("kind".into(), Json::Str(l.kind.clone()));
                                        if l.interp != "step" {
                                            lm.insert("interp".into(), Json::Str(l.interp.clone()));
                                        }
                                        if l.sampler != "fb-hermite" {
                                            lm.insert(
                                                "sampler".into(),
                                                Json::Str(l.sampler.clone()),
                                            );
                                        }
                                        if l.wrap_mode != "loop" {
                                            lm.insert(
                                                "wrap".into(),
                                                Json::Str(l.wrap_mode.clone()),
                                            );
                                        }
                                        lm.insert(
                                            "keys".into(),
                                            Json::Arr(
                                                l.keys
                                                    .iter()
                                                    .map(|(tick, parts)| {
                                                        let mut km = BTreeMap::new();
                                                        km.insert(
                                                            "tick".into(),
                                                            Json::Int(*tick as i64),
                                                        );
                                                        let mut pm = BTreeMap::new();
                                                        for (n, v) in parts {
                                                            let arr = match v {
                                                                PartKey::Offset(dx, dy) => {
                                                                    vec![
                                                                        Json::Int(*dx),
                                                                        Json::Int(*dy),
                                                                    ]
                                                                }
                                                                PartKey::Transform(t) => t
                                                                    .iter()
                                                                    .map(|x| Json::Int(*x))
                                                                    .collect(),
                                                            };
                                                            pm.insert(n.clone(), Json::Arr(arr));
                                                        }
                                                        km.insert("parts".into(), Json::Obj(pm));
                                                        Json::Obj(km)
                                                    })
                                                    .collect(),
                                            ),
                                        );
                                        if !l.eases.is_empty() {
                                            lm.insert(
                                                "eases".into(),
                                                Json::Arr(
                                                    l.eases
                                                        .iter()
                                                        .map(|(tick, parts)| {
                                                            let mut km = BTreeMap::new();
                                                            km.insert(
                                                                "tick".into(),
                                                                Json::Int(*tick as i64),
                                                            );
                                                            let mut pm = BTreeMap::new();
                                                            for (n, e) in parts {
                                                                pm.insert(
                                                                    n.clone(),
                                                                    Json::Arr(vec![
                                                                        Json::Int(e[0]),
                                                                        Json::Int(e[1]),
                                                                    ]),
                                                                );
                                                            }
                                                            km.insert(
                                                                "parts".into(),
                                                                Json::Obj(pm),
                                                            );
                                                            Json::Obj(km)
                                                        })
                                                        .collect(),
                                                ),
                                            );
                                        }
                                        if !l.cells.is_empty() {
                                            lm.insert(
                                                "cells".into(),
                                                Json::Arr(
                                                    l.cells
                                                        .iter()
                                                        .map(|(tick, cells)| {
                                                            let mut km = BTreeMap::new();
                                                            km.insert(
                                                                "tick".into(),
                                                                Json::Int(*tick as i64),
                                                            );
                                                            let mut pm = BTreeMap::new();
                                                            for (n, (cx, cy)) in cells {
                                                                pm.insert(
                                                                    n.clone(),
                                                                    Json::Arr(vec![
                                                                        Json::Int(*cx),
                                                                        Json::Int(*cy),
                                                                    ]),
                                                                );
                                                            }
                                                            km.insert(
                                                                "parts".into(),
                                                                Json::Obj(pm),
                                                            );
                                                            Json::Obj(km)
                                                        })
                                                        .collect(),
                                                ),
                                            );
                                        }
                                        Json::Obj(lm)
                                    })
                                    .collect(),
                            ),
                        );
                        Json::Obj(m)
                    })
                    .collect(),
            ),
        );
        let mut travel = BTreeMap::new();
        travel.insert("tick_ms".into(), Json::Int(self.travel.tick_ms as i64));
        travel.insert(
            "cells_per_tick".into(),
            Json::Int(self.travel.cells_per_tick),
        );
        travel.insert(
            "every_n_ticks".into(),
            Json::Int(self.travel.every_n_ticks as i64),
        );
        travel.insert("corridor_cols".into(), Json::Int(self.travel.corridor_cols));
        travel.insert("start_offset".into(), Json::Int(self.travel.start_offset));
        root.insert("travel".into(), Json::Obj(travel));
        Json::Obj(root)
    }

    /// The frozen export: canonical JSON with a `freeze.sha256` over the
    /// canonical form of the same document without the freeze block.
    pub fn export(&self) -> String {
        let doc = self.to_json();
        let hash = sha256_hex(doc.canonical().as_bytes());
        let mut with_freeze = doc.as_obj().cloned().unwrap_or_default();
        let mut freeze = BTreeMap::new();
        freeze.insert("sha256".into(), Json::Str(hash));
        with_freeze.insert("freeze".into(), Json::Obj(freeze));
        Json::Obj(with_freeze).canonical()
    }

    /// Also export a `sprite-clip/1` document for the surface driver
    /// (primo `sprite-surface`): clips + travel + canvas only — the seam
    /// between this crate (authoring + layout) and the surface (playback).
    pub fn export_clip_spec(&self) -> String {
        let mut root = BTreeMap::new();
        root.insert("format".into(), Json::Str("sprite-clip/1".into()));
        root.insert("name".into(), Json::Str(self.name.clone()));
        root.insert(
            "canvas_px".into(),
            Json::Arr(vec![
                Json::Int(self.canvas_px.0 as i64),
                Json::Int(self.canvas_px.1 as i64),
            ]),
        );
        root.insert(
            "clips".into(),
            Json::Arr(
                self.clips
                    .iter()
                    .map(|c| {
                        let mut m = BTreeMap::new();
                        m.insert("name".into(), Json::Str(c.name.clone()));
                        m.insert(
                            "frames".into(),
                            Json::Arr(
                                (0..c.frames)
                                    .map(|i| {
                                        let mut f = BTreeMap::new();
                                        f.insert(
                                            "file".into(),
                                            Json::Str(format!("{}_f{i}.png", c.name)),
                                        );
                                        f.insert("ms".into(), Json::Int(c.frame_ms as i64));
                                        Json::Obj(f)
                                    })
                                    .collect(),
                            ),
                        );
                        Json::Obj(m)
                    })
                    .collect(),
            ),
        );
        let mut travel = BTreeMap::new();
        travel.insert("tick_ms".into(), Json::Int(self.travel.tick_ms as i64));
        travel.insert(
            "cells_per_tick".into(),
            Json::Int(self.travel.cells_per_tick),
        );
        travel.insert(
            "every_n_ticks".into(),
            Json::Int(self.travel.every_n_ticks as i64),
        );
        travel.insert("corridor_cols".into(), Json::Int(self.travel.corridor_cols));
        travel.insert("start_offset".into(), Json::Int(self.travel.start_offset));
        root.insert("travel".into(), Json::Obj(travel));
        let doc = Json::Obj(root);
        let hash = sha256_hex(doc.canonical().as_bytes());
        let mut with_freeze = doc.as_obj().cloned().unwrap_or_default();
        let mut freeze = BTreeMap::new();
        freeze.insert("sha256".into(), Json::Str(hash));
        with_freeze.insert("freeze".into(), Json::Obj(freeze));
        Json::Obj(with_freeze).canonical()
    }

    pub fn from_json(doc: &Json) -> Result<Character, String> {
        match doc.get("format").and_then(Json::as_str) {
            Some(f) if f == FORMAT || f == FORMAT_V2 || f == FORMAT_V3 => {}
            _ => {
                return Err(format!(
                    "expected format {FORMAT}, {FORMAT_V2} or {FORMAT_V3}"
                ));
            }
        }
        let mut ch = Character::new(doc.get("name").and_then(Json::as_str).unwrap_or("unnamed"));
        if let Some(c) = doc.get("canvas_px").and_then(Json::as_arr)
            && c.len() == 2
        {
            ch.canvas_px = (
                c[0].as_int().unwrap_or(0) as u32,
                c[1].as_int().unwrap_or(0) as u32,
            );
        }
        if let Some(sheet) = doc.get("sheet") {
            ch.sheet_file = sheet
                .get("file")
                .and_then(Json::as_str)
                .unwrap_or("sheet.png")
                .to_string();
            if let Some(c) = sheet.get("cell_px").and_then(Json::as_arr)
                && c.len() == 2
            {
                ch.cell_px = (
                    c[0].as_int().unwrap_or(64) as u32,
                    c[1].as_int().unwrap_or(64) as u32,
                );
            }
            ch.sheet_cols = sheet.get("cols").and_then(Json::as_int).unwrap_or(8) as u32;
        }
        if let Some(pal) = doc.get("palette").and_then(Json::as_arr) {
            ch.palette = pal
                .iter()
                .filter_map(|c| {
                    let a = c.as_arr()?;
                    if a.len() == 3 {
                        Some([
                            a[0].as_int()? as u8,
                            a[1].as_int()? as u8,
                            a[2].as_int()? as u8,
                        ])
                    } else {
                        None
                    }
                })
                .collect();
        }
        if let Some(parts) = doc.get("parts").and_then(Json::as_arr) {
            ch.parts = parts
                .iter()
                .filter_map(|p| {
                    let pair = |k: &str| -> (i64, i64) {
                        let a = p.get(k).and_then(Json::as_arr);
                        match a {
                            Some(a) if a.len() == 2 => {
                                (a[0].as_int().unwrap_or(0), a[1].as_int().unwrap_or(0))
                            }
                            _ => (0, 0),
                        }
                    };
                    Some(Part {
                        name: p.get("name")?.as_str()?.to_string(),
                        cell: pair("cell"),
                        at: pair("at"),
                        pivot: pair("pivot"),
                        z: p.get("z").and_then(Json::as_int).unwrap_or(0),
                        color: p.get("color").and_then(Json::as_int).unwrap_or(0) as usize,
                        visible: matches!(p.get("visible"), Some(Json::Bool(true)) | None),
                        parent: p.get("parent").and_then(Json::as_str).map(str::to_string),
                    })
                })
                .collect();
        }
        if let Some(outfits) = doc.get("outfits").and_then(Json::as_arr) {
            ch.outfits = outfits
                .iter()
                .filter_map(|o| {
                    let mut swaps = BTreeMap::new();
                    if let Some(s) = o.get("swaps").and_then(Json::as_obj) {
                        for (k, v) in s {
                            if let (Ok(k), Some(v)) = (k.parse::<usize>(), v.as_int()) {
                                swaps.insert(k, v as usize);
                            }
                        }
                    }
                    Some(Outfit {
                        name: o.get("name")?.as_str()?.to_string(),
                        parts: o
                            .get("parts")
                            .and_then(Json::as_arr)
                            .map(|a| {
                                a.iter()
                                    .filter_map(|n| n.as_str().map(str::to_string))
                                    .collect()
                            })
                            .unwrap_or_default(),
                        swaps,
                    })
                })
                .collect();
        }
        if let Some(clips) = doc.get("clips").and_then(Json::as_arr) {
            ch.clips = clips
                .iter()
                .filter_map(|c| {
                    let fp = c.get("frame_px").and_then(Json::as_arr);
                    let layers = c
                        .get("layers")
                        .and_then(Json::as_arr)
                        .map(|ls| {
                            ls.iter()
                                .filter_map(|l| {
                                    let interp = l
                                        .get("interp")
                                        .and_then(Json::as_str)
                                        .unwrap_or("step")
                                        .to_string();
                                    let parse_keymap =
                                        |k: &Json| -> Option<BTreeMap<String, PartKey>> {
                                            let mut parts = BTreeMap::new();
                                            if let Some(pm) = k.get("parts").and_then(Json::as_obj)
                                            {
                                                for (n, v) in pm {
                                                    let a = v.as_arr()?;
                                                    let ints: Vec<i64> = a
                                                        .iter()
                                                        .map(|x| x.as_int().unwrap_or(0))
                                                        .collect();
                                                    let pk = if interp == "hermite" {
                                                        // [dx, dy] milli-px, rot
                                                        // milli-rad, scale milli;
                                                        // trailing fields default
                                                        // to 0 / 0 / 1000.
                                                        if !(2..=4).contains(&ints.len()) {
                                                            return None;
                                                        }
                                                        PartKey::Transform([
                                                            ints[0],
                                                            ints[1],
                                                            ints.get(2).copied().unwrap_or(0),
                                                            ints.get(3).copied().unwrap_or(1000),
                                                        ])
                                                    } else {
                                                        if ints.len() != 2 {
                                                            return None;
                                                        }
                                                        PartKey::Offset(ints[0], ints[1])
                                                    };
                                                    parts.insert(n.clone(), pk);
                                                }
                                            }
                                            Some(parts)
                                        };
                                    let keys = l
                                        .get("keys")
                                        .and_then(Json::as_arr)
                                        .map(|ks| {
                                            ks.iter()
                                                .filter_map(|k| {
                                                    let tick = k.get("tick")?.as_int()? as u64;
                                                    Some((tick, parse_keymap(k)?))
                                                })
                                                .collect()
                                        })
                                        .unwrap_or_default();
                                    let cells = l
                                        .get("cells")
                                        .and_then(Json::as_arr)
                                        .map(|ks| {
                                            ks.iter()
                                                .filter_map(|k| {
                                                    let tick = k.get("tick")?.as_int()? as u64;
                                                    let mut parts = BTreeMap::new();
                                                    if let Some(pm) =
                                                        k.get("parts").and_then(Json::as_obj)
                                                    {
                                                        for (n, v) in pm {
                                                            if let Some(a) = v.as_arr()
                                                                && a.len() == 2
                                                            {
                                                                parts.insert(
                                                                    n.clone(),
                                                                    (
                                                                        a[0].as_int().unwrap_or(0),
                                                                        a[1].as_int().unwrap_or(0),
                                                                    ),
                                                                );
                                                            }
                                                        }
                                                    }
                                                    Some((tick, parts))
                                                })
                                                .collect()
                                        })
                                        .unwrap_or_default();
                                    let eases = l
                                        .get("eases")
                                        .and_then(Json::as_arr)
                                        .map(|ks| {
                                            ks.iter()
                                                .filter_map(|k| {
                                                    let tick = k.get("tick")?.as_int()? as u64;
                                                    let mut parts = BTreeMap::new();
                                                    if let Some(pm) =
                                                        k.get("parts").and_then(Json::as_obj)
                                                    {
                                                        for (n, v) in pm {
                                                            if let Some(a) = v.as_arr()
                                                                && a.len() == 2
                                                            {
                                                                parts.insert(
                                                                    n.clone(),
                                                                    [
                                                                        a[0].as_int().unwrap_or(0),
                                                                        a[1].as_int().unwrap_or(0),
                                                                    ],
                                                                );
                                                            }
                                                        }
                                                    }
                                                    Some((tick, parts))
                                                })
                                                .collect()
                                        })
                                        .unwrap_or_default();
                                    Some(ClipLayer {
                                        kind: l.get("kind")?.as_str()?.to_string(),
                                        interp,
                                        keys,
                                        cells,
                                        sampler: l
                                            .get("sampler")
                                            .and_then(Json::as_str)
                                            .unwrap_or("fb-hermite")
                                            .to_string(),
                                        wrap_mode: l
                                            .get("wrap")
                                            .and_then(Json::as_str)
                                            .unwrap_or("loop")
                                            .to_string(),
                                        eases,
                                    })
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    let mut clip = Clip::new(
                        c.get("name")?.as_str()?,
                        c.get("frame_ms").and_then(Json::as_int).unwrap_or(100) as u64,
                        c.get("frames").and_then(Json::as_int).unwrap_or(1) as u32,
                        c.get("strip_file").and_then(Json::as_str).unwrap_or(""),
                        match fp {
                            Some(a) if a.len() == 2 => (
                                a[0].as_int().unwrap_or(0) as u32,
                                a[1].as_int().unwrap_or(0) as u32,
                            ),
                            _ => (0, 0),
                        },
                        layers,
                    );
                    clip.fps = c.get("fps").and_then(Json::as_int).map(|v| v.max(0) as u32);
                    clip.flip_y = matches!(c.get("flip_y"), Some(Json::Bool(true)));
                    clip.face_damp_milli = c.get("face_damp").and_then(Json::as_int).unwrap_or(0);
                    clip.damp_parts = c
                        .get("damp_parts")
                        .and_then(Json::as_arr)
                        .map(|a| {
                            a.iter()
                                .filter_map(|n| n.as_str().map(str::to_string))
                                .collect()
                        })
                        .unwrap_or_default();
                    if let Some(rp) = c.get("rig_profile").and_then(Json::as_str) {
                        clip.rig_profile = rp.to_string();
                    }
                    if let Some(v) = c.get("boy_step").and_then(Json::as_int) {
                        clip.boy_step_milli = v;
                    }
                    if let Some(v) = c.get("boy_base_scale").and_then(Json::as_int) {
                        clip.boy_base_scale_milli = v;
                    }
                    clip.events = c
                        .get("events")
                        .and_then(Json::as_arr)
                        .map(|es| {
                            es.iter()
                                .filter_map(|e| {
                                    Some(ClipEvent {
                                        tick: e.get("tick")?.as_int()? as u64,
                                        kind: e.get("kind")?.as_str()?.to_string(),
                                        name: e.get("name")?.as_str()?.to_string(),
                                        clock: e
                                            .get("clock")
                                            .and_then(Json::as_str)
                                            .unwrap_or("female")
                                            .to_string(),
                                    })
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    clip.guides = c
                        .get("guides")
                        .and_then(Json::as_arr)
                        .map(|gs| {
                            gs.iter()
                                .filter_map(|g| {
                                    Some(Guide {
                                        part: g.get("part")?.as_str()?.to_string(),
                                        channel: g.get("channel")?.as_int()? as u8,
                                        allowance_milli: g
                                            .get("allowance")
                                            .and_then(Json::as_int)
                                            .unwrap_or(0),
                                        keys: g
                                            .get("keys")
                                            .and_then(Json::as_arr)
                                            .map(|ks| {
                                                ks.iter()
                                                    .filter_map(|k| {
                                                        let a = k.as_arr()?;
                                                        if a.len() == 2 {
                                                            Some((a[0].as_int()?, a[1].as_int()?))
                                                        } else {
                                                            None
                                                        }
                                                    })
                                                    .collect()
                                            })
                                            .unwrap_or_default(),
                                    })
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    Some(clip)
                })
                .collect();
        }
        if let Some(t) = doc.get("travel") {
            ch.travel = Travel {
                tick_ms: t.get("tick_ms").and_then(Json::as_int).unwrap_or(100) as u64,
                cells_per_tick: t.get("cells_per_tick").and_then(Json::as_int).unwrap_or(1),
                every_n_ticks: t.get("every_n_ticks").and_then(Json::as_int).unwrap_or(2) as u64,
                corridor_cols: t.get("corridor_cols").and_then(Json::as_int).unwrap_or(40),
                start_offset: t.get("start_offset").and_then(Json::as_int).unwrap_or(0),
            };
        }
        Ok(ch)
    }

    /// Pose evaluation for step layers (the sprite-character/1
    /// semantics): whole-cell part offsets at a tick, absolute layers
    /// replacing and additive layers accumulating, in layer order.
    /// Deterministic. Transform keys are not evaluated here — they
    /// belong to hermite layers and are evaluated fractionally by
    /// `crate::rig::evaluate`.
    pub fn pose_at(&self, clip: &Clip, tick: u64) -> BTreeMap<String, (i64, i64)> {
        // The tick wraps modulo the clip length, and a step layer
        // holds across the seam: before its first key, the LAST key
        // of the loop is in force (the looping stepped fallback,
        // EVALUATOR-SPEC §1.2 — cure #3, D-12; previously the tick
        // was unwrapped and the pose before the first key was empty).
        let tick = tick % clip.frames.max(1) as u64;
        let mut pose: BTreeMap<String, (i64, i64)> = self
            .parts
            .iter()
            .map(|p| (p.name.clone(), (0, 0)))
            .collect();
        for layer in &clip.layers {
            if layer.interp != "step" {
                continue;
            }
            // latest key at or before this tick, else the last key
            let mut active: Option<&KeyMap> = None;
            for (kt, parts) in &layer.keys {
                if *kt <= tick {
                    active = Some(parts);
                } else {
                    break;
                }
            }
            if active.is_none() {
                active = layer.keys.last().map(|(_, parts)| parts);
            }
            if let Some(parts) = active {
                for (name, v) in parts {
                    let PartKey::Offset(dx, dy) = v else {
                        continue;
                    };
                    let entry = pose.entry(name.clone()).or_insert((0, 0));
                    if layer.kind == "absolute" {
                        *entry = (*dx, *dy);
                    } else {
                        entry.0 += dx;
                        entry.1 += dy;
                    }
                }
            }
        }
        pose
    }
}

/// Verify the freeze hash on an exported document (either format).
pub fn verify_freeze(text: &str) -> Result<String, String> {
    let doc = crate::json::parse(text)?;
    let claimed = doc
        .get("freeze")
        .and_then(|f| f.get("sha256"))
        .and_then(Json::as_str)
        .ok_or("document has no freeze.sha256")?
        .to_string();
    let mut bare = doc.as_obj().cloned().ok_or("document is not an object")?;
    bare.remove("freeze");
    let actual = sha256_hex(Json::Obj(bare).canonical().as_bytes());
    if actual == claimed {
        Ok(claimed)
    } else {
        Err(format!(
            "freeze mismatch: claimed {claimed}, computed {actual}"
        ))
    }
}

fn default_palette() -> Vec<[u8; 3]> {
    // A 48-entry class-floor starter palette: skin ramp, hair ramp, cloth.
    let mut pal = Vec::with_capacity(PALETTE_CLASS_MIN);
    for i in 0..16 {
        let t = i as u8 * 8;
        pal.push([232 - t / 2, 184 - t / 2, 148 - t / 3]);
    }
    for i in 0..16 {
        let t = i as u8 * 6;
        pal.push([148 + t, 44, 52]);
    }
    for i in 0..16 {
        let t = i as u8 * 5;
        pal.push([32, 96 + t, 112 + t]);
    }
    pal
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Character {
        let mut ch = Character::new("test-girl");
        ch.parts.push(Part {
            name: "body".into(),
            cell: (0, 0),
            at: (1, 2),
            pivot: (32, 60),
            z: 1,
            color: 0,
            visible: true,
            parent: None,
        });
        ch.parts.push(Part {
            name: "hair".into(),
            cell: (1, 0),
            at: (1, 0),
            pivot: (32, 8),
            z: 3,
            color: 20,
            visible: true,
            parent: None,
        });
        ch.clips.push(Clip::new(
            "walk_r",
            100,
            8,
            "filmstrip_r.png",
            (280, 356),
            vec![ClipLayer::step(
                "additive",
                vec![(
                    0,
                    BTreeMap::from([("hair".to_string(), PartKey::Offset(0, 1))]),
                )],
            )],
        ));
        ch
    }

    #[test]
    fn export_twin_run_byte_identical_and_freeze_verifies() {
        let ch = sample();
        let a = ch.export();
        let b = ch.export();
        assert_eq!(a, b);
        assert!(verify_freeze(&a).is_ok());
        let back = Character::from_json(&crate::json::parse(&a).unwrap()).unwrap();
        assert_eq!(back.export(), a);
    }

    #[test]
    fn palette_ceiling_enforced() {
        let mut ch = sample();
        ch.palette = (0..=256).map(|i| [i as u8, 0, 0]).collect();
        assert!(ch.validate().is_err());
    }

    fn v2_sample() -> Character {
        let mut ch = sample();
        ch.parts[1].parent = Some("body".to_string());
        ch.clips[0].layers = vec![ClipLayer::hermite(
            "absolute",
            vec![
                (
                    0,
                    BTreeMap::from([("hair".to_string(), PartKey::Transform([0, 0, 0, 1000]))]),
                ),
                (
                    3,
                    BTreeMap::from([(
                        "hair".to_string(),
                        PartKey::Transform([1500, -2000, 262, 1000]),
                    )]),
                ),
            ],
        )];
        ch.clips[0].layers[0].cells = vec![(2, BTreeMap::from([("hair".to_string(), (3, 1))]))];
        ch
    }

    #[test]
    fn v2_export_roundtrips_and_carries_the_v2_format() {
        let ch = v2_sample();
        assert!(ch.validate().is_ok());
        let a = ch.export();
        assert!(a.contains("sprite-character/2"), "{a}");
        assert!(verify_freeze(&a).is_ok());
        let back = Character::from_json(&crate::json::parse(&a).unwrap()).unwrap();
        assert_eq!(back.export(), a);
        assert_eq!(back.parts[1].parent.as_deref(), Some("body"));
        assert_eq!(back.clips[0].layers[0].interp, "hermite");
    }

    #[test]
    fn v1_sample_still_exports_as_v1() {
        let ch = sample();
        assert!(!ch.uses_v2());
        let a = ch.export();
        assert!(a.contains("sprite-character/1"));
        assert!(!a.contains("sprite-character/2"));
    }

    #[test]
    fn validation_rejects_parent_cycle_and_unknown_parent() {
        let mut ch = v2_sample();
        ch.parts[0].parent = Some("hair".to_string());
        assert!(ch.validate().is_err(), "cycle body<->hair must fail");
        let mut ch2 = v2_sample();
        ch2.parts[1].parent = Some("ghost".to_string());
        assert!(ch2.validate().is_err(), "unknown parent must fail");
    }

    #[test]
    fn validation_rejects_unsorted_hermite_keys_and_bad_scale() {
        let mut ch = v2_sample();
        ch.clips[0].layers[0].keys.swap(0, 1);
        assert!(ch.validate().is_err(), "unsorted hermite ticks must fail");
        let mut ch2 = v2_sample();
        ch2.clips[0].layers[0].keys[0]
            .1
            .insert("body".to_string(), PartKey::Transform([0, 0, 0, 0]));
        assert!(ch2.validate().is_err(), "zero scale must fail");
        let mut ch3 = v2_sample();
        ch3.clips[0].layers[0].keys[0]
            .1
            .insert("body".to_string(), PartKey::Offset(1, 1));
        assert!(
            ch3.validate().is_err(),
            "offset in a hermite layer must fail"
        );
    }

    fn v3_sample() -> Character {
        let mut ch = v2_sample();
        let layer = &mut ch.clips[0].layers[0];
        layer.sampler = "maji-ease".to_string();
        layer.eases = vec![(0, BTreeMap::from([("hair".to_string(), [500, 1200])]))];
        ch.clips[0].flip_y = true;
        ch.clips[0].fps = Some(30);
        ch.clips[0].events = vec![ClipEvent {
            tick: 2,
            kind: "clip".to_string(),
            name: "react".to_string(),
            clock: "female".to_string(),
        }];
        ch.clips[0].guides = vec![Guide {
            part: "hair".to_string(),
            channel: 2,
            allowance_milli: 100,
            keys: vec![(0, 0), (3000, 500)],
        }];
        ch.clips.push(Clip::new(
            "react",
            33,
            10,
            "react.png",
            (280, 356),
            vec![ClipLayer::maji_ease(
                "additive",
                vec![(
                    0,
                    BTreeMap::from([("hair".to_string(), PartKey::Transform([0, 0, 0, 0]))]),
                )],
            )],
        ));
        ch
    }

    #[test]
    fn v3_export_roundtrips_and_carries_the_v3_format() {
        let ch = v3_sample();
        assert!(ch.validate().is_ok(), "{:?}", ch.validate());
        assert!(ch.uses_v3());
        let a = ch.export();
        assert!(a.contains("sprite-character/3"), "{a}");
        assert!(verify_freeze(&a).is_ok());
        let back = Character::from_json(&crate::json::parse(&a).unwrap()).unwrap();
        assert_eq!(back.export(), a);
        assert_eq!(back.clips[0].layers[0].sampler, "maji-ease");
        assert_eq!(back.clips[0].layers[0].eases[0].1["hair"], [500, 1200]);
        assert!(back.clips[0].flip_y);
        assert_eq!(back.clips[0].fps, Some(30));
        assert_eq!(back.clips[0].events[0].name, "react");
        assert_eq!(back.clips[0].guides[0].channel, 2);
    }

    #[test]
    fn v3_defaults_leave_v1_and_v2_exports_untouched() {
        // The v2 sample gains no v3 field by construction: its
        // export must stay /2 with no v3 keys present.
        let ch = v2_sample();
        assert!(!ch.uses_v3());
        let a = ch.export();
        assert!(a.contains("sprite-character/2"));
        assert!(!a.contains("sprite-character/3"));
        assert!(!a.contains("sampler"));
        assert!(!a.contains("flip_y"));
    }

    #[test]
    fn validation_rejects_bad_v3_fields() {
        // ease outside the source ranges
        let mut ch = v3_sample();
        ch.clips[0].layers[0].eases[0]
            .1
            .insert("hair".to_string(), [1001, 0]);
        assert!(ch.validate().is_err(), "ease > 1 must fail");
        // ease at a tick that is not a key tick
        let mut ch = v3_sample();
        ch.clips[0].layers[0].eases[0].0 = 1;
        assert!(ch.validate().is_err(), "ease off a key tick must fail");
        // clip event naming an unknown clip
        let mut ch = v3_sample();
        ch.clips[0].events[0].name = "ghost".to_string();
        assert!(ch.validate().is_err(), "unknown reaction clip must fail");
        // clip event naming a clip with an absolute layer
        let mut ch = v3_sample();
        ch.clips[0].events[0].name = "walk_r".to_string();
        assert!(ch.validate().is_err(), "absolute reaction target must fail");
        // guide keys unsorted
        let mut ch = v3_sample();
        ch.clips[0].guides[0].keys.swap(0, 1);
        assert!(ch.validate().is_err(), "unsorted guide keys must fail");
        // frame_ms 0 divides by zero in the stepping layer
        let mut ch = v3_sample();
        ch.clips[0].frame_ms = 0;
        assert!(ch.validate().is_err(), "frame_ms 0 must fail");
        // face_damp outside milli range
        let mut ch = v3_sample();
        ch.clips[0].face_damp_milli = 1001;
        assert!(ch.validate().is_err(), "face_damp > 1000 must fail");
    }

    #[test]
    fn additive_scale_deviation_may_be_zero_absolute_may_not() {
        // The D-02 convention: additive scale keys are deviations
        // around 0, so 0 (a no-op) and negatives validate; the same
        // key in an absolute layer is a pose value and must be > 0.
        let mut ch = v2_sample();
        ch.clips[0].layers[0].kind = "additive".to_string();
        ch.clips[0].layers[0].keys[0]
            .1
            .insert("body".to_string(), PartKey::Transform([0, 0, 0, 0]));
        ch.clips[0].layers[0].keys[1]
            .1
            .insert("body".to_string(), PartKey::Transform([0, 0, 0, -250]));
        assert!(
            ch.validate().is_ok(),
            "additive deviations validate: {:?}",
            ch.validate()
        );
        ch.clips[0].layers[0].kind = "absolute".to_string();
        assert!(ch.validate().is_err(), "absolute scale 0 must fail");
    }

    #[test]
    fn pose_at_wraps_the_tick_and_wrap_holds_step_layers() {
        // D-12: a step layer keyed only at tick 6 of 8 holds that
        // key before tick 6 (the last key of the previous loop) and
        // the tick wraps modulo the clip length.
        let mut ch = sample();
        ch.clips[0].layers = vec![ClipLayer::step(
            "absolute",
            vec![(
                6,
                BTreeMap::from([("hair".to_string(), PartKey::Offset(3, 4))]),
            )],
        )];
        let clip = ch.clips[0].clone();
        assert_eq!(ch.pose_at(&clip, 0)["hair"], (3, 4));
        assert_eq!(ch.pose_at(&clip, 5)["hair"], (3, 4));
        assert_eq!(ch.pose_at(&clip, 6)["hair"], (3, 4));
        assert_eq!(ch.pose_at(&clip, 14)["hair"], (3, 4), "tick wraps mod 8");
        assert_eq!(
            ch.pose_at(&clip, 9)["hair"],
            (3, 4),
            "wrapped tick 1 wrap-holds"
        );
    }

    #[test]
    fn pose_layers_absolute_then_additive() {
        let mut ch = sample();
        ch.clips[0].layers = vec![
            ClipLayer::step(
                "absolute",
                vec![(
                    0,
                    BTreeMap::from([("hair".to_string(), PartKey::Offset(2, 2))]),
                )],
            ),
            ClipLayer::step(
                "additive",
                vec![(
                    0,
                    BTreeMap::from([("hair".to_string(), PartKey::Offset(0, 1))]),
                )],
            ),
        ];
        let pose = ch.pose_at(&ch.clips[0].clone(), 5);
        assert_eq!(pose["hair"], (2, 3));
    }
}
