# Design inputs from the sprite docs-fix batch — 2026-12-19

Filed by the docs-fix batch (register: hatch
`~/workspace/sprite-tui-docs-research-20261219/REGISTER.md`; batch record:
hatch `~/workspace/sprite-docs-fixes-20261219/RECORD.md`). These are
**binding inputs** to the overlay crate + creator TUI, measured on the
installed stack (kitty 0.51.1, ghostty 1.4.0, nvim 0.14.0-dev-29,
tmux 3.8a). The surface/player side of each item is already landed;
what follows is only what belongs to the crate/creator.

## 1. Alt-screen is a HARD constraint on the creator TUI (register M7)

Terminal image state does not survive screen switches: entering or
leaving the alternate screen, a terminal reset, or `ESC[2J` clears
placements (and a full reset clears image data). The creator TUI
lives in the alternate screen, so:

- The creator must emit placements **only inside its own alt-screen
  session**, and must **re-place after every redraw/focus event**
  that can coincide with a screen switch (the surface bridge's landed
  pattern: FocusGained + resize → forced re-place at the current
  anchor; eviction ENOENT → one re-transmit, cooldown + cap).
- A preview that alt-screens away (help pager, shell-out, suspend)
  must re-place on return — never assume the image survived.
- Treat image residence as a lease, not a fact (kitty's per-buffer
  quota is 320 MB decoded, shared with every other tool in the same
  terminal; unplaced images evict first). The eviction signal is an
  `ENOENT` placement reply; hearing it requires placements at `q=1`
  (q=2 suppresses too much: on kitty a `q=2` transmit gets no reply
  at all, not even the assignment OK — measured).

## 2. Keyboard protocol for the creator (register M8)

Crossterm defaults report only key presses, coarsely. Rigging
interactions (hold-to-drag, key-up commits, chorded nudges) need the
kitty keyboard protocol: **query support first, then push enhancement
flags `1|2|8`** (disambiguate escape codes | report event types |
report all keys as escape codes) via crossterm's
`PushKeyboardEnhancementFlags`, and **pop on exit including the panic
path** (a flags leak poisons the user's shell afterwards). Neither
installed terminal answered mode-2026 or keyboard queries in the
surface's probe set beyond kitty's graphics features — the creator
must negotiate, not assume.

## 3. Mode 2026 synchronized output (register M9)

Where DECRQM reports mode 2026 supported, wrap each frame's output
burst in BSU (`ESC[?2026h`) / ESU (`ESC[?2026l`) so previews never
tear. Measured on the installed builds: kitty 0.51.1 and ghostty
1.4.0 both answer **unsupported** — so today this is a negotiated
no-op, and the code path must be probe-gated exactly like the
surface's (caps struct, `--caps` file shape:
`caps graphics=.. placeholders=.. cursor_policy=.. anim_load=..
anim_control=.. anim_compose=.. sync2026=..`).

## 4. tmux (register M1)

Inside tmux, graphics reach the outer terminal only with
`allow-passthrough` on/all plus the DCS passthrough envelope
(`ESC P tmux;` … `ESC \`, every inner ESC doubled). Off (the default
since tmux 3.3a) means silent nothing — the crate's detection must
classify it and abstain by name with the remedy, as the surface
driver and Lua anchor now do. Note: primo's global is `on`, so test
the off branch with a **pane** option override.

## 5. Capability by query, never by name (register C1/M2/M12) — and a correction to this crate's frontend

The surface now probes (`a=q` support query + `e=` feature queries +
DECRQM, DA1 last) and passes a caps file; the crate should consume
the same caps shape rather than growing a second detector.
**Correction flagged, not edited:** this crate's `frontend.rs`
hardcodes a ghostty frame-set strategy justified by the "~144 s
ghostty ingestion" claim. That claim was corrected by cure A
(2026-12-19): through a bounded async writer the filmstrip drains
on ghostty in 1.5–20.7 ms and the surface now runs the strip profile
on ghostty by caps default (gates green). The frame-set strategy may
still be right for the crate's own reasons, but its stated premise is
dead — re-justify or simplify when next touched. Measured ghostty
1.4.0 matrix for reference: graphics ✓ (strip + source-rect),
placeholders ✗, animation ✗, cursor-policy not echoed, mode 2026 ✗;
payload ceiling ~65 MiB per image (the surface's converter refuses
strips above it at compile time).

**Resolved (2026-12-20, Pax-owed cure, as amended by the Owner's
terminals-of-record ruling the same day):** `frontend.rs` no longer
carries the frame-set-era ghostty premise, and no terminal is
hardcoded anywhere in the crate's classes. The front-end classes are
protocol classes — `KittyGraphics` (the shared route) and `Sixel`
(foot's fallback) — detection is capability-first (`Probe` carries
the host layer's kitty-graphics probe result: a probed absence
closes the shared route even on a terminal of record, a probed
presence opens it on any terminal; unprobed, ghostty takes the
shared route on its measured basis and foot takes sixel until a
probe confirms the route for it). The terminals of record, ghostty
and foot, are both supported; the shared class carries one
transmission budget, asserted by the budget test; the engine.rs
comments naming a live "ghostty frame-set" route were corrected.
The `FrameSet` strategy variant remains for image-scoped classes;
no current class selects it.

## 6. Deletes need the assigned id (measured, kitty 0.51.1)

Kitty does **not** resolve the `I=` image number for delete commands
(`d=I,I=<n>` is a silent no-op); working deletes use the
terminal-assigned id from the transmit's OK reply
(`d=i,i=<id>,p=<pid>` / `d=I,i=<id>`). Any crate code that deletes by
number will leak images on kitty. Capture the assignment (transmit
at `q=0` — a `q=2` transmit is answered with silence) and delete by
id. The `d=a`/`d=A` sweeps are a user-invoked reset only, never a
play-path act: they destroy other tools' images (yazi, image.nvim,
snacks.image share the terminal).
