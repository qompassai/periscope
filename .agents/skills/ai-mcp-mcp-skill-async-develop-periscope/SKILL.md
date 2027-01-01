---
name: ai-mcp-mcp-skill-async-develop-periscope
description: >-
  Work on Periscope, the MCP server that brokers to a real Neovim
  running the user's actual diver config (ai.qompass/periscope): MCP
  clients query the same language servers, formatter and linter
  registries and DAP tree the user edits with, in managed or attach
  mode, plus the MATE joint-attention board. Use when editing periscope
  code, docs or tests, adding a brokered tool, debugging the
  msgpack-RPC bridge or a managed/attach session, or syncing its
  version surfaces. Trigger keywords: periscope, ai.qompass/periscope,
  Neovim broker, managed mode, attach mode, attention board, MATE.
allowed-tools: Read Grep Glob Bash Write Edit
compatibility: Requires the primo mirror of qompassai/periscope, the Rust toolchain, and Neovim with the user's diver config for brokered probes.
metadata:
  origin_lane: qompassai
  content_label: sfw
---

# Periscope — the Neovim broker MCP

Repo `qompassai/periscope`, primo mirror `~/.GH/Qompass/periscope`.
A single Rust binary: MCP over stdio (NDJSON JSON-RPC) to the
client, msgpack-RPC to Neovim. Fleet rmcp pin `=3.8.0`, MCP modern
era only. One configuration source of truth — the user's diver
config — with no duplicate servers and no translated config files.

## Modes (never blur them)

- **Managed (default):** periscope spawns its own
  `nvim --headless --listen <tmp socket>` with cwd at the workspace;
  the config loads exactly as it does for the user. Project-local
  config execution is refused (`--cmd "set noexrc"`).
- **Attach (`--attach <socket>`):** connects to a Neovim the user
  already runs. The broker **never signals or closes an editor it
  did not spawn**.

## Boundary with seahawk (charter)

**Charter (Owner ruling, M-11 Pair 4 Option A,
2026-12-20):** the host is the dividing line — the
user's live editor and terminal are **periscope's
host**; seahawk's own display and its downstream MCP
servers are seahawk's. Presentation follows the host:
a surface that must appear in the user's editor goes
through periscope; actuation on seahawk's display goes
through seahawk. Seahawk → periscope consumption — the
`code.feedback` catalog and diagnostics routes, which
seahawk serves through theodolite and periscope and
consumes live through periscope's catalog, never a
second hardcoded one — is a **designed dependency**,
named as such in both skills, not a fold candidate in
either direction.

## Tool discipline

- Tools are small Lua programs run inside the editor via
  `nvim_exec_lua`, native APIs only (`vim.lsp`, `vim.diagnostic`,
  runtime files), inheriting every per-server setting in the
  config's `lsp/*.lua` — including deliberate choices (e.g.
  rust-analyzer's native diagnostics off in favour of bacon-ls).
  A tool that re-implements config instead of inheriting it is a
  defect.
- Read-only intelligence (`broker_status`, `get_*`, `list_*`) plus
  two execution tools: `run_format` and `run_lint` run the config's
  own pipelines in the brokered buffer. Formatting is returned as
  text — **the file on disk is never written** (`written` is always
  `false`); write-to-disk is a later phase behind an explicit
  enable flag. Linting only reads.
- The four `attention_*` tools serve the MATE joint-attention board
  held in the server process (vendored from phlow-attention): the
  board never touches the editor or the filesystem, and a publish is
  bound to the identity the client presented at `initialize`.

## The sprite family (folded 2026-12-19; converged 2026-12-20; surface 20 tools at 0.3.0)

Sprite-surface is folded into this repo (determination of record:
hatch `~/workspace/sprite-surface-mcp-home-20261219/DETERMINATION.md`;
fold record: hatch
`~/workspace/sprite-surface-periscope-fold-20261219/RECORD.md`).
Four tools, annotated from birth — the baseline's sixteen predate
the hints and keep their wire shape:

- `sprite_probe` / `sprite_state` — read-only. Probe returns the
  terminal's measured kitty-graphics capability matrix (`probed:
  false` means unmeasured, not incapable); state returns the
  session (running, mode, socket, driver job, log tail).
- `sprite_show` / `sprite_stop` — execution-class: they spawn the
  driver process and write image placements to the editor's
  terminal. Stop's teardown deletes only the session's own images.

Architecture, three parts:

- **Driver = the sprite-overlay crate's seam bin.** Since the
  2026-12-20 convergence the driver is
  `crates/sprite-overlay/src/bin/sprite-surface.rs` — a bin of the
  sprite-overlay crate, which is folded into this repo's workspace
  (`[workspace] members = [".", "crates/sprite-overlay"]`), so it
  still builds beside the broker (install layout
  `/opt/periscope/bin/`); the process + line-socket contract is
  the proven interface and is not ported in-process. Resolution:
  `$SPRITE_SURFACE_BIN`, else the `sprite-surface` sibling of the
  running executable, else a refusal by name. The driver keeps
  its own CLI for hand use (hash / convert / freeze / play /
  probe / reset / stop). Its mechanisms are the crate's: travel
  through `layout::travel_at_px`, terminal selection through the
  probe-based `frontend::detect` fed by the measured caps, JSON /
  SHA-256 / base64 from the crate modules. It deliberately does
  NOT use the crate's `Engine` (delete-all teardown, self-assigned
  image ids, q=2 dialect — the crate frontend's contracts, which
  would break the seam's M3/M6 registers).
- **Bridge = tool payload.** `lua/sprite_surface.lua` is vendored
  in the repo and loaded on demand through the broker's Lua-chunk
  mechanism; it is **never written into the user's config**. The
  chunks resolve it via `$PERISCOPE_SPRITE_BRIDGE`, else beside /
  above the executable, else the manifest tree. A bridge copy a
  hand load registered in `_G.__periscope_sprite_surface` is
  reused only if it carries the fold's exports (probe / precheck /
  state_table); otherwise the vendored one replaces it.
- **Attach-mode contract.** The family displays in the editor's
  own terminal, so it is attach-mode only: the chunk's prelude
  checks `#vim.api.nvim_list_uis() == 0` before the bridge loads,
  and the family refuses by name (`sprite_requires_attached_ui`)
  writing zero bytes — no probe burst, no spawn, no float. The
  managed-headless refusal is a contract test in `tests/sprite.rs`
  against the real config.

Show's contract is initiation, not settlement: the chunk answers
the bridge's synchronous decisions via `M.precheck` (already
running, frontend, placeholder, unknown mode), schedules the
start on the editor's main loop, and returns the state as of
acceptance; `sprite_state` is the settle read. Do not reintroduce
an inline settle wait — measured live on a cold real-config
editor, a chunk that called start inline and waited on its
outcome intermittently failed to return for tens of seconds while
the start landed and played correctly underneath it (fold record
carries the investigation). Placeholder mode stays unimplemented
(the bridge refuses it by name; the 2026-12-19 retest reversed the
capability verdict, not the scope). The sixel fallback did not
fold. The frozen walk spec is the test/demo fixture at
`tests/fixtures/sprite-surface/` (freeze `6dd149ad…`).

Convergence note: the sprite-overlay ↔ sprite-surface convergence
was RULED (Owner, 2026-12-20) and LANDED the same day (periscope
main `1f16d0b`, card refresh `4faed20`): the driver behind the
bridge + socket seam is now the overlay crate's seam bin (above),
and the tool surface, bridge, and schemas did not move — the swap
is the worked proof that the seam holds. The pre-convergence
sidecar (`src/bin/sprite-surface.rs`) is deleted; do not revive
it. Record: the fold record's convergence-resolution addendum.

## Version surfaces

Root `Cargo.toml`, both `server.json` fields and
`.well-known/agent-card.json` move together. Development register
(0.x — a 1.x stamp was corrected back to the dev register by the
2026-12-01 version-legitimacy audit; do not re-cross without the
Owner's register-crossing ruling). Repo landing ≠ crates.io /
Registry republication (`ai-mcp-mcp-skill-async-verify-publish`,
`dev-rust-cargo-publish-crates`).

## Working rules

- Measure on a pristine clone of the live head, before and after;
  primo's mirror is parked. Land via Git Data API, non-force,
  read-back verified.
- A broker bug is reproduced against a headless editor running the
  real config before any fix is proposed (investigate-and-reproduce
  first).

## Guardrails

- Preconditions: the mode (managed or attach) is named before any probe — the two are never blurred; a broker bug is reproduced against a headless editor running the real config before any fix is proposed.
- Forbidden: attaching a proof or probe session to the Owner's live editor or terminal, or leaving a driver running in it; plain `git push` (landing is via the Git Data API, non-force, with read-back).
- Stop conditions: the bug does not reproduce under the real config, or a version surface disagrees with the tree — stop and name it.
- Owner-escalation acts: register-crossing republication (crates.io / Registry) and changes to the user's live diver config stay the Owner's acts.

## Outputs

- Artefacts: code, docs, and test changes in the periscope tree, with version surfaces synced in the same change.
- Homes: a fresh clone of `qompassai/periscope` for the lane; primo's mirror is parked and is not the work tree.
- Formats: Rust (rmcp `=3.8.0`, modern era only); the broker speaks NDJSON JSON-RPC to the client and msgpack-RPC to Neovim.
- Verification: the repo's test suite plus the reproduction probe (managed or attach, named) against the real config.
- Failure output: the failing test or probe transcript verbatim, naming the mode and session it came from.
