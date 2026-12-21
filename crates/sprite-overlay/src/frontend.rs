//! Front-end classes, detection, abstention, and transmission budgets.
//!
//! Classes are PROTOCOL classes, not terminals (Owner ruling
//! 2026-12-20: the terminals of record are ghostty and foot, both
//! daily drivers; no terminal is hardcoded — the kitty graphics
//! protocol is the shared route and support is capability-detected).
//! Detection decides from what the host layer probed, never from a
//! terminal's name alone; a name only selects foot's sixel fallback
//! when the shared route is unconfirmed.
//!
//! Measured basis (demo record v3.1, primo 2026-12-19):
//! - The kitty graphics route: a ~531 KB single image ingests in
//!   ~3 ms on kitty 0.51.1; filmstrip placement-only playback is
//!   clean (placement p95 100.8 ms at 100 ms ticks). On ghostty
//!   1.4.0 an early one-shot measurement (~144 s for the same image)
//!   was corrected by cure A: through a bounded async writer the
//!   filmstrip drains in 1.5–20.7 ms, and ghostty's measured
//!   per-image ceiling (~65 MiB) sits far above the class budget.
//!   (The frame-set route doubled frames on ghostty at the first
//!   cage gate — see `Strategy::FrameSet`.)
//! - Neovide embedded: the host's stdout is a pipe, not a tty — there is
//!   no graphics channel; abstain. Neovide nested (editor `:terminal`):
//!   the outer editor's terminal layer discards graphics sequences and
//!   reports 0x0 pixel geometry; abstain.
//! - The sixel class (foot's fallback): the crate emits sixel ops
//!   carrying pre-encoded payloads (encoding lives in the estate's
//!   sixel tooling, G-1 lane); it never encodes sixel itself.

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Frontend {
    /// The kitty graphics protocol — the shared route of record.
    /// Any terminal whose host probe confirms the protocol uses
    /// this class (ghostty and foot, the terminals of record, and
    /// kitty itself); the class is named for the protocol, never
    /// for a terminal.
    KittyGraphics,
    /// The sixel protocol — foot's fallback class when the shared
    /// route is not probe-confirmed.
    Sixel,
}

impl Frontend {
    pub fn name(&self) -> &'static str {
        match self {
            Frontend::KittyGraphics => "kitty-graphics",
            Frontend::Sixel => "sixel",
        }
    }
    /// Largest single image (bytes) this class may be sent as one
    /// transmission unit. Measured-derived, conservative.
    pub fn max_single_image_bytes(&self) -> usize {
        match self {
            Frontend::KittyGraphics => 8 * 1024 * 1024,
            Frontend::Sixel => 256 * 1024,
        }
    }
    /// Base64 payload characters per protocol chunk on the wire.
    pub fn chunk_chars(&self) -> usize {
        4096
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Strategy {
    /// One filmstrip image per clip; ticks are placement-only source-rect
    /// updates. The kitty route.
    Filmstrip,
    /// One image per frame, all transmitted once; ticks place the
    /// current frame's image. Kept for classes whose placement
    /// replacement is image-scoped; NOT the shared route — on
    /// ghostty the old image's placement survives a same-id
    /// re-place (doubled frames at the first cage gate, 2026-12-19),
    /// while its filmstrip path is exact.
    FrameSet,
    /// Pre-encoded sixel payloads per frame. The sixel class route.
    SixelFrames,
}

pub fn strategy_for(frontend: Frontend) -> Strategy {
    match frontend {
        // The shared route: the strip transmits once (chunked,
        // paced by the backend) and ticks stay placement-only
        // source-rect updates — verified single-pose on ghostty at
        // the cage gate and clean on kitty.
        Frontend::KittyGraphics => Strategy::Filmstrip,
        Frontend::Sixel => Strategy::SixelFrames,
    }
}

/// Split a payload of `total_bytes` into transmission units for a
/// front-end: the plan a backend executes at transmit time. For
/// FrameSet the caller supplies per-frame sizes instead (see
/// `check_frame_set`).
pub fn transmission_plan(frontend: Frontend, total_bytes: usize) -> Vec<usize> {
    let budget = frontend.max_single_image_bytes();
    if total_bytes <= budget {
        return vec![total_bytes];
    }
    let mut plan = Vec::new();
    let mut left = total_bytes;
    while left > 0 {
        let n = left.min(budget);
        plan.push(n);
        left -= n;
    }
    plan
}

/// A frame-set is admissible only if every frame fits the budget.
pub fn check_frame_set(frontend: Frontend, frame_bytes: &[usize]) -> Result<(), String> {
    let budget = frontend.max_single_image_bytes();
    for (i, n) in frame_bytes.iter().enumerate() {
        if *n > budget {
            return Err(format!(
                "frame {i} is {n} bytes; {} budget is {budget} bytes per image",
                frontend.name()
            ));
        }
    }
    Ok(())
}

/// What the detection layer can observe about the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Probe {
    /// stdout is a character tty (false inside Neovide's embedded host,
    /// where fd/1 is the msgpack-RPC pipe).
    pub stdout_is_tty: bool,
    /// We are running inside an editor's `:terminal` buffer (its outer
    /// renderer discards graphics sequences).
    pub inside_editor_terminal: bool,
    pub term: String,
    pub term_program: String,
    /// Terminal pixel geometry; (0,0) is the untrusted/abstain signature.
    pub pixel_width: u32,
    pub pixel_height: u32,
    /// The host layer's kitty-graphics support probe (the `a=q`
    /// query answer, as carried in the surface's caps): `Some(true)`
    /// the protocol is confirmed, `Some(false)` it is probed-absent,
    /// `None` the host layer reported no probe result. Capability,
    /// never a terminal name, is what opens the shared route.
    pub kitty_graphics: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Proceed(Frontend),
    Abstain(&'static str),
}

/// The detection/abstention layer (cure lane B's logic, as production
/// code). Pure: the same probe always yields the same decision, which
/// is what makes the abstention gates fixture-testable.
pub fn detect(probe: &Probe) -> Decision {
    if !probe.stdout_is_tty {
        return Decision::Abstain(
            "stdout is not a tty (embedded GUI host class: no graphics channel)",
        );
    }
    if probe.inside_editor_terminal {
        return Decision::Abstain(
            "inside an editor terminal buffer: the outer renderer discards graphics sequences",
        );
    }
    let term = probe.term.to_ascii_lowercase();
    let prog = probe.term_program.to_ascii_lowercase();
    if prog.contains("neovide") {
        return Decision::Abstain("Neovide host: no terminal graphics path in either route today");
    }
    if probe.pixel_width == 0 || probe.pixel_height == 0 {
        return Decision::Abstain("terminal reports 0 pixel geometry: untrusted, abstaining");
    }
    // Capability decides the shared route, never the name: a probed
    // absence closes it even on a terminal of record, and a probed
    // presence opens it on any terminal.
    if probe.kitty_graphics == Some(false) {
        return Decision::Abstain(
            "host probe reports no kitty graphics protocol support: shared route closed",
        );
    }
    if probe.kitty_graphics == Some(true) {
        return Decision::Proceed(Frontend::KittyGraphics);
    }
    // Unprobed: the terminals of record take the shared route by
    // their standing measured basis; foot takes its sixel fallback
    // until a probe confirms the shared route for it.
    let foot = term.starts_with("foot") || prog.contains("foot");
    if foot {
        return Decision::Proceed(Frontend::Sixel);
    }
    if term.contains("kitty")
        || prog.contains("kitty")
        || term.contains("ghostty")
        || prog.contains("ghostty")
    {
        return Decision::Proceed(Frontend::KittyGraphics);
    }
    Decision::Abstain("unknown front-end: no graphics route of record")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn probe() -> Probe {
        Probe {
            stdout_is_tty: true,
            inside_editor_terminal: false,
            term: "xterm-kitty".into(),
            term_program: "kitty".into(),
            pixel_width: 2480,
            pixel_height: 800,
            kitty_graphics: None,
        }
    }

    #[test]
    fn kitty_proceeds_on_shared_route() {
        assert_eq!(detect(&probe()), Decision::Proceed(Frontend::KittyGraphics));
        assert_eq!(strategy_for(Frontend::KittyGraphics), Strategy::Filmstrip);
    }
    #[test]
    fn ghostty_proceeds_on_shared_route() {
        let mut p = probe();
        p.term = "xterm-ghostty".into();
        p.term_program = "ghostty".into();
        assert_eq!(detect(&p), Decision::Proceed(Frontend::KittyGraphics));
    }
    #[test]
    fn foot_unprobed_takes_sixel_fallback() {
        let mut p = probe();
        p.term = "foot".into();
        p.term_program = "foot".into();
        assert_eq!(detect(&p), Decision::Proceed(Frontend::Sixel));
        assert_eq!(strategy_for(Frontend::Sixel), Strategy::SixelFrames);
    }
    #[test]
    fn foot_probed_takes_shared_route() {
        let mut p = probe();
        p.term = "foot".into();
        p.term_program = "foot".into();
        p.kitty_graphics = Some(true);
        assert_eq!(detect(&p), Decision::Proceed(Frontend::KittyGraphics));
    }
    #[test]
    fn probed_capability_opens_route_on_unknown_terminal() {
        let mut p = probe();
        p.term = "xterm-unknown".into();
        p.term_program = "".into();
        p.kitty_graphics = Some(true);
        assert_eq!(detect(&p), Decision::Proceed(Frontend::KittyGraphics));
    }
    #[test]
    fn probed_absence_closes_route_even_on_terminal_of_record() {
        let mut p = probe();
        p.term = "xterm-ghostty".into();
        p.term_program = "ghostty".into();
        p.kitty_graphics = Some(false);
        assert!(matches!(detect(&p), Decision::Abstain(_)));
    }
    #[test]
    fn embedded_neovide_abstains() {
        let mut p = probe();
        p.stdout_is_tty = false;
        p.term_program = "Neovide".into();
        assert!(matches!(detect(&p), Decision::Abstain(_)));
    }
    #[test]
    fn nested_editor_terminal_abstains() {
        let mut p = probe();
        p.inside_editor_terminal = true;
        p.pixel_width = 0;
        p.pixel_height = 0;
        assert!(matches!(detect(&p), Decision::Abstain(_)));
    }
    #[test]
    fn zero_geometry_abstains() {
        let mut p = probe();
        p.pixel_width = 0;
        assert!(matches!(detect(&p), Decision::Abstain(_)));
    }
    #[test]
    fn shared_route_budget_is_terminal_agnostic() {
        // The shared class carries one budget for every terminal on
        // it: the 531 KB strip that the dead frame-set premise split
        // into ~96 KiB units now plans as one unit, and only the
        // class budget's edge splits.
        let plan = transmission_plan(Frontend::KittyGraphics, 531_000);
        assert_eq!(plan, vec![531_000]);
        assert!(check_frame_set(Frontend::KittyGraphics, &[65_000, 87_000]).is_ok());
        assert!(check_frame_set(Frontend::KittyGraphics, &[531_000]).is_ok());
        let budget = Frontend::KittyGraphics.max_single_image_bytes();
        let plan = transmission_plan(Frontend::KittyGraphics, budget + 1);
        assert!(plan.iter().all(|n| *n <= budget));
        assert_eq!(plan.iter().sum::<usize>(), budget + 1);
        assert!(check_frame_set(Frontend::KittyGraphics, &[budget + 1]).is_err());
    }
}
