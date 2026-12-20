//! The client half of the attention fold (GQ-07, ruled
//! 2026-12-20): phlow's board is the board of record; periscope
//! holds no board of its own.
//!
//! Periscope spawns phlow's MCP face (`<phlow-bin> serve`) as a
//! stdio subprocess and forwards its `attention_*` tools to
//! phlow's `phlow_attention_*` tools over one lazily opened rmcp
//! client connection — the same subprocess-client shape phlow
//! itself uses to reach bloch (phlow-mcp's `McpClient`), and the
//! same lazy-connect/retry posture as this crate's Neovim broker.
//!
//! Identity: phlow binds attention calls to the caller named in
//! the request `_meta` clientInfo (its handler reads exactly that
//! field). Periscope authenticates its own caller the same way and
//! stamps that name into each forwarded request's `_meta`
//! (`PeerRequestOptions::with_meta` — explicit values take
//! precedence over the connection's discover-lifecycle defaults),
//! so phlow's anti-spoofing check (payload agent_id == caller)
//! judges the real principal, not the proxy. The connection's own
//! clientInfo names periscope, which is the truth about the
//! transport.
//!
//! Failure posture: a spawn failure, a dead subprocess, or a
//! refused call is an error the caller surfaces in-band — never a
//! fallback to a local board. A second store is exactly what the
//! fold retired.

use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use rmcp::RoleClient;
use rmcp::model::{
    CallToolRequest, CallToolRequestParams, ClientCapabilities, ClientConfig, ClientRequest,
    ContentBlock, Implementation, ProtocolVersion, RequestMetaObject, ServerResult,
};
use rmcp::service::{ClientServiceExt, PeerRequestOptions, RunningService};
use rmcp::transport::TokioChildProcess;
use serde_json::Value as JsonValue;
use tokio::process::Command;

use crate::error::{Error, Result};

/// Wait bound for one forwarded attention call. Board calls are
/// in-memory lookups on phlow's side; 30 s is generous headroom,
/// and matches the bound phlow's own lease issuer allows its
/// bloch `tracker_state` read.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// How to reach phlow's board: the program periscope spawns with
/// the single argument `serve`. Operator-supplied (`--phlow-bin`),
/// defaulting to `phlow` resolved on PATH. An operator whose
/// phlow needs flags of its own points the option at a wrapper,
/// exactly as `--nvim-bin` operators do.
#[derive(Debug, Clone)]
pub struct PhlowBoardConfig {
    /// The phlow executable (path or PATH-resolved name).
    pub command: PathBuf,
}

/// A live client connection to phlow's board server. Owned by the
/// server state; opened lazily on the first attention call and
/// re-opened after any transport failure.
pub struct PhlowBoard {
    service: RunningService<RoleClient, ClientConfig>,
}

impl PhlowBoard {
    /// Spawn phlow's MCP face and complete the modern-era
    /// discover lifecycle (2026-07-28 only, the fleet posture:
    /// a server that cannot discover at that version is a
    /// negotiation failure, never a silent downgrade).
    pub async fn connect(config: &PhlowBoardConfig) -> Result<PhlowBoard> {
        let mut command = Command::new(&config.command);
        command.arg("serve");
        let (transport, _stderr) = TokioChildProcess::builder(command)
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| Error::Io {
                context: "spawning the phlow board server",
                detail: format!("{}: {error}", config.command.display()),
            })?;
        let handler = ClientConfig::new(
            ClientCapabilities::default(),
            Implementation::new("periscope", env!("CARGO_PKG_VERSION")),
        );
        let service = handler
            .serve_with_lifecycle(
                transport,
                rmcp::service::ClientLifecycleMode::Discover {
                    preferred_versions: vec![ProtocolVersion::V_2026_07_28],
                },
            )
            .await
            .map_err(|error| Error::Io {
                context: "connecting to the phlow board server",
                detail: error.to_string(),
            })?;
        Ok(PhlowBoard { service })
    }

    /// Forward one call to phlow's board, stamped with `caller`'s
    /// identity. `tool` is the phlow-side tool name; `args` passes
    /// through verbatim (the two surfaces share the argument
    /// shapes by the vendored protocol). Phlow's result document
    /// passes back verbatim; its tool errors surface as this
    /// crate's errors with phlow's message text intact, in the
    /// same error class the retired local board produced.
    pub async fn call(&self, caller: &str, tool: &str, args: JsonValue) -> Result<JsonValue> {
        let arguments = match args {
            JsonValue::Object(map) => Some(map),
            _ => {
                return Err(Error::InvalidInput(
                    "attention arguments must be an object".to_string(),
                ));
            }
        };
        let mut params = CallToolRequestParams::new(tool.to_string());
        params.arguments = arguments;
        let request = ClientRequest::CallToolRequest(CallToolRequest::new(params));
        let options =
            PeerRequestOptions::with_timeout(CALL_TIMEOUT).with_meta(request_meta(caller));
        let handle = self
            .service
            .peer()
            .send_request_with_option(request, options)
            .await
            .map_err(|error| Error::Io {
                context: "phlow board call",
                detail: error.to_string(),
            })?;
        let result = handle.await_response().await.map_err(|error| Error::Io {
            context: "phlow board call",
            detail: error.to_string(),
        })?;
        let result = match result {
            ServerResult::CallToolResult(result) => result,
            _ => {
                return Err(Error::Io {
                    context: "phlow board call",
                    detail: "unexpected response shape for a tools/call".to_string(),
                });
            }
        };
        let text = result
            .content
            .iter()
            .find_map(|block| match block {
                ContentBlock::Text(text) => Some(text.text.clone()),
                _ => None,
            })
            .ok_or_else(|| Error::Io {
                context: "phlow board call",
                detail: "the result carried no text content".to_string(),
            })?;
        if result.is_error.unwrap_or(false) {
            return Err(Error::InvalidInput(text));
        }
        serde_json::from_str(&text).map_err(|error| Error::Io {
            context: "phlow board call",
            detail: format!("the result was not a JSON document: {error}"),
        })
    }

    /// Close the connection and reap the subprocess.
    pub async fn close(mut self) {
        let _ = self.service.close().await;
    }
}

/// The per-request `_meta` for one forwarded call: the modern
/// era's required client context, with the clientInfo naming the
/// principal on whose behalf periscope calls — the identity
/// phlow's board binds the call to.
fn request_meta(caller: &str) -> RequestMetaObject {
    let mut info = Implementation::default();
    info.name = caller.to_string();
    RequestMetaObject::with_client_context(
        ProtocolVersion::V_2026_07_28,
        info,
        ClientCapabilities::default(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_meta_names_the_caller() {
        let meta = request_meta("alice");
        let info = meta.client_info().expect("client info present");
        assert_eq!(info.name, "alice");
        assert_eq!(meta.protocol_version(), Some(ProtocolVersion::V_2026_07_28));
    }
}
