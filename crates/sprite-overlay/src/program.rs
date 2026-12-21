//! The tick programme (sprite-character/3): the deterministic
//! clock layer and the multi-clip composition the EVALUATOR-SPEC
//! defines around single-clip evaluation.
//!
//! **Clocks (§4.1).** Stepping runs at 60 Hz; presentation at
//! 30 Hz (every second tick). A clip's phase is a pure function of
//! the integer tick count, stated in exact rational form:
//! phase_frames(n) = n·fps/60 with an explicit `fps`, else
//! n·50/(3·frame_ms) (fps = 1000/frame_ms). Nothing in this module
//! reads a wall clock.
//!
//! **Composition (§5), one tick:** 1 — events fire on the phase
//! intervals crossed since the previous tick; 2 — the base clip
//! evaluates; 3 — face-swing damping (inside `crate::rig`); 4 —
//! reaction clips compose additively in start order; 5 — the guide
//! correction; 6 — the flipY post-pass; 7 — hands (the crate has no
//! hand sub-rig class; the stage is empty by construction); 8 —
//! the boy rig's base pose merges; 9 — boy clip offsets (the boy
//! clip's own additive layers, inside its evaluation).
//!
//! **Events (§6).** Each event key fires when its phase lies in
//! (prev, cur] on its clock stream — female (the base clip), or
//! boy-vaginal / boy-oral (the attached boy clip's phase, carrying
//! the −0.25-period offset; with one boy clip attached both boy
//! streams read it). **Drop semantics:** a discontinuity — a seek,
//! or ticks evaluated while the rig is out of view — silently
//! re-bases the registers and fires nothing, including keys inside
//! the gap. Catch-up firing would be a conformance failure.
//!
//! **Reaction clips (§3.4/§4.2).** A "clip" event starts the named
//! clip (re-starting a running one resets its frame counter to 0).
//! A running clip has a float frame counter; at each tick its
//! u = frame / duration is computed *before* the counter increments,
//! and a clip whose u ≥ 1 at a tick's start is removed before
//! composing. Parts a reaction keys that the base programme does
//! not are recorded in `touched_static` while any reaction touching
//! them runs, and restored (removed from the set — the pose itself
//! is base-only again) when the last one ends. Events authored
//! inside a reaction clip fire on its (lastU, u] interval, except
//! "clip" events, which are suppressed inside clips.

use crate::model::{Character, Clip, ClipEvent};
use crate::rig::{PartPose, STAGES_LAYERS_ONLY, apply_flip_y, apply_guides, evaluate_staged};
use std::collections::{BTreeMap, BTreeSet};

/// The stepping rate (Hz) and the presentation rate (Hz): the
/// evaluator's rate pair (EVALUATOR-SPEC §4.1).
pub const STEP_HZ: u64 = 60;
pub const PRESENT_HZ: u64 = 30;
/// Stepping ticks per presented frame (2 at the canonical pair).
pub const STEPS_PER_PRESENTED: u64 = STEP_HZ / PRESENT_HZ;

/// A clip's rate in frames/second: the explicit `fps` when the
/// document carries one, else 1000/frame_ms.
pub fn clip_fps(clip: &Clip) -> f64 {
    clip.fps
        .map(|f| f as f64)
        .unwrap_or(1000.0 / clip.frame_ms.max(1) as f64)
}

/// A clip's phase (in its own frame units, fractional) at stepping
/// tick n — an exact rational evaluated once: n·fps/60, or
/// n·50/(3·frame_ms) when the rate derives from frame_ms.
pub fn clip_phase_frames(clip: &Clip, tick: u64) -> f64 {
    match clip.fps {
        Some(f) => (tick as f64 * f as f64) / STEP_HZ as f64,
        None => (tick as f64 * 50.0) / (3.0 * clip.frame_ms.max(1) as f64),
    }
}

/// A clip's duration in stepping ticks (the reaction-clip frame
/// counter's denominator): frames / frames-per-tick.
fn duration_ticks(clip: &Clip) -> f64 {
    clip.frames as f64 * STEP_HZ as f64 / clip_fps(clip)
}

/// True when the phase key p ∈ [0, 1) lies in the interval
/// (prev, cur] of a monotonically advancing raw (unwrapped) phase.
fn crossed(prev: f64, cur: f64, p: f64) -> bool {
    (cur - p).floor() - (prev - p).floor() > 0.0
}

/// The parts a clip keys anywhere (transform keys or cell
/// overrides, any layer).
fn keyed_parts(clip: &Clip) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for layer in &clip.layers {
        for (_, parts) in &layer.keys {
            out.extend(parts.keys().cloned());
        }
        for (_, cells) in &layer.cells {
            out.extend(cells.keys().cloned());
        }
    }
    out
}

/// The parts a clip keys that neither the base clip nor the boy
/// clip keys — the static (non-animated) base parts a reaction
/// clip touches, in the source's sense.
fn static_parts_of(
    clip: &Clip,
    base_keyed: &BTreeSet<String>,
    boy_keyed: &BTreeSet<String>,
) -> BTreeSet<String> {
    keyed_parts(clip)
        .into_iter()
        .filter(|p| !base_keyed.contains(p) && !boy_keyed.contains(p))
        .collect()
}

struct ActiveClip {
    clip: usize,
    /// Float frame counter in stepping ticks.
    frame: f64,
    last_u: f64,
    /// Parts this clip touches that the base programme does not key.
    statics: BTreeSet<String>,
}

/// A running programme: a base clip, an optional boy clip, the
/// event registers, and the active reaction clips. Deterministic:
/// the pose and the event log at any tick are a pure function of
/// (character, base, boy, the tick sequence since construction or
/// the last seek).
pub struct Player {
    ch: Character,
    base: usize,
    boy: Option<usize>,
    /// The next tick to evaluate.
    next: u64,
    /// Raw (unwrapped) normalised phases at the last evaluated
    /// tick, per clock stream: [female, boy-vaginal, boy-oral].
    prev: [f64; 3],
    in_view: bool,
    active: Vec<ActiveClip>,
    touched_static: BTreeSet<String>,
    log: Vec<(u64, ClipEvent)>,
    base_keyed: BTreeSet<String>,
    boy_keyed: BTreeSet<String>,
}

impl Player {
    pub fn new(ch: Character, base: &str, boy: Option<&str>) -> Result<Player, String> {
        let base_idx = ch
            .clips
            .iter()
            .position(|c| c.name == base)
            .ok_or_else(|| format!("unknown base clip '{base}'"))?;
        let boy_idx = match boy {
            Some(name) => Some(
                ch.clips
                    .iter()
                    .position(|c| c.name == name)
                    .ok_or_else(|| format!("unknown boy clip '{name}'"))?,
            ),
            None => None,
        };
        let base_keyed = keyed_parts(&ch.clips[base_idx]);
        let boy_keyed = boy_idx
            .map(|i| keyed_parts(&ch.clips[i]))
            .unwrap_or_default();
        let mut p = Player {
            ch,
            base: base_idx,
            boy: boy_idx,
            next: 0,
            prev: [0.0; 3],
            in_view: true,
            active: Vec::new(),
            touched_static: BTreeSet::new(),
            log: Vec::new(),
            base_keyed,
            boy_keyed,
        };
        p.prev = p.phases(0);
        Ok(p)
    }

    /// Raw normalised phases of the three clock streams at a tick.
    /// The boy streams carry the −0.25-period offset (§4.2).
    fn phases(&self, tick: u64) -> [f64; 3] {
        let b = &self.ch.clips[self.base];
        let female = clip_phase_frames(b, tick) / b.frames.max(1) as f64;
        let boy_phase = self.boy.map(|i| {
            let bc = &self.ch.clips[i];
            clip_phase_frames(bc, tick) / bc.frames.max(1) as f64 - 0.25
        });
        [female, boy_phase.unwrap_or(0.0), boy_phase.unwrap_or(0.0)]
    }

    fn clock_index(clock: &str) -> usize {
        match clock {
            "boy-vaginal" => 1,
            "boy-oral" => 2,
            _ => 0,
        }
    }

    /// The frames denominator of an event's clock stream.
    fn stream_frames(&self, clock: &str) -> f64 {
        if clock == "female" {
            self.ch.clips[self.base].frames.max(1) as f64
        } else {
            self.boy
                .map(|i| self.ch.clips[i].frames.max(1) as f64)
                .unwrap_or(1.0)
        }
    }

    /// Whether the rig is in view. While out of view, ticks re-base
    /// the event registers and fire nothing (drop semantics).
    pub fn set_in_view(&mut self, in_view: bool) {
        self.in_view = in_view;
    }

    /// Discontinuity: jump the programme clock to `tick`. The event
    /// registers re-base at the target tick and no keys fire for
    /// the gap — including on the next step. Active reaction clips
    /// keep their counters (they are time-based, not phase-based).
    pub fn seek(&mut self, tick: u64) {
        self.next = tick;
        self.prev = self.phases(tick);
    }

    pub fn tick(&self) -> u64 {
        self.next
    }

    /// Every event fired so far, with the tick it fired on.
    pub fn log(&self) -> &[(u64, ClipEvent)] {
        &self.log
    }

    /// Parts currently held by reaction clips that the base
    /// programme does not key (the static-part record; a part
    /// leaves the set when the last clip touching it ends — the
    /// restore act).
    pub fn touched_static(&self) -> &BTreeSet<String> {
        &self.touched_static
    }

    pub fn active_clips(&self) -> usize {
        self.active.len()
    }

    fn start_clip(&mut self, name: &str) {
        let Some(idx) = self.ch.clips.iter().position(|c| c.name == name) else {
            return;
        };
        if let Some(a) = self.active.iter_mut().find(|a| a.clip == idx) {
            // Re-starting a running clip resets its frame to 0.
            a.frame = 0.0;
            a.last_u = 0.0;
            return;
        }
        let statics = static_parts_of(&self.ch.clips[idx], &self.base_keyed, &self.boy_keyed);
        for p in &statics {
            self.touched_static.insert(p.clone());
        }
        self.active.push(ActiveClip {
            clip: idx,
            frame: 0.0,
            last_u: 0.0,
            statics,
        });
    }

    /// Advance one stepping tick: fire events, compose the pose at
    /// the current tick, advance the reaction counters. Returns the
    /// pose and the events fired on this tick.
    pub fn step(&mut self) -> (BTreeMap<String, PartPose>, Vec<ClipEvent>) {
        let t = self.next;
        let cur = self.phases(t);
        let mut fired: Vec<ClipEvent> = Vec::new();

        // Stage 1 — events on the base programme's tracks.
        if self.in_view {
            let events = self.ch.clips[self.base].events.clone();
            for ev in &events {
                let s = Self::clock_index(&ev.clock);
                if s > 0 && self.boy.is_none() {
                    continue;
                }
                let p = ev.tick as f64 / self.stream_frames(&ev.clock);
                if crossed(self.prev[s], cur[s], p) {
                    self.log.push((t, ev.clone()));
                    fired.push(ev.clone());
                    if ev.kind == "clip" {
                        self.start_clip(&ev.name);
                    }
                }
            }
        }
        self.prev = cur;

        // Reaction lifecycle at the tick's start: u is computed
        // from the counter BEFORE it increments; a clip at u ≥ 1 is
        // removed before composing (and its static parts restored
        // when no other active clip touches them).
        let mut compose: Vec<(usize, f64)> = Vec::new();
        let mut i = 0;
        while i < self.active.len() {
            let idx = self.active[i].clip;
            let dur = duration_ticks(&self.ch.clips[idx]).max(1.0);
            let u = self.active[i].frame / dur;
            if u >= 1.0 {
                let done = self.active.remove(i);
                for p in &done.statics {
                    if !self.active.iter().any(|a| a.statics.contains(p)) {
                        self.touched_static.remove(p);
                    }
                }
                continue;
            }
            // Clip-internal events fire for (lastU, u], except the
            // "clip" kind, which is suppressed inside clips.
            if self.in_view {
                let clip = &self.ch.clips[idx];
                for ev in &clip.events {
                    if ev.kind == "clip" {
                        continue;
                    }
                    let p = ev.tick as f64 / clip.frames.max(1) as f64;
                    if crossed(self.active[i].last_u, u, p) {
                        self.log.push((t, ev.clone()));
                        fired.push(ev.clone());
                    }
                }
            }
            self.active[i].last_u = u;
            compose.push((idx, u));
            i += 1;
        }

        // Stages 2+3 — the base clip (damping inside the evaluator).
        let base_clip = &self.ch.clips[self.base];
        let base_phase = clip_phase_frames(base_clip, t);
        let mut pose = evaluate_staged(&self.ch, base_clip, base_phase, false, STAGES_LAYERS_ONLY);

        // Stage 4 — reaction clips compose additively, in start
        // order, at their stored u.
        for (idx, u) in &compose {
            let rc = &self.ch.clips[*idx];
            let rpose = evaluate_staged(
                &self.ch,
                rc,
                u * rc.frames as f64,
                false,
                STAGES_LAYERS_ONLY,
            );
            let keyed = keyed_parts(rc);
            for name in &keyed {
                let (Some(dst), Some(src)) = (pose.get_mut(name), rpose.get(name)) else {
                    continue;
                };
                dst.transform = dst.transform.add(src.transform);
                dst.cell = src.cell;
            }
        }

        // Stage 5 — the guide correction, at the base phase.
        apply_guides(&mut pose, base_clip, base_phase);

        // Stage 6 — the flipY post-pass.
        if base_clip.flip_y {
            apply_flip_y(&self.ch, &mut pose);
        }

        // Stage 8 — the boy rig's base pose merges (its parts are
        // disjoint from the female rig's; the boy evaluation
        // carries the profile's own offsets internally).
        if let Some(bi) = self.boy {
            let bc = &self.ch.clips[bi];
            let bpose = evaluate_staged(
                &self.ch,
                bc,
                clip_phase_frames(bc, t),
                false,
                STAGES_LAYERS_ONLY,
            );
            for (name, pp) in bpose {
                if self.boy_keyed.contains(&name) {
                    pose.insert(name, pp);
                }
            }
        }

        // Counters advance after u was taken.
        for a in &mut self.active {
            a.frame += 1.0;
        }
        self.next += 1;
        (pose, fired)
    }

    /// Advance (with firing) up to and including `tick`, returning
    /// the pose at that tick. Asking for an earlier tick resets the
    /// programme and replays — the pose at a tick is a function of
    /// the tick sequence, never of the asking order.
    pub fn run_to(&mut self, tick: u64) -> BTreeMap<String, PartPose> {
        if tick < self.next && self.next > 0 {
            let base = self.ch.clips[self.base].name.clone();
            let boy = self.boy.map(|i| self.ch.clips[i].name.clone());
            let fresh = Player::new(self.ch.clone(), &base, boy.as_deref())
                .expect("clips came from this character");
            *self = fresh;
        }
        let mut pose = None;
        while self.next <= tick {
            pose = Some(self.step().0);
        }
        pose.expect("run_to always steps at least once")
    }

    /// The presented pose at presented-frame k: stepping tick 2k
    /// under the canonical rate pair.
    pub fn presented(&mut self, k: u64) -> BTreeMap<String, PartPose> {
        self.run_to(k * STEPS_PER_PRESENTED)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ClipLayer, Part, PartKey};
    use std::collections::BTreeMap;

    fn key(dx: i64, dy: i64, rot: i64, scale: i64) -> PartKey {
        PartKey::Transform([dx, dy, rot, scale])
    }

    fn fixture() -> Character {
        let mut ch = Character::new("prog-test");
        ch.cell_px = (100, 100);
        let mk = |name: &str, parent: Option<&str>| Part {
            name: name.into(),
            cell: (0, 0),
            at: (0, 0),
            pivot: (50, 50),
            z: 0,
            color: 0,
            visible: true,
            parent: parent.map(str::to_string),
        };
        ch.parts.push(mk("body", None));
        ch.parts.push(mk("hair", Some("body")));
        // Base clip: 10 frames at 60 fps (one frame per tick), keys
        // the body only.
        let mut main = Clip::new(
            "main",
            16,
            10,
            "main.png",
            (100, 100),
            vec![ClipLayer::hermite(
                "absolute",
                vec![
                    (
                        0,
                        BTreeMap::from([("body".to_string(), key(0, 0, 0, 1000))]),
                    ),
                    (
                        9,
                        BTreeMap::from([("body".to_string(), key(9000, 0, 0, 1000))]),
                    ),
                ],
            )],
        );
        main.fps = Some(60);
        // Reaction clip: 4 frames at 60 fps (4 ticks), additive,
        // keys the hair only (a static part for the base).
        let mut react = Clip::new(
            "react",
            16,
            4,
            "react.png",
            (100, 100),
            vec![ClipLayer::maji_ease(
                "additive",
                vec![
                    (
                        0,
                        BTreeMap::from([("hair".to_string(), key(1000, 0, 0, 0))]),
                    ),
                    (
                        3,
                        BTreeMap::from([("hair".to_string(), key(4000, 0, 0, 0))]),
                    ),
                ],
            )],
        );
        react.fps = Some(60);
        react.layers[0].eases = vec![(0, BTreeMap::from([("hair".to_string(), [0, 0])]))];
        ch.clips.push(main);
        ch.clips.push(react);
        ch
    }

    fn with_event(ch: &mut Character, tick: u64, kind: &str, name: &str) {
        ch.clips[0].events.push(ClipEvent {
            tick,
            kind: kind.to_string(),
            name: name.to_string(),
            clock: "female".to_string(),
        });
    }

    #[test]
    fn clock_phase_is_rational_and_rate_driven() {
        let ch = fixture();
        let main = &ch.clips[0];
        // 60 fps: one frame per stepping tick.
        assert_eq!(clip_phase_frames(main, 7), 7.0);
        // frame_ms-derived: 100 ms/frame -> a frame every 6 ticks.
        let mut slow = main.clone();
        slow.fps = None;
        slow.frame_ms = 100;
        assert!((clip_phase_frames(&slow, 6) - 1.0).abs() < 1e-12);
        assert!((clip_phase_frames(&slow, 3) - 0.5).abs() < 1e-12);
        // 30 fps: odd ticks land on half frames (D-09).
        let mut c30 = main.clone();
        c30.fps = Some(30);
        assert!((clip_phase_frames(&c30, 1) - 0.5).abs() < 1e-12);
    }

    #[test]
    fn fractional_stepping_differs_from_both_presented_neighbours() {
        // D-09's check: at 60 Hz stepping under a 30 fps clip, the
        // odd tick's pose differs from both neighbouring presented
        // frames, and the presented sequence is the even-tick subset.
        let mut ch = fixture();
        ch.clips[0].fps = Some(30);
        let mut p = Player::new(ch, "main", None).unwrap();
        let t0 = p.run_to(0)["body"].transform.dx;
        let t1 = p.run_to(1)["body"].transform.dx;
        let t2 = p.run_to(2)["body"].transform.dx;
        assert!(
            t1 > t0 && t1 < t2,
            "half-frame pose {t1} between {t0} and {t2}"
        );
        let mut p2 = Player::new(fixture(), "main", None).unwrap();
        p2.ch.clips[0].fps = Some(30);
        // presented(1) == the pose at stepping tick 2.
        let mut p3 = Player::new(p2.ch.clone(), "main", None).unwrap();
        assert_eq!(p2.presented(1), p3.run_to(2));
    }

    #[test]
    fn events_fire_on_interval_crossing_including_wrap() {
        let mut ch = fixture();
        with_event(&mut ch, 3, "se", "a");
        with_event(&mut ch, 0, "se", "wrap");
        let mut p = Player::new(ch, "main", None).unwrap();
        p.run_to(2);
        assert!(p.log().is_empty(), "nothing crossed yet: {:?}", p.log());
        p.run_to(3);
        assert_eq!(p.log().len(), 1);
        assert_eq!(p.log()[0].1.name, "a");
        assert_eq!(p.log()[0].0, 3);
        // The phase-0 key fires when the loop wraps (tick 10).
        p.run_to(9);
        assert_eq!(p.log().len(), 1);
        p.run_to(10);
        assert_eq!(p.log().len(), 2);
        assert_eq!(p.log()[1].1.name, "wrap");
    }

    #[test]
    fn discontinuity_and_view_drop_fire_nothing() {
        let mut ch = fixture();
        with_event(&mut ch, 5, "se", "gap");
        with_event(&mut ch, 9, "se", "after");
        let mut p = Player::new(ch, "main", None).unwrap();
        p.run_to(2);
        p.seek(8); // the gap (2, 8] is never evaluated: "gap" must not fire
        p.run_to(9);
        let names: Vec<&str> = p.log().iter().map(|(_, e)| e.name.as_str()).collect();
        assert_eq!(names, vec!["after"], "no catch-up firing across a seek");
        // Out of view: registers re-base silently.
        let mut ch2 = fixture();
        with_event(&mut ch2, 3, "se", "hidden");
        with_event(&mut ch2, 6, "se", "seen");
        let mut p2 = Player::new(ch2, "main", None).unwrap();
        p2.set_in_view(false);
        p2.run_to(5);
        p2.set_in_view(true);
        p2.run_to(6);
        let names: Vec<&str> = p2.log().iter().map(|(_, e)| e.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["seen"],
            "the hidden key dropped, never caught up"
        );
    }

    #[test]
    fn reaction_clip_lifecycle_and_static_restore() {
        let mut ch = fixture();
        with_event(&mut ch, 2, "clip", "react");
        let mut p = Player::new(ch, "main", None).unwrap();
        let pose = p.run_to(2);
        // Started this tick: u = 0 -> the tick-0 key applies.
        assert!((pose["hair"].transform.dx - 1.0).abs() < 1e-9);
        assert!(p.touched_static().contains("hair"));
        assert_eq!(p.active_clips(), 1);
        // Tick 3: u = 1/4, evaluated at frame 1.0 of 0->3 with
        // linear ease: 1000 + 3000/3 = 2000 milli-px = 2 px.
        let pose = p.run_to(3);
        assert!((pose["hair"].transform.dx - 2.0).abs() < 1e-9, "{pose:?}");
        // Tick 6: frame counter reaches 4 -> u = 1 at the tick's
        // start -> removed before composing; static part restored.
        let pose = p.run_to(6);
        assert_eq!(p.active_clips(), 0);
        assert!(p.touched_static().is_empty(), "restore empties the record");
        assert!((pose["hair"].transform.dx - 0.0).abs() < 1e-9);
    }

    #[test]
    fn reaction_restart_resets_the_frame_counter() {
        let mut ch = fixture();
        with_event(&mut ch, 2, "clip", "react");
        with_event(&mut ch, 4, "clip", "react");
        let mut p = Player::new(ch, "main", None).unwrap();
        // Without the restart, tick 5 would be u = 3/4 (frame 3.0,
        // dx 4.0). Restarted at tick 4: tick 5 is u = 1/4 -> 2.0.
        let pose = p.run_to(5);
        assert!(
            (pose["hair"].transform.dx - 2.0).abs() < 1e-9,
            "restart reset the counter: {pose:?}"
        );
    }

    #[test]
    fn clip_events_are_suppressed_inside_reaction_clips() {
        let mut ch = fixture();
        with_event(&mut ch, 2, "clip", "react");
        // The reaction clip carries its own events: a "se" (fires)
        // and a "clip" naming a second reaction (suppressed).
        ch.clips[1].events = vec![
            ClipEvent {
                tick: 2,
                kind: "se".to_string(),
                name: "inner".to_string(),
                clock: "female".to_string(),
            },
            ClipEvent {
                tick: 2,
                kind: "clip".to_string(),
                name: "react2".to_string(),
                clock: "female".to_string(),
            },
        ];
        let mut react2 = ch.clips[1].clone();
        react2.name = "react2".to_string();
        ch.clips.push(react2);
        let mut p = Player::new(ch, "main", None).unwrap();
        p.run_to(6);
        let names: Vec<&str> = p.log().iter().map(|(_, e)| e.name.as_str()).collect();
        assert!(names.contains(&"inner"), "internal se fires: {names:?}");
        assert_eq!(
            p.active_clips(),
            0,
            "react2 never started from inside a clip"
        );
    }

    #[test]
    fn twin_programmes_agree_exactly() {
        let mut ch = fixture();
        with_event(&mut ch, 2, "clip", "react");
        with_event(&mut ch, 7, "se", "x");
        let mut a = Player::new(ch.clone(), "main", None).unwrap();
        let mut b = Player::new(ch, "main", None).unwrap();
        let pa = a.run_to(23);
        let pb = b.run_to(23);
        assert_eq!(pa, pb);
        assert_eq!(a.log(), b.log());
    }

    #[test]
    fn boy_clip_merges_into_the_programme_pose() {
        let mut ch = fixture();
        ch.parts.push(Part {
            name: "boyarm".into(),
            cell: (0, 0),
            at: (0, 0),
            pivot: (50, 50),
            z: 0,
            color: 0,
            visible: true,
            parent: None,
        });
        let mut boy = Clip::new(
            "boy",
            16,
            8,
            "boy.png",
            (100, 100),
            vec![ClipLayer::maji_ease(
                "absolute",
                vec![
                    (
                        0,
                        BTreeMap::from([("boyarm".to_string(), key(0, 0, 0, 1000))]),
                    ),
                    (
                        4,
                        BTreeMap::from([("boyarm".to_string(), key(8000, 0, 0, 1000))]),
                    ),
                ],
            )],
        );
        boy.fps = Some(60);
        boy.rig_profile = "maji-boy".to_string();
        ch.clips.push(boy);
        let mut p = Player::new(ch, "main", Some("boy")).unwrap();
        let pose = p.run_to(0);
        // sin_se at counter 0: cycle = 0 -> the S/E mean = 4 px.
        assert!(
            (pose["boyarm"].transform.dx - 4.0).abs() < 1e-9,
            "boy part merged via sin_se: {:?}",
            pose["boyarm"]
        );
        // The female parts are untouched by the merge.
        assert!(pose.contains_key("body"));
    }
}
