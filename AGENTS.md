# AGENTS.md — periscope

## What this repo is

Periscope is an MCP server that brokers to a real Neovim running the
actual diver config, so MCP clients query the same language servers,
formatter registry, linter registry, and DAP module tree the user edits
with — one configuration source of truth, no duplicate servers, no
translated config files.

It is a single Rust binary. It speaks MCP over stdio (NDJSON JSON-RPC)
to the client and msgpack-RPC to Neovim.

## How it runs

- Managed mode (default): spawns its own `nvim --headless --listen
  <tmp socket>` with cwd set to the workspace. The broker never touches
  the interactive editor. Project-local config execution is refused
  (`--cmd "set noexrc"`).
- Attach mode (`--attach <socket>`): connects to a Neovim already
  running with `--listen`. The broker never signals or closes an editor
  it did not spawn.
- Tools are small Lua programs executed inside the editor via
  `nvim_exec_lua`, using native APIs only (`vim.lsp`, `vim.diagnostic`,
  runtime files) and inheriting every per-server setting in the
  config's `lsp/*.lua` files.

## Layout

- `src/` — library `periscope` (`src/lib.rs`) and binary `periscope`
  (`src/main.rs`); the crates.io package is `periscope-mcp`.
- `tests/` — test suite.
- `Cargo.toml`, `rust-toolchain.toml`, `flake.nix` / `flake.lock`.
- `server.json` — MCP Registry record (`ai.qompass/periscope`).
- `.well-known/agent-card.json` — discovery / capability manifest.
- `PROGRESS.md`, `CHANGELOG.md`, `COMPLIANCE.md`, `LICENSE` (Apache-2.0).

## Build and test

- Cargo is the fast dev loop on the host (per `flake.nix`).
- `nix build` — sandboxed package build (crane; no network at build
  time).
- `nix flake check` — the package build; its check phase runs the test
  suite where `doCheck` is set. Note (per `flake.nix`): one protocol
  test is skipped in the sandbox check because it expects a host
  `/etc/hostname`; it runs on the host via cargo.
- `nix develop` — dev shell with the pinned toolchain.

## Conventions

- Read-only intelligence tools (`broker_status`, `get_*`, `list_*`) plus
  two execution tools (`run_format`, `run_lint`) that run the config's
  own pipelines inside the editor. Formatting is applied to the brokered
  editor's buffer and returned as text — the file on disk is never
  written (`written` is always `false`). Linting only reads.
- Four `attention_*` tools serve a joint-attention coordination board
  held in the server process (the MATE protocol, vendored from
  phlow-attention); the board never touches the editor or the
  filesystem, and a publish is bound to the identity presented at
  `initialize`.
- MCP framing uses rmcp pinned at `=3.8.0` in `Cargo.toml` — the fleet
  pin; bumps are single fleet events, not per-repo changes.

## Pointers

- Project memory, where present, lives under `.agents/memory/`.
- Skills, where present, live in the repo's skills slots — see
  `CLAUDE.md` for the Claude Code discovery path.
- `README.md` carries the full tool table.
