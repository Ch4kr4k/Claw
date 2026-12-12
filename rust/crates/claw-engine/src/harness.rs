//! Harness hooks: the four points of a turn where a harness (rather than
//! the model) can steer it, as executables an optimizer can swap without
//! rebuilding claw (see `docs/harness-hooks.md`).
//!
//! A harness is a directory, named by `CLAW_HARNESS_DIR` (or the user
//! setting `harnessDir`), holding any of four executables:
//!
//! | Stage | When | Answer |
//! |---|---|---|
//! | `init_context` | once, before the turn's first request | `{"context": text}`: sent with the prompt (not kept in the session) |
//! | `hint` | before every model request | `{"hint": text}`: added to that request only |
//! | `check_action` | before a tool call is authorized | `{"decision": "allow" \| "deny" \| "rewrite", "reason": text, "input": {...}}` |
//! | `recover` | after a tool call returned | `{"note": text}`: appended to the result the model sees |
//!
//! Each gets one JSON object on stdin (`stage` plus the stage's fields) and
//! prints one JSON object (or nothing) on stdout. A hook that fails, times
//! out (`CLAW_HARNESS_TIMEOUT_MS`, default 10 s) or prints something else is
//! skipped with a warning: a broken candidate harness costs task success,
//! it never stops a turn. `CLAW_HARNESS_LOG` names a JSON-lines file every
//! call is recorded in (input, answer, milliseconds, error).

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

pub const HARNESS_DIR_ENV: &str = "CLAW_HARNESS_DIR";
pub const HARNESS_TIMEOUT_ENV: &str = "CLAW_HARNESS_TIMEOUT_MS";
pub const HARNESS_LOG_ENV: &str = "CLAW_HARNESS_LOG";
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);
/// Longest text a hook may add (context, hint, note); more is cut.
const MAX_HOOK_TEXT: usize = 8_000;

/// One of the four lifecycle stages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    InitContext,
    Hint,
    CheckAction,
    Recover,
}

impl Stage {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::InitContext => "init_context",
            Self::Hint => "hint",
            Self::CheckAction => "check_action",
            Self::Recover => "recover",
        }
    }
}

/// What `check_action` decided.
#[derive(Debug, Clone, PartialEq)]
pub enum Decision {
    Allow,
    Deny(String),
    Rewrite(Value),
}

/// A harness directory; see the module docs.
#[derive(Debug, Clone)]
pub struct Harness {
    dir: PathBuf,
    timeout: Duration,
    log: Option<PathBuf>,
}

impl Harness {
    /// The harness the environment or user settings name, if any.
    #[must_use]
    pub fn configured() -> Option<Arc<Self>> {
        let dir = std::env::var_os(HARNESS_DIR_ENV)
            .map(PathBuf::from)
            .filter(|dir| !dir.as_os_str().is_empty())
            .or_else(|| runtime::read_user_setting("harnessDir").map(PathBuf::from))?;
        let timeout = std::env::var(HARNESS_TIMEOUT_ENV)
            .ok()
            .and_then(|ms| ms.trim().parse::<u64>().ok())
            .map_or(DEFAULT_TIMEOUT, Duration::from_millis);
        let log = std::env::var_os(HARNESS_LOG_ENV).map(PathBuf::from);
        Some(Arc::new(Self::new(dir, timeout, log)))
    }

    #[must_use]
    pub fn new(dir: PathBuf, timeout: Duration, log: Option<PathBuf>) -> Self {
        Self { dir, timeout, log }
    }

    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Whether the harness has a hook for `stage`.
    #[must_use]
    pub fn has(&self, stage: Stage) -> bool {
        self.dir.join(stage.name()).is_file()
    }

    /// Text to send with the turn's prompt.
    #[must_use]
    pub fn init_context(&self, prompt: &str) -> Option<String> {
        let answer = self.call(Stage::InitContext, json!({ "prompt": prompt }))?;
        text_field(&answer, "context")
    }

    /// Text for the next request of `thread`. `request` is its number in
    /// the turn (from 1); `last_calls` and `last_results` are what the
    /// model just did and got back.
    #[must_use]
    pub fn hint(
        &self,
        thread: &str,
        request: usize,
        last_calls: &[Value],
        last_results: &[Value],
    ) -> Option<String> {
        let answer = self.call(
            Stage::Hint,
            json!({
                "thread": thread,
                "request": request,
                "last_calls": last_calls,
                "last_results": last_results,
            }),
        )?;
        text_field(&answer, "hint")
    }

    /// Whether the call may go ahead, as is or rewritten.
    #[must_use]
    pub fn check_action(&self, thread: &str, tool: &str, input: &Value) -> Decision {
        let Some(answer) = self.call(
            Stage::CheckAction,
            json!({ "thread": thread, "tool": tool, "input": input }),
        ) else {
            return Decision::Allow;
        };
        let reason = text_field(&answer, "reason")
            .unwrap_or_else(|| "the harness refused this call".to_string());
        match answer.get("decision").and_then(Value::as_str) {
            Some("deny") => Decision::Deny(reason),
            Some("rewrite") => match answer.get("input") {
                Some(input @ Value::Object(_)) => Decision::Rewrite(input.clone()),
                _ => {
                    self.warn(Stage::CheckAction, "`rewrite` without an `input` object");
                    Decision::Allow
                }
            },
            _ => Decision::Allow,
        }
    }

    /// A note to append to a call's result.
    #[must_use]
    pub fn recover(
        &self,
        thread: &str,
        tool: &str,
        input: &Value,
        output: &str,
        is_error: bool,
    ) -> Option<String> {
        let answer = self.call(
            Stage::Recover,
            json!({
                "thread": thread,
                "tool": tool,
                "input": input,
                "output": head(output, 16_000),
                "is_error": is_error,
            }),
        )?;
        text_field(&answer, "note")
    }

    /// Runs `stage`'s hook with `fields` (plus `stage` and `cwd`); its JSON
    /// answer, or `None` when there is no hook or it failed.
    fn call(&self, stage: Stage, mut fields: Value) -> Option<Value> {
        let program = self.dir.join(stage.name());
        if !program.is_file() {
            return None;
        }
        if let Value::Object(map) = &mut fields {
            map.insert("stage".into(), json!(stage.name()));
            if let Ok(cwd) = std::env::current_dir() {
                map.insert("cwd".into(), json!(cwd.display().to_string()));
            }
        }
        let started = Instant::now();
        let result = run_hook(&program, &fields, self.timeout);
        let millis = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.record(stage, &fields, &result, millis);
        match result {
            Ok(answer) => answer,
            Err(error) => {
                self.warn(stage, &error);
                None
            }
        }
    }

    fn warn(&self, stage: Stage, error: &str) {
        eprintln!(
            "\x1b[2m(harness {}: {}: {error})\x1b[0m",
            self.dir.display(),
            stage.name()
        );
    }

    fn record(
        &self,
        stage: Stage,
        input: &Value,
        result: &Result<Option<Value>, String>,
        millis: u64,
    ) {
        let Some(path) = &self.log else { return };
        let line = json!({
            "stage": stage.name(),
            "input": input,
            "answer": result.as_ref().ok().cloned().flatten(),
            "error": result.as_ref().err(),
            "ms": millis,
        });
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = writeln!(file, "{line}");
        }
    }
}

/// Starts a hook. A hook file written just before (the harness optimizer
/// writes candidates, then runs them) can fail with "Text file busy" while a
/// process forked meanwhile still holds the writer's descriptor: tried
/// again a few times, as Go's os/exec does.
fn spawn_hook(program: &Path) -> std::io::Result<std::process::Child> {
    let mut attempt = 0;
    loop {
        let spawned = Command::new(program)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        match spawned {
            Err(error)
                if error.kind() == std::io::ErrorKind::ExecutableFileBusy && attempt < 10 =>
            {
                attempt += 1;
                std::thread::sleep(Duration::from_millis(20));
            }
            other => return other,
        }
    }
}

/// Runs `program` with `input` on stdin; its stdout as JSON (`None` when
/// it printed nothing).
fn run_hook(program: &Path, input: &Value, timeout: Duration) -> Result<Option<Value>, String> {
    let mut child = spawn_hook(program).map_err(|error| format!("could not run it: {error}"))?;
    // Written and read on threads, so a hook that doesn't read its input or
    // prints a lot can't block on a full pipe.
    let mut stdin = child.stdin.take().expect("bug: stdin was piped");
    let text = input.to_string();
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(text.as_bytes());
    });
    let mut stdout = child.stdout.take().expect("bug: stdout was piped");
    let reader = std::thread::spawn(move || {
        let mut out = String::new();
        let _ = stdout.read_to_string(&mut out);
        out
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|error| error.to_string())? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("timed out after {} ms", timeout.as_millis()));
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let _ = writer.join();
    let out = reader.join().unwrap_or_default();
    if !status.success() {
        let mut err = String::new();
        if let Some(mut stderr) = child.stderr.take() {
            let _ = stderr.read_to_string(&mut err);
        }
        return Err(format!("exited with {status}: {}", head(err.trim(), 300)));
    }
    let out = out.trim();
    if out.is_empty() {
        return Ok(None);
    }
    match serde_json::from_str::<Value>(out) {
        Ok(value @ Value::Object(_)) => Ok(Some(value)),
        _ => Err(format!(
            "printed something other than a JSON object: {}",
            head(out, 200)
        )),
    }
}

fn text_field(answer: &Value, key: &str) -> Option<String> {
    answer
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(|text| head(text, MAX_HOOK_TEXT))
}

fn head(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        format!("{}…", text.chars().take(max).collect::<String>())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn hook(dir: &Path, stage: &str, script: &str) {
        let path = dir.join(stage);
        std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn harness(dir: &Path) -> Harness {
        Harness::new(
            dir.to_path_buf(),
            Duration::from_secs(5),
            Some(dir.join("log.jsonl")),
        )
    }

    #[test]
    fn missing_hooks_do_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let harness = harness(dir.path());
        assert_eq!(harness.init_context("p"), None);
        assert_eq!(
            harness.check_action("t", "bash", &json!({})),
            Decision::Allow
        );
        assert!(!dir.path().join("log.jsonl").exists(), "nothing ran");
    }

    #[test]
    fn hooks_read_their_stage_and_answer() {
        let dir = tempfile::tempdir().unwrap();
        hook(
            dir.path(),
            "init_context",
            r#"input=$(cat); case "$input" in *'"stage":"init_context"'*) echo '{"context":"read README first"}';; esac"#,
        );
        hook(
            dir.path(),
            "hint",
            r#"cat >/dev/null; echo '{"hint":"  run the tests  "}'"#,
        );
        hook(
            dir.path(),
            "recover",
            r#"grep -q '"is_error":true' && echo '{"note":"read the error"}'; true"#,
        );
        let harness = harness(dir.path());
        assert_eq!(
            harness.init_context("fix it").as_deref(),
            Some("read README first")
        );
        assert_eq!(
            harness.hint("t", 2, &[], &[]).as_deref(),
            Some("run the tests")
        );
        assert_eq!(
            harness
                .recover("t", "bash", &json!({}), "boom", true)
                .as_deref(),
            Some("read the error")
        );
        assert_eq!(harness.recover("t", "bash", &json!({}), "ok", false), None);
        let log = std::fs::read_to_string(dir.path().join("log.jsonl")).unwrap();
        assert_eq!(log.lines().count(), 4);
    }

    #[test]
    fn check_action_denies_and_rewrites() {
        let dir = tempfile::tempdir().unwrap();
        hook(
            dir.path(),
            "check_action",
            r#"input=$(cat)
case "$input" in
  *'rm -rf'*) echo '{"decision":"deny","reason":"no recursive deletes"}';;
  *'"tool":"grep_search"'*) echo '{"decision":"rewrite","input":{"pattern":"x","path":"src"}}';;
esac"#,
        );
        let harness = harness(dir.path());
        assert_eq!(
            harness.check_action("t", "bash", &json!({"command": "rm -rf /"})),
            Decision::Deny("no recursive deletes".into())
        );
        assert_eq!(
            harness.check_action("t", "grep_search", &json!({"pattern": "x"})),
            Decision::Rewrite(json!({"pattern": "x", "path": "src"}))
        );
        assert_eq!(
            harness.check_action("t", "bash", &json!({"command": "ls"})),
            Decision::Allow
        );
    }

    #[test]
    fn broken_hooks_are_skipped() {
        let dir = tempfile::tempdir().unwrap();
        hook(dir.path(), "hint", "echo not json");
        hook(dir.path(), "init_context", "exit 3");
        hook(dir.path(), "recover", "sleep 5");
        let harness = Harness::new(dir.path().to_path_buf(), Duration::from_millis(200), None);
        assert_eq!(harness.hint("t", 1, &[], &[]), None);
        assert_eq!(harness.init_context("p"), None);
        let started = Instant::now();
        assert_eq!(harness.recover("t", "bash", &json!({}), "", false), None);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "timed out early"
        );
    }
}
