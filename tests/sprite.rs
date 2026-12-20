//! Sprite family contract tests: the compiled server driven over
//! stdio, against the fake editor and against a real headless
//! managed editor.
//!
//! Validation: valid sprite calls dispatch through the broker like
//! every other tool family. Adversarial: against a headless managed
//! editor (no attached UI, hence no terminal), every sprite tool
//! refuses by name — and the refusal writes zero bytes: the bridge
//! is never loaded, so no driver log appears, no driver socket or
//! caps file is created, and no driver process starts.

mod common;

use common::{Behavior, spawn_fake_editor, temp_socket};
use serde_json::{Value as JsonValue, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

struct Client {
    child: tokio::process::Child,
    pending: HashMap<JsonValue, JsonValue>,
    receiver: mpsc::UnboundedReceiver<JsonValue>,
    stdin: tokio::process::ChildStdin,
}

fn modern_meta() -> JsonValue {
    json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {},
        "io.modelcontextprotocol/clientInfo": {"name": "periscope-sprite-test", "version": "test"},
    })
}

async fn spawn_server(extra_args: &[String], envs: &[(&str, String)]) -> Client {
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_periscope"));
    command
        .arg("--workspace")
        .arg(std::env::temp_dir())
        .args(extra_args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    for (key, value) in envs {
        command.env(key, value);
    }
    let mut child = command.spawn().expect("spawn periscope");
    let stdin = child.stdin.take().expect("stdin");
    let stdout = child.stdout.take().expect("stdout");
    let (sender, receiver) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut lines = BufReader::new(stdout).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if let Ok(value) = serde_json::from_str::<JsonValue>(&line) {
                let _ = sender.send(value);
            }
        }
    });
    Client {
        child,
        pending: HashMap::new(),
        receiver,
        stdin,
    }
}

impl Client {
    async fn send(&mut self, message: &JsonValue) {
        let mut text = message.to_string();
        text.push('\n');
        self.stdin.write_all(text.as_bytes()).await.expect("send");
        self.stdin.flush().await.expect("flush");
    }

    async fn receive_for(&mut self, id: &JsonValue) -> JsonValue {
        if let Some(response) = self.pending.remove(id) {
            return response;
        }
        loop {
            let response =
                tokio::time::timeout(std::time::Duration::from_secs(90), self.receiver.recv())
                    .await
                    .expect("response within deadline")
                    .expect("a response line");
            if response.get("id") == Some(id) {
                return response;
            }
            if let Some(other) = response.get("id").cloned() {
                self.pending.insert(other, response);
            }
        }
    }

    async fn discover(&mut self, id: u64) {
        self.send(
            &json!({"jsonrpc": "2.0", "id": id, "method": "server/discover",
                    "params": {"_meta": modern_meta()}}),
        )
        .await;
        self.receive_for(&json!(id)).await;
    }

    async fn call(&mut self, id: u64, name: &str, arguments: JsonValue) -> JsonValue {
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
                    "params": {"name": name, "arguments": arguments,
                               "_meta": modern_meta()}}))
            .await;
        self.receive_for(&json!(id)).await
    }

    async fn finish(mut self) {
        drop(self.stdin);
        let status = tokio::time::timeout(std::time::Duration::from_secs(15), self.child.wait())
            .await
            .expect("server exits at EOF")
            .expect("wait");
        assert!(status.success(), "clean exit, got {status}");
    }
}

fn tool_text(response: &JsonValue) -> &str {
    response["result"]["content"][0]["text"]
        .as_str()
        .expect("text content")
}

fn fixture_spec() -> String {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/sprite-surface/walk.sprite-clip.json")
        .to_string_lossy()
        .into_owned()
}

/// Files the bridge/driver pair creates in /tmp when it runs:
/// session sockets and caps files, both pid-stamped.
fn surface_artefacts() -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir("/tmp")
        .expect("read /tmp")
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("sprsurf-"))
        .collect();
    names.sort();
    names
}

#[tokio::test]
async fn sprite_calls_dispatch_through_the_broker() {
    let socket = temp_socket("sprite-dispatch");
    spawn_fake_editor(socket.clone(), Behavior::Normal);
    let args = vec![
        "--attach".to_string(),
        socket.to_string_lossy().into_owned(),
    ];
    let mut client = spawn_server(&args, &[]).await;
    client.discover(1).await;
    // The fake editor echoes exec_lua arguments instead of running
    // Lua, so a successful, echo-carrying answer proves the call
    // validated, dispatched through the broker, and was not mapped
    // to a refusal on the way back.
    for (id, name, arguments) in [
        (2, "sprite_probe", json!({})),
        (3, "sprite_show", json!({"spec": fixture_spec()})),
        (4, "sprite_state", json!({})),
        (5, "sprite_stop", json!({})),
    ] {
        let response = client.call(id, name, arguments).await;
        assert_eq!(
            response["result"]["isError"],
            json!(false),
            "{name} against the fake editor: {response}"
        );
        assert!(
            tool_text(&response).contains("echo"),
            "{name} should carry the fake editor's echo: {response}"
        );
    }
    client.finish().await;
}

#[tokio::test]
async fn sprite_family_refuses_by_name_headless_and_writes_zero_bytes() {
    // A unique driver log path for this run: if the bridge were
    // loaded, its refusals and the driver would write here.
    let log = std::env::temp_dir().join(format!(
        "periscope-sprite-headless-{}.log",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&log);
    let before = surface_artefacts();
    // No --attach: the server manages its own headless editor,
    // which by construction has no attached UI and no terminal.
    let mut client = spawn_server(
        &[],
        &[("SPRITE_SURFACE_LOG", log.to_string_lossy().into_owned())],
    )
    .await;
    client.discover(1).await;
    for (id, name, arguments) in [
        (2, "sprite_probe", json!({})),
        (3, "sprite_show", json!({"spec": fixture_spec()})),
        (4, "sprite_state", json!({})),
        (5, "sprite_stop", json!({})),
    ] {
        let response = client.call(id, name, arguments).await;
        assert_eq!(
            response["result"]["isError"],
            json!(true),
            "{name} against a headless editor must refuse: {response}"
        );
        let text = tool_text(&response);
        assert!(
            text.contains("sprite_requires_attached_ui"),
            "{name} must refuse by name, got: {text}"
        );
    }
    client.finish().await;
    // Zero bytes: the bridge never loaded, so nothing logged, no
    // driver socket or caps file appeared, and no driver started.
    assert!(
        !log.exists(),
        "the driver log must not exist after a headless refusal"
    );
    assert_eq!(
        surface_artefacts(),
        before,
        "no sprsurf socket or caps file may appear after a headless refusal"
    );
}
