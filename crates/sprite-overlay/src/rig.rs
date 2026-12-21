//! Fractional rig evaluation (sprite-character/2, evaluator
//! surfaces /3) — the evaluator the reference systems run and the
//! flipbook never had.
//!
//! Two sampler families, selected per layer, never mixed in one
//! layer (EVALUATOR-SPEC §3):
//!
//! - **fb_hermite** (OpenSprite): playback sampling is fractional.
//!   Transform channels are sampled with monotone Hermite
//!   interpolation — Fritsch–Butland tangents (the harmonic mean of
//!   adjacent secant slopes when they agree in sign, else 0), so
//!   the curve passes through every key and can never overshoot
//!   one. The tangents here are in the **rate form — the
//!   `curveValue` construction** (secants are rates, the Hermite
//!   correction term scales with the interval duration), which
//!   reduces to the `between()`/`cycle()` per-step form on uniform
//!   keys (EVALUATOR-SPEC D-13). Angular channels interpolate along
//!   the wrapped shortest path and are returned wrapped to (−π, π].
//!   The cel-id channel steps, never interpolates. (Tangent family
//!   corrected per the full-RE programme's OPENSPRITE-RE §1.2,
//!   2026-12-19: the harmonic-mean tangent is Fritsch–Butland
//!   (1984); no Fritsch–Carlson limiter exists in the source. The
//!   arithmetic here is unchanged by the correction — only the
//!   name was wrong.)
//! - **maji_ease** (Maji_Iki, EVALUATOR-SPEC §3.2): each segment is
//!   driven by its FROM key's `ease`/`easeBack` — a lerp toward
//!   smoothstep, or EaseInOutBack when easeBack > 0.001 — applied
//!   **unclamped**: the value may pass the TO key (overshoot) or
//!   dip below the FROM key. That is authored content; clamping it
//!   would falsify the programme.
//!
//! Wrap modes are per layer (EVALUATOR-SPEC §2): `loop` (periodic,
//! seam-crossing), `one-shot` (phase clamped to the key range, then
//! evaluated by the looping evaluator — both ends hold), and `open`
//! (the `curveValue` form: endpoint tangents forced to 0, clamped
//! outside the range). The cel channel always steps with the
//! looping fallback regardless of wrap mode.
//!
//! Composition inside one clip (EVALUATOR-SPEC §5, the stages this
//! module owns): base/absolute layers → face-swing damping →
//! additive layers → guide correction → flipY post-pass. The
//! programme stages around them (events, reaction clips, boy rigs)
//! live in `crate::program`.
//!
//! Evaluation is a pure function of the phase (a frame position in
//! the clip's own frame units, fractional allowed): the same phase
//! always yields the same pose, on any machine, in any order
//! (D-1397).

use crate::model::{Character, Clip, ClipLayer, KeyMap, Part, PartKey};
use std::collections::BTreeMap;

/// A part transform in evaluation units: translation in pixels
/// (relative to the bind pivot, in the parent part's frame),
/// rotation in radians (relative to bind), scale as a ratio
/// (1.0 = bind). Authored fixed-point in the document
/// (`PartKey::Transform`: milli-pixels, milli-radians, milli-scale).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Transform {
    pub dx: f64,
    pub dy: f64,
    pub rot: f64,
    pub scale: f64,
}

impl Transform {
    pub const IDENTITY: Transform = Transform {
        dx: 0.0,
        dy: 0.0,
        rot: 0.0,
        scale: 1.0,
    };

    pub fn from_key(k: [i64; 4]) -> Transform {
        Transform {
            dx: k[0] as f64 / 1000.0,
            dy: k[1] as f64 / 1000.0,
            rot: k[2] as f64 / 1000.0,
            scale: k[3] as f64 / 1000.0,
        }
    }

    /// Additive-layer composition (Maji_Iki A-5: position, Euler and
    /// scale channels all ADD — raw `+=` on every channel).
    ///
    /// Scale keys in an additive layer are **deviations authored
    /// around 0** (the Maji_Iki form, EVALUATOR-SPEC D-02): an
    /// additive scale key of 0 is a no-op, +0.25 grows the composed
    /// scale by 0.25. Cure #2 composed scale around 1.0 instead
    /// (`base + (other − 1.0)`); that convention is superseded —
    /// no frozen document ever carried an additive transform-scale
    /// key (the /1 additive layers key whole-cell offsets, the demo
    /// rig's hermite layer is absolute), so the change migrates no
    /// authored data. An importer holding around-1.0 data converts
    /// at import: additive key s ↦ s − 1.0.
    pub fn add(&self, other: Transform) -> Transform {
        Transform {
            dx: self.dx + other.dx,
            dy: self.dy + other.dy,
            rot: self.rot + other.rot,
            scale: self.scale + other.scale,
        }
    }
}

/// One part's evaluated state at a phase: its local transform and
/// the sheet cell in force (stepped channel).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PartPose {
    pub transform: Transform,
    pub cell: (i64, i64),
    /// The flipY post-pass marker (EVALUATOR-SPEC §5 stage 6): set
    /// on root parts by evaluation when the clip carries `flip_y`.
    /// Forward kinematics reads it on the root and mirrors the whole
    /// subtree's local frame vertically (the planar reduction of
    /// negating the root's localScale.y — see `World::mirrored`).
    pub flip_y: bool,
}

impl PartPose {
    pub fn new(transform: Transform, cell: (i64, i64)) -> PartPose {
        PartPose {
            transform,
            cell,
            flip_y: false,
        }
    }
}

/// Wrap an angle to (−π, π].
pub fn wrap_pi(a: f64) -> f64 {
    let t = (a + std::f64::consts::PI).rem_euclid(2.0 * std::f64::consts::PI);
    t - std::f64::consts::PI
}

fn smoothstep(u: f64) -> f64 {
    u * u * (3.0 - 2.0 * u)
}

/// Fritsch–Butland tangent: the harmonic mean of two secant slopes
/// when they agree in sign (the curve stays monotone between keys),
/// else 0 (an extremum key gets a flat tangent — no overshoot).
fn fb_slope(d0: f64, d1: f64) -> f64 {
    if d0 * d1 > 0.0 {
        2.0 * d0 * d1 / (d0 + d1)
    } else {
        0.0
    }
}

/// The Maji_Iki ease weight (EVALUATOR-SPEC §3.2): given the segment
/// parameter u ∈ [0, 1] and the FROM key's `ease` ∈ [0, 1] and
/// `easeBack` ∈ [0, 2], the interpolation weight w. The result is
/// deliberately **unclamped**: with easeBack > 0.001 the
/// EaseInOutBack curve (s = 1.70158 · easeBack · 1.525) dips below 0
/// in its first half and rises above 1 in its second — the value
/// passes the TO key by the formula's amount, and that overshoot is
/// authored content. Otherwise w lerps between linear (ease 0) and
/// smoothstep (ease 1).
pub fn evaluate_ease(u: f64, ease: f64, ease_back: f64) -> f64 {
    if ease_back > 0.001 {
        let s = 1.70158 * ease_back * 1.525;
        if u < 0.5 {
            let v = 2.0 * u;
            (v * v * ((s + 1.0) * v - s)) / 2.0
        } else {
            let v = 2.0 * u - 2.0;
            (v * v * ((s + 1.0) * v + s) + 2.0) / 2.0
        }
    } else {
        u + (smoothstep(u) - u) * ease.clamp(0.0, 1.0)
    }
}

/// Sample an open scalar track — the OpenSprite `curveValue`
/// construction (EVALUATOR-SPEC §2.4/§3.3): Hermite interpolation in
/// the rate form over [time, value] keys, with the first and last
/// keys' tangents forced to 0 and interior tangents the
/// Fritsch–Butland harmonic mean of the adjacent secant *rates*.
/// Outside the key range the end values hold (no wrap, no
/// extrapolation). With `angular`, the series is unwrapped along
/// the wrapped shortest path and the result returned wrapped.
/// A single-point track is constant; an empty track is 0.
pub fn sample_open(points: &[(f64, f64)], x: f64, angular: bool) -> f64 {
    let n = points.len();
    if n == 0 {
        return 0.0;
    }
    if n == 1 {
        return points[0].1;
    }
    // Unwrap (angular tracks) along the wrapped shortest path.
    let mut w: Vec<f64> = Vec::with_capacity(n);
    w.push(points[0].1);
    for i in 1..n {
        let d = if angular {
            wrap_pi(points[i].1 - points[i - 1].1)
        } else {
            points[i].1 - points[i - 1].1
        };
        w.push(w[i - 1] + d);
    }
    if x <= points[0].0 {
        return if angular { wrap_pi(w[0]) } else { w[0] };
    }
    if x >= points[n - 1].0 {
        return if angular { wrap_pi(w[n - 1]) } else { w[n - 1] };
    }
    // Interior segment [k, k+1] holding x.
    let mut k = 0;
    for i in 0..n - 1 {
        if x >= points[i].0 && x < points[i + 1].0 {
            k = i;
            break;
        }
    }
    let rate = |i: usize| -> f64 { (w[i + 1] - w[i]) / (points[i + 1].0 - points[i].0) };
    let tangent = |i: usize| -> f64 {
        if i == 0 || i == n - 1 {
            0.0
        } else {
            fb_slope(rate(i - 1), rate(i))
        }
    };
    let (t0, t1) = (points[k].0, points[k + 1].0);
    let dur = t1 - t0;
    let u = (x - t0) / dur;
    let (a, b) = (w[k], w[k + 1]);
    let (m0, m1) = (tangent(k), tangent(k + 1));
    let v = a + (b - a) * smoothstep(u) + dur * u * (1.0 - u) * ((1.0 - u) * m0 - u * m1);
    if angular { wrap_pi(v) } else { v }
}

/// Sample a periodic scalar track with monotone Hermite
/// interpolation (the OpenSprite construction, SPEC-RE §5.3/§6.2).
///
/// `points` are (time, value) with strictly increasing times inside
/// `[0, period)`; the track wraps with `period`. With `angular`,
/// values are angles: the series is unwrapped along the wrapped
/// shortest path before tangents are computed, so a track crossing
/// the ±π seam interpolates through the seam, not the long way
/// around. A single-point track is constant.
pub fn sample_track(points: &[(f64, f64)], period: f64, x: f64, angular: bool) -> f64 {
    let n = points.len();
    if n == 0 {
        return 0.0;
    }
    if n == 1 || period <= 0.0 {
        // Angular output is normalised at the sampler boundary
        // (EVALUATOR-SPEC D-15): consumers see the wrapped
        // representative in (−π, π]; cos/sin are unaffected.
        return if angular {
            wrap_pi(points[0].1)
        } else {
            points[0].1
        };
    }
    // Unwrap (angular tracks): w[i] is points[i].1 carried along the
    // shortest path from w[0]; w[n] is the first key one period on.
    let mut w: Vec<f64> = Vec::with_capacity(n + 1);
    w.push(points[0].1);
    for i in 1..n {
        let d = if angular {
            wrap_pi(points[i].1 - points[i - 1].1)
        } else {
            points[i].1 - points[i - 1].1
        };
        w.push(w[i - 1] + d);
    }
    let close = if angular {
        wrap_pi(points[0].1 - points[n - 1].1)
    } else {
        points[0].1 - points[n - 1].1
    };
    w.push(w[n - 1] + close);

    // Secant slope of segment i: from key i to key i+1 (wrapping).
    let secant = |i: usize| -> f64 {
        let (t0, t1) = if i + 1 < n {
            (points[i].0, points[i + 1].0)
        } else {
            (points[n - 1].0, points[0].0 + period)
        };
        (w[i + 1] - w[i]) / (t1 - t0)
    };
    // Fritsch–Butland tangent at key i.
    let tangent = |i: usize| -> f64 {
        let prev = secant((i + n - 1) % n);
        let next = secant(i);
        fb_slope(prev, next)
    };

    // Locate the segment holding x (times wrap: a phase before the
    // first key lives in the closing segment).
    let x = x.rem_euclid(period);
    let (k, t0, t1) = if x < points[0].0 {
        (n - 1, points[n - 1].0, points[0].0 + period)
    } else {
        let mut k = 0;
        for i in 0..n - 1 {
            if x >= points[i].0 && x < points[i + 1].0 {
                k = i;
                break;
            }
            k = n - 1;
        }
        if k + 1 < n {
            (k, points[k].0, points[k + 1].0)
        } else {
            (k, points[k].0, points[0].0 + period)
        }
    };
    let xx = if x < t0 { x + period } else { x };
    let dur = t1 - t0;
    let u = (xx - t0) / dur;
    let a = w[k];
    let b = w[k + 1];
    let (m0, m1) = (tangent(k), tangent((k + 1) % n));
    let v = a + (b - a) * smoothstep(u) + dur * u * (1.0 - u) * ((1.0 - u) * m0 - u * m1);
    if angular { wrap_pi(v) } else { v }
}

/// Sample a track one-shot (EVALUATOR-SPEC §2.2): the phase is
/// clamped to the key range, then evaluated by the looping
/// evaluator — both ends hold, nothing wraps or extrapolates.
fn sample_track_one_shot(points: &[(f64, f64)], period: f64, x: f64, angular: bool) -> f64 {
    let n = points.len();
    if n == 0 {
        return 0.0;
    }
    let xc = x.clamp(points[0].0, points[n - 1].0);
    sample_track(points, period, xc, angular)
}

/// Sample a scalar track with the Maji_Iki ease family
/// (EVALUATOR-SPEC §2.1/§3.2). `points` are (time, value, ease,
/// easeBack) with strictly increasing times in `[0, period)`; the
/// ease on a key drives the segment *starting* at that key.
///
/// Loop form: the segment holding x is the greatest key ≤ x →
/// smallest key > x; before the first key the LAST key serves as
/// FROM with its time shifted one period back, after the last key
/// the FIRST key is TO one period on. u is the clamped segment
/// parameter (0 when the span is ≤ 1e-5 of the period). The value
/// is `from + (to − from)·w` with w from `evaluate_ease` —
/// **unclamped**, so EaseInOutBack overshoot passes the TO key.
/// Angular values take the wrapped difference and return wrapped.
/// One-shot/open: the phase clamps to the key range first, then
/// the loop form evaluates (wrap segments become unreachable).
fn sample_maji_track(
    points: &[(f64, f64, f64, f64)],
    period: f64,
    x: f64,
    angular: bool,
    wrap_mode: &str,
) -> f64 {
    let n = points.len();
    if n == 0 {
        return 0.0;
    }
    if n == 1 || period <= 0.0 {
        return if angular {
            wrap_pi(points[0].1)
        } else {
            points[0].1
        };
    }
    let x = if wrap_mode == "loop" {
        x.rem_euclid(period)
    } else {
        x.clamp(points[0].0, points[n - 1].0)
    };
    // Segment selection: (from index, from time, to index, to time),
    // times possibly shifted by ±period for the wrap segments.
    let (fi, ft, ti, tt) = if x < points[0].0 {
        (n - 1, points[n - 1].0 - period, 0, points[0].0)
    } else if x >= points[n - 1].0 {
        (n - 1, points[n - 1].0, 0, points[0].0 + period)
    } else {
        let mut k = 0;
        for i in 0..n - 1 {
            if x >= points[i].0 && x < points[i + 1].0 {
                k = i;
                break;
            }
        }
        (k, points[k].0, k + 1, points[k + 1].0)
    };
    let span = tt - ft;
    let u = if span / period <= 1e-5 {
        0.0
    } else {
        ((x - ft) / span).clamp(0.0, 1.0)
    };
    let w = evaluate_ease(u, points[fi].2, points[fi].3);
    let (a, b) = (points[fi].1, points[ti].1);
    let d = if angular { wrap_pi(b - a) } else { b - a };
    let v = a + d * w;
    if angular { wrap_pi(v) } else { v }
}

/// Sample a track stepped — the pre-cure semantics (latest key at or
/// before the phase, wrapping across the seam). Kept as the contrast
/// arm for measurement: the same keys, held instead of interpolated.
pub fn sample_track_stepped(points: &[(f64, f64)], period: f64, x: f64) -> f64 {
    let n = points.len();
    if n == 0 {
        return 0.0;
    }
    let x = x.rem_euclid(period);
    let mut v = points[n - 1].1;
    for (t, val) in points {
        if *t <= x {
            v = *val;
        } else {
            break;
        }
    }
    v
}

/// The ease (in unit form) a layer assigns to one part's key at one
/// tick: the layer's `eases` entry, or the source defaults
/// (ease 1.0, easeBack 0) when the key carries none.
fn key_ease(layer: &ClipLayer, part: &str, tick: u64) -> (f64, f64) {
    for (t, parts) in &layer.eases {
        if *t == tick
            && let Some(e) = parts.get(part)
        {
            return (e[0] as f64 / 1000.0, e[1] as f64 / 1000.0);
        }
    }
    (1.0, 0.0)
}

/// Sample one part's four channels from its keys on a layer, under
/// the layer's sampler family and wrap mode.
fn sample_keys(
    layer: &ClipLayer,
    part: &str,
    keys: &[(u64, Transform)],
    period: f64,
    phase: f64,
) -> Transform {
    let mut tracks: [Vec<(f64, f64)>; 4] = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
    let mut etracks: [Vec<(f64, f64, f64, f64)>; 4] =
        [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
    for (tick, t) in keys {
        let vals = [t.dx, t.dy, t.rot, t.scale];
        let (ease, ease_back) = key_ease(layer, part, *tick);
        for (ch, v) in vals.iter().enumerate() {
            tracks[ch].push((*tick as f64, *v));
            etracks[ch].push((*tick as f64, *v, ease, ease_back));
        }
    }
    let sample = |ch: usize, angular: bool| -> f64 {
        if layer.sampler == "maji-ease" {
            sample_maji_track(&etracks[ch], period, phase, angular, &layer.wrap_mode)
        } else {
            match layer.wrap_mode.as_str() {
                "one-shot" => sample_track_one_shot(&tracks[ch], period, phase, angular),
                "open" => sample_open(&tracks[ch], phase, angular),
                _ => sample_track(&tracks[ch], period, phase, angular),
            }
        }
    };
    Transform {
        dx: sample(0, false),
        dy: sample(1, false),
        rot: sample(2, true),
        scale: sample(3, false),
    }
}

/// The Maji_Iki boy profile for one part (EVALUATOR-SPEC §3.5/§3.6),
/// applied when the clip's `rig_profile` is "maji-boy". The gate is
/// on the part's key count *on this layer* (the crate's track
/// bundle; a boy clip authors one layer per rig):
///
/// - **≥ 3 keys — the keyframe path.** The phase is shifted by
///   −0.25 of the period before sampling (the boy rigs' standing
///   offset, §4.2), then the result is truncated to the boy channel
///   set: rotation is the z angle only (the crate's `rot` by
///   construction), position divides by the clip's base scale, and
///   scale reaches the transform **only for part index 7** — other
///   parts keep the bind scale (1.0 absolute; a 0 deviation
///   additive).
/// - **< 3 keys — the sin_se fallback.** S and E are the keys
///   nearest phase 0 and phase 0.5 (cyclically); with
///   cycle = sin(2π·counter/1000)/2 driven by the clip's counter
///   (advance `boy_step` per 60 Hz tick), each channel is
///   S·(cycle + 0.5) + E·(0.5 − cycle) — the rotation channel along
///   the wrapped difference.
fn boy_transform(
    clip: &Clip,
    layer: &ClipLayer,
    part: &str,
    part_index: usize,
    keys: &[(u64, Transform)],
    period: f64,
    phase: f64,
) -> Transform {
    if keys.len() >= 3 {
        let shifted = phase - 0.25 * period;
        let mut t = sample_keys(layer, part, keys, period, shifted);
        let bs = clip.boy_base_scale_milli as f64 / 1000.0;
        t.dx /= bs;
        t.dy /= bs;
        if part_index != 7 {
            t.scale = if layer.kind == "additive" { 0.0 } else { 1.0 };
        }
        t
    } else {
        let cyc_dist = |tick: f64, target: f64| -> f64 {
            let d = (tick - target).abs();
            d.min(period - d)
        };
        let nearest = |target: f64| -> Transform {
            keys.iter()
                .min_by(|a, b| {
                    cyc_dist(a.0 as f64, target)
                        .partial_cmp(&cyc_dist(b.0 as f64, target))
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .map(|(_, t)| *t)
                .unwrap_or(Transform::IDENTITY)
        };
        let s = nearest(0.0);
        let e = nearest(period / 2.0);
        // The anime counter at this phase: it advances boy_step per
        // stepping tick; the phase advances frames-per-tick, so the
        // counter is phase · step / frames-per-tick.
        let fps = clip
            .fps
            .map(|f| f as f64)
            .unwrap_or(1000.0 / clip.frame_ms.max(1) as f64);
        let counter_per_frame = (clip.boy_step_milli as f64 / 1000.0) * (60.0 / fps);
        let counter = phase * counter_per_frame;
        let cycle = (2.0 * std::f64::consts::PI * counter / 1000.0).sin() / 2.0;
        let mix = |sv: f64, ev: f64| sv * (cycle + 0.5) + ev * (0.5 - cycle);
        Transform {
            dx: mix(s.dx, e.dx),
            dy: mix(s.dy, e.dy),
            rot: s.rot + wrap_pi(e.rot - s.rot) * (0.5 - cycle),
            scale: mix(s.scale, e.scale),
        }
    }
}

/// One layer's transform track for one part, or None when the layer
/// never keys the part.
fn layer_transform(
    clip: &Clip,
    layer: &ClipLayer,
    part: &str,
    part_index: usize,
    period: f64,
    phase: f64,
    stepped: bool,
) -> Option<Transform> {
    let mut keys: Vec<(u64, Transform)> = Vec::new();
    for (tick, parts) in &layer.keys {
        if let Some(PartKey::Transform(k)) = parts.get(part) {
            keys.push((*tick, Transform::from_key(*k)));
        }
    }
    if keys.is_empty() {
        return None;
    }
    if stepped {
        // The contrast arm holds the same keys (wrap-hold across
        // the seam), whatever the layer's sampler or profile.
        let mut tracks: [Vec<(f64, f64)>; 4] = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
        for (tick, t) in &keys {
            let vals = [t.dx, t.dy, t.rot, t.scale];
            for (ch, v) in vals.iter().enumerate() {
                tracks[ch].push((*tick as f64, *v));
            }
        }
        let sample = |ch: usize| sample_track_stepped(&tracks[ch], period, phase);
        return Some(Transform {
            dx: sample(0),
            dy: sample(1),
            rot: sample(2),
            scale: sample(3),
        });
    }
    if clip.rig_profile == "maji-boy" {
        return Some(boy_transform(
            clip, layer, part, part_index, &keys, period, phase,
        ));
    }
    Some(sample_keys(layer, part, &keys, period, phase))
}

/// One layer's stepped cell value for one part at a phase (wrapping:
/// before the first cell key, the last key of the previous loop is
/// in force — the channel is periodic like the clip).
fn layer_cell(layer: &ClipLayer, part: &str, period: f64, phase: f64) -> Option<(i64, i64)> {
    let x = phase.rem_euclid(period.max(1.0));
    let mut found: Option<(i64, i64)> = None;
    let mut last: Option<(i64, i64)> = None;
    for (tick, cells) in &layer.cells {
        if let Some(c) = cells.get(part) {
            last = Some(*c);
            if (*tick as f64) <= x {
                found = Some(*c);
            }
        }
    }
    found.or(last)
}

/// Which post-layer stages a staged evaluation applies. The
/// programme player (`crate::program`) composes several clips into
/// one pose, so it runs the layer stages per clip and applies the
/// guide correction and the flipY post-pass itself, at their
/// programme positions (after reaction clips, EVALUATOR-SPEC §5);
/// a standalone clip evaluation applies all of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stages {
    pub guide: bool,
    pub flip_y: bool,
}

pub const STAGES_ALL: Stages = Stages {
    guide: true,
    flip_y: true,
};
pub const STAGES_LAYERS_ONLY: Stages = Stages {
    guide: false,
    flip_y: false,
};

/// Evaluate a clip at a fractional phase: every part's local
/// transform and sheet cell, layers composed in order (base → clips
/// → offsets, Maji_Iki A-5), then the guide correction and the
/// flipY post-pass. Pure in (character, clip, phase).
pub fn evaluate(ch: &Character, clip: &Clip, phase: f64) -> BTreeMap<String, PartPose> {
    evaluate_staged(ch, clip, phase, false, STAGES_ALL)
}

/// The stepped contrast arm: the same evaluation with every
/// transform track held instead of interpolated (the flipbook
/// semantics the Owner's verdict rejected). Measurement only.
pub fn evaluate_stepped(ch: &Character, clip: &Clip, phase: f64) -> BTreeMap<String, PartPose> {
    evaluate_staged(ch, clip, phase, true, STAGES_ALL)
}

pub fn evaluate_staged(
    ch: &Character,
    clip: &Clip,
    phase: f64,
    stepped: bool,
    stages: Stages,
) -> BTreeMap<String, PartPose> {
    let mut pose = evaluate_layers(ch, clip, phase, stepped);
    if stages.guide {
        apply_guides(&mut pose, clip, phase);
    }
    if stages.flip_y && clip.flip_y {
        apply_flip_y(ch, &mut pose);
    }
    pose
}

/// The flipY post-pass (EVALUATOR-SPEC §5 stage 6): mark the root
/// parts — the negation lands on the root's world transform in
/// forward kinematics, after every layer and clip has composed, so
/// additive contributions are inside the negation.
pub fn apply_flip_y(ch: &Character, pose: &mut BTreeMap<String, PartPose>) {
    for p in &ch.parts {
        if p.parent.is_none()
            && let Some(entry) = pose.get_mut(&p.name)
        {
            entry.flip_y = true;
        }
    }
}

/// The guide stage (EVALUATOR-SPEC §5 stage 5): for each guide
/// channel, pull the part's evaluated channel value toward the
/// guide curve at the same phase — `out = center +
/// allowance·tanh(error/allowance)`, the error wrapped for the
/// rotation channel; allowance 0 hard-pins to the curve. A channel
/// with no guide is on-curve by definition and untouched. (The
/// OpenSprite ground-contact mode — re-deriving dy from FK against
/// a floor — is a named non-goal of this crate: the format carries
/// no floor. See the cure-#3 record.)
pub fn apply_guides(pose: &mut BTreeMap<String, PartPose>, clip: &Clip, phase: f64) {
    for g in &clip.guides {
        if g.keys.is_empty() {
            continue;
        }
        let Some(entry) = pose.get_mut(&g.part) else {
            continue;
        };
        let pts: Vec<(f64, f64)> = g
            .keys
            .iter()
            .map(|(t, v)| (*t as f64 / 1000.0, *v as f64 / 1000.0))
            .collect();
        let center = sample_open(&pts, phase, false);
        let limit = g.allowance_milli as f64 / 1000.0;
        let pull = |current: f64, angular: bool| -> f64 {
            let err = if angular {
                wrap_pi(current - center)
            } else {
                current - center
            };
            if limit <= 0.0 {
                center
            } else {
                center + limit * (err / limit).tanh()
            }
        };
        let t = &mut entry.transform;
        match g.channel {
            0 => t.dx = pull(t.dx, false),
            1 => t.dy = pull(t.dy, false),
            _ => t.rot = wrap_pi(pull(t.rot, true)),
        }
    }
}

/// The layer stages of one clip: absolute (base) layers, the
/// face-swing damping stage when the clip carries it, then additive
/// layers. With no damping configured this is exactly the document
/// order composition the crate has always run.
fn evaluate_layers(
    ch: &Character,
    clip: &Clip,
    phase: f64,
    stepped: bool,
) -> BTreeMap<String, PartPose> {
    if clip.face_damp_milli > 0 && !clip.damp_parts.is_empty() {
        // Damping (EVALUATOR-SPEC §5 stage 3): the named parts'
        // base-pass transforms blend toward their own phase-0
        // evaluation, after the base layers, before additive layers
        // compose. Factor 1000 = fully damped (phase-0 pose at
        // every phase); the blend is per channel, rotation along
        // the wrapped difference. Cells are not damped (the stage
        // acts on TRS only).
        let mut pose = compose_layers(ch, clip, phase, stepped, Some("absolute"));
        let pose0 = compose_layers(ch, clip, 0.0, stepped, Some("absolute"));
        let keep = 1.0 - clip.face_damp_milli as f64 / 1000.0;
        for name in &clip.damp_parts {
            let (Some(p), Some(p0)) = (pose.get_mut(name), pose0.get(name)) else {
                continue;
            };
            let (a, b) = (p.transform, p0.transform);
            p.transform = Transform {
                dx: b.dx + (a.dx - b.dx) * keep,
                dy: b.dy + (a.dy - b.dy) * keep,
                rot: b.rot + wrap_pi(a.rot - b.rot) * keep,
                scale: b.scale + (a.scale - b.scale) * keep,
            };
        }
        compose_into(&mut pose, ch, clip, phase, stepped, Some("additive"));
        pose
    } else {
        compose_layers(ch, clip, phase, stepped, None)
    }
}

fn compose_layers(
    ch: &Character,
    clip: &Clip,
    phase: f64,
    stepped: bool,
    only_kind: Option<&str>,
) -> BTreeMap<String, PartPose> {
    let mut pose: BTreeMap<String, PartPose> = ch
        .parts
        .iter()
        .map(|p| (p.name.clone(), PartPose::new(Transform::IDENTITY, p.cell)))
        .collect();
    compose_into(&mut pose, ch, clip, phase, stepped, only_kind);
    pose
}

fn compose_into(
    pose: &mut BTreeMap<String, PartPose>,
    ch: &Character,
    clip: &Clip,
    phase: f64,
    stepped: bool,
    only_kind: Option<&str>,
) {
    let period = clip.frames.max(1) as f64;
    for layer in &clip.layers {
        if let Some(k) = only_kind
            && layer.kind != k
        {
            continue;
        }
        if layer.interp == "hermite" {
            for (idx, p) in ch.parts.iter().enumerate() {
                if let Some(t) = layer_transform(clip, layer, &p.name, idx, period, phase, stepped)
                {
                    let entry = pose.get_mut(&p.name).unwrap();
                    entry.transform = if layer.kind == "absolute" {
                        t
                    } else {
                        entry.transform.add(t)
                    };
                }
                if let Some(c) = layer_cell(layer, &p.name, period, phase) {
                    pose.get_mut(&p.name).unwrap().cell = c;
                }
            }
        } else {
            // Step layers keep their /1 semantics inside a
            // fractionally evaluated clip: the latest key at or
            // before the frame under the phase, whole-cell offsets
            // converted to pixels, touching translation only. The
            // selection wraps with the clip and wrap-holds: before
            // the first key, the LAST key of the loop is in force
            // (EVALUATOR-SPEC §1.2, D-12).
            let tick = phase.floor().rem_euclid(period) as u64;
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
                    let entry = pose.get_mut(name).unwrap();
                    let px = (
                        *dx as f64 * ch.cell_px.0 as f64,
                        *dy as f64 * ch.cell_px.1 as f64,
                    );
                    if layer.kind == "absolute" {
                        entry.transform.dx = px.0;
                        entry.transform.dy = px.1;
                    } else {
                        entry.transform.dx += px.0;
                        entry.transform.dy += px.1;
                    }
                }
            }
            for p in &ch.parts {
                if let Some(c) = layer_cell(layer, &p.name, period, phase) {
                    pose.get_mut(&p.name).unwrap().cell = c;
                }
            }
        }
    }
}

/// The bind pivot of a part in character space (pixels): the point
/// the part rotates about when nothing is keyed.
pub fn bind_pivot(ch: &Character, part: &Part) -> (f64, f64) {
    (
        part.at.0 as f64 * ch.cell_px.0 as f64 + part.pivot.0 as f64,
        part.at.1 as f64 * ch.cell_px.1 as f64 + part.pivot.1 as f64,
    )
}

/// A part's world transform after forward kinematics: where its
/// pivot sits in character space, its total rotation, its total
/// scale. Children inherit their parent's transform applied to the
/// bind offset between the pivots.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct World {
    pub pos: (f64, f64),
    pub rot: f64,
    pub scale: f64,
    /// The world frame is y-mirrored: the flipY post-pass negated a
    /// root ancestor's local scale-y (EVALUATOR-SPEC §5 stage 6).
    /// A mirrored frame negates the local y of every point mapped
    /// through it, flips the sign of accumulated child rotations,
    /// and mirrors the part's own rendering about its pivot — the
    /// planar form of a negative-determinant transform.
    pub mirrored: bool,
}

pub fn solve(ch: &Character, pose: &BTreeMap<String, PartPose>) -> BTreeMap<String, World> {
    let mut out: BTreeMap<String, World> = BTreeMap::new();
    for p in &ch.parts {
        solve_part(ch, pose, p, &mut out);
    }
    out
}

fn solve_part(
    ch: &Character,
    pose: &BTreeMap<String, PartPose>,
    part: &Part,
    out: &mut BTreeMap<String, World>,
) -> World {
    if let Some(w) = out.get(&part.name) {
        return *w;
    }
    let pp = pose.get(&part.name);
    let t = pp.map(|p| p.transform).unwrap_or(Transform::IDENTITY);
    let bind = bind_pivot(ch, part);
    let w = match &part.parent {
        None => World {
            pos: (bind.0 + t.dx, bind.1 + t.dy),
            rot: t.rot,
            scale: t.scale,
            mirrored: pp.map(|p| p.flip_y).unwrap_or(false),
        },
        Some(parent_name) => {
            let parent = ch.part(parent_name).expect("validated parent");
            let pw = solve_part(ch, pose, parent, out);
            let pbind = bind_pivot(ch, parent);
            // The child's bind offset from the parent's pivot, plus
            // the child's own keyed translation — both live in the
            // parent's frame: scaled by the parent, then rotated.
            // Under a mirrored parent the offset's y negates in the
            // parent frame and the child's rotation subtracts
            // (reflection composition: diag(1,−1)·R(θ) =
            // R(−θ)·diag(1,−1)).
            let sign = if pw.mirrored { -1.0 } else { 1.0 };
            let lx = (bind.0 - pbind.0 + t.dx) * pw.scale;
            let ly = (bind.1 - pbind.1 + t.dy) * pw.scale * sign;
            let (c, s) = (pw.rot.cos(), pw.rot.sin());
            World {
                pos: (pw.pos.0 + lx * c - ly * s, pw.pos.1 + lx * s + ly * c),
                rot: if pw.mirrored {
                    pw.rot - t.rot
                } else {
                    pw.rot + t.rot
                },
                scale: pw.scale * t.scale,
                mirrored: pw.mirrored,
            }
        }
    };
    out.insert(part.name.clone(), w);
    w
}

/// Map a point given in a part's sheet-cell coordinates (pixels)
/// through the part's world transform: the point's bind offset from
/// the pivot is scaled, rotated about the pivot, and placed at the
/// world pivot. This is the mapping the rasteriser inverts, and the
/// trajectory probe reads joint positions from.
pub fn world_point(w: &World, part: &Part, local: (f64, f64)) -> (f64, f64) {
    let sign = if w.mirrored { -1.0 } else { 1.0 };
    let dx = (local.0 - part.pivot.0 as f64) * w.scale;
    let dy = (local.1 - part.pivot.1 as f64) * w.scale * sign;
    let (c, s) = (w.rot.cos(), w.rot.sin());
    (w.pos.0 + dx * c - dy * s, w.pos.1 + dx * s + dy * c)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Character, Clip, ClipLayer};

    fn track(v: &[(f64, f64)]) -> Vec<(f64, f64)> {
        v.to_vec()
    }

    // ---- validation arm ----

    #[test]
    fn hermite_passes_through_every_key_exactly() {
        let pts = track(&[(0.0, 0.0), (3.0, 9.0), (6.0, -4.0), (9.0, 2.0)]);
        for (t, v) in &pts {
            let got = sample_track(&pts, 12.0, *t, false);
            assert!((got - v).abs() < 1e-9, "at {t}: got {got}, want {v}");
        }
    }

    #[test]
    fn hermite_reproduces_a_linear_ramp() {
        // Constant secants -> FB tangents equal the secant -> the
        // cubic degenerates to the line. Checked on the interior
        // segment [2, 4]: the track is periodic, so the closing
        // segment plunges 12 -> 0 across the seam and the end keys'
        // tangents correctly differ there.
        let pts = track(&[(0.0, 0.0), (2.0, 4.0), (4.0, 8.0), (6.0, 12.0)]);
        for i in 0..9 {
            let x = 2.0 + i as f64 * 0.25;
            let got = sample_track(&pts, 8.0, x, false);
            let want = 2.0 * x;
            assert!((got - want).abs() < 1e-9, "at {x}: got {got}, want {want}");
        }
        // The closing segment interpolates the plunge (no hold, no jump).
        let mid = sample_track(&pts, 8.0, 7.0, false);
        assert!(mid > 0.0 && mid < 12.0, "closing midpoint {mid}");
    }

    #[test]
    fn hermite_wraps_across_the_cycle_seam() {
        // Last key 10 at t=9, first key 0 at t=0, period 12: the
        // closing segment runs 9 -> 12(=0) and must interpolate, not
        // hold or jump.
        let pts = track(&[(0.0, 0.0), (9.0, 10.0)]);
        let mid = sample_track(&pts, 12.0, 10.5, false);
        assert!(
            (mid - 5.0).abs() < 1e-9,
            "seam midpoint {mid} (both tangents flatten at the sign change, so the midpoint is the exact smoothstep mean)"
        );
        let at_seam = sample_track(&pts, 12.0, 12.0, false);
        assert!(at_seam.abs() < 1e-9);
        // continuity across the seam
        let before = sample_track(&pts, 12.0, 11.99, false);
        let after = sample_track(&pts, 12.0, 0.01, false);
        assert!((before - after).abs() < 0.1, "{before} vs {after}");
    }

    #[test]
    fn cell_channel_steps_never_interpolates() {
        let mut layer = ClipLayer::hermite("absolute", vec![]);
        layer.cells = vec![
            (0, BTreeMap::from([("p".to_string(), (1, 0))])),
            (6, BTreeMap::from([("p".to_string(), (2, 0))])),
        ];
        // Just before the second key the first cell is still in force.
        assert_eq!(layer_cell(&layer, "p", 12.0, 5.999), Some((1, 0)));
        // At the key the new cell steps in.
        assert_eq!(layer_cell(&layer, "p", 12.0, 6.0), Some((2, 0)));
        // Before the first key (wrap): the last key of the loop holds.
        let mut l2 = ClipLayer::hermite("absolute", vec![]);
        l2.cells = vec![
            (3, BTreeMap::from([("p".to_string(), (4, 0))])),
            (9, BTreeMap::from([("p".to_string(), (5, 0))])),
        ];
        assert_eq!(layer_cell(&l2, "p", 12.0, 1.0), Some((5, 0)));
    }

    #[test]
    fn additive_scale_is_a_deviation_from_zero() {
        // D-02: additive scale keys are deviations around 0 (the
        // Maji_Iki form). A zero additive transform — scale key 0 —
        // is a no-op; +0.5 grows the composed scale by 0.5.
        let base = Transform {
            dx: 1.0,
            dy: 2.0,
            rot: 0.3,
            scale: 1.2,
        };
        let zero = Transform {
            dx: 0.0,
            dy: 0.0,
            rot: 0.0,
            scale: 0.0,
        };
        assert_eq!(base.add(zero), base, "additive scale key 0 must be a no-op");
        let grown = base.add(Transform { scale: 0.5, ..zero });
        assert!((grown.scale - 1.7).abs() < 1e-12);
        // Cure #2's around-1.0 reading would have made the identity
        // transform (scale 1.0) a no-op; under the spec form it adds
        // a full +1.0. Pinned so the convention cannot drift back.
        let by_identity = base.add(Transform::IDENTITY);
        assert!((by_identity.scale - 2.2).abs() < 1e-12);
    }

    // ---- adversarial arm ----

    #[test]
    fn fritsch_butland_refuses_overshoot_at_extrema() {
        // Rise, plateau, fall: the plateau keys are extrema of the
        // secants' sign pattern; a naive cubic (Catmull-Rom) bulges
        // past the keyed range there. FB must not.
        let pts = track(&[(0.0, 0.0), (2.0, 10.0), (4.0, 10.0), (6.0, 0.0), (8.0, 0.0)]);
        let mut i = 0.0;
        while i < 10.0 {
            let v = sample_track(&pts, 10.0, i, false);
            assert!(
                (-1e-9..=10.0 + 1e-9).contains(&v),
                "overshoot at {i}: {v} outside [0, 10]"
            );
            i += 0.05;
        }
    }

    #[test]
    fn monotone_data_stays_monotone() {
        let pts = track(&[(0.0, 0.0), (1.0, 1.0), (2.0, 1.5), (5.0, 9.0)]);
        let mut prev = f64::NEG_INFINITY;
        let mut x = 0.0;
        while x < 5.0 {
            let v = sample_track(&pts, 8.0, x, false);
            assert!(v >= prev - 1e-12, "non-monotone at {x}: {v} < {prev}");
            prev = v;
            x += 0.02;
        }
    }

    #[test]
    fn angular_track_crosses_the_pi_seam_the_short_way() {
        // 170deg -> -170deg must pass through 180deg, not sweep
        // backwards through 0.
        let deg = std::f64::consts::PI / 180.0;
        let pts = track(&[(0.0, 170.0 * deg), (6.0, -170.0 * deg)]);
        let mid = sample_track(&pts, 12.0, 3.0, true);
        assert!(
            mid.abs() > 170.0 * deg && mid.abs() <= 180.0 * deg + 1e-9,
            "mid {mid} should sit at the seam, not at {}",
            0.0
        );
    }

    #[test]
    fn stepped_contrast_arm_holds_between_keys() {
        let pts = track(&[(0.0, 0.0), (3.0, 30.0)]);
        assert_eq!(sample_track_stepped(&pts, 12.0, 2.999), 0.0);
        assert_eq!(sample_track_stepped(&pts, 12.0, 3.0), 30.0);
        // and the hermite arm at the same phases is strictly between
        let mid = sample_track(&pts, 12.0, 1.5, false);
        assert!(mid > 0.0 && mid < 30.0);
    }

    // ---- cure #3: the EVALUATOR-SPEC delta surfaces ----

    #[test]
    fn ease_family_matches_the_spec_table() {
        // EVALUATOR-SPEC §3.2 / MAJI §1.2: ease 0 is linear, ease 1
        // is smoothstep, easeBack > 0 overshoots by the formula.
        for u in [0.0, 0.13, 0.25, 0.5, 0.77, 1.0] {
            assert!(
                (evaluate_ease(u, 0.0, 0.0) - u).abs() < 1e-12,
                "linear at {u}"
            );
            let ss = u * u * (3.0 - 2.0 * u);
            assert!(
                (evaluate_ease(u, 1.0, 0.0) - ss).abs() < 1e-12,
                "smoothstep at {u}"
            );
        }
        // easeBack = 1: s = 1.70158 * 1.525 = 2.5949095. First half
        // dips below 0, second half overshoots past 1.
        let dip = evaluate_ease(0.25, 0.0, 1.0);
        assert!((dip - (-0.09968184)).abs() < 1e-6, "dip {dip}");
        let over = evaluate_ease(0.75, 0.0, 1.0);
        assert!((over - 1.09968184).abs() < 1e-6, "overshoot {over}");
        // Endpoints stay pinned whatever the ease.
        assert_eq!(evaluate_ease(0.0, 0.0, 2.0), 0.0);
        assert!((evaluate_ease(1.0, 0.0, 2.0) - 1.0).abs() < 1e-12);
    }

    fn one_part_character(layer: ClipLayer, frames: u32) -> (Character, Clip) {
        let mut ch = Character::new("spec-test");
        ch.cell_px = (100, 100);
        ch.parts.push(Part {
            name: "p".into(),
            cell: (0, 0),
            at: (0, 0),
            pivot: (50, 50),
            z: 0,
            color: 0,
            visible: true,
            parent: None,
        });
        let clip = Clip::new("c", 33, frames, "c.png", (100, 100), vec![layer]);
        (ch, clip)
    }

    #[test]
    fn maji_ease_track_overshoots_the_to_key_unclamped() {
        // Keys 0 -> 100 px over frames 0..4, FROM key carries
        // easeBack 1. At u = 0.75 (phase 3) the value passes the TO
        // key by the formula amount; at u = 0.25 it dips below FROM.
        let mut layer = ClipLayer::maji_ease(
            "absolute",
            vec![
                (
                    0,
                    BTreeMap::from([("p".to_string(), PartKey::Transform([0, 0, 0, 1000]))]),
                ),
                (
                    4,
                    BTreeMap::from([("p".to_string(), PartKey::Transform([100_000, 0, 0, 1000]))]),
                ),
            ],
        );
        layer.eases = vec![(0, BTreeMap::from([("p".to_string(), [0, 1000])]))];
        let (ch, clip) = one_part_character(layer, 8);
        let over = evaluate(&ch, &clip, 3.0)["p"].transform.dx;
        assert!(
            (over - 109.968184).abs() < 1e-3,
            "overshoot past TO key: {over}"
        );
        let dip = evaluate(&ch, &clip, 1.0)["p"].transform.dx;
        assert!(
            (dip - (-9.968184)).abs() < 1e-3,
            "dip below FROM key: {dip}"
        );
        // Key exactness survives the ease family.
        assert!((evaluate(&ch, &clip, 4.0)["p"].transform.dx - 100.0).abs() < 1e-9);
        assert!(evaluate(&ch, &clip, 0.0)["p"].transform.dx.abs() < 1e-9);
    }

    #[test]
    fn maji_ease_wraps_the_closing_segment() {
        // Keys at 0 (0 px) and 6 (60 px), period 8, linear ease:
        // phase 7 is the midpoint of the wrap segment 6 -> 0(+8).
        let mut layer = ClipLayer::maji_ease(
            "absolute",
            vec![
                (
                    0,
                    BTreeMap::from([("p".to_string(), PartKey::Transform([0, 0, 0, 1000]))]),
                ),
                (
                    6,
                    BTreeMap::from([("p".to_string(), PartKey::Transform([60_000, 0, 0, 1000]))]),
                ),
            ],
        );
        layer.eases = vec![
            (0, BTreeMap::from([("p".to_string(), [0, 0])])),
            (6, BTreeMap::from([("p".to_string(), [0, 0])])),
        ];
        let (ch, clip) = one_part_character(layer, 8);
        let mid = evaluate(&ch, &clip, 7.0)["p"].transform.dx;
        assert!((mid - 30.0).abs() < 1e-9, "wrap midpoint {mid}");
        // Before the first key the LAST key is FROM (phase -1 side):
        // a track keyed first at 2 still evaluates at phase 0.
        let mut layer2 = ClipLayer::maji_ease(
            "absolute",
            vec![
                (
                    2,
                    BTreeMap::from([("p".to_string(), PartKey::Transform([20_000, 0, 0, 1000]))]),
                ),
                (
                    6,
                    BTreeMap::from([("p".to_string(), PartKey::Transform([60_000, 0, 0, 1000]))]),
                ),
            ],
        );
        layer2.eases = vec![
            (2, BTreeMap::from([("p".to_string(), [0, 0])])),
            (6, BTreeMap::from([("p".to_string(), [0, 0])])),
        ];
        let (ch2, clip2) = one_part_character(layer2, 8);
        // Segment: FROM = key 6 at time -2, TO = key 2; u = 2/4.
        let v = evaluate(&ch2, &clip2, 0.0)["p"].transform.dx;
        assert!((v - 40.0).abs() < 1e-9, "pre-first-key segment {v}");
    }

    #[test]
    fn one_shot_holds_both_ends_and_open_flattens_end_tangents() {
        // D-04. fb_hermite one-shot: outside the key range the end
        // keys hold (no wrap, no extrapolation).
        let mut layer = ClipLayer::hermite(
            "absolute",
            vec![
                (
                    0,
                    BTreeMap::from([("p".to_string(), PartKey::Transform([0, 0, 0, 1000]))]),
                ),
                (
                    4,
                    BTreeMap::from([("p".to_string(), PartKey::Transform([40_000, 0, 0, 1000]))]),
                ),
            ],
        );
        layer.wrap_mode = "one-shot".to_string();
        let (ch, clip) = one_part_character(layer, 8);
        assert!(evaluate(&ch, &clip, 6.0)["p"].transform.dx - 40.0 < 1e-9);
        assert!(evaluate(&ch, &clip, 100.0)["p"].transform.dx - 40.0 < 1e-9);
        assert!(evaluate(&ch, &clip, -2.0)["p"].transform.dx.abs() < 1e-9);
        // Open form via sample_open: endpoint tangents forced 0.
        let pts = track(&[(0.0, 0.0), (2.0, 10.0), (4.0, 0.0)]);
        assert!((sample_open(&pts, 1.0, false) - 5.0).abs() < 1e-9);
        assert!((sample_open(&pts, 3.0, false) - 5.0).abs() < 1e-9);
        assert_eq!(sample_open(&pts, -3.0, false), 0.0);
        assert_eq!(sample_open(&pts, 99.0, false), 0.0);
        // A one-shot maji layer clamps the same way.
        let mut mlayer = ClipLayer::maji_ease(
            "absolute",
            vec![
                (
                    0,
                    BTreeMap::from([("p".to_string(), PartKey::Transform([0, 0, 0, 1000]))]),
                ),
                (
                    4,
                    BTreeMap::from([("p".to_string(), PartKey::Transform([40_000, 0, 0, 1000]))]),
                ),
            ],
        );
        mlayer.wrap_mode = "one-shot".to_string();
        let (ch2, clip2) = one_part_character(mlayer, 8);
        assert!(evaluate(&ch2, &clip2, 7.0)["p"].transform.dx - 40.0 < 1e-9);
    }

    #[test]
    fn face_damping_blends_named_parts_toward_phase_zero() {
        // D-07: damp 1000 -> the named part sits at its phase-0
        // pose at every phase; damp 500 -> halfway; unnamed parts
        // are untouched.
        let mk = |damp: i64| {
            let mut ch = Character::new("damp-test");
            ch.cell_px = (100, 100);
            for name in ["face", "arm"] {
                ch.parts.push(Part {
                    name: name.into(),
                    cell: (0, 0),
                    at: (0, 0),
                    pivot: (50, 50),
                    z: 0,
                    color: 0,
                    visible: true,
                    parent: None,
                });
            }
            let layer = ClipLayer::hermite(
                "absolute",
                vec![
                    (
                        0,
                        BTreeMap::from([
                            ("face".to_string(), PartKey::Transform([0, 0, 0, 1000])),
                            ("arm".to_string(), PartKey::Transform([0, 0, 0, 1000])),
                        ]),
                    ),
                    (
                        4,
                        BTreeMap::from([
                            ("face".to_string(), PartKey::Transform([40_000, 0, 0, 1000])),
                            ("arm".to_string(), PartKey::Transform([40_000, 0, 0, 1000])),
                        ]),
                    ),
                ],
            );
            let mut clip = Clip::new("c", 33, 8, "c.png", (100, 100), vec![layer]);
            clip.face_damp_milli = damp;
            clip.damp_parts = vec!["face".to_string()];
            (ch, clip)
        };
        let (ch, clip) = mk(1000);
        let pose = evaluate(&ch, &clip, 4.0);
        assert!(
            pose["face"].transform.dx.abs() < 1e-9,
            "fully damped: {pose:?}"
        );
        assert!(
            (pose["arm"].transform.dx - 40.0).abs() < 1e-9,
            "arm undamped"
        );
        let (ch, clip) = mk(500);
        let pose = evaluate(&ch, &clip, 4.0);
        assert!(
            (pose["face"].transform.dx - 20.0).abs() < 1e-9,
            "half damped: {:?}",
            pose["face"]
        );
        let (ch, clip) = mk(0);
        let pose = evaluate(&ch, &clip, 4.0);
        assert!(
            (pose["face"].transform.dx - 40.0).abs() < 1e-9,
            "damp 0 = unchanged"
        );
    }

    #[test]
    fn flip_y_negates_the_composed_subtree_about_the_root() {
        // D-08: with flip_y set, the root's subtree mirrors
        // vertically — including an additive layer's contribution,
        // because the post-pass runs after composition.
        let (ch, mut clip) = rig_character();
        // The thigh's bind pivot sits 10 px below the torso's.
        // Add an additive layer pushing the thigh +5 px in y.
        clip.layers.push(ClipLayer::hermite(
            "additive",
            vec![(
                0,
                BTreeMap::from([("thigh".to_string(), PartKey::Transform([0, 5000, 0, 0]))]),
            )],
        ));
        let plain = solve(&ch, &evaluate(&ch, &clip, 0.0));
        clip.flip_y = true;
        let flipped = solve(&ch, &evaluate(&ch, &clip, 0.0));
        let (tp, tf) = (plain["torso"].pos, flipped["torso"].pos);
        assert_eq!(tp, tf, "the root pivot itself does not move");
        assert!(flipped["torso"].mirrored && !plain["torso"].mirrored);
        // Thigh pivot offset from the torso pivot: (0, +10 bind +5
        // additive) -> mirrored to (0, -15).
        let off_p = (plain["thigh"].pos.0 - tp.0, plain["thigh"].pos.1 - tp.1);
        let off_f = (flipped["thigh"].pos.0 - tf.0, flipped["thigh"].pos.1 - tf.1);
        assert!((off_p.1 - 15.0).abs() < 1e-9, "unflipped offset {off_p:?}");
        assert!((off_f.1 + 15.0).abs() < 1e-9, "flipped offset {off_f:?}");
        assert!((off_f.0 - off_p.0).abs() < 1e-9, "x unchanged");
        // The root's own rendering mirrors about its pivot: the
        // cell-top point lands as far below as it was above.
        let torso_part = ch.part("torso").unwrap().clone();
        let top = (torso_part.pivot.0 as f64, 0.0);
        let wp = world_point(&plain["torso"], &torso_part, top);
        let wf = world_point(&flipped["torso"], &torso_part, top);
        assert!((wp.1 - (tp.1 - 50.0)).abs() < 1e-9);
        assert!((wf.1 - (tf.1 + 50.0)).abs() < 1e-9);
    }

    #[test]
    fn step_layers_wrap_hold_before_their_first_key() {
        // D-12 in the fractional evaluator: a step layer keyed only
        // at tick 6 of 12 applies that key at phase 0.
        let layer = ClipLayer::step(
            "absolute",
            vec![(
                6,
                BTreeMap::from([("p".to_string(), PartKey::Offset(1, 2))]),
            )],
        );
        let (ch, clip) = one_part_character(layer, 12);
        let pose = evaluate(&ch, &clip, 0.0);
        assert_eq!(pose["p"].transform.dx, 100.0);
        assert_eq!(pose["p"].transform.dy, 200.0);
        let pose = evaluate(&ch, &clip, 3.5);
        assert_eq!(pose["p"].transform.dx, 100.0, "still the wrap-held key");
    }

    #[test]
    fn guide_stage_pulls_toward_the_curve_with_a_tanh_clamp() {
        // D-14: allowance 0 hard-pins; a finite allowance bounds
        // the deviation to allowance*tanh(err/allowance).
        let mk = |allowance: i64| {
            let layer = ClipLayer::hermite(
                "absolute",
                vec![(
                    0,
                    BTreeMap::from([("p".to_string(), PartKey::Transform([9000, 0, 0, 1000]))]),
                )],
            );
            let (ch, mut clip) = one_part_character(layer, 8);
            clip.guides = vec![crate::model::Guide {
                part: "p".to_string(),
                channel: 0,
                allowance_milli: allowance,
                keys: vec![(0, 0), (4000, 10_000)],
            }];
            (ch, clip)
        };
        // Curve at phase 2 (milli-frame 2000): endpoints tangents 0
        // -> 10 px * smoothstep(0.5) = 5 px.
        let (ch, clip) = mk(0);
        let dx = evaluate(&ch, &clip, 2.0)["p"].transform.dx;
        assert!((dx - 5.0).abs() < 1e-9, "hard pin to the curve: {dx}");
        let (ch, clip) = mk(2000);
        let dx = evaluate(&ch, &clip, 2.0)["p"].transform.dx;
        let want = 5.0 + 2.0 * (4.0f64 / 2.0).tanh();
        assert!((dx - want).abs() < 1e-9, "tanh clamp: {dx} want {want}");
        assert!(dx < 7.0 && dx > 6.9, "bounded by the allowance");
    }

    #[test]
    fn boy_profile_gates_sin_se_and_truncates_the_keyframe_path() {
        // D-06. Eight parts so indices 3 and 7 both exist.
        let mut ch = Character::new("boy-test");
        ch.cell_px = (100, 100);
        for i in 0..8 {
            ch.parts.push(Part {
                name: format!("b{i}"),
                cell: (0, 0),
                at: (0, 0),
                pivot: (50, 50),
                z: 0,
                color: 0,
                visible: true,
                parent: None,
            });
        }
        // b0: two keys -> sin_se. b3 and b7: four keys -> keyframe
        // path with the scale gate (only index 7 keeps its scale).
        let keys = vec![
            (
                0,
                BTreeMap::from([
                    ("b0".to_string(), PartKey::Transform([0, 0, 0, 1000])),
                    ("b3".to_string(), PartKey::Transform([0, 0, 0, 2000])),
                    ("b7".to_string(), PartKey::Transform([0, 0, 0, 2000])),
                ]),
            ),
            (
                2,
                BTreeMap::from([
                    ("b3".to_string(), PartKey::Transform([2000, 0, 0, 2000])),
                    ("b7".to_string(), PartKey::Transform([2000, 0, 0, 2000])),
                ]),
            ),
            (
                4,
                BTreeMap::from([
                    ("b0".to_string(), PartKey::Transform([8000, 0, 0, 1000])),
                    ("b3".to_string(), PartKey::Transform([0, 0, 0, 2000])),
                    ("b7".to_string(), PartKey::Transform([0, 0, 0, 2000])),
                ]),
            ),
            (
                6,
                BTreeMap::from([
                    ("b3".to_string(), PartKey::Transform([-2000, 0, 0, 2000])),
                    ("b7".to_string(), PartKey::Transform([-2000, 0, 0, 2000])),
                ]),
            ),
        ];
        let mut clip = Clip::new(
            "boy",
            33,
            8,
            "boy.png",
            (100, 100),
            vec![ClipLayer::maji_ease("absolute", keys)],
        );
        clip.rig_profile = "maji-boy".to_string();
        let pose = evaluate(&ch, &clip, 0.0);
        // sin_se at counter 0: cycle 0 -> mean of S (0) and E (8) = 4.
        assert!(
            (pose["b0"].transform.dx - 4.0).abs() < 1e-9,
            "sin_se mean: {:?}",
            pose["b0"]
        );
        // Keyframe path at phase 0 samples the -0.25-period shifted
        // phase (frame 6 of 8): dx = -2 px for both.
        assert!(
            (pose["b3"].transform.dx - (-2.0)).abs() < 1e-9,
            "{:?}",
            pose["b3"]
        );
        assert!(
            (pose["b7"].transform.dx - (-2.0)).abs() < 1e-9,
            "{:?}",
            pose["b7"]
        );
        // The scale gate: index 3 truncated to bind, index 7 keeps 2.0.
        assert!(
            (pose["b3"].transform.scale - 1.0).abs() < 1e-9,
            "gate: {:?}",
            pose["b3"]
        );
        assert!(
            (pose["b7"].transform.scale - 2.0).abs() < 1e-9,
            "index 7: {:?}",
            pose["b7"]
        );
    }

    #[test]
    fn angular_output_is_wrapped_at_the_sampler_boundary() {
        // D-15: a track accumulating past pi returns the wrapped
        // representative everywhere.
        let deg = std::f64::consts::PI / 180.0;
        let pts = track(&[
            (0.0, 0.0),
            (3.0, 170.0 * deg),
            (6.0, 340.0 * deg),
            (9.0, 510.0 * deg),
        ]);
        let mut x = 0.0;
        while x < 12.0 {
            let v = sample_track(&pts, 12.0, x, true);
            assert!(v.abs() <= std::f64::consts::PI + 1e-9, "at {x}: {v}");
            x += 0.1;
        }
        // At the 340-degree key the wrapped value is -20 degrees.
        let at_key = sample_track(&pts, 12.0, 6.0, true);
        assert!(
            (at_key - (-20.0 * deg)).abs() < 1e-9,
            "wrapped key {at_key}"
        );
    }

    fn rig_character() -> (Character, Clip) {
        let mut ch = Character::new("rig-test");
        ch.cell_px = (100, 100);
        let mk = |name: &str, at: (i64, i64), pivot: (i64, i64), parent: Option<&str>| Part {
            name: name.into(),
            cell: (0, 0),
            at,
            pivot,
            z: 0,
            color: 0,
            visible: true,
            parent: parent.map(str::to_string),
        };
        // torso pivot at (150, 150); thigh hangs from it, pivot at
        // (150, 160); shin hangs from the thigh, pivot at (150, 220).
        ch.parts.push(mk("torso", (1, 1), (50, 50), None));
        ch.parts.push(mk("thigh", (1, 1), (50, 60), Some("torso")));
        ch.parts.push(mk("shin", (1, 2), (50, 20), Some("thigh")));
        let layer = ClipLayer::hermite(
            "absolute",
            vec![
                (
                    0,
                    BTreeMap::from([("thigh".to_string(), PartKey::Transform([0, 0, 0, 1000]))]),
                ),
                (
                    6,
                    BTreeMap::from([("thigh".to_string(), PartKey::Transform([0, 0, 1571, 1000]))]),
                ),
            ],
        );
        let clip = Clip::new("swing", 33, 12, "swing.png", (300, 300), vec![layer]);
        (ch, clip)
    }

    #[test]
    fn fk_child_follows_parent_rotation() {
        let (ch, clip) = rig_character();
        // At phase 6 the thigh is keyed at +90deg (1571 mrad): the
        // shin's pivot (bind 60px below the thigh's pivot, straight
        // down) must land 60px to the LEFT of the thigh pivot
        // (rotating (0, +60) by +90deg in y-down space gives (-60, 0)).
        let pose = evaluate(&ch, &clip, 6.0);
        let worlds = solve(&ch, &pose);
        let thigh = worlds["thigh"];
        let shin = worlds["shin"];
        assert!((shin.pos.0 - (thigh.pos.0 - 60.0)).abs() < 0.05, "{shin:?}");
        assert!((shin.pos.1 - thigh.pos.1).abs() < 0.05, "{shin:?}");
        assert!((shin.rot - thigh.rot).abs() < 1e-9);
    }

    #[test]
    fn unkeyed_part_evaluates_to_identity_at_bind() {
        let (ch, clip) = rig_character();
        let pose = evaluate(&ch, &clip, 3.0);
        assert_eq!(pose["torso"].transform, Transform::IDENTITY);
        assert_eq!(pose["torso"].cell, (0, 0));
        let worlds = solve(&ch, &pose);
        assert_eq!(worlds["torso"].pos, (150.0, 150.0));
    }
}
