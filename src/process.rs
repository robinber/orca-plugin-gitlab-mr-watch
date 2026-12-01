//! Runs child commands with a direct argv, bounded output, a timeout and cancellation.

use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::thread;
use std::time::{Duration, Instant};

const POLL_INTERVAL: Duration = Duration::from_millis(15);
/// How long pipes may stay open after the child is gone, held by a process it left behind.
const DRAIN_GRACE: Duration = Duration::from_secs(2);
const STDOUT_LIMIT: usize = 64 * 1024 * 1024;
const STDERR_LIMIT: usize = 16 * 1024;

/// Shared flag that ends every running child.
#[derive(Debug, Clone, Default)]
pub(crate) struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub(crate) fn trigger(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub(crate) fn is_triggered(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum RunError {
    #[error("cannot start {}", .program.display())]
    Spawn {
        program: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("cannot exchange data with {}", .program.display())]
    Pipe {
        program: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("{} did not finish in time", .program.display())]
    TimedOut { program: PathBuf },
    #[error("{} was stopped because the scan was cancelled", .program.display())]
    Cancelled { program: PathBuf },
    #[error("{} printed more than {STDOUT_LIMIT} bytes", .program.display())]
    OutputTooLarge { program: PathBuf },
}

#[derive(Debug)]
pub(crate) struct Output {
    pub(crate) status: ExitStatus,
    pub(crate) stdout: Vec<u8>,
    /// At most [`STDERR_LIMIT`] bytes; the rest was drained and dropped.
    pub(crate) stderr: String,
}

/// Child process launcher for one scan.
#[derive(Debug, Clone)]
pub(crate) struct Runner {
    cancel: Cancel,
    deadline: Instant,
}

impl Runner {
    pub(crate) fn new(cancel: Cancel, budget: Duration) -> Self {
        Self {
            cancel,
            deadline: Instant::now() + budget,
        }
    }

    /// Runs `command` to completion, feeding it `stdin`.
    ///
    /// The exit status is reported, not judged. On timeout or cancellation the child is killed
    /// and reaped before this returns.
    pub(crate) fn run(
        &self,
        mut command: Command,
        stdin: Option<Vec<u8>>,
        timeout: Duration,
    ) -> Result<Output, RunError> {
        let program = PathBuf::from(command.get_program());
        if self.cancel.is_triggered() {
            return Err(RunError::Cancelled { program });
        }
        let deadline = self.deadline.min(Instant::now() + timeout);
        if Instant::now() >= deadline {
            return Err(RunError::TimedOut { program });
        }
        command
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = Reaped(command.spawn().map_err(|source| RunError::Spawn {
            program: program.clone(),
            source,
        })?);

        let pipe_error = |source| RunError::Pipe {
            program: program.clone(),
            source,
        };
        let fed = feed(child.0.stdin.take(), stdin).map_err(pipe_error)?;
        let stdout = drain(child.0.stdout.take(), STDOUT_LIMIT).map_err(pipe_error)?;
        let stderr = drain(child.0.stderr.take(), STDERR_LIMIT).map_err(pipe_error)?;

        let status = self.wait(&mut child, &program, deadline)?;
        let stdout = collect(&stdout).map_err(pipe_error)?;
        let stderr = collect(&stderr).map_err(pipe_error)?;
        // A command that fails without reading its input gives its reason on stderr.
        if status.success() {
            collect(&fed).map_err(pipe_error)?;
        }
        if stdout.truncated {
            return Err(RunError::OutputTooLarge { program });
        }
        Ok(Output {
            status,
            stdout: stdout.bytes,
            stderr: String::from_utf8_lossy(&stderr.bytes).into_owned(),
        })
    }

    fn wait(
        &self,
        child: &mut Reaped,
        program: &Path,
        deadline: Instant,
    ) -> Result<ExitStatus, RunError> {
        let program = || program.to_owned();
        loop {
            match child.0.try_wait() {
                Ok(Some(status)) => return Ok(status),
                Ok(None) if self.cancel.is_triggered() => {
                    return Err(RunError::Cancelled { program: program() });
                }
                Ok(None) if Instant::now() >= deadline => {
                    return Err(RunError::TimedOut { program: program() });
                }
                Ok(None) => thread::sleep(POLL_INTERVAL),
                Err(source) => {
                    return Err(RunError::Pipe {
                        program: program(),
                        source,
                    });
                }
            }
        }
    }
}

/// A child that never outlives the run: dropping it kills and reaps it.
struct Reaped(Child);

impl Drop for Reaped {
    fn drop(&mut self) {
        // Both calls succeed at once on a child already waited for. A failure leaves nothing
        // to do here, and the run already reports its own outcome.
        drop(self.0.kill());
        drop(self.0.wait());
    }
}

struct Drained {
    bytes: Vec<u8>,
    truncated: bool,
}

/// Reads a pipe to its end on its own thread, keeping at most `limit` bytes.
fn drain(
    pipe: Option<impl Read + Send + 'static>,
    limit: usize,
) -> io::Result<Receiver<io::Result<Drained>>> {
    in_background(move || {
        pipe.map_or_else(
            || Err(io::Error::other("the child has no output pipe")),
            |pipe| read_bounded(pipe, limit),
        )
    })
}

fn read_bounded(mut pipe: impl Read, limit: usize) -> io::Result<Drained> {
    let mut drained = Drained {
        bytes: Vec::new(),
        truncated: false,
    };
    let mut chunk = [0_u8; 16 * 1024];
    loop {
        let count = match pipe.read(&mut chunk) {
            Ok(0) => return Ok(drained),
            Ok(count) => count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        let kept = count.min(limit - drained.bytes.len());
        drained.bytes.extend(chunk.iter().take(kept));
        drained.truncated |= kept < count;
    }
}

/// Writes `input` on its own thread, so a child that does not read cannot block the run.
fn feed(
    pipe: Option<impl Write + Send + 'static>,
    input: Option<Vec<u8>>,
) -> io::Result<Receiver<io::Result<()>>> {
    in_background(move || match (pipe, input) {
        (Some(mut pipe), Some(input)) => pipe.write_all(&input),
        _ => Ok(()),
    })
}

fn in_background<T: Send + 'static>(
    work: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<Receiver<io::Result<T>>> {
    let (sender, receiver) = channel();
    thread::Builder::new().spawn(move || {
        // Sending fails only once the run gave up on this child.
        drop(sender.send(work()));
    })?;
    Ok(receiver)
}

fn collect<T>(receiver: &Receiver<io::Result<T>>) -> io::Result<T> {
    receiver
        .recv_timeout(DRAIN_GRACE)
        .unwrap_or_else(|error| match error {
            RecvTimeoutError::Timeout => Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "a background process kept the pipe open",
            )),
            RecvTimeoutError::Disconnected => {
                Err(io::Error::other("the thread reading the pipe stopped"))
            }
        })
}

/// One line saying why a command failed: its last diagnostic line, else its exit status.
pub(crate) fn failure_reason(output: &Output) -> String {
    const MAX_CHARS: usize = 300;
    let line = output
        .stderr
        .lines()
        .map(str::trim)
        .rfind(|line| !line.is_empty() && *line != "ERROR");
    match line {
        Some(line) => line
            .chars()
            .filter(|c| !c.is_control())
            .take(MAX_CHARS)
            .collect(),
        None => output.status.to_string(),
    }
}

/// Builds a command whose result cannot depend on the directory the scan was started from.
pub(crate) fn command(program: &Path, args: impl IntoIterator<Item = OsString>) -> Command {
    let mut command = Command::new(program);
    command.args(args).current_dir("/");
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runner() -> Runner {
        Runner::new(Cancel::default(), Duration::from_secs(20))
    }

    fn sh(script: &str) -> Command {
        command(Path::new("/bin/sh"), ["-c".into(), script.into()])
    }

    #[test]
    fn reports_status_and_both_streams() {
        let output = runner()
            .run(
                sh("cat; printf oops >&2; exit 3"),
                Some(b"in".to_vec()),
                Duration::from_secs(10),
            )
            .unwrap();
        assert_eq!(output.status.code(), Some(3));
        assert_eq!(output.stdout, b"in");
        assert_eq!(output.stderr, "oops");
    }

    #[test]
    fn drains_more_than_a_pipe_buffer_on_both_streams() {
        let output = runner()
            .run(
                sh("head -c 300000 /dev/zero; head -c 300000 /dev/zero >&2"),
                None,
                Duration::from_secs(10),
            )
            .unwrap();
        assert_eq!(output.stdout.len(), 300_000);
        assert_eq!(output.stderr.len(), STDERR_LIMIT);
    }

    #[test]
    fn kills_a_command_that_outlives_its_timeout() {
        let started = Instant::now();
        let error = runner()
            .run(sh("exec sleep 30"), None, Duration::from_millis(50))
            .unwrap_err();
        assert!(matches!(error, RunError::TimedOut { .. }));
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn cancellation_stops_a_running_command_and_refuses_the_next() {
        let dir = tempfile::tempdir().unwrap();
        let started = dir.path().join("started");
        let script = format!(": > '{}'; exec sleep 30", started.display());
        let cancel = Cancel::default();
        let runner = Runner::new(cancel.clone(), Duration::from_secs(20));
        let error = thread::scope(|scope| {
            let running = scope.spawn(|| runner.run(sh(&script), None, Duration::from_secs(20)));
            while !started.exists() && !running.is_finished() {
                thread::yield_now();
            }
            cancel.trigger();
            running.join().unwrap().unwrap_err()
        });
        assert!(matches!(error, RunError::Cancelled { .. }));
        let error = runner
            .run(sh("exit 0"), None, Duration::from_secs(1))
            .unwrap_err();
        assert!(matches!(error, RunError::Cancelled { .. }));
    }

    #[test]
    fn a_spent_budget_starts_nothing() {
        let runner = Runner::new(Cancel::default(), Duration::ZERO);
        let error = runner
            .run(sh("exit 0"), None, Duration::from_secs(1))
            .unwrap_err();
        assert!(matches!(error, RunError::TimedOut { .. }));
    }

    #[test]
    fn a_missing_program_names_itself() {
        let error = runner()
            .run(
                command(Path::new("/nonexistent/tool"), []),
                None,
                Duration::from_secs(1),
            )
            .unwrap_err();
        assert_eq!(error.to_string(), "cannot start /nonexistent/tool");
    }

    #[test]
    fn failure_reason_is_the_last_diagnostic_line() {
        let reason = |script: &str| {
            failure_reason(
                &runner()
                    .run(sh(script), None, Duration::from_secs(10))
                    .unwrap(),
            )
        };
        assert_eq!(
            reason("printf '\n  ERROR \n\n  dial tcp: no such host \n\n' >&2; exit 1"),
            "dial tcp: no such host"
        );
        assert_eq!(reason("exit 4"), "exit status: 4");
    }

    #[test]
    fn truncation_is_flagged_not_hidden() {
        let drained = read_bounded(&b"abcdef"[..], 4).unwrap();
        assert_eq!(drained.bytes, b"abcd");
        assert!(drained.truncated);
        assert!(!read_bounded(&b"abcd"[..], 4).unwrap().truncated);
    }
}
