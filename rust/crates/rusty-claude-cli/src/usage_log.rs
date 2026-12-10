//! The usage log, `~/.claw/usage.jsonl`: a line per model call with its time,
//! model, folder and token counts, and nothing of what was said. It also has
//! the calls a session forgets (compaction, `/clear`, rewind), and those of
//! sub-agents and summaries.

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use runtime::TokenUsage;
use serde_json::{json, Value};

/// Past this size the log loses its older half when claw starts.
const MAX_BYTES: u64 = 20 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Call {
    /// Milliseconds since 1970.
    pub(crate) at: i64,
    pub(crate) model: String,
    pub(crate) usage: TokenUsage,
}

fn path() -> PathBuf {
    runtime::default_config_home().join("usage.jsonl")
}

/// Starts logging this process's model calls.
pub(crate) fn start() {
    let _ = shorten(&path(), MAX_BYTES);
    api::set_usage_hook(|model, usage| {
        // Counting must never get in the way of the work.
        let _ = append(&path(), model, usage);
    });
}

fn append(path: &std::path::Path, model: &str, usage: TokenUsage) -> std::io::Result<()> {
    let at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis());
    let mut line = json!({
        "at": u64::try_from(at).unwrap_or(u64::MAX),
        "model": model,
        "cwd": std::env::current_dir().ok(),
        "input": usage.input_tokens,
        "output": usage.output_tokens,
        "cache_write": usage.cache_creation_input_tokens,
        "cache_read": usage.cache_read_input_tokens,
    })
    .to_string();
    line.push('\n');
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    // One write, so lines of several claws do not mix.
    options.open(path)?.write_all(line.as_bytes())
}

fn shorten(path: &std::path::Path, max: u64) -> std::io::Result<()> {
    if std::fs::metadata(path)?.len() <= max {
        return Ok(());
    }
    let log = std::fs::read_to_string(path)?;
    let mut half = log.len() / 2;
    while !log.is_char_boundary(half) {
        half += 1;
    }
    let start = log[half..].find('\n').map_or(log.len(), |at| half + at + 1);
    let shorter = path.with_extension(format!("{}.tmp", std::process::id()));
    std::fs::write(&shorter, &log[start..])?;
    std::fs::rename(&shorter, path)
}

/// Every call in the log, oldest first.
pub(crate) fn read() -> Vec<Call> {
    read_from(&path())
}

fn read_from(path: &std::path::Path) -> Vec<Call> {
    let Ok(file) = std::fs::File::open(path) else {
        return Vec::new();
    };
    BufReader::new(file)
        .lines()
        .map_while(Result::ok)
        .filter_map(|line| {
            let line = serde_json::from_str::<Value>(&line).ok()?;
            let count = |key: &str| {
                line[key]
                    .as_u64()
                    .and_then(|count| u32::try_from(count).ok())
                    .unwrap_or(0)
            };
            Some(Call {
                at: line["at"].as_i64()?,
                model: line["model"].as_str()?.to_string(),
                usage: TokenUsage {
                    input_tokens: count("input"),
                    output_tokens: count("output"),
                    cache_creation_input_tokens: count("cache_write"),
                    cache_read_input_tokens: count("cache_read"),
                },
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calls_are_kept_and_the_oldest_go_first() {
        let folder = std::env::temp_dir().join(format!("claw-usage-log-{}", std::process::id()));
        let path = folder.join("usage.jsonl");
        assert_eq!(read_from(&path), []);
        let usage = |input_tokens| TokenUsage {
            input_tokens,
            output_tokens: 2,
            cache_creation_input_tokens: 3,
            cache_read_input_tokens: 4,
        };
        for input in 1..=10 {
            append(&path, "a/b", usage(input)).unwrap();
        }
        let calls = read_from(&path);
        assert_eq!(calls.len(), 10);
        assert_eq!((calls[0].model.as_str(), calls[0].usage), ("a/b", usage(1)));
        assert!(calls[0].at > 1_700_000_000_000);
        shorten(&path, 1_000_000).unwrap();
        assert_eq!(read_from(&path), calls);
        shorten(&path, 10).unwrap();
        let left = read_from(&path);
        assert!(!left.is_empty() && left.len() < 10);
        assert_eq!(left.last(), calls.last());
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
