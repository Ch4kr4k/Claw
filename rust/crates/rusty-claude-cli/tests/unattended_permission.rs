//! A call that needs approval in a run nobody can answer (stdin at end of
//! input, as in scripts and scheduled tasks): stdout stays pure JSON, and
//! the model is told nobody can approve, not that the user declined.

use std::fs;
use std::process::{Command, Stdio};

use mock_anthropic_service::{MockAnthropicService, SCENARIO_PREFIX};
use serde_json::Value;

#[test]
fn an_unattended_run_refuses_honestly_and_keeps_stdout_json() {
    let runtime = tokio::runtime::Runtime::new().expect("tokio runtime");
    let server = runtime
        .block_on(MockAnthropicService::spawn())
        .expect("mock service");
    let root = std::env::temp_dir().join(format!("claw-unattended-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let workspace = root.join("workspace");
    let config_home = root.join("config-home");
    let home = root.join("home");
    for dir in [&workspace, &config_home, &home] {
        fs::create_dir_all(dir).expect("dir");
    }
    // Every bash command asks, so the scenario's harmless one needs approval.
    fs::write(
        config_home.join("settings.json"),
        r#"{"permissions":{"bashApproval":"always"}}"#,
    )
    .expect("settings");

    let output = Command::new(env!("CARGO_BIN_EXE_claw"))
        .current_dir(&workspace)
        .env_clear()
        .env("ANTHROPIC_API_KEY", "test-unattended-key")
        .env("ANTHROPIC_BASE_URL", server.base_url())
        .env("CLAW_CONFIG_HOME", &config_home)
        .env("HOME", &home)
        .env("NO_COLOR", "1")
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::null())
        .args([
            "--model",
            "sonnet",
            "--permission-mode",
            "workspace-write",
            "--allowedTools",
            "bash",
            "--output-format",
            "json",
            "prompt",
            &format!("{SCENARIO_PREFIX}bash_permission_prompt_denied"),
        ])
        .output()
        .expect("claw runs");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );

    let report: Value = serde_json::from_str(stdout.trim())
        .unwrap_or_else(|error| panic!("stdout is one JSON object ({error}):\n{stdout}"));
    assert!(stderr.contains("Permission required: bash"), "{stderr}");
    let result = &report["tool_results"][0];
    assert_eq!(result["is_error"], Value::Bool(true));
    let reason = result["output"].as_str().expect("tool output");
    assert!(reason.contains("nobody can give it"), "{reason}");
    assert!(!reason.contains("denied by user"), "{reason}");
    fs::remove_dir_all(&root).expect("cleanup");
}
