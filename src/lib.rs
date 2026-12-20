#![forbid(unsafe_code)]
//! Periscope: an MCP server that brokers into a Neovim instance
//! running the user's own config.
//!
//! Instead of re-implementing editor intelligence (or spawning
//! duplicate language servers the way a standalone LSP bridge does),
//! periscope executes small Lua programs inside a real editor — one
//! the user already has running (attach mode) or a headless one it
//! spawns and owns (managed mode) — so every answer carries that
//! config's exact servers, settings, formatter and linter registries,
//! and debug setup. Slice 1 is read-only: status, registry listings,
//! diagnostics, hover, definition, references, and document symbols.
//!
//! The sprite family (`sprite_probe`, `sprite_show`, `sprite_state`,
//! `sprite_stop`) brokers sprite display in the editor's own
//! terminal, through the sprite-surface driver folded into this repo
//! as a sidecar binary and its bridge vendored as tool payload. It
//! is attach-mode only: where no UI is attached it refuses by name
//! and writes zero bytes.

pub mod attention;
pub mod broker;
pub mod codec;
pub mod config;
pub mod error;
pub mod guard;
pub mod lua;
pub mod phlow_board;
pub mod server;
pub mod sprite;
pub mod tools;
