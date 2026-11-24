//! What [`crate::provider::ClawPrompt`] watches on each request:
//!
//! - **Stalls.** A model that sends nothing within [`stall_timeout`] of the
//!   request (the classic loop's post-tool stall timeout) is asked again,
//!   once: the first stall is a transient error, which Infinity retries; a
//!   second one in a row ends the reply.
//! - **Context overflows.** The threads whose last request was refused as
//!   too large for the model's window ([`Overflows`]), so the engine can
//!   tell a turn that failed for it from one that failed otherwise.

use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{stream, StreamExt};
use infinity_provider_protocol::{CompletionError, ErrorClass, ModelStream};
use tokio::time::Instant;

/// How long a hosted model may stay silent before the request is sent
/// again. A provider reading hundreds of thousands of tokens sends its first
/// byte late, so this is generous (it was 60 s in the classic loop).
const HOSTED_STALL_TIMEOUT: Duration = Duration::from_secs(60);
/// A local server sends nothing until it has read the whole prompt: a full
/// 32k window takes minutes on a small GPU.
const LOCAL_STALL_TIMEOUT: Duration = Duration::from_secs(900);
/// Seconds; `0` turns the timeout off.
pub const STALL_TIMEOUT_ENV: &str = "CLAW_STALL_TIMEOUT_SECS";

/// How long `model_id` may take to send its first chunk; `None` waits for
/// as long as the HTTP client does.
#[must_use]
pub fn stall_timeout(model_id: &str) -> Option<Duration> {
    stall_timeout_from(model_id, std::env::var(STALL_TIMEOUT_ENV).ok().as_deref())
}

fn stall_timeout_from(model_id: &str, configured: Option<&str>) -> Option<Duration> {
    match configured.map(str::trim).map(str::parse::<u64>) {
        Some(Ok(0)) => None,
        Some(Ok(secs)) => Some(Duration::from_secs(secs)),
        _ if model_id.starts_with("local/") => Some(LOCAL_STALL_TIMEOUT),
        _ => Some(HOSTED_STALL_TIMEOUT),
    }
}

/// Threads whose last request overflowed the model's context window.
pub type Overflows = Arc<Mutex<HashSet<String>>>;

/// Per-turn state of the watch (shared by every request of the turn).
#[derive(Clone, Default)]
pub struct Watch {
    pub overflows: Overflows,
    /// Stalls in a row (any thread); reset by a reply that starts.
    stalls: Arc<AtomicUsize>,
}

impl Watch {
    /// A new request for `thread` is being made: what its last one did no
    /// longer counts.
    pub fn begin(&self, thread: &str) {
        lock(&self.overflows).remove(thread);
    }

    /// Notes `error` (a refused request) for `thread`.
    pub fn note_error(&self, thread: &str, error: &CompletionError) {
        if matches!(error.class(), ErrorClass::ContextOverflow) {
            lock(&self.overflows).insert(thread.to_string());
        }
    }

    /// Whether `thread`'s last request overflowed the context.
    #[must_use]
    pub fn overflowed(&self, thread: &str) -> bool {
        lock(&self.overflows).contains(thread)
    }

    /// The error for a request that sent nothing for `waited`.
    #[must_use]
    pub fn stalled(&self, waited: Duration) -> CompletionError {
        let earlier = self.stalls.fetch_add(1, Ordering::Relaxed);
        let secs = waited.as_secs();
        if earlier == 0 {
            CompletionError::provider(
                ErrorClass::Transient,
                format!("the model sent nothing for {secs}s; asking again"),
            )
        } else {
            self.stalls.store(0, Ordering::Relaxed);
            CompletionError::provider(
                ErrorClass::Fatal,
                format!(
                    "the model sent nothing for {secs}s, twice in a row (set {STALL_TIMEOUT_ENV} to wait longer)"
                ),
            )
        }
    }

    /// `inner` with its first chunk due by `deadline` (if any) and its
    /// errors noted for `thread`.
    #[must_use]
    pub fn stream(
        &self,
        inner: ModelStream,
        thread: String,
        deadline: Option<(Instant, Duration)>,
    ) -> ModelStream {
        struct State {
            inner: ModelStream,
            watch: Watch,
            thread: String,
            deadline: Option<(Instant, Duration)>,
            done: bool,
        }
        let state = State {
            inner,
            watch: self.clone(),
            thread,
            deadline,
            done: false,
        };
        Box::pin(stream::unfold(state, |mut state| async move {
            if state.done {
                return None;
            }
            let next = match state.deadline.take() {
                Some((deadline, waited)) => {
                    match tokio::time::timeout_at(deadline, state.inner.next()).await {
                        Ok(next) => next,
                        Err(_) => {
                            state.done = true;
                            let error = state.watch.stalled(waited);
                            return Some((Err(error), state));
                        }
                    }
                }
                None => state.inner.next().await,
            };
            match &next {
                Some(Ok(_)) => state.watch.stalls.store(0, Ordering::Relaxed),
                Some(Err(error)) => state.watch.note_error(&state.thread, error),
                None => {}
            }
            next.map(|item| (item, state))
        }))
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use infinity_provider_protocol::StreamChunk;

    #[test]
    fn stall_timeout_depends_on_model_and_setting() {
        assert_eq!(
            stall_timeout_from("local/qwen", None),
            Some(LOCAL_STALL_TIMEOUT)
        );
        assert_eq!(
            stall_timeout_from("claude-opus", None),
            Some(HOSTED_STALL_TIMEOUT)
        );
        assert_eq!(stall_timeout_from("local/qwen", Some("0")), None);
        assert_eq!(
            stall_timeout_from("claude-opus", Some(" 30 ")),
            Some(Duration::from_secs(30))
        );
        assert_eq!(
            stall_timeout_from("claude-opus", Some("soon")),
            Some(HOSTED_STALL_TIMEOUT)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_silent_stream_stalls_once_then_fails() {
        let watch = Watch::default();
        let waited = Duration::from_secs(5);
        let silent = || -> ModelStream { Box::pin(stream::pending()) };
        let mut first = watch.stream(
            silent(),
            "t".into(),
            Some((Instant::now() + waited, waited)),
        );
        let error = first.next().await.unwrap().unwrap_err();
        assert!(matches!(error.class(), ErrorClass::Transient));
        assert!(first.next().await.is_none());
        let mut second = watch.stream(
            silent(),
            "t".into(),
            Some((Instant::now() + waited, waited)),
        );
        let error = second.next().await.unwrap().unwrap_err();
        assert!(matches!(error.class(), ErrorClass::Fatal));
    }

    #[tokio::test(start_paused = true)]
    async fn a_reply_that_starts_resets_the_stall_count() {
        let watch = Watch::default();
        let waited = Duration::from_secs(5);
        let mut stalled = watch.stream(
            Box::pin(stream::pending()),
            "t".into(),
            Some((Instant::now() + waited, waited)),
        );
        assert!(stalled.next().await.unwrap().is_err());
        let answering: ModelStream = Box::pin(stream::iter([Ok(StreamChunk::Text("hi".into()))]));
        let mut ok = watch.stream(
            answering,
            "t".into(),
            Some((Instant::now() + waited, waited)),
        );
        assert!(ok.next().await.unwrap().is_ok());
        let mut again = watch.stream(
            Box::pin(stream::pending()),
            "t".into(),
            Some((Instant::now() + waited, waited)),
        );
        let error = again.next().await.unwrap().unwrap_err();
        assert!(matches!(error.class(), ErrorClass::Transient));
    }

    #[tokio::test]
    async fn overflow_errors_are_noted_per_thread() {
        let watch = Watch::default();
        let failing: ModelStream = Box::pin(stream::iter([Err(CompletionError::provider(
            ErrorClass::ContextOverflow,
            "too long",
        ))]));
        let mut stream = watch.stream(failing, "root".into(), None);
        assert!(stream.next().await.unwrap().is_err());
        assert!(watch.overflowed("root"));
        assert!(!watch.overflowed("child"));
        watch.begin("root");
        assert!(!watch.overflowed("root"));
    }
}
