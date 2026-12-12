//! One long turn against a small local model: the session is compacted
//! between two steps and the turn runs on. It used to grow to the edge of
//! the window, where every reply was cut off after fewer tokens.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

/// Tokens the fake server has room for; about 4 characters each.
const WINDOW: usize = 48_000;
/// `bash` calls the model makes before it answers: about 2k tokens each, so
/// a turn that is never compacted needs far more than the window.
const STEPS: usize = 40;

/// One request: its size in tokens and whether the user's prompt is in it.
struct Seen {
    tokens: usize,
    has_prompt: bool,
}

/// The sizes of the compaction-summary requests (a local model writes its
/// own summary), in tokens.
static SUMMARIES: Mutex<Vec<usize>> = Mutex::new(Vec::new());

fn serve(mut stream: TcpStream, seen: &Mutex<Vec<Seen>>) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    let mut length = 0;
    let mut post = false;
    loop {
        line.clear();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        let lower = line.to_ascii_lowercase();
        post |= lower.starts_with("post ");
        if let Some(value) = lower.strip_prefix("content-length:") {
            length = value.trim().parse().unwrap();
        }
        if lower.trim().is_empty() {
            break;
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    let (status, kind, reply) = if post {
        answer(&String::from_utf8_lossy(&body), seen)
    } else {
        (
            "200 OK",
            "application/json",
            json!({"data": []}).to_string(),
        )
    };
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\ncontent-type: {kind}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
        reply.len()
    );
}

fn answer(body: &str, seen: &Mutex<Vec<Seen>>) -> (&'static str, &'static str, String) {
    let tokens = body.len() / 4;
    if body.contains("You summarize a coding-agent conversation") {
        SUMMARIES.lock().unwrap().push(tokens);
        let summary =
            "## Objective\ncount the long way\n\n## Findings\n- each step prints its number";
        let reply = json!({
            "id": "summary", "object": "chat.completion", "model": "fake",
            "choices": [{"index": 0, "finish_reason": "stop",
                "message": {"role": "assistant", "content": summary}}],
            "usage": {"prompt_tokens": tokens, "completion_tokens": 20, "total_tokens": tokens + 20},
        });
        return ("200 OK", "application/json", reply.to_string());
    }
    let step = {
        let mut seen = seen.lock().unwrap();
        seen.push(Seen {
            tokens,
            has_prompt: body.contains("count the long way"),
        });
        seen.len()
    };
    if tokens >= WINDOW {
        let error = json!({"error": {
            "message": "the request exceeds the available context size",
            "type": "exceed_context_size_error",
        }});
        return ("400 Bad Request", "application/json", error.to_string());
    }
    let (delta, finish) = if step > STEPS {
        (json!({"role": "assistant", "content": "Counted."}), "stop")
    } else {
        let command = format!("echo step {step}; printf '%08000d' {step}");
        let call = json!({
            "index": 0,
            "id": format!("call-{step}"),
            "type": "function",
            "function": {"name": "bash", "arguments": json!({"command": command}).to_string()},
        });
        (
            json!({"role": "assistant", "tool_calls": [call]}),
            "tool_calls",
        )
    };
    let chunk = |delta: &Value, finish: Value, usage: Value| {
        let chunk = json!({
            "id": "chunk", "object": "chat.completion.chunk", "model": "fake",
            "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
            "usage": usage,
        });
        format!("data: {chunk}\n\n")
    };
    let usage = json!({
        "prompt_tokens": tokens, "completion_tokens": 50, "total_tokens": tokens + 50,
    });
    let stream = [
        chunk(&delta, Value::Null, Value::Null),
        chunk(&json!({}), json!(finish), usage),
        "data: [DONE]\n\n".to_string(),
    ]
    .concat();
    ("200 OK", "text/event-stream", stream)
}

#[test]
fn a_long_turn_is_compacted_between_its_steps() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let requests = Arc::clone(&seen);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let requests = Arc::clone(&requests);
            std::thread::spawn(move || serve(stream, &requests));
        }
    });
    let root = std::env::temp_dir().join(format!("claw-long-turn-{}", std::process::id()));
    let work = root.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_claw"))
        .current_dir(&work)
        .env_clear()
        .env("HOME", &root)
        .env("CLAW_CONFIG_HOME", root.join("config"))
        .env("PATH", "/usr/bin:/bin")
        .env("OPENAI_API_KEY", "test-key")
        .env("CLAW_LOCAL_BASE_URL", url)
        .env("CLAW_CONTEXT_WINDOW", WINDOW.to_string())
        .args([
            "--model",
            "local/fake",
            "--dangerously-skip-permissions",
            "--output-format",
            "json",
            "-p",
            "count the long way",
        ])
        .stdin(Stdio::null())
        .output()
        .expect("claw runs");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stdout}\n{stderr}");

    let seen = seen.lock().unwrap();
    let sizes = seen.iter().map(|seen| seen.tokens).collect::<Vec<_>>();
    assert_eq!(seen.len(), STEPS + 1, "{sizes:?}");
    assert!(sizes.iter().all(|size| *size < WINDOW * 3 / 4), "{sizes:?}");
    assert!(
        seen.iter().all(|seen| seen.has_prompt),
        "the prompt was lost"
    );
    // Each compaction had the model write its summary, in a request that
    // fit the window.
    let summaries = SUMMARIES.lock().unwrap();
    assert!(!summaries.is_empty(), "no summary was asked for");
    assert!(summaries.iter().all(|size| *size < WINDOW), "{summaries:?}");

    // One turn to the caller, whatever happened inside it.
    let reply: Value = serde_json::from_str(stdout.trim()).expect("only JSON on stdout");
    assert_eq!(reply["message"], "Counted.");
    assert_eq!(reply["iterations"], STEPS + 1);
    assert_eq!(reply["tool_uses"].as_array().unwrap().len(), STEPS);
    assert!(reply["auto_compaction"].is_object(), "{stderr}");
    assert!(stderr.contains("[auto-compacted:"), "{stderr}");
    let _ = std::fs::remove_dir_all(&root);
}
