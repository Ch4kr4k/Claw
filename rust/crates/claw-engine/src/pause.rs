//! [`ContextPause`]: stops a turn between two of its steps once the root's
//! context is full, so the caller can compact the session and go on.
//!
//! Compaction used to wait for the end of the turn. One long turn on a 64k
//! local model grew past the threshold to the edge of the window, where
//! every reply was cut off after fewer tokens than the one before.
//!
//! [`crate::provider::ClawPrompt`] asks [`ContextPause::is_due`] before each
//! request. When it is, the thread gets an empty reply in place of the
//! model's: Infinity then keeps what the request would have sent (the last
//! tool results) in the history and, with nothing left to do, the run ends.

use std::sync::atomic::{AtomicU64, Ordering};

use infinity_provider_protocol::{Message, ToolResultContent, UserContent};

/// See the module docs. One per turn.
#[derive(Debug)]
pub struct ContextPause {
    root: String,
    limit: u64,
    /// What the root's last request sent plus its reply; 0 before the first.
    last: AtomicU64,
    /// The context size the turn was paused at; 0 while it was not.
    paused_at: AtomicU64,
}

impl ContextPause {
    /// Pauses the thread `root` before a request of `limit` tokens or more.
    #[must_use]
    pub fn new(root: String, limit: u64) -> Self {
        Self {
            root,
            limit,
            last: AtomicU64::new(0),
            paused_at: AtomicU64::new(0),
        }
    }

    /// Notes that a request of `thread` and its reply took `tokens`.
    pub fn note_reply(&self, thread: &str, tokens: u64) {
        if thread == self.root && tokens > 0 {
            self.last.store(tokens, Ordering::Relaxed);
        }
    }

    /// Whether `thread` should not be sent to the model with `history`. The
    /// turn's first request always goes out: the session was compacted
    /// before it if it needed to be, so pausing there could go on forever.
    pub fn is_due(&self, thread: &str, history: &[Message]) -> bool {
        let last = self.last.load(Ordering::Relaxed);
        if thread != self.root || last == 0 {
            return false;
        }
        let tokens = last + new_input_tokens(history);
        let due = tokens >= self.limit;
        if due {
            self.paused_at.store(tokens, Ordering::Relaxed);
        }
        due
    }

    /// The context size in tokens the turn was paused at, if it was.
    #[must_use]
    pub fn paused_at(&self) -> Option<u64> {
        Some(self.paused_at.load(Ordering::Relaxed)).filter(|tokens| *tokens > 0)
    }
}

/// Roughly what the messages after the last reply add: the provider has not
/// counted them yet. Tool output (code, listings, hex) runs to about three
/// characters a token.
fn new_input_tokens(history: &[Message]) -> u64 {
    let chars: usize = history
        .iter()
        .rev()
        .map_while(|message| match message {
            Message::User { content } => Some(content),
            Message::Assistant { .. } => None,
        })
        .flatten()
        .map(|item| match item {
            UserContent::Text(text) => text.text.len(),
            UserContent::ToolResult(result) => result
                .content
                .iter()
                .map(|part| match part {
                    ToolResultContent::Text(text) => text.text.len(),
                    ToolResultContent::Image(_) => IMAGE_CHARS,
                })
                .sum(),
            UserContent::Image(_) => IMAGE_CHARS,
        })
        .sum();
    (chars / 3) as u64
}

/// An image as characters of text (about 1,500 tokens).
const IMAGE_CHARS: usize = 4_500;
