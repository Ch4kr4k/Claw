//! The harness hooks (`CLAW_HARNESS_DIR`, see docs/harness-hooks.md) run in a
//! real `claw` turn: a tool-using scenario of the mock Anthropic service
//! goes through all four stages, and `CLAW_HARNESS_LOG` records them.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use mock_anthropic_service::{MockAnthropicService, SCENARIO_PREFIX};
use serde_json::Value;

fn hook(dir: &Path, stage: &str, answer: &str) {
    let path = dir.join(stage);
    fs::write(&path, format!("#!/bin/sh\ncat >/dev/null\n{answer}\n")).expect("write hook");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod hook");
}

#[test]
fn a_turn_runs_every_harness_stage() {
    let runtime = tokio::runtime::Runtime::new().expect("tokio runtime");
    let server = runtime
        .block_on(MockAnthropicService::spawn())
        .expect("mock service");
    let root = std::env::temp_dir().join(format!("claw-harness-hooks-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let workspace = root.join("workspace");
    let config_home = root.join("config-home");
    let home = root.join("home");
    let harness = root.join("harness");
    for dir in [&workspace, &config_home, &home, &harness] {
        fs::create_dir_all(dir).expect("dir");
    }
    fs::write(workspace.join("fixture.txt"), "alpha parity line\n").expect("fixture");
    hook(
        &harness,
        "init_context",
        r#"echo '{"context":"project notes"}'"#,
    );
    hook(&harness, "hint", "true");
    hook(&harness, "check_action", r#"echo '{"decision":"allow"}'"#);
    hook(&harness, "recover", r#"echo '{"note":"checked"}'"#);
    let log = root.join("harness.jsonl");

    let output = Command::new(env!("CARGO_BIN_EXE_claw"))
        .current_dir(&workspace)
        .env_clear()
        .env("ANTHROPIC_API_KEY", "test-harness-key")
        .env("ANTHROPIC_BASE_URL", server.base_url())
        .env("CLAW_CONFIG_HOME", &config_home)
        .env("HOME", &home)
        .env("NO_COLOR", "1")
        .env("PATH", "/usr/bin:/bin")
        .env("CLAW_HARNESS_DIR", &harness)
        .env("CLAW_HARNESS_LOG", &log)
        .args([
            "--model",
            "sonnet",
            "--permission-mode",
            "read-only",
            "--allowedTools",
            "read_file",
            "--output-format",
            "json",
            "prompt",
            &format!("{SCENARIO_PREFIX}read_file_roundtrip"),
        ])
        .output()
        .expect("claw runs");
    assert!(
        output.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let entries: Vec<Value> = fs::read_to_string(&log)
        .expect("the harness log is written")
        .lines()
        .map(|line| serde_json::from_str(line).expect("log line is JSON"))
        .collect();
    let stages: Vec<&str> = entries
        .iter()
        .filter_map(|entry| entry["stage"].as_str())
        .collect();
    for stage in ["init_context", "hint", "check_action", "recover"] {
        assert!(stages.contains(&stage), "{stage} ran: {stages:?}");
    }
    assert_eq!(stages[0], "init_context", "context comes first: {stages:?}");
    assert!(
        entries.iter().all(|entry| entry["error"].is_null()),
        "no hook failed: {entries:?}"
    );
    let check = entries
        .iter()
        .find(|entry| entry["stage"] == "check_action")
        .expect("check_action entry");
    assert_eq!(check["input"]["tool"], "read_file");
    let recover = entries
        .iter()
        .find(|entry| entry["stage"] == "recover")
        .expect("recover entry");
    assert!(
        recover["input"]["output"]
            .as_str()
            .is_some_and(|output| output.contains("alpha parity line")),
        "recover sees the tool's output: {recover}"
    );
    fs::remove_dir_all(&root).expect("cleanup");
}
