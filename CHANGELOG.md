# Changelog

## 0.3.0 — 2026-12-20 (development register; not a registry republication)

- Tool surface 16 → 20: the sprite family (`sprite_probe`, `sprite_show`, `sprite_state`, `sprite_stop`) folds sprite-surface into periscope under the fold determination (hatch record `sprite-surface-mcp-home-20261219/DETERMINATION.md`). The sprite-surface driver ships in this repo with its own CLI intact; under the Owner's convergence ruling of the same landing it is a bin of the sprite-overlay crate folded into this repo's workspace (`crates/sprite-overlay/src/bin/sprite-surface.rs`, installed beside the broker), its travel, detection, JSON, and hashing mechanisms unified with the crate's — the bridge, the four tools, and the wire contract unchanged; its Neovim bridge is vendored at `lua/sprite_surface.lua` as tool payload, never written into the user's config. The family is attach-mode only and refuses by name, writing zero bytes, where no UI is attached. `sprite_show`/`sprite_stop` are execution-class and the family carries its annotation hints from birth; the baseline's sixteen tools are unchanged on the wire.
- Version surfaces move together: package, `server.json` (both fields), and the agent card advance to 0.3.0 (0.2.0 was the phlow-board landing already on main); the card gains a `sprite-display` skill entry and the four sprite tools join its tool list. The walk spec from sprite-surface becomes a test fixture (`tests/fixtures/sprite-surface/`, freeze `6dd149ad…`).

## 1.1.1 — 2026-11-27

- crates.io README fix: the 1.1.0 publish's registry metadata carried the README filename instead of its content, so crates.io rendered the literal text "README.md" and the MCP Registry ownership check could not find the `mcp-name:` marker. This patch re-publishes with the README content carried correctly. No code or tool-surface change.

## 1.1.0 — 2026-11-27

- First publication to the MCP Registry as `ai.qompass/periscope` (Registry onboarding scoped by the release sweep record, ~/workspace/release-sweep-20261127/RECORD.md, held item 7). server.json package surface is now the cargo entry (`periscope-mcp` 1.1.0, stdio): the MCPB bundle entry's fileSha256 still named the 0.1.0 bundle (noted in the 1.0.0 entry below), so it is retired rather than carried forward stale.
- README gains the `mcp-name: ai.qompass/periscope` ownership marker the Registry verifies against the crates.io package.
- No tool-surface or behaviour change from 1.0.0.

## 1.0.0 — 2026-10-31

- rmcp modern-only migration landed (rmcp 3.8.0, protocol 2026-07-28; WS2-W2 gate pass).
- Toolchain pin swept to nightly-2026-10-30 (rustc 1.101.0-nightly 92b5b8c87, clippy 0.1.101).
- Gates on the new pin: cargo test 34 passed / 0 failed; clippy --all-targets -D warnings clean; fmt --check clean; no future-incompatibilities reported.
- server.json advanced to 1.0.0 (bundle identifier now points at the v1.0.0 release path; fileSha256 still names the 0.1.0 bundle — MCPB repackage + MCP Registry republish are the pending primo-side leg, not claimed here).
