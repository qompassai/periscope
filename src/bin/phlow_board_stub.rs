//! A stand-in phlow board server, for tests and development.
//!
//! Periscope's `attention_*` tools are clients of phlow's board
//! (GQ-07: phlow is the board of record), so periscope's protocol
//! tests need a board server to talk to without depending on a
//! phlow install. This companion binary is that server: it serves the four
//! `phlow_attention_*` tools over stdio with the same result
//! shapes as phlow-mcp's dispatch, over a small in-process board
//! whose publish rules (identity binding, sequence advance,
//! capacity) mirror `phlow-attention`'s, and whose alignment and
//! decision come from periscope's vendored protocol core — the
//! same code the shared test vectors pin against phlow's.
//!
//! It is a test double, not a deployment: no lease, no bloch
//! export, no persistence. Production periscope points
//! `--phlow-bin` at the real phlow.
//!
//! Usage: `phlow_board_stub [serve]` (the argument is accepted
//! and ignored, so the stub can stand in for `phlow serve`).

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use periscope::attention::{BOARD_AGENTS_MAX, Focus, alignment, decide};
use rmcp::model::{
    CallToolRequestParams, CallToolResult, ContentBlock, Implementation, InitializeResult,
    ListToolsResult, PaginatedRequestParams, ProtocolVersion, ServerCapabilities, Tool,
};
use rmcp::service::RequestContext;
use rmcp::transport::async_rw::AsyncRwTransport;
use rmcp::{ErrorData, RoleServer, ServerHandler, ServiceExt};
use serde_json::{Value as JsonValue, json};

/// The stub's board: the latest focus per agent, with phlow's
/// publish-time guards.
#[derive(Default)]
struct Board {
    foci: HashMap<String, Focus>,
}

impl Board {
    fn publish(&mut self, caller: &str, focus: Focus) -> Result<(), String> {
        if focus.agent_id != caller {
            return Err(format!(
                "focus agent_id {:?} does not match the caller identity {caller:?}",
                focus.agent_id
            ));
        }
        focus
            .validate()
            .map_err(|error| format!("invalid focus: {error}"))?;
        match self.foci.get(caller) {
            Some(previous) => {
                if focus.seq <= previous.seq {
                    return Err(format!(
                        "stale focus sequence {} (current {})",
                        focus.seq, previous.seq
                    ));
                }
            }
            None => {
                if self.foci.len() >= BOARD_AGENTS_MAX {
                    return Err(format!(
                        "attention board is full ({BOARD_AGENTS_MAX} agents)"
                    ));
                }
            }
        }
        self.foci.insert(caller.to_string(), focus);
        Ok(())
    }
}

#[derive(Clone, Default)]
struct StubServer {
    board: Arc<Mutex<Board>>,
}

fn tool(name: &str, description: &str, properties: JsonValue, required: &[&str]) -> Tool {
    let schema = json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    });
    Tool::new(
        name.to_string(),
        description.to_string(),
        schema.as_object().expect("schema object").clone(),
    )
}

fn text_result(text: String, is_error: bool) -> CallToolResult {
    let content = vec![ContentBlock::text(text)];
    if is_error {
        CallToolResult::error(content)
    } else {
        CallToolResult::success(content)
    }
}

impl StubServer {
    fn dispatch(&self, caller: Option<&str>, name: &str, args: &JsonValue) -> CallToolResult {
        let caller = match caller {
            Some(caller) => caller,
            None => {
                return text_result(
                    "attention tools require an identified client".to_string(),
                    true,
                );
            }
        };
        let mut board = self.board.lock().expect("board lock");
        let outcome: Result<JsonValue, String> = match name {
            "phlow_attention_publish" => (|| {
                let raw = args
                    .get("focus")
                    .ok_or_else(|| "focus argument is required".to_string())?;
                let focus: Focus = serde_json::from_value(raw.clone())
                    .map_err(|error| format!("invalid focus: {error}"))?;
                board.publish(caller, focus)?;
                Ok(json!({
                    "status": "ok",
                    "agent_id": caller,
                    "seq": raw.get("seq").cloned().unwrap_or(JsonValue::Null),
                    "snapshot_hash": raw
                        .get("snapshot_hash")
                        .cloned()
                        .unwrap_or(JsonValue::Null),
                }))
            })(),
            "phlow_attention_focus" => (|| {
                let agent_id = required_agent_id(args)?;
                let focus = board
                    .foci
                    .get(agent_id)
                    .map(|focus| serde_json::to_value(focus).expect("focus serialises"));
                Ok(json!({"status": "ok", "focus": focus}))
            })(),
            "phlow_attention_alignment" => (|| {
                let partner = required_agent_id(args)?;
                let (own, other) = (board.foci.get(caller), board.foci.get(partner));
                match (own, other) {
                    (Some(own), Some(other)) => {
                        let score = alignment(own, other).map_err(|error| error.to_string())?;
                        Ok(json!({
                            "status": "ok",
                            "alignment": serde_json::to_value(score)
                                .expect("alignment serialises"),
                        }))
                    }
                    _ => Err("both agents must publish a focus before alignment".to_string()),
                }
            })(),
            "phlow_attention_decide" => (|| {
                let partner = required_agent_id(args)?;
                let (own, other) = (board.foci.get(caller), board.foci.get(partner));
                match (own, other) {
                    (Some(own), Some(other)) => Ok(json!({
                        "status": "ok",
                        "decision": serde_json::to_value(decide(own, other))
                            .expect("decision serialises"),
                    })),
                    _ => Err("both agents must publish a focus before a decision".to_string()),
                }
            })(),
            _ => Err(format!("unknown attention tool: {name}")),
        };
        match outcome {
            Ok(value) => text_result(value.to_string(), false),
            Err(message) => text_result(message, true),
        }
    }
}

fn required_agent_id(args: &JsonValue) -> Result<&str, String> {
    args.get("agent_id")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| "agent_id argument is required".to_string())
}

impl ServerHandler for StubServer {
    fn get_info(&self) -> InitializeResult {
        let mut server_info = Implementation::default();
        server_info.name = "phlow-board-stub".to_string();
        server_info.version = env!("CARGO_PKG_VERSION").to_string();
        let mut info = InitializeResult::default();
        info.protocol_version = ProtocolVersion::V_2026_07_28;
        info.capabilities = ServerCapabilities::builder().enable_tools().build();
        info.server_info = server_info;
        info
    }

    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        Cow::Borrowed(&[ProtocolVersion::V_2026_07_28])
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let agent_id = json!({"type": "string"});
        let tools = vec![
            tool(
                "phlow_attention_publish",
                "Publish your attention focus to the coordination board (stub).",
                json!({"focus": {"type": "object"}}),
                &["focus"],
            ),
            tool(
                "phlow_attention_focus",
                "Read a partner agent's advertised focus (stub).",
                json!({"agent_id": agent_id.clone()}),
                &["agent_id"],
            ),
            tool(
                "phlow_attention_alignment",
                "Alignment between your focus and a partner's (stub).",
                json!({"agent_id": agent_id.clone()}),
                &["agent_id"],
            ),
            tool(
                "phlow_attention_decide",
                "Coordination decision against a partner's focus (stub).",
                json!({"agent_id": agent_id}),
                &["agent_id"],
            ),
        ];
        Ok(ListToolsResult {
            tools,
            ..Default::default()
        })
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<rmcp::model::CallToolResponse, ErrorData> {
        let caller = context.meta.client_info().map(|info| info.name);
        let arguments = JsonValue::Object(request.arguments.unwrap_or_default());
        let result = self.dispatch(caller.as_deref(), &request.name, &arguments);
        Ok(result.into())
    }
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let transport = AsyncRwTransport::new_server(tokio::io::stdin(), tokio::io::stdout());
    let server = StubServer::default();
    let running = server
        .serve(transport)
        .await
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    running
        .waiting()
        .await
        .map(|_| ())
        .map_err(|error| std::io::Error::other(error.to_string()))
}
