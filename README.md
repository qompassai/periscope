# Periscope
[![MCP Registry](https://img.shields.io/badge/dynamic/json?url=https%3A%2F%2Fregistry.modelcontextprotocol.io%2Fv0%2Fservers%2Fai.qompass%252Fperiscope%2Fversions&query=%24.servers%5B0%5D.server.version&label=MCP%20Registry)](https://registry.modelcontextprotocol.io/v0/servers/ai.qompass%2Fperiscope/versions)
mcp-name: ai.qompass/periscope

An MCP server that brokers to a real Neovim running your actual diver
config, so MCP clients (agents) query the same language servers,
formatter registry, linter registry, and DAP module tree you edit
with — one configuration source of truth, no duplicate servers, no
translated config files.

Periscope is a single Rust binary. It speaks MCP over stdio
(NDJSON JSON-RPC) to the client and msgpack-RPC to Neovim.

## How it runs

- **Managed mode** (default): spawns its own
  `nvim --headless --listen <tmp socket>` with cwd set to the
  workspace. Your config loads exactly as it does for you; the
  broker never touches your interactive editor. Project-local config
  execution is refused (`--cmd "set noexrc"`).
- **Attach mode** (`--attach <socket>`): connects to a Neovim you
  already have running (anything started with `--listen`). The
  broker never signals or closes an editor it did not spawn.

Tools are small Lua programs executed inside the editor via
`nvim_exec_lua`. They use native APIs only (`vim.lsp`, `vim.diagnostic`,
runtime files) and inherit every per-server setting in your `lsp/*.lua`
files — including deliberate choices like rust-analyzer's native
diagnostics being disabled in favour of bacon-ls.

## Tools

Read-only intelligence (`broker_status`, `get_*`, `list_*`) plus two
execution tools (`run_format`, `run_lint`) that run the config's own
pipelines inside the editor. Formatting is applied to the brokered
editor's buffer and returned as text — the file on disk is never
written (`written` is always `false`; write-to-disk tools are a
later phase behind an explicit enable flag). Linting only reads.
Four `attention_*` tools are clients of phlow's joint-attention
coordination board (the MATE protocol): phlow holds the board of
record, and periscope holds no board of its own. Periscope spawns
phlow's MCP face (`--phlow-bin`, defaulting to `phlow` on `PATH`) as
a stdio subprocess and forwards the attention calls to it over a
lazily opened client connection: agents publish an ordered focus,
read each other's, and ask for an alignment score or a coordination
decision. A publish is bound to the client identity presented in the
request metadata, which periscope stamps into each forwarded call
for phlow's anti-spoofing check. If phlow cannot be spawned or a
forwarded call fails, the error surfaces in-band — there is no
fallback to a local board.

Four `sprite_*` tools display sprites in the brokered editor's own
terminal — joint attention made visual. The terminal protocol lives
in the sprite-surface driver, which since the 2026-12-20
convergence is a bin of the sprite-overlay crate folded into this
repo's workspace (`crates/sprite-overlay`, `sprite-surface`
installed beside the broker), built on the crate's layout, travel,
and detection core, and keeping its own CLI for hand use; its Neovim bridge is vendored at
`lua/sprite_surface.lua` and loaded on demand as tool payload, never
written into your config. `sprite_probe` and `sprite_state` are
read-only; `sprite_show` and `sprite_stop` are execution-class (they
spawn the driver and write image placements to the terminal). The
family is attach-mode only: in an editor with no attached UI it
refuses by name and writes zero bytes.

| Tool | What it returns |
| --- | --- |
| `attention_alignment` | Alignment between your published focus and a partner agent's, measured only inside one saliency snapshot frame (Jaccard overlap, shared targets, shared top); refused across frames |
| `attention_decide` | Coordination decision against a partner agent's focus: parallel (no contention), serialize (same top target — the named holder proceeds, you defer), or reject (stale frame or invalid focus — re-snapshot, never guess) |
| `attention_focus` | A partner agent's currently advertised focus (ordered salient targets + the snapshot hash it was computed from) from the coordination board |
| `attention_publish` | Publish your focus to the coordination board: a focus document `{agent_id, snapshot_hash, seq, targets[]}` (at most 8 targets); the agent_id must equal your client identity and sequences must strictly advance |
| `broker_status` | mode, Neovim version, cwd, config root |
| `get_definition` | merged definition locations across attached clients |
| `get_diagnostics` | buffer diagnostics from `vim.diagnostic` (LSP + linter pipelines), with the producing `source` named on every entry |
| `get_document_symbols` | flattened symbol outline with containers |
| `get_hover` | hover text at a position |
| `get_references` | merged reference locations across attached clients |
| `list_dap` | DAP modules in the config tree plus adapters/configurations registered in the session |
| `list_formatters` | formatter modules in the config tree |
| `list_linters` | linter modules in the config tree (underscore-prefixed modules reported as internal) |
| `list_servers` | LSP servers configured in the tree, plus servers attached to any open buffer |
| `run_format` | Format a file with the config's formatter pipeline (`require('formatters')`); optional explicit formatter names and LSP mode (`fallback` / `never` / `only`); returns status, `changed`, the steps that ran, and the formatted text |
| `run_lint` | Lint a file with the config's linter runner (`require('linters')`); optional explicit linter names, otherwise the filetype's configured set; returns per-linter status, exit code, and diagnostics (each naming its linter in `source`) |
| `sprite_probe` | Read-only: the terminal's measured kitty graphics capability matrix (support + `e=` feature queries + mode-2026), probed through the sprite bridge; `probed: false` means unmeasured, not incapable |
| `sprite_show` | Execution-class: start the sprite-surface driver on a sprite-clip/2 document (float anchor) or show a still PNG; spawns the driver and writes placements to the editor's terminal; returns the settled session state |
| `sprite_state` | Read-only: the sprite session's state — driver running, mode, socket, still displayed, and the driver log tail |
| `sprite_stop` | Execution-class: stop the driver and tear down the anchor float and any still; deletes target this session's own images only |

Positions are 0-based; `character` counts UTF-16 code units (the LSP
convention). LSP request tools poll inside the editor while servers
report in-flight progress, so a cold rust-analyzer returns its real
answer (~10 s on a small project) instead of a fast, empty one.

<details>
<summary>Usage</summary>

```
periscope [--config <file>] [--workspace <dir>] [--attach <socket>]
[--nvim-bin <path>] [--phlow-bin <path>]
```

- `--workspace` defaults to the current directory and is where the
  managed editor starts.
- Register it where you register MCP servers; in diver that is a
  `declared_servers` entry in `lua/ai/mcp/declared_servers.lua`:

```lua
periscope = {
    args = { '--workspace', '/path/to/project' },
    cmd = '/home/phaedrus/.local/bin/periscope',
    kind = 'stdio',
    name = 'periscope',
    source = 'local',
    timeout = 5000,
    tools = 'all',
},
```

Adapt `cmd`/`args` to the installation; drop the `--workspace` arg
entry to use the client's working directory, or point it at a
running editor with `--attach <socket>` instead.

</details>

<details>
<summary>Budgets and bounds</summary>

Every wait and every list is bounded: editor attach 20 s, LSP
request phase 30 s (progress-gated polling), diagnostics settle 5 s,
connect deadline 10 s, VimEnter readiness 20 s. Result caps:
500 diagnostics locations per call, 1,000 document symbols (depth 6),
500 definition/reference locations, 4 MiB per MCP input line.
Errors from the editor are forwarded capped at 512 characters.
Tool failures are in-band MCP `isError` results, never protocol
errors.

</details>

<details>
<summary>Security posture</summary>

stdio transport only — nothing listens on a network port. The
managed editor's socket lives in a private temp path and is removed
on shutdown; the broker reaps its child. No tool writes a file to
disk, renames, or starts a debug session: formatting changes only the
brokered editor's buffer and is returned as text. Periscope keeps no
attention-board state of its own — the board is phlow's, reached
only through the spawned phlow subprocess.

</details>

<details>
<summary>Roadmap</summary>

- P2 (done): formatter and linter *execution* through the config's
  own pipelines (`run_format`, `run_lint`).
- P3: write tools (rename, code actions, format-and-write) behind
  an explicit enable flag.
- P4: SCIP query tools over `index.scip` (native Rust reader).
- P5: DAP session driving.

</details>

## License

This repository is licensed under the Apache License, Version 2.0. See [LICENSE](LICENSE) for the full text.
