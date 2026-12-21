//! sprite-overlay — the layout/overlay core for animated terminal sprites.
//!
//! One core, three consumers:
//! - the nvim shim (thin Lua: editor events in, this crate's ops out),
//! - the CLI (`sprite-overlay plan|check|export|detect|play`),
//! - the Ratatui character creator (`sprite-overlay tui`).
//!
//! Frozen spec in (`sprite-character/1`), deterministic operation stream
//! out (D-1397): transmit-once, placement-only afterwards; layout objects
//! (anchors) instead of cursor state; per-front-end transmission budgets;
//! detection with clean abstention where no graphics path exists.

pub mod backend;
pub mod creator;
pub mod engine;
pub mod frontend;
pub mod json;
pub mod layout;
pub mod model;
pub mod ops;
pub mod program;
pub mod render;
pub mod rig;
pub mod sha;
pub mod tui;
