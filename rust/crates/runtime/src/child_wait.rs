//! Waiting for a tool's child process so that Esc stops it.
//!
//! `Command::output()` blocks until the child exits: a stopped turn returned
//! at once, but `cargo check`, `rg` over a large tree or an image generator
//! ran on to the end. [`output_or_stop`] and [`wait_or_stop`] wait the same
//! way while watching the turn's stop signal (and an optional timeout), and
//! end the child's whole process group when either fires.

use std::io::{self, Read};
use std::process::{Child, Command, Output, Stdio};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How often the child and the stop signal are checked.
const POLL: Duration = Duration::from_millis(25);

/// Like `command.output()`, but ends the child (and everything it started)
/// when the turn running this tool is stopped: the error then has kind
/// `Interrupted`. Pipes stdout and stderr; set stdin before calling.
pub fn output_or_stop(command: &mut Command) -> io::Result<Output> {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    own_process_group(command);
    wait_or_stop(command.spawn()?, None)
}

/// Puts the child in a process group of its own, so [`wait_or_stop`] can end
/// what it started too. Use it on a command whose child goes to
/// [`wait_or_stop`].
pub fn own_process_group(command: &mut Command) -> &mut Command {
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(command, 0);
    command
}

/// How a child waited on by [`run_child`] ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChildEnd {
    Exited(std::process::ExitStatus),
    /// The turn was stopped (Esc, Ctrl+C, Stop) and the child ended.
    Stopped,
    /// The timeout passed and the child was ended.
    TimedOut,
}

/// What a child wrote, and how it ended.
#[derive(Debug)]
pub struct ChildRun {
    pub end: ChildEnd,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// Waits for `child`, reading its piped stdout and stderr, until it exits,
/// the turn is stopped or `timeout` passes; in the last two cases the child
/// and its process group are ended. The output so far is kept either way.
pub fn run_child(mut child: Child, timeout: Option<Duration>) -> io::Result<ChildRun> {
    let stdout = read_on_thread(child.stdout.take());
    let stderr = read_on_thread(child.stderr.take());
    let started = Instant::now();
    let end = loop {
        if let Some(status) = child.try_wait()? {
            break ChildEnd::Exited(status);
        }
        if crate::turn_aborted() {
            break ChildEnd::Stopped;
        }
        if timeout.is_some_and(|timeout| started.elapsed() >= timeout) {
            break ChildEnd::TimedOut;
        }
        std::thread::sleep(POLL);
    };
    if !matches!(end, ChildEnd::Exited(_)) {
        crate::bash::signal_group(Some(child.id()), true);
        let _ = child.kill();
        let _ = child.wait();
    }
    Ok(ChildRun {
        end,
        stdout: stdout.map(join).unwrap_or_default(),
        stderr: stderr.map(join).unwrap_or_default(),
    })
}

/// [`run_child`] as `Child::wait_with_output` does it: a stop is an error of
/// kind `Interrupted`, a timeout one of kind `TimedOut`.
pub fn wait_or_stop(child: Child, timeout: Option<Duration>) -> io::Result<Output> {
    let run = run_child(child, timeout)?;
    match run.end {
        ChildEnd::Exited(status) => Ok(Output {
            status,
            stdout: run.stdout,
            stderr: run.stderr,
        }),
        ChildEnd::Stopped => Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "stopped by the user",
        )),
        ChildEnd::TimedOut => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            format!(
                "timed out after {} s",
                timeout.unwrap_or_default().as_secs_f32()
            ),
        )),
    }
}

/// Runs `work` (a blocking network call, say) so that the turn running
/// this tool can stop it: with a stop signal in scope, `work` runs on a
/// thread of its own and `None` comes back as soon as the turn is stopped.
/// `work` itself runs on to its own end (an HTTP request to its timeout) and
/// its result is dropped; use it only for work without side effects.
pub fn unless_stopped<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let Some(abort) = crate::current_turn_abort() else {
        return Some(work());
    };
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(work());
    });
    loop {
        match receiver.recv_timeout(POLL) {
            Ok(value) => return Some(value),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return None,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) if abort.is_aborted() => return None,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
}

fn read_on_thread<R: Read + Send + 'static>(stream: Option<R>) -> Option<JoinHandle<Vec<u8>>> {
    stream.map(|mut stream| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = stream.read_to_end(&mut bytes);
            bytes
        })
    })
}

fn join(reader: JoinHandle<Vec<u8>>) -> Vec<u8> {
    reader.join().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::{output_or_stop, wait_or_stop};
    use std::io::ErrorKind;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    #[test]
    fn output_matches_command_output() {
        let output = output_or_stop(Command::new("sh").args(["-c", "echo out; echo err >&2"]))
            .expect("runs");
        assert!(output.status.success());
        assert_eq!(output.stdout, b"out\n");
        assert_eq!(output.stderr, b"err\n");
    }

    #[test]
    fn a_stopped_turn_ends_the_child_and_its_children() {
        let signal = crate::HookAbortSignal::new();
        let _scope = crate::TurnAbortScope::enter(&signal);
        let started = Instant::now();
        let stopper = {
            let signal = signal.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(150));
                signal.abort();
            })
        };
        // The grandchild keeps the pipe open: only ending the group returns.
        let error = output_or_stop(
            Command::new("sh")
                .args(["-c", "sleep 30 & sleep 30"])
                .stdin(Stdio::null()),
        )
        .expect_err("stopped");
        stopper.join().unwrap();
        assert_eq!(error.kind(), ErrorKind::Interrupted);
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn stoppable_work_returns_its_value_or_nothing_once_stopped() {
        assert_eq!(super::unless_stopped(|| 7), Some(7));
        let signal = crate::HookAbortSignal::new();
        let _scope = crate::TurnAbortScope::enter(&signal);
        assert_eq!(super::unless_stopped(|| 8), Some(8));
        let stopper = {
            let signal = signal.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(100));
                signal.abort();
            })
        };
        let started = Instant::now();
        let slow = super::unless_stopped(|| {
            std::thread::sleep(Duration::from_secs(30));
            9
        });
        stopper.join().unwrap();
        assert_eq!(slow, None);
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn timeout_ends_the_child() {
        let child = Command::new("sleep")
            .arg("30")
            .stdout(Stdio::piped())
            .spawn()
            .expect("spawn");
        let error = wait_or_stop(child, Some(Duration::from_millis(100))).expect_err("times out");
        assert_eq!(error.kind(), ErrorKind::TimedOut);
    }
}
