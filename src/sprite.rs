//! The sprite family: brokered sprite display in the editor's own
//! terminal, folded into periscope from sprite-surface (2026-12-19,
//! under the fold determination in the hatch record
//! `sprite-surface-mcp-home-20261219/DETERMINATION.md`).
//!
//! The family is a seam, not a port. The terminal protocol lives in
//! the sprite-surface driver, which since the 2026-12-20 convergence
//! (Owner ruling; hatch record
//! `sprite-surface-periscope-fold-20261219/RECORD.md`) is a bin of
//! the sprite-overlay crate folded into this repo's workspace
//! (`crates/sprite-overlay/src/bin/sprite-surface.rs`, installed
//! beside the broker), built on the crate's layout, travel, and
//! detection core, and keeping its own CLI for hand use; the
//! editor-side half is the driver's Neovim bridge, vendored at
//! `lua/sprite_surface.lua` and loaded on demand by these tools' Lua
//! chunks. It is never written into the user's config. Broker and
//! bridge meet the driver only through the bridge's process +
//! line-socket contract — the convergence swapped the driver behind
//! that seam without moving the surface, exactly as the seam was
//! designed to allow.
//!
//! Contract, stated in every tool's description and enforced in the
//! chunks (see `lua.rs`): the family is attach-mode. In an editor
//! with no attached UI there is no terminal to display in, so every
//! sprite tool refuses by name and writes zero bytes — no probe
//! burst, no spawned driver, no float. `sprite_probe` and
//! `sprite_state` are read-only; `sprite_show` and `sprite_stop`
//! are execution-class (they spawn the driver process and write
//! image placements to the terminal), and are annotated as such.

use std::path::PathBuf;

use serde_json::{Value as JsonValue, json};

use crate::broker::NvimBroker;
use crate::error::{Error, Result};
use crate::lua;

/// RPC deadline for a probe: the bridge allows the terminal 3 s to
/// answer its capability burst; the rest is round-trip slack.
const PROBE_RPC_TIMEOUT_MS: u64 = 10_000;
/// RPC deadline for a show: the chunk is synchronous by
/// construction (precheck, a scheduled start, the state read), so
/// this bound is cold-editor scheduling slack. Settlement of the
/// start itself is read through `sprite_state`.
const SHOW_RPC_TIMEOUT_MS: u64 = 10_000;
/// RPC deadline for state and stop: a log read and a teardown.
const STATE_RPC_TIMEOUT_MS: u64 = 10_000;
/// Environment variable naming the driver binary explicitly; the
/// bridge reads the same variable inside the editor.
const DRIVER_BIN_ENV: &str = "SPRITE_SURFACE_BIN";
/// Environment variable naming the vendored bridge explicitly
/// (install layouts the standard candidates do not cover).
const BRIDGE_PATH_ENV: &str = "PERISCOPE_SPRITE_BRIDGE";
/// The driver binary's file name, in build trees and installs alike.
const DRIVER_BIN_NAME: &str = "sprite-surface";
/// The vendored bridge's path relative to the repo / install root.
const BRIDGE_RELATIVE: &str = "lua/sprite_surface.lua";

/// Probe the brokered editor's terminal capabilities.
pub async fn probe(broker: &NvimBroker) -> Result<JsonValue> {
    run(
        broker,
        &lua::sprite_probe(),
        Vec::new(),
        PROBE_RPC_TIMEOUT_MS,
    )
    .await
}

/// Display a clip spec or a still in the brokered editor.
pub async fn show(broker: &NvimBroker, args: &JsonValue) -> Result<JsonValue> {
    let spec = spec_arg(args)?;
    let kind = SpecKind::of(&spec);
    let mode = mode_arg(args, kind)?;
    run(
        broker,
        &lua::sprite_show(),
        vec![json!(spec), json!(mode), json!(kind.as_str())],
        SHOW_RPC_TIMEOUT_MS,
    )
    .await
}

/// Report the sprite session's state.
pub async fn state(broker: &NvimBroker) -> Result<JsonValue> {
    run(
        broker,
        &lua::sprite_state(),
        Vec::new(),
        STATE_RPC_TIMEOUT_MS,
    )
    .await
}

/// Stop the sprite session and tear down its anchor.
pub async fn stop(broker: &NvimBroker) -> Result<JsonValue> {
    run(
        broker,
        &lua::sprite_stop(),
        Vec::new(),
        STATE_RPC_TIMEOUT_MS,
    )
    .await
}

/// Run one sprite chunk with the resolved bridge and driver paths
/// as its first arguments, and translate the bridge's refusal
/// tables into typed refusals. Every other result passes through.
async fn run(
    broker: &NvimBroker,
    chunk: &str,
    mut args: Vec<JsonValue>,
    timeout_ms: u64,
) -> Result<JsonValue> {
    let mut full = vec![json!(bridge_path()?), json!(driver_bin()?)];
    full.append(&mut args);
    let result = broker.exec_lua(chunk, full, timeout_ms).await?;
    if result.get("refused").and_then(JsonValue::as_bool) == Some(true) {
        let name = result
            .get("name")
            .and_then(JsonValue::as_str)
            .unwrap_or("sprite_refused");
        let message = result
            .get("message")
            .and_then(JsonValue::as_str)
            .unwrap_or("");
        return Err(Error::Refused(format!("{name}: {message}")));
    }
    Ok(result)
}

/// What a `spec` argument names: a clip document the driver plays,
/// or a still PNG the bridge shows through `vim.ui.img`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SpecKind {
    Clip,
    Still,
}

impl SpecKind {
    fn of(path: &str) -> SpecKind {
        if path.to_ascii_lowercase().ends_with(".png") {
            SpecKind::Still
        } else {
            SpecKind::Clip
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            SpecKind::Clip => "clip",
            SpecKind::Still => "still",
        }
    }
}

/// Validate the `spec` argument with the tool surface's path
/// discipline: present, a string, an existing regular file, valid
/// UTF-8. Returns the canonical path.
fn spec_arg(args: &JsonValue) -> Result<String> {
    let raw = args
        .get("spec")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| Error::InvalidInput("missing string argument: spec".to_string()))?;
    let canonical = std::fs::canonicalize(raw)
        .map_err(|error| Error::InvalidInput(format!("spec does not resolve: {raw} ({error})")))?;
    if !canonical.is_file() {
        return Err(Error::InvalidInput(format!("not a regular file: {raw}")));
    }
    canonical
        .to_str()
        .map(str::to_owned)
        .ok_or_else(|| Error::InvalidInput(format!("spec is not valid UTF-8: {raw}")))
}

/// Validate the optional clip `mode`: `float` (the shipped mode) or
/// `placeholder` (which the bridge refuses by name — the refusal is
/// the bridge's own wording, so the value passes through). Stills
/// take no mode.
fn mode_arg(args: &JsonValue, kind: SpecKind) -> Result<String> {
    let Some(value) = args.get("mode") else {
        return Ok("float".to_string());
    };
    let mode = value
        .as_str()
        .ok_or_else(|| Error::InvalidInput("argument mode must be a string".to_string()))?;
    if !matches!(mode, "float" | "placeholder") {
        return Err(Error::InvalidInput(format!(
            "argument mode must be float or placeholder: {mode:?}"
        )));
    }
    if kind == SpecKind::Still && mode != "float" {
        return Err(Error::InvalidInput(
            "argument mode applies to clip specs; a still PNG takes no mode".to_string(),
        ));
    }
    Ok(mode.to_string())
}

/// Resolve the driver binary: the explicit environment variable,
/// else the binary installed (or built) beside this broker binary
/// (`/opt/periscope/bin/sprite-surface` in the install layout). A
/// miss refuses by name — the family never guesses a path.
fn driver_bin() -> Result<String> {
    if let Ok(raw) = std::env::var(DRIVER_BIN_ENV) {
        let path = PathBuf::from(&raw);
        if path.is_file() {
            return utf8(path);
        }
        return Err(Error::Refused(format!(
            "sprite driver unavailable: {DRIVER_BIN_ENV} names {raw}, which is not a file"
        )));
    }
    if let Ok(exe) = std::env::current_exe() {
        let sibling = exe.with_file_name(DRIVER_BIN_NAME);
        if sibling.is_file() {
            return utf8(sibling);
        }
    }
    Err(Error::Refused(format!(
        "sprite driver unavailable: {DRIVER_BIN_ENV} is unset and no {DRIVER_BIN_NAME} binary sits beside the broker binary"
    )))
}

/// Resolve the vendored bridge: the explicit environment variable,
/// else beside / above the broker binary (the repo and install
/// layouts), else the tree this server was built from.
fn bridge_path() -> Result<String> {
    if let Ok(raw) = std::env::var(BRIDGE_PATH_ENV) {
        let path = PathBuf::from(&raw);
        if path.is_file() {
            return utf8(path);
        }
        return Err(Error::Refused(format!(
            "sprite bridge unavailable: {BRIDGE_PATH_ENV} names {raw}, which is not a file"
        )));
    }
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        candidates.push(dir.join(BRIDGE_RELATIVE));
        candidates.push(dir.join("..").join(BRIDGE_RELATIVE));
    }
    candidates.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(BRIDGE_RELATIVE));
    for candidate in candidates {
        if candidate.is_file() {
            return utf8(candidate);
        }
    }
    Err(Error::Refused(format!(
        "sprite bridge unavailable: no {BRIDGE_RELATIVE} found beside the broker binary or in its build tree (set {BRIDGE_PATH_ENV})"
    )))
}

fn utf8(path: PathBuf) -> Result<String> {
    path.to_str().map(str::to_owned).ok_or_else(|| {
        Error::Refused(format!(
            "sprite path is not valid UTF-8: {}",
            path.display()
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_kind_follows_the_extension() {
        assert_eq!(SpecKind::of("/tmp/walk.sprite-clip.json"), SpecKind::Clip);
        assert_eq!(SpecKind::of("/tmp/frame.PNG"), SpecKind::Still);
        assert_eq!(SpecKind::of("/tmp/frame.png"), SpecKind::Still);
        assert_eq!(SpecKind::of("/tmp/png.json"), SpecKind::Clip);
    }

    #[test]
    fn mode_defaults_to_float_and_validates() {
        let args = json!({});
        assert_eq!(mode_arg(&args, SpecKind::Clip).expect("default"), "float");
        let args = json!({"mode": "placeholder"});
        assert_eq!(
            mode_arg(&args, SpecKind::Clip).expect("placeholder passes through"),
            "placeholder"
        );
        assert!(mode_arg(&args, SpecKind::Still).is_err());
        let args = json!({"mode": "sideways"});
        assert!(mode_arg(&args, SpecKind::Clip).is_err());
        let args = json!({"mode": 3});
        assert!(mode_arg(&args, SpecKind::Clip).is_err());
    }

    #[test]
    fn spec_must_name_an_existing_regular_file() {
        let args = json!({});
        assert!(spec_arg(&args).is_err());
        let args = json!({"spec": "/nonexistent/periscope-sprite-spec.json"});
        assert!(spec_arg(&args).is_err());
        let args = json!({"spec": "/tmp"});
        assert!(spec_arg(&args).is_err());
    }
}
