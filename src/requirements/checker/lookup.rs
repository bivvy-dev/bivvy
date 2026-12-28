//! Runs the short commands that ask a version manager what it has installed.

use std::io::Read;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const EXIT_CHECK_INTERVAL: Duration = Duration::from_millis(10);

/// How long a version manager may take to answer.
pub(super) const TIME_LIMIT: Duration = Duration::from_secs(5);

/// What came of asking a version manager something.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Answer {
    Printed(String),
    Failed,
    /// The command did not end in time.
    None,
}

/// Run a command and return its answer. A command that takes longer than `limit` is
/// stopped with everything it started.
pub(super) fn ask_within(mut command: Command, limit: Duration) -> Answer {
    let deadline = Instant::now() + limit;
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let Ok(mut child) = child else {
        return Answer::Failed;
    };
    let printed = printed_until(&mut child, deadline);
    let status = printed
        .is_some()
        .then(|| exit_status_until(&mut child, deadline))
        .flatten();
    let Some(status) = status else {
        tracing::warn!(
            "Gave up after {limit:?} on a version manager that did not answer: {command:?}"
        );
        stop(&mut child);
        return Answer::None;
    };
    match printed.filter(|_| status.success()) {
        Some(printed) => Answer::Printed(String::from_utf8_lossy(&printed).trim().to_string()),
        None => Answer::Failed,
    }
}

fn printed_until(child: &mut Child, deadline: Instant) -> Option<Vec<u8>> {
    let mut stdout = child.stdout.take()?;
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut printed = Vec::new();
        let was_read = stdout.read_to_end(&mut printed).is_ok();
        if was_read && sender.send(printed).is_err() {
            tracing::debug!("A version manager answered too late");
        }
    });
    receiver
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .ok()
}

fn exit_status_until(child: &mut Child, deadline: Instant) -> Option<ExitStatus> {
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(EXIT_CHECK_INTERVAL),
            _ => return None,
        }
    }
}

fn stop(child: &mut Child) {
    crate::runner::run_lock::kill_process_group(child.id());
    if let Err(error) = child.kill().and_then(|()| child.wait()) {
        tracing::warn!("Could not stop a version manager that did not answer: {error}");
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::time::Instant;
    use tempfile::TempDir;

    fn shell(script: &str) -> Command {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]);
        command
    }

    #[test]
    fn output_of_a_command_that_ends_is_returned() {
        let limit = Duration::from_secs(60);

        let answer = ask_within(shell("echo found; echo problem >&2"), limit);
        assert_eq!(answer, Answer::Printed("found".to_string()));
        assert_eq!(
            ask_within(shell("echo found; exit 1"), limit),
            Answer::Failed
        );

        let long = ask_within(shell("head -c 300000 /dev/zero | tr '\\0' x"), limit);
        assert_eq!(long, Answer::Printed("x".repeat(300_000)));
    }

    #[test]
    fn command_that_does_not_end_is_stopped_with_what_it_started() {
        let temp = TempDir::new().unwrap();
        let process = temp.path().join("process");
        let script = format!("sleep 8 & echo $! > '{}'; wait", process.display());
        for script in [script, "exec >&-; sleep 8".to_string()] {
            let started = Instant::now();

            assert_eq!(
                ask_within(shell(&script), Duration::from_secs(2)),
                Answer::None
            );

            assert!(started.elapsed() < Duration::from_secs(6), "{script}");
        }
        let process = std::fs::read_to_string(process).unwrap();
        let is_gone = || {
            let probe = format!("kill -0 {} 2>/dev/null", process.trim());
            !shell(&probe).status().unwrap().success()
        };
        assert!((0..50).any(|_| {
            std::thread::sleep(Duration::from_millis(20));
            is_gone()
        }));
    }
}
