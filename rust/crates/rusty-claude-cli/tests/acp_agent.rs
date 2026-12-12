//! `claw acp serve` against the mock Anthropic service, as an editor drives
//! it: the handshake, a streamed reply, and a bash call the editor approves
//! through `session/request_permission`. Every stdout line must be a
//! JSON-RPC message.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mock_anthropic_service::{MockAnthropicService, SCENARIO_PREFIX};
use serde_json::{json, Value};

struct Editor {
    child: Child,
    stdin: ChildStdin,
    messages: mpsc::Receiver<Value>,
    next_id: u64,
}

impl Editor {
    fn start(root: &Path, base_url: &str) -> Self {
        let config_home = root.join("config-home");
        let home = root.join("home");
        fs::create_dir_all(&config_home).unwrap();
        fs::create_dir_all(&home).unwrap();
        fs::write(
            config_home.join("settings.json"),
            r#"{"permissions":{"bashApproval":"always"}}"#,
        )
        .unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_claw"))
            .current_dir(&home)
            .env_clear()
            .env("ANTHROPIC_API_KEY", "test-acp-key")
            .env("ANTHROPIC_BASE_URL", base_url)
            .env("CLAW_CONFIG_HOME", &config_home)
            .env("HOME", &home)
            .env("NO_COLOR", "1")
            .env("PATH", "/usr/bin:/bin")
            .args([
                "--model",
                "sonnet",
                "--permission-mode",
                "workspace-write",
                "--allowedTools",
                "bash",
                "acp",
                "serve",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("claw acp serve should launch");
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, messages) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                let value: Value =
                    serde_json::from_str(&line).unwrap_or_else(|_| json!({"not_json": line}));
                if tx.send(value).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            stdin,
            messages,
            next_id: 0,
        }
    }

    fn send(&mut self, message: &Value) {
        writeln!(self.stdin, "{message}").unwrap();
        self.stdin.flush().unwrap();
    }

    /// Sends a request; returns everything up to and including its response,
    /// approving permission requests with `option`.
    fn request(&mut self, method: &str, params: Value, option: &str) -> Vec<Value> {
        self.next_id += 1;
        let id = self.next_id;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        let mut seen = Vec::new();
        loop {
            let message = self
                .messages
                .recv_timeout(Duration::from_secs(60))
                .unwrap_or_else(|_| panic!("no response to {method}; saw {seen:#?}"));
            assert!(message.get("not_json").is_none(), "{message}");
            assert_eq!(message["jsonrpc"], "2.0", "{message}");
            if message["method"] == "session/request_permission" {
                self.send(&json!({
                    "jsonrpc": "2.0",
                    "id": message["id"],
                    "result": {"outcome": {"outcome": "selected", "optionId": option}},
                }));
            }
            let done = message["id"] == id && message.get("method").is_none();
            seen.push(message);
            if done {
                return seen;
            }
        }
    }
}

impl Drop for Editor {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn updates<'a>(messages: &'a [Value], kind: &str) -> Vec<&'a Value> {
    messages
        .iter()
        .filter(|m| {
            m["method"] == "session/update" && m["params"]["update"]["sessionUpdate"] == kind
        })
        .map(|m| &m["params"]["update"])
        .collect()
}

fn temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("claw-acp-{label}-{nanos}"));
    fs::create_dir_all(dir.join("workspace")).unwrap();
    dir
}

#[test]
fn an_editor_runs_claw_over_acp() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let server = runtime.block_on(MockAnthropicService::spawn()).unwrap();
    let root = temp_dir("session");
    let workspace = root.join("workspace").canonicalize().unwrap();
    let mut editor = Editor::start(&root, &server.base_url());

    let init = editor.request(
        "initialize",
        json!({"protocolVersion": 1, "clientCapabilities": {}}),
        "",
    );
    let result = &init.last().unwrap()["result"];
    assert_eq!(result["protocolVersion"], 1);
    assert_eq!(result["agentCapabilities"]["loadSession"], true);
    assert_eq!(
        result["agentCapabilities"]["promptCapabilities"]["image"],
        true
    );

    let new = editor.request(
        "session/new",
        json!({"cwd": workspace, "mcpServers": []}),
        "",
    );
    let session = new.last().unwrap()["result"]["sessionId"]
        .as_str()
        .expect("a session id")
        .to_string();

    // A streamed reply.
    let prompt = |text: &str| json!({"sessionId": session, "prompt": [{"type": "text", "text": format!("{SCENARIO_PREFIX}{text}")}]});
    let turn = editor.request("session/prompt", prompt("streaming_text"), "deny");
    assert_eq!(turn.last().unwrap()["result"]["stopReason"], "end_turn");
    let text: String = updates(&turn, "agent_message_chunk")
        .iter()
        .filter_map(|u| u["content"]["text"].as_str())
        .collect();
    assert!(!text.is_empty(), "{turn:#?}");

    // A bash call the editor approves: the call, the permission request
    // naming it, and its result.
    let turn = editor.request(
        "session/prompt",
        prompt("bash_permission_prompt_approved"),
        "allow",
    );
    assert_eq!(turn.last().unwrap()["result"]["stopReason"], "end_turn");
    let calls = updates(&turn, "tool_call");
    assert_eq!(calls.len(), 1, "{turn:#?}");
    assert_eq!(calls[0]["kind"], "execute");
    let asked: Vec<_> = turn
        .iter()
        .filter(|m| m["method"] == "session/request_permission")
        .collect();
    assert_eq!(asked.len(), 1, "{turn:#?}");
    assert_eq!(
        asked[0]["params"]["toolCall"]["toolCallId"],
        calls[0]["toolCallId"]
    );
    let done = updates(&turn, "tool_call_update");
    assert_eq!(done.len(), 1, "{turn:#?}");
    assert_eq!(done[0]["status"], "completed");
    assert!(done[0]["content"][0]["content"]["text"]
        .as_str()
        .unwrap_or_default()
        .contains("approved via prompt"));

    // Unknown methods and sessions are refused, not ignored.
    let other = editor.request(
        "session/set_mode",
        json!({"sessionId": session, "modeId": "x"}),
        "",
    );
    assert_eq!(other.last().unwrap()["error"]["code"], -32601);
    let wrong = editor.request(
        "session/prompt",
        json!({"sessionId": "nope", "prompt": [{"type": "text", "text": "hi"}]}),
        "",
    );
    assert_eq!(wrong.last().unwrap()["error"]["code"], -32002);
    drop(editor);

    // Reopening the thread: a new process loads the session and replays it.
    let mut editor = Editor::start(&root, &server.base_url());
    editor.request("initialize", json!({"protocolVersion": 1}), "");
    let loaded = editor.request(
        "session/load",
        json!({"sessionId": session, "cwd": workspace, "mcpServers": []}),
        "",
    );
    assert_eq!(loaded.last().unwrap()["result"], json!({}), "{loaded:#?}");
    let prompts: Vec<_> = updates(&loaded, "user_message_chunk")
        .iter()
        .filter_map(|u| u["content"]["text"].as_str())
        .collect();
    assert!(
        prompts.iter().any(|text| text.contains("streaming_text")),
        "{loaded:#?}"
    );
    assert!(!updates(&loaded, "agent_message_chunk").is_empty());
    assert_eq!(updates(&loaded, "tool_call").len(), 1, "{loaded:#?}");
    // The loaded session takes prompts.
    let turn = editor.request("session/prompt", prompt("streaming_text"), "deny");
    assert_eq!(turn.last().unwrap()["result"]["stopReason"], "end_turn");
    drop(editor);

    // A session claw does not have is refused.
    let mut editor = Editor::start(&root, &server.base_url());
    editor.request("initialize", json!({"protocolVersion": 1}), "");
    let missing = editor.request(
        "session/load",
        json!({"sessionId": "session-that-does-not-exist", "cwd": workspace, "mcpServers": []}),
        "",
    );
    assert_eq!(
        missing.last().unwrap()["error"]["code"],
        -32002,
        "{missing:#?}"
    );
    drop(editor);
    let _ = fs::remove_dir_all(&root);
}
