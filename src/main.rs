#![forbid(unsafe_code)]
//! Periscope entry point.
//!
//! Usage: `periscope [--config FILE] [--workspace DIR] [--attach SOCK]
//! [--nvim-bin PATH] [--phlow-bin PATH]`
//!
//! Settings resolve flag > XDG config file (see
//! [`periscope::config`]) > compiled-in default.
//!
//! Speaks MCP on stdio. All diagnostics go to stderr; stdout carries
//! protocol traffic only. Configuration errors (a missing workspace)
//! fail fast with exit code 2 before the protocol starts.
//!
//! As of 0.2.0 (WS2 of the MCP standardization program, decision
//! D-113) this server runs on rmcp, the official Rust MCP SDK, and
//! speaks the modern protocol era only (2026-07-28): sessions open
//! with `server/discover`, and every request carries its protocol
//! version in `_meta` — there is no `initialize` handshake. Legacy
//! contact is refused at the stdio front door (see `guard`) with
//! the typed `-32022` unsupported-version error, naming 2026-07-28
//! as the one supported version. The broker and the tool surface
//! are unchanged; the attention board is now phlow's — periscope
//! forwards its attention tools to phlow's board, the board of
//! record since GQ-07 (ruled 2026-12-20), and holds no board
//! state of its own.

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use periscope::broker::BrokerConfig;
use periscope::config::Config;
use periscope::guard;
use periscope::phlow_board::PhlowBoardConfig;
use periscope::server::PeriscopeServer;
use rmcp::ServiceExt;
use rmcp::transport::async_rw::AsyncRwTransport;
use tokio::sync::Mutex;

fn main() -> ExitCode {
    let (config, file, board_config) = match parse_args() {
        Ok(triple) => triple,
        Err(message) => {
            eprintln!("periscope: {message}");
            eprintln!(
                "usage: periscope [--config FILE] [--workspace DIR] [--attach SOCK] [--nvim-bin PATH] [--phlow-bin PATH]"
            );
            return ExitCode::from(2);
        }
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("periscope: cannot start the async runtime: {error}");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(run(config, file.duplex_buffer_bytes, board_config)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("periscope: serve loop ended: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Wire the pieces together: the guard owns stdio, the SDK service
/// sits behind an in-process duplex, and a pump copies its responses
/// back to stdout through the same lock the guard writes with. When
/// the serve ends (stdin EOF), the broker is shut down — the
/// baseline front end's exit contract.
async fn run(
    config: BrokerConfig,
    duplex_buffer_bytes: usize,
    board_config: PhlowBoardConfig,
) -> std::io::Result<()> {
    let (client_side, server_side) = tokio::io::duplex(duplex_buffer_bytes);
    let (server_read, server_write) = tokio::io::split(server_side);
    let (client_read, client_write) = tokio::io::split(client_side);
    let stdout: guard::SharedStdout = Arc::new(Mutex::new(tokio::io::stdout()));

    let ordering = guard::Ordering::new();
    let handler = PeriscopeServer::new(config, board_config);
    let serve_handler = handler.clone();
    let serve = tokio::spawn(async move {
        let transport = AsyncRwTransport::new_server(server_read, server_write);
        match serve_handler.serve(transport).await {
            Ok(running) => running
                .waiting()
                .await
                .map(|_| ())
                .map_err(|e| std::io::Error::other(e.to_string())),
            // The client closed the connection before selecting a
            // lifecycle (a probe, a spawn check, a client that only
            // ever wanted the refusal): the baseline treated bare
            // EOF as a clean end of session, and so do we.
            Err(rmcp::service::ServerInitializeError::ConnectionClosed(_)) => Ok(()),
            Err(e) => Err(std::io::Error::other(e.to_string())),
        }
    });
    let mut pump = tokio::spawn(guard::pump(
        client_read,
        Arc::clone(&stdout),
        Arc::clone(&ordering),
    ));

    // When stdin reaches EOF the guard shuts the duplex write side
    // down, which ends the SDK service; the pump ends when the
    // service's transport drops. The pump wait is bounded as a
    // backstop: a response still in flight when the service ends
    // gets its chance to drain, but a wedged pump cannot hang exit.
    let guard_result = guard::run(tokio::io::stdin(), client_write, stdout, ordering).await;
    let serve_result = match serve.await {
        Ok(result) => result,
        Err(e) => Err(std::io::Error::other(e.to_string())),
    };
    if tokio::time::timeout(std::time::Duration::from_secs(2), &mut pump)
        .await
        .is_err()
    {
        pump.abort();
    }
    handler.shutdown_broker().await;
    handler.shutdown_board().await;
    guard_result.and(serve_result)
}

/// Parse the (deliberately tiny) CLI into a broker configuration
/// over the XDG config file's values: each `--flag` overrides the
/// file's key, which overrides the compiled-in default. The
/// `--config` flag (or `$PERISCOPE_CONFIG`) names the file. The
/// board-client configuration rides alongside: `--phlow-bin`
/// names the phlow binary whose board the attention tools
/// forward to (default `phlow` on PATH).
fn parse_args() -> Result<(BrokerConfig, Config, PhlowBoardConfig), String> {
    let mut workspace: Option<PathBuf> = None;
    let mut attach_socket: Option<PathBuf> = None;
    let mut nvim_bin: Option<PathBuf> = None;
    let mut phlow_bin: PathBuf = PathBuf::from("phlow");
    let mut config_path: Option<PathBuf> = None;
    let mut raw: Vec<String> = std::env::args().skip(1).collect();
    // First pass: extract --config so the file can be loaded
    // before the remaining flags are resolved over it.
    let mut index = 0;
    while index < raw.len() {
        if raw[index] == "--config" {
            let Some(value) = raw.get(index + 1) else {
                return Err("--config requires a value".to_string());
            };
            config_path = Some(PathBuf::from(value));
            raw.drain(index..=index + 1);
        } else if let Some(value) = raw[index].strip_prefix("--config=") {
            config_path = Some(PathBuf::from(value.to_string()));
            raw.remove(index);
        } else {
            index += 1;
        }
    }
    let file = Config::load(&config_path.unwrap_or_else(periscope::config::default_config_path))?;
    let mut args = raw.into_iter();
    while let Some(arg) = args.next() {
        let mut take_value = |flag: &str| -> Result<String, String> {
            args.next()
                .ok_or_else(|| format!("{flag} requires a value"))
        };
        match arg.as_str() {
            "--workspace" => workspace = Some(PathBuf::from(take_value("--workspace")?)),
            "--attach" => {
                attach_socket = Some(PathBuf::from(take_value("--attach")?));
            }
            "--nvim-bin" => nvim_bin = Some(PathBuf::from(take_value("--nvim-bin")?)),
            "--phlow-bin" => phlow_bin = PathBuf::from(take_value("--phlow-bin")?),
            "--help" | "-h" => {
                return Err("periscope speaks MCP on stdio; it has no interactive mode".to_string());
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    let workspace = match workspace.or(file.workspace.clone()) {
        Some(path) => path,
        None => std::env::current_dir()
            .map_err(|error| format!("cannot determine the working directory: {error}"))?,
    };
    let workspace = std::fs::canonicalize(&workspace)
        .map_err(|error| format!("workspace does not resolve: {error}"))?;
    if !workspace.is_dir() {
        return Err(format!(
            "workspace is not a directory: {}",
            workspace.display()
        ));
    }
    Ok((
        BrokerConfig {
            attach_socket: attach_socket.or(file.attach_socket.clone()),
            nvim_bin: nvim_bin
                .or(file.nvim_bin.clone())
                .unwrap_or_else(|| PathBuf::from(periscope::config::DEFAULT_NVIM_BIN)),
            workspace,
        },
        file,
        PhlowBoardConfig { command: phlow_bin },
    ))
}
