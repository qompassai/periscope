# sprite-overlay — the layout/overlay crate for animated terminal sprites

Commissioned 2026-12-19 12:06 PT (Owner: "can we just make a rust
crate/small tool in rust that can act as the layout/overlay for the
animated sprites?"), expanded 12:07 PT with the character-creator TUI.
Built 2026-12-19, hatch authoring home `~/workspace/sprite-overlay-20261219/`
(this tree), live gates on primo seat
`~/.local/share/pax/sprite-overlay-20261219/` (retained as gate evidence).

## Name

**`sprite-overlay`** (package `sprite-overlay` 0.1.0, Rust edition 2024).
Name check: no estate crate of this name exists in the estate catalogue
or the workspace; the in-flight surface build's crate is `sprite-surface`
(primo `~/.GH/Qompass/sprite-surface`) — a different name for a different
layer (see Composition). No repo of record created and nothing pushed;
both await the Owner's word.

## What it is

One core, three consumers (nvim shim, CLI, Ratatui creator TUI):

- `model` — the frozen document `sprite-character/1`: named parts with
  pivots and z-order, palette (256-entry ceiling is a hard error; the
  48-colour class floor is a recorded note), outfits with palette
  swaps, clips with absolute + additive key layers over a PartRig pose
  model (`pose_at` evaluates a tick to a part pose). `export()` freezes
  the document with its SHA-256; `verify_freeze` re-derives it;
  `export_clip_spec` emits the surface's `sprite-clip/1` form.
- `layout` — named layers, `AnchorSpec`/`AnchorPoint` resolution in
  cell geometry, corridor travel as a layout operation (triangle wave,
  direction flips at the ends), resize re-derivation + viewport clamp,
  and the scroll contract (`ScrollState`: withdraw while scrolling,
  re-place on settle).
- `frontend` — front-end classes (kitty / ghostty / sixel-foot),
  per-class transmission budgets and chunking, and the pure detection
  layer `detect(Probe) -> Decision` (proceed / abstain-with-reason:
  non-tty fd, embedded-GUI host class, zero pixel geometry,
  inside-editor-terminal).
- `ops` — the canonical text op stream (one line per op) + stream
  hash; the determinism surface every gate compares.
- `engine` — per tick, given layout + playback state, emits the
  minimal op stream: image data transmits once per clip and stays
  resident for the engine's lifetime; afterwards placement-only
  updates. Scroll withdraws placements; settle re-places; teardown is
  exactly one DeleteAll.
- `backend` — wire emission for the graphics backends in the proven
  form (save-cursor / CUP / `a=p` with source rect + cell size + `C=1`
  / restore; chunked `a=t` transmit). The crate never emits `a=f`
  (the nvim-segfault path). Sixel ops carry pre-encoded payloads; the
  crate never encodes sixel.
- `creator` + `tui` — the character creator: a TUI-independent
  `Creator` state machine (import sheet, rename/nudge parts and
  pivots, z-order, visibility, outfits, palette select/adjust + swaps,
  clips, keyframes, export) driven by a Ratatui 0.29 front-end
  (parts / palette / outfits / clips panes). The preview is driven by
  the crate's own Engine ops — the creator previews through the exact
  machinery that ships the sprite. Freehand pixel painting is out of
  scope by the commission; sheets are imported (sheet-forge /
  generation tooling produce them).
- CLI: `plan | check | export [--clip-spec] | detect | play | tui`.
  `play` is the runtime: detection from bridge-passed env + explicit
  `--tty` pty path + `--pixels`, `--anchor-file` host-rect mode (the
  float IS the movement), placement logging with interval stats, and
  SIGTERM/SIGINT handling so teardown (DeleteAll) always runs.
- `lua/sprite_overlay.lua` — the thin nvim shim: a borderless
  non-focusable float as the anchor object, anchor file rewritten on
  WinScrolled / VimResized / CursorMoved, pty path resolved from
  `/proc/self/fd/1` (never `/dev/tty`; abstains with a warning when
  fd/1 is a pipe — the embedded-Neovide class), starts/stops
  `sprite-overlay play` as a job. Loaded on demand only; nothing is
  wired into config startup.

## Composition with the in-flight work

- **Surface build** (hatch `~/workspace/terminal-sprite-surface-20261219/RECORD.md`):
  the agreed end shape holds — this crate is the surface's core
  (layout, engine, detection, wire forms, document model). The surface
  lane's landed driver remains the working nvim integration of record
  today; the crate's shim + `play` path is the production form that
  integration adopts next. There is no second layout implementation:
  the crate's `layout` module is the single layout implementation
  going forward; the surface driver's internal anchor math is
  superseded by it (its gates stand for its own build). Two of the
  crate's wire decisions were adopted directly from the surface
  driver's proven forms, with attribution here: the `a=t`
  transmit-only action and the placement form carrying `c`/`r`/`C=1`.
- **Cure lane A (player)** (hatch `~/workspace/sprite-stutter-cure-20261219/RECORD.md`):
  its mechanism — transmit-once, placement-only ticks, drain-aware
  pacing — is the crate engine's contract, implemented in
  `engine`/`backend`, not re-derived. One measured divergence: A's Lua
  player runs a per-frame profile on ghostty cleanly (median
  100.13 ms); the crate's frame-set emission doubled frames on
  ghostty (below), so the crate standardised ghostty on the filmstrip.
  The frame-set strategy remains in the crate for front-ends with
  image-scoped placement replacement.
- **Cure lane B (anchor + detection)** (hatch `~/workspace/sprite-anchor-cure-20261219/RECORD.md`):
  its logic lands as production code in `frontend::detect` +
  `layout` (float/layout anchoring; the anchor file is the layout
  object) + the shim's pipe-fd abstention. The crate's live probes
  below reproduce B's abstention classes through the CLI path.

## Defects found at the gates, causes confirmed, cured at the source

1. **Whole filmstrip displayed across the screen** (first kitty cage
   gate; also reproduced with `play` alone in cage — not an nvim
   interaction). Cause: the transmit used kitty action `a=T`, which
   is transmit-AND-display at the cursor; the surface driver uses
   `a=t` (transmit-only). Cured: backend transmits with `a=t`;
   regression assertion in the backend tests. (The earlier desktop
   "play alone is clean" observation was wrong — the band fell
   outside that window's captured region; the cage bisect is the
   evidence of record.)
2. **Ghostty doubled frames** (first ghostty cage gate): under the
   frame-set strategy each frame is a distinct image under one
   placement id; ghostty keeps the previous image's placement alive,
   and an explicit `a=d,d=p` retire before the re-place did not cure
   it. The filmstrip strategy in the same ghostty window renders a
   single exact pose. Cured: ghostty's strategy is Filmstrip (chunked
   transmit at its chunk size; per-unit budget invariant kept as a
   test). The engine still emits DeletePlacement when a placement
   changes image (correct on kitty-class semantics and required for
   scroll-withdraw).
3. **Corridor travel pinned at the right edge** (first `plan` run):
   `demo_layout` composed a bottom-right anchor with corridor travel,
   so the viewport clamp pinned the sprite at col 92. Not an engine
   bug — a layout composition bug in the demo path. Cured: corridor
   travel composes with a bottom-left anchor spanning the viewport;
   `plan` now walks col 1,1,2,2,3,3,… as designed.
4. Pre-gate, caught by unit tests: a SHA-256 K-table typo
   (`0x4d7484aa` for `0x4a7484aa`, one hex digit; K re-derived from
   cube roots of the first 64 primes) and per-sprite (rather than
   per-clip) transmit keying that re-transmitted on every direction
   flip. Both fixed before any live gate.

## Gates (all 2026-12-19, primo, cage-nested compositor for captures)

Core (headless):
- `cargo test --release`: **23/23 pass** — layout math, corridor
  travel flips + twin-run, export twin-run byte-identity + freeze
  verify + roundtrip, palette ceiling, pose layer semantics,
  abstention fixtures ×5, transmission-unit budgets, op-stream
  twin-run byte-identity, transmit-once-then-placement-only (exactly
  2 transmits / 1,000,000 image bytes over 200 ticks), scroll
  withdraw/settle, backend byte forms incl. the no-`a=f` assertion,
  creator full-loop (import → outfit → palette swap → clip →
  keyframe → export → freeze verify).
- `cargo clippy --all-targets`: 0 warnings. `cargo fmt` applied.

Creator acceptance loop (the commission's full-loop proof):
- TUI driven over a real pty (import 4×2 sheet → add clip → play →
  keyframe → export → clean exit). Export
  `new-character.sprite-character.json`: 8 parts, clip of 8 frames,
  48-entry palette, freeze SHA-256
  `b46fe12a3d49a561da39f3c45e7238def514ae7c891945f1a4fc2ace028e3b66`,
  verified by the CLI `check` on hatch AND primo.
- That exact exported character is the spec played in both live
  gates below.

Live, through the crate (nvim + shim + `play`, float anchor, driver
phases: float travel → cursor abuse → scroll → split → stop):
- **Kitty**: placement intervals median 100 ms / p95 101 / max 101
  (150 places) — at the filmstrip cure's numbers. Screenshots: one
  cropped pose at the float; a later frame shows her moved with the
  travelled float in a different stride pose; after-stop frame
  spotless (no residue).
- **Ghostty**: same interval stats (median 100 / p95 101 / max 101).
  Screenshots: one cropped pose at the float; after-stop clean (the
  dark rectangle in frame is the shim's empty float, not residue).
- **Abstention (CLI path, live)**: `TERM_PROGRAM=Neovide` with a pipe
  tty target → `ABSTAIN stdout is not a tty (embedded GUI host
  class: no graphics channel)`, rc 0, nothing written to any tty.
  `--pixels 0x0` with a kitty term → `ABSTAIN terminal reports 0
  pixel geometry`, rc 0. `detect` verb agrees.
- Teardown on signal: the gate's SIGTERM path logged `SIGNAL stop
  requested; tearing down` and the DeleteAll fired (after-close
  frames static, sprite gone) in both front-ends.

Release binary SHA-256 (hatch build == primo seat copy, verified):
`9690371861ee3563474d8db1fc651afa8e6e526b2bbe40e222e84c6bac47f838`.

## Named limits

1. Sixel/foot is ops-level only in this build: the op stream carries
   pre-encoded sixel payloads from the estate's sixel tooling; no
   live foot gate was run for the crate.
2. Placeholder anchoring is not implemented (float anchor only),
   matching the surface lane's ruling.
3. One graphics writer owns the terminal's placement namespace while
   running (the surface record's limit 2 applies unchanged).
4. The walk character is the demo programme's generated candidate
   art, re-homed; art class is unchanged by this crate.
5. Local tree only — repo of record and any push await the Owner.

## Verdict

**ADOPT.** The crate is the layout/overlay layer as commissioned:
one deterministic core serving the nvim shim, the CLI, and the
creator TUI; the full loop — character built in the TUI, exported as
the frozen document, played in kitty and ghostty through the runtime
path — is gated end to end, and the abstention classes behave
through the same code the editor path uses.

## Addendum — 2026-12-19, stutter-motion cure (pixel travel)

The Owner's eye verdict on the animation clip ("shes still stutter
stepping") opened a follow-on lane: the motion itself was
cell-quantised even though wire pacing was proven. Diagnosis and
full measurements: hatch
`~/workspace/sprite-stutter-motion-20261219/RECORD.md`. What changed
in this crate:

- Layout travel is evaluated in pixel space (`travel_at_px`);
  `Placement` carries a sub-cell `off_px`, emitted as kitty `X=`/`Y=`
  keys only when non-zero (cell-aligned wire bytes unchanged).
- The anchor path accepts fractional cells end to end (anchor file
  parsed as f64; the shim forwards `nvim_win_get_config` fractions),
  so a gliding float anchor moves the sprite in pixel steps.
- The frozen document form and freeze hash are unchanged; travel
  remains a pure function of tick count.
- Gates: 25/25 tests (2 new), clippy clean; corridor before/after
  pair measured (+10 px per 200 ms staircase → +5 px per 100 ms
  tick); phase-course glide clip at hatch
  `~/workspace/sprite-overlay-view-20261219/animation-glide.mp4`.
- Release binary SHA-256
  `f4d7c990112c8525d9d0ec3669833770829b912ed744b0992e782e4d3996fc4f`,
  deployed to the primo seat (pre-cure binary and shim preserved
  there as `.bak-20261219-precure`).

## Addendum 2026-12-19 — rig-motion cure #2 (fractional part-rig evaluation)

- The evaluator the reference systems run is now in the crate: `rig.rs`
  samples keyframed part transforms (position / rotation / scale) at
  fractional frame positions with the OpenSprite Hermite construction
  (Fritsch–Butland tangents — family name corrected per the full-RE
  programme's OPENSPRITE-RE §1.2; the harmonic-mean arithmetic is the
  one originally implemented), rotation wrap-aware, tracks periodic
  across the loop seam; `render.rs` composites named parts per tick
  into dense frames (Maji_Iki A-1) with additive layer composition
  (A-5) and a stepped cell channel (A-3). New subcommands `bake` and
  `traj`. Full record: hatch
  `~/workspace/sprite-rig-motion-20261219/RECORD.md`.
- Format: `sprite-character/2` (v2 features only; /1 documents export
  byte-identically, freeze `b46fe12a…` preserved). Demo character
  rebuilt as a 12-part keyframed rig ("runner", freeze `b3062a97…`) in
  `examples/runner/`.
- Defect cured en route: kitty silently ignores the placement-scoped
  delete `a=d,d=p,…`; DeletePlacement now emits image-scoped
  `a=d,d=i,i=…,p=…` (cage-proven, regression test pins the bytes).
- Gates: 46/46 tests, clippy clean; twin plan stream hash at 30 Hz
  `1371e0d0…`; twin bake hashes seat-reproduced. Release binary
  SHA-256 `c8237ad34cd6de9c3a5bada87ea566f9c2763e6512f2dfabd8a91114b987c2af`
  deployed to the primo seat (backups `.bak-20261219-prerig`,
  `.bak-20261219-rigv1`, `.bak-20261219-rigv2` beside it). Proof clip:
  hatch `~/workspace/sprite-overlay-view-20261219/animation-rig.mp4`,
  SHA-256 `648c4e892db64d52fe0e72f6baf73383399ec01ff8c7773f0b98e72cbe41f613`.

## Cure #3 — EVALUATOR-SPEC conformance (2026-12-19)

- Conformed to hatch `~/workspace/full-re-animation-20261219/
  EVALUATOR-SPEC.md` §10 (D-01…D-15). Format `sprite-character/3`;
  /1 and /2 documents export byte-identically (v3 keys only when a
  v3 feature is present). Both sampler families per track
  (fb-hermite + maji_ease, FROM-key ease/easeBack unclamped), wrap
  modes loop / one-shot / open, UV/cel stepped; additive scale is a
  deviation around 0 (D-02, the cure-#2 around-1.0 convention
  superseded); the tick programme (`program.rs`) steps at 60 Hz
  under 30 Hz presentation with phase-interval event firing,
  reaction-clip lifecycle and static-part restore; composition
  order events → base → face-damp → additive clips → guide tanh →
  flipY post-pass → boy profile (keyframe path + sin_se +
  truncation). Full item-by-item closure + residuals (guide ground
  mode non-goal; hands stage and multi-rig namespaces are
  frozen-form concerns): hatch
  `~/workspace/sprite-rig-motion-20261219/RECORD.md`, cure-#3
  addendum.
- Cross-check vs sprite-motion-core (primo mirror
  `~/.GH/Qompass/sprite-motion`, `pax/leg4-build` @ `4486eab`):
  pure grids bit-exact; compiled grids within one milli quantum;
  no disagreements, no findings. Reference committed at
  `tests/xcheck_reference.txt`, asserted by `tests/cross_check.rs`;
  grid dump bin at `src/bin/xcheck.rs`.
- Gates: 71/71 tests (46 original + 24 new + 1 integration), clippy
  clean, fmt clean. Runner freeze `b3062a97…` still verifies (hatch
  + seat); runner bake byte-identical to cure #2 (strip `430a3a30…`,
  frames `1967dd35…`). Twin plan at the new 60 Hz stepping clock
  `9af4c85f…` (supersedes cure #2's `1371e0d0…` at the old tick),
  seat-reproduced.
- Demo: `examples/runner/runner_maji.json` (freeze `927a4ca2…`) —
  the runner cycle re-authored in maji_ease; measured overshoot
  vs the fb arm on identical keys: thigh +2.29°, shin +4.59°,
  hair_back +2.62° (world |rot| maxima). Proof clip: hatch
  `~/workspace/sprite-overlay-view-20261219/animation-maji.mp4`,
  SHA-256 `4200099ef628d3442ce65d37fe4844c5ae4eb3ff079ebef57535ef7bcd50c45d`.
- Release binary SHA-256
  `0cdc1dcc0c5d541539cd3333b29f4498f24331b5db7a210dc5bbef7979192857`
  deployed to the primo seat; cure-#2 binary preserved as
  `sprite-overlay.bak-20261219-preconform`. No pushes (no repo of
  record yet).
