//! Shell command execution.

use crate::config::TimeoutValue;
use crate::error::{BivvyError, Result};
use std::collections::HashMap;
use std::fmt;
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};

const CHILD_WAIT_POLL_INTERVAL: Duration = Duration::from_millis(20);

/// Reason a command was stopped by bivvy before exiting on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminationReason {
    /// Command exceeded its configured wall-clock timeout.
    Timeout(Duration),
    /// Command produced no stdout or stderr output for longer than the watchdog limit.
    NoOutput(Duration),
}

impl TerminationReason {
    /// Human-readable description of why the command was stopped.
    pub fn description(&self) -> String {
        match self {
            Self::Timeout(limit) => {
                format!("timed out after {}", TimeoutValue::format_duration(*limit))
            }
            Self::NoOutput(limit) => format!(
                "stopped after {} with no output",
                TimeoutValue::format_duration(*limit)
            ),
        }
    }
}

impl fmt::Display for TerminationReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.description())
    }
}

/// Re-claim the terminal foreground process group.
///
/// After a child process exits, the parent shell (especially zsh) may
/// reclaim the foreground group, leaving bivvy as a background process.
/// Any subsequent terminal I/O would then trigger SIGTTOU/SIGTTIN.
/// This function re-asserts bivvy's ownership of the foreground group.
///
/// Safe to call multiple times — no-op if already foreground or if
/// `/dev/tty` is unavailable (non-TTY, CI, piped environments).
#[cfg(unix)]
pub(crate) fn claim_foreground() {
    unsafe {
        let tty_fd = libc::open(c"/dev/tty".as_ptr(), libc::O_RDWR);
        if tty_fd >= 0 {
            libc::tcsetpgrp(tty_fd, libc::getpgrp());
            libc::close(tty_fd);
        }
    }
}

/// Drain any buffered terminal input to prevent queued keypresses
/// from triggering unintended actions after a child process exits.
#[cfg(unix)]
pub(crate) fn drain_input() {
    use std::io::Read;
    unsafe {
        let fd = libc::STDIN_FILENO;
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags >= 0 {
            libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
            let mut buf = [0u8; 1024];
            while std::io::stdin().read(&mut buf).unwrap_or(0) > 0 {}
            libc::fcntl(fd, libc::F_SETFL, flags);
        }
    }
}

/// Result of executing a shell command.
#[derive(Debug, Clone)]
pub struct CommandResult {
    /// Exit code (None if killed by signal).
    pub exit_code: Option<i32>,

    /// Standard output.
    pub stdout: String,

    /// Standard error.
    pub stderr: String,

    /// Execution duration.
    pub duration: Duration,

    /// Whether command succeeded (exit code 0).
    pub success: bool,

    /// Reason the command was stopped early (timeout or no-output watchdog), if any.
    pub termination_reason: Option<TerminationReason>,
}

impl CommandResult {
    /// Create a success result.
    pub fn success(stdout: String, stderr: String, duration: Duration) -> Self {
        Self {
            exit_code: Some(0),
            stdout,
            stderr,
            duration,
            success: true,
            termination_reason: None,
        }
    }

    /// Create a failure result.
    pub fn failure(
        exit_code: Option<i32>,
        stdout: String,
        stderr: String,
        duration: Duration,
    ) -> Self {
        Self {
            exit_code,
            stdout,
            stderr,
            duration,
            success: false,
            termination_reason: None,
        }
    }

    /// Create a failure result for a command stopped by timeout or no-output watchdog.
    pub fn terminated(
        reason: TerminationReason,
        stdout: String,
        stderr: String,
        duration: Duration,
    ) -> Self {
        Self {
            exit_code: None,
            stdout,
            stderr,
            duration,
            success: false,
            termination_reason: Some(reason),
        }
    }
}

/// Callback invoked right after a child shell process spawns.
///
/// Receives the spawned child's process ID and returns `true` to continue
/// waiting or `false` if cancellation was already requested and the child
/// should be terminated immediately.
#[derive(Clone)]
pub struct SpawnHook(Arc<dyn Fn(u32) -> bool + Send + Sync>);

impl SpawnHook {
    /// Wrap a spawn callback closure.
    pub fn new(callback: impl Fn(u32) -> bool + Send + Sync + 'static) -> Self {
        Self(Arc::new(callback))
    }

    fn notify(&self, pid: u32) -> bool {
        (self.0)(pid)
    }
}

impl std::fmt::Debug for SpawnHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SpawnHook(..)")
    }
}

/// Options for command execution.
#[derive(Debug, Clone, Default)]
pub struct CommandOptions {
    /// Working directory.
    pub cwd: Option<std::path::PathBuf>,

    /// Environment variables (merged with system env).
    pub env: HashMap<String, String>,

    /// Capture stdout (if false, inherits from parent).
    pub capture_stdout: bool,

    /// Capture stderr (if false, inherits from parent).
    pub capture_stderr: bool,

    /// Redirect stdin from /dev/null instead of inheriting the terminal.
    ///
    /// Use this for commands that don't need interactive input (e.g.,
    /// variable evaluation, completed checks). Prevents child processes
    /// from accessing the terminal and interfering with process groups.
    pub stdin_null: bool,

    /// Wall-clock timeout (None = no timeout).
    pub timeout: Option<Duration>,

    /// Maximum duration with no stdout or stderr output before stopping the command.
    pub no_output_timeout: Option<Duration>,

    /// Start the child in its own session and process group on Unix so the
    /// entire child process tree can be terminated as a unit without touching
    /// the controlling terminal.
    pub isolate_process_group: bool,

    /// Optional callback notified with the child PID immediately after spawn.
    pub on_spawn: Option<SpawnHook>,
}

impl CommandOptions {
    fn has_limits(&self) -> bool {
        self.timeout.is_some() || self.no_output_timeout.is_some()
    }

    fn should_isolate_process_group(&self) -> bool {
        self.isolate_process_group || self.has_limits()
    }
}

/// Output line from command execution.
#[derive(Debug, Clone)]
pub enum OutputLine {
    Stdout(String),
    Stderr(String),
}

/// Trait for consuming streaming command output.
///
/// Implementations receive each line of stdout/stderr as it is produced
/// by a running command. The trait replaces raw `println!()` / `eprintln!()`
/// closures so that all command output flows through a named, testable path.
///
/// A blanket implementation is provided for any `Fn(OutputLine) + Send`,
/// so closures continue to work wherever `OutputSink` is expected.
pub trait OutputSink: Send {
    /// Handle a single line of output from a running command.
    fn write_line(&self, line: OutputLine);
}

impl<F: Fn(OutputLine) + Send> OutputSink for F {
    fn write_line(&self, line: OutputLine) {
        self(line);
    }
}

/// Callback for streaming output.
pub type OutputCallback = Box<dyn OutputSink>;

#[derive(Debug, Clone, Copy)]
enum StreamKind {
    Stdout,
    Stderr,
}

enum StreamEvent {
    Activity,
    Line(OutputLine),
}

/// Execute a shell command.
pub fn execute(command: &str, options: &CommandOptions) -> Result<CommandResult> {
    let needs_pipes =
        options.capture_stdout || options.capture_stderr || options.no_output_timeout.is_some();

    if needs_pipes {
        return execute_with_pipes(
            command,
            options,
            options.capture_stdout || options.no_output_timeout.is_some(),
            options.capture_stderr || options.no_output_timeout.is_some(),
            !options.capture_stdout && options.no_output_timeout.is_some(),
            !options.capture_stderr && options.no_output_timeout.is_some(),
            None,
        );
    }

    let start = Instant::now();
    let isolated = options.should_isolate_process_group();
    let mut cmd = build_shell_command(command, options, false, false, isolated);

    let mut child = cmd.spawn().map_err(|e| BivvyError::CommandFailed {
        command: command.to_string(),
        code: None,
        source: Some(e),
    })?;

    notify_spawn_or_terminate(&mut child, options, isolated);

    let overall = options.timeout.map(|limit| (start + limit, limit));
    let (status, termination_reason) =
        wait_child_with_deadlines(&mut child, command, overall, None, start, isolated)?;

    #[cfg(unix)]
    claim_foreground();

    let duration = start.elapsed();

    Ok(build_command_result(
        status,
        termination_reason,
        String::new(),
        String::new(),
        duration,
    ))
}

/// Execute a command and return success/failure.
///
/// Stdin is redirected from `/dev/null` - check commands should not
/// interact with the terminal.
pub fn execute_check(command: &str, cwd: Option<&Path>) -> bool {
    execute_check_with_path(command, cwd, None)
}

/// Execute a check command like [`execute_check`], with `search_path` as its PATH.
pub fn execute_check_with_path(
    command: &str,
    cwd: Option<&Path>,
    search_path: Option<&str>,
) -> bool {
    let options = CommandOptions {
        cwd: cwd.map(|p| p.to_path_buf()),
        env: search_path
            .map(|path| ("PATH".to_string(), path.to_string()))
            .into_iter()
            .collect(),
        capture_stdout: true,
        capture_stderr: true,
        stdin_null: true,
        ..Default::default()
    };

    execute(command, &options)
        .map(|r| r.success)
        .unwrap_or(false)
}

/// Join a reader thread and surface a panic as a hard error.
///
/// `execute_streaming` spawns one reader thread per stdio stream. If
/// either panics, joining returns `Err` and the captured output is
/// incomplete; we promote that to `BivvyError::CommandFailed` instead
/// of silently substituting an empty string.
fn join_reader(
    handle: thread::JoinHandle<String>,
    command: &str,
    stream: &'static str,
) -> Result<String> {
    handle.join().map_err(|_| {
        tracing::error!(
            "{} reader thread panicked while capturing command: {}",
            stream,
            command
        );
        BivvyError::CommandFailed {
            command: command.to_string(),
            code: None,
            source: None,
        }
    })
}

/// Execute a command with streaming output.
pub fn execute_streaming(
    command: &str,
    options: &CommandOptions,
    callback: OutputCallback,
) -> Result<CommandResult> {
    execute_with_pipes(command, options, true, true, false, false, Some(callback))
}

fn execute_with_pipes(
    command: &str,
    options: &CommandOptions,
    pipe_stdout: bool,
    pipe_stderr: bool,
    forward_stdout: bool,
    forward_stderr: bool,
    callback: Option<OutputCallback>,
) -> Result<CommandResult> {
    let start = Instant::now();
    let isolated = options.should_isolate_process_group();
    let mut cmd = build_shell_command(command, options, pipe_stdout, pipe_stderr, isolated);

    let mut child = cmd.spawn().map_err(|e| BivvyError::CommandFailed {
        command: command.to_string(),
        code: None,
        source: Some(e),
    })?;

    notify_spawn_or_terminate(&mut child, options, isolated);

    let (tx, rx) = mpsc::channel();
    let emit_lines = callback.is_some();

    let stdout_handle = if pipe_stdout {
        let stdout = child
            .stdout
            .take()
            .expect("BUG: cmd.stdout(Stdio::piped()) above guarantees a stdout handle");
        Some(spawn_stream_reader(
            stdout,
            StreamKind::Stdout,
            options.capture_stdout || emit_lines,
            forward_stdout,
            emit_lines,
            tx.clone(),
        ))
    } else {
        None
    };

    let stderr_handle = if pipe_stderr {
        let stderr = child
            .stderr
            .take()
            .expect("BUG: cmd.stderr(Stdio::piped()) above guarantees a stderr handle");
        Some(spawn_stream_reader(
            stderr,
            StreamKind::Stderr,
            options.capture_stderr || emit_lines,
            forward_stderr,
            emit_lines,
            tx.clone(),
        ))
    } else {
        None
    };

    drop(tx);

    let overall = options.timeout.map(|limit| (start + limit, limit));
    let mut last_output = start;
    let stream_termination = monitor_stream_events(
        &rx,
        overall,
        options.no_output_timeout,
        callback.as_ref(),
        &mut last_output,
    );

    let (status, termination_reason) = if let Some(reason) = stream_termination {
        stop_child_tree(&mut child, isolated);
        let status = child.wait().map_err(|e| BivvyError::CommandFailed {
            command: command.to_string(),
            code: None,
            source: Some(e),
        })?;
        drain_stream_events(&rx, callback.as_ref());
        (status, Some(reason))
    } else {
        wait_child_with_deadlines(
            &mut child,
            command,
            overall,
            options.no_output_timeout,
            last_output,
            isolated,
        )?
    };

    let stdout_output = match stdout_handle {
        Some(handle) => join_reader(handle, command, "stdout")?,
        None => String::new(),
    };
    let stderr_output = match stderr_handle {
        Some(handle) => join_reader(handle, command, "stderr")?,
        None => String::new(),
    };

    #[cfg(unix)]
    claim_foreground();

    let duration = start.elapsed();

    Ok(build_command_result(
        status,
        termination_reason,
        stdout_output,
        stderr_output,
        duration,
    ))
}

fn build_shell_command(
    command: &str,
    options: &CommandOptions,
    pipe_stdout: bool,
    pipe_stderr: bool,
    isolated: bool,
) -> Command {
    let shell = detect_shell();
    let shell_flag = shell_flag(&shell);

    let mut cmd = Command::new(&shell);
    cmd.arg(shell_flag);
    cmd.arg(command);

    apply_process_group_isolation(&mut cmd, isolated);

    if let Some(cwd) = &options.cwd {
        cmd.current_dir(cwd);
    }

    for (key, value) in &options.env {
        cmd.env(key, value);
    }

    if options.stdin_null {
        cmd.stdin(Stdio::null());
    }

    if pipe_stdout {
        cmd.stdout(Stdio::piped());
    } else {
        cmd.stdout(Stdio::inherit());
    }

    if pipe_stderr {
        cmd.stderr(Stdio::piped());
    } else {
        cmd.stderr(Stdio::inherit());
    }

    cmd
}

fn spawn_stream_reader<R: Read + Send + 'static>(
    mut reader: R,
    kind: StreamKind,
    capture: bool,
    forward_to_parent: bool,
    emit_lines: bool,
    tx: mpsc::Sender<StreamEvent>,
) -> thread::JoinHandle<String> {
    thread::spawn(move || {
        let mut buf = [0u8; 4096];
        let mut captured = Vec::new();
        let mut line_buf = Vec::new();

        loop {
            match reader.read(&mut buf) {
                Ok(0) => {
                    if emit_lines && !line_buf.is_empty() {
                        send_buffered_line(&mut line_buf, kind, &tx);
                    }
                    break;
                }
                Ok(n) => {
                    let chunk = &buf[..n];
                    if capture {
                        captured.extend_from_slice(chunk);
                    }
                    if forward_to_parent {
                        forward_chunk(kind, chunk);
                    }
                    if emit_lines {
                        let emitted = push_chunk_lines(&mut line_buf, chunk, kind, &tx);
                        if !emitted {
                            let _ = tx.send(StreamEvent::Activity);
                        }
                    } else {
                        let _ = tx.send(StreamEvent::Activity);
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }

        if capture {
            String::from_utf8_lossy(&captured).into_owned()
        } else {
            String::new()
        }
    })
}

fn forward_chunk(kind: StreamKind, chunk: &[u8]) {
    match kind {
        StreamKind::Stdout => {
            let mut out = std::io::stdout().lock();
            let _ = out.write_all(chunk);
            let _ = out.flush();
        }
        StreamKind::Stderr => {
            let mut err = std::io::stderr().lock();
            let _ = err.write_all(chunk);
            let _ = err.flush();
        }
    }
}

fn push_chunk_lines(
    line_buf: &mut Vec<u8>,
    chunk: &[u8],
    kind: StreamKind,
    tx: &mpsc::Sender<StreamEvent>,
) -> bool {
    let mut emitted = false;
    let mut start = 0;
    for (idx, &byte) in chunk.iter().enumerate() {
        if byte == b'\n' {
            line_buf.extend_from_slice(&chunk[start..idx]);
            send_buffered_line(line_buf, kind, tx);
            emitted = true;
            start = idx + 1;
        }
    }
    if start < chunk.len() {
        line_buf.extend_from_slice(&chunk[start..]);
    }
    emitted
}

fn send_buffered_line(line_buf: &mut Vec<u8>, kind: StreamKind, tx: &mpsc::Sender<StreamEvent>) {
    if line_buf.last() == Some(&b'\r') {
        line_buf.pop();
    }
    let line = String::from_utf8_lossy(line_buf).into_owned();
    line_buf.clear();
    let event = match kind {
        StreamKind::Stdout => StreamEvent::Line(OutputLine::Stdout(line)),
        StreamKind::Stderr => StreamEvent::Line(OutputLine::Stderr(line)),
    };
    let _ = tx.send(event);
}

fn next_deadline(
    overall: Option<(Instant, Duration)>,
    no_output: Option<Duration>,
    last_output: Instant,
) -> Option<(Instant, TerminationReason)> {
    let watchdog = no_output.map(|limit| (last_output + limit, limit));
    match (overall, watchdog) {
        (Some((t_at, t_limit)), Some((w_at, w_limit))) => {
            if t_at <= w_at {
                Some((t_at, TerminationReason::Timeout(t_limit)))
            } else {
                Some((w_at, TerminationReason::NoOutput(w_limit)))
            }
        }
        (Some((t_at, t_limit)), None) => Some((t_at, TerminationReason::Timeout(t_limit))),
        (None, Some((w_at, w_limit))) => Some((w_at, TerminationReason::NoOutput(w_limit))),
        (None, None) => None,
    }
}

fn monitor_stream_events(
    rx: &mpsc::Receiver<StreamEvent>,
    overall: Option<(Instant, Duration)>,
    no_output: Option<Duration>,
    callback: Option<&OutputCallback>,
    last_output: &mut Instant,
) -> Option<TerminationReason> {
    loop {
        let received = match next_deadline(overall, no_output, *last_output) {
            Some((deadline, reason)) => {
                let now = Instant::now();
                if now >= deadline {
                    return Some(reason);
                }
                match rx.recv_timeout(deadline.saturating_duration_since(now)) {
                    Ok(event) => Some(event),
                    Err(mpsc::RecvTimeoutError::Timeout) => return Some(reason),
                    Err(mpsc::RecvTimeoutError::Disconnected) => None,
                }
            }
            None => rx.recv().ok(),
        };

        match received {
            Some(StreamEvent::Activity) => {
                *last_output = Instant::now();
            }
            Some(StreamEvent::Line(line)) => {
                *last_output = Instant::now();
                if let Some(cb) = callback {
                    cb.write_line(line);
                }
            }
            None => return None,
        }
    }
}

fn drain_stream_events(rx: &mpsc::Receiver<StreamEvent>, callback: Option<&OutputCallback>) {
    let Some(cb) = callback else {
        return;
    };
    while let Ok(event) = rx.try_recv() {
        if let StreamEvent::Line(line) = event {
            cb.write_line(line);
        }
    }
}

fn wait_child_with_deadlines(
    child: &mut Child,
    command: &str,
    overall: Option<(Instant, Duration)>,
    no_output: Option<Duration>,
    last_output: Instant,
    isolated: bool,
) -> Result<(ExitStatus, Option<TerminationReason>)> {
    if overall.is_none() && no_output.is_none() {
        let status = child.wait().map_err(|e| BivvyError::CommandFailed {
            command: command.to_string(),
            code: None,
            source: Some(e),
        })?;
        return Ok((status, None));
    }

    loop {
        if let Some(status) = child.try_wait().map_err(|e| BivvyError::CommandFailed {
            command: command.to_string(),
            code: None,
            source: Some(e),
        })? {
            return Ok((status, None));
        }

        if let Some((deadline, reason)) = next_deadline(overall, no_output, last_output) {
            let now = Instant::now();
            if now >= deadline {
                stop_child_tree(child, isolated);
                let status = child.wait().map_err(|e| BivvyError::CommandFailed {
                    command: command.to_string(),
                    code: None,
                    source: Some(e),
                })?;
                return Ok((status, Some(reason)));
            }
            let remaining = deadline.saturating_duration_since(now);
            thread::sleep(remaining.min(CHILD_WAIT_POLL_INTERVAL));
        } else {
            thread::sleep(CHILD_WAIT_POLL_INTERVAL);
        }
    }
}

fn stop_child_tree(child: &mut Child, isolated: bool) {
    let child_pid = child.id();
    let child_pgid = (cfg!(unix) && isolated).then_some(child_pid);
    crate::runner::run_lock::terminate_child_process_tree(child_pid, child_pgid);
    if let Err(err) = child.kill() {
        if err.kind() != std::io::ErrorKind::InvalidInput {
            tracing::debug!("Failed to terminate child {child_pid}: {err}");
        }
    }
}

fn build_command_result(
    status: ExitStatus,
    termination_reason: Option<TerminationReason>,
    stdout: String,
    stderr: String,
    duration: Duration,
) -> CommandResult {
    if let Some(reason) = termination_reason {
        CommandResult::terminated(reason, stdout, stderr, duration)
    } else if status.success() {
        CommandResult::success(stdout, stderr, duration)
    } else {
        CommandResult::failure(status.code(), stdout, stderr, duration)
    }
}

fn apply_process_group_isolation(cmd: &mut Command, isolate: bool) {
    #[cfg(unix)]
    if isolate {
        use std::os::unix::process::CommandExt;
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (cmd, isolate);
    }
}

fn notify_spawn_or_terminate(child: &mut Child, options: &CommandOptions, isolated: bool) {
    if let Some(ref hook) = options.on_spawn {
        if !hook.notify(child.id()) {
            #[cfg(unix)]
            if isolated {
                crate::runner::run_lock::kill_process_group(child.id());
            }
            if let Err(err) = child.kill() {
                if err.kind() != std::io::ErrorKind::InvalidInput {
                    tracing::debug!("Failed to terminate child {}: {err}", child.id());
                }
            }
        }
    }
}

/// Execute a command and collect output without streaming.
///
/// Stdin is redirected from `/dev/null` — these commands run silently
/// and should not interact with the terminal.
pub fn execute_quiet(command: &str, cwd: Option<&Path>) -> Result<CommandResult> {
    let options = CommandOptions {
        cwd: cwd.map(|p| p.to_path_buf()),
        capture_stdout: true,
        capture_stderr: true,
        stdin_null: true,
        ..Default::default()
    };
    execute(command, &options)
}

/// Detect the current shell.
fn detect_shell() -> String {
    if cfg!(target_os = "windows") {
        std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".to_string())
    } else {
        std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_string())
    }
}

/// Get the flag to pass commands to the shell.
///
/// Uses `-c` (non-login, non-interactive) on Unix. Bivvy inherits
/// the invoking shell's environment, so re-sourcing login configs
/// via `-l` is unnecessary and can override the correct PATH/tool
/// versions that are already set up in the parent environment.
///
/// **Why not `-l` (login)?**  The parent shell has already sourced
/// `.zprofile`/`.bash_profile`/`.zshenv`. Re-sourcing them in the
/// child can reset PATH modifications made by version managers
/// (mise, asdf, rbenv) that activate per-directory, causing the
/// wrong tool version to be used.
///
/// **Why not `-i` (interactive)?**  The `-i` flag makes the child
/// shell set up job control: it calls `setpgid`/`tcsetpgrp` to create
/// its own process group and steal the terminal foreground. This causes:
///   - **SIGTTOU** — bivvy becomes a background process; terminal
///     writes trigger "zsh: suspended (tty output)"
///   - **Ctrl+C/Ctrl+Z broken** — signals go to the child's process
///     group, not bivvy's, so the user can't interrupt or suspend
///   - **Prompt hangs** — after the child exits, bivvy is background;
///     `read_key()` returns EIO or blocks
fn shell_flag(_shell: &str) -> &'static str {
    if cfg!(target_os = "windows") {
        "/C"
    } else {
        "-c"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn execute_successful_command() {
        let options = CommandOptions {
            capture_stdout: true,
            capture_stderr: true,
            ..Default::default()
        };

        let result = execute("echo hello", &options).unwrap();

        assert!(result.success);
        assert_eq!(result.exit_code, Some(0));
        assert!(result.stdout.contains("hello"));
    }

    #[test]
    fn execute_failing_command() {
        let options = CommandOptions {
            capture_stdout: true,
            capture_stderr: true,
            ..Default::default()
        };

        let result = execute("exit 1", &options).unwrap();

        assert!(!result.success);
        assert_eq!(result.exit_code, Some(1));
    }

    #[test]
    fn execute_with_env() {
        let mut options = CommandOptions {
            capture_stdout: true,
            capture_stderr: true,
            ..Default::default()
        };
        options
            .env
            .insert("MY_VAR".to_string(), "my_value".to_string());

        let cmd = if cfg!(target_os = "windows") {
            "echo %MY_VAR%"
        } else {
            "echo $MY_VAR"
        };

        let result = execute(cmd, &options).unwrap();

        assert!(result.success);
        assert!(result.stdout.contains("my_value"));
    }

    #[test]
    fn execute_with_cwd() {
        let temp = tempfile::TempDir::new().unwrap();
        let options = CommandOptions {
            cwd: Some(temp.path().to_path_buf()),
            capture_stdout: true,
            ..Default::default()
        };

        let cmd = if cfg!(target_os = "windows") {
            "cd"
        } else {
            "pwd"
        };

        let result = execute(cmd, &options).unwrap();

        assert!(result.success);
    }

    #[test]
    fn execute_check_returns_bool() {
        assert!(execute_check("exit 0", None));
        assert!(!execute_check("exit 1", None));
    }

    #[test]
    fn command_result_tracks_duration() {
        let options = CommandOptions {
            capture_stdout: true,
            ..Default::default()
        };

        let result = execute("echo fast", &options).unwrap();

        assert!(result.duration.as_millis() < 5000);
    }

    #[test]
    fn execute_streaming_captures_output() {
        use std::sync::{Arc, Mutex};

        let lines = Arc::new(Mutex::new(Vec::new()));
        let lines_clone = Arc::clone(&lines);

        let callback: OutputCallback = Box::new(move |line| {
            lines_clone.lock().unwrap().push(line);
        });

        let options = CommandOptions::default();
        let result = execute_streaming("echo line1 && echo line2", &options, callback).unwrap();

        assert!(result.success);

        let captured = lines.lock().unwrap();
        assert!(captured.len() >= 2);
    }

    #[test]
    fn execute_streaming_captures_stderr() {
        use std::sync::{Arc, Mutex};

        let lines = Arc::new(Mutex::new(Vec::new()));
        let lines_clone = Arc::clone(&lines);

        let callback: OutputCallback = Box::new(move |line| {
            lines_clone.lock().unwrap().push(line);
        });

        let options = CommandOptions::default();
        let cmd = if cfg!(target_os = "windows") {
            "echo error 1>&2"
        } else {
            "echo error >&2"
        };

        let _ = execute_streaming(cmd, &options, callback);

        let captured = lines.lock().unwrap();
        assert!(captured.iter().any(|l| matches!(l, OutputLine::Stderr(_))));
    }

    #[test]
    fn execute_quiet_captures_silently() {
        let result = execute_quiet("echo hello", None).unwrap();
        assert!(result.success);
        assert!(result.stdout.contains("hello"));
    }

    #[test]
    fn join_reader_promotes_panic_to_command_failed() {
        let handle = thread::spawn(|| -> String {
            panic!("simulated reader thread panic");
        });
        let err = join_reader(handle, "fake-cmd", "stdout").unwrap_err();
        match err {
            BivvyError::CommandFailed {
                command,
                code,
                source,
            } => {
                assert_eq!(command, "fake-cmd");
                assert!(code.is_none());
                assert!(source.is_none());
            }
            other => panic!("expected CommandFailed, got {:?}", other),
        }
    }

    #[test]
    fn join_reader_returns_captured_output_on_success() {
        let handle = thread::spawn(|| "hello".to_string());
        let captured = join_reader(handle, "fake-cmd", "stdout").unwrap();
        assert_eq!(captured, "hello");
    }

    #[test]
    fn shell_flag_uses_non_login_non_interactive() {
        let flag = shell_flag("/bin/bash");
        assert_eq!(flag, "-c");
    }

    #[test]
    fn termination_reason_descriptions_format_cleanly() {
        assert_eq!(
            TerminationReason::Timeout(Duration::from_secs(30)).description(),
            "timed out after 30s"
        );
        assert_eq!(
            TerminationReason::NoOutput(Duration::from_secs(300)).to_string(),
            "stopped after 5m with no output"
        );
    }

    #[test]
    fn next_deadline_picks_earlier_limit() {
        let base = Instant::now();
        let timeout_limit = Duration::from_secs(10);
        let watchdog_limit = Duration::from_secs(3);

        let (_, reason) = next_deadline(
            Some((base + timeout_limit, timeout_limit)),
            Some(watchdog_limit),
            base,
        )
        .unwrap();
        assert_eq!(reason, TerminationReason::NoOutput(watchdog_limit));

        let (_, reason) = next_deadline(
            Some((base + Duration::from_secs(2), Duration::from_secs(2))),
            Some(watchdog_limit),
            base,
        )
        .unwrap();
        assert_eq!(reason, TerminationReason::Timeout(Duration::from_secs(2)));
    }

    #[cfg(unix)]
    #[test]
    fn execute_stops_command_past_timeout_and_kills_process_tree() {
        let temp = tempfile::TempDir::new().unwrap();
        let grandchild_pid_file = temp.path().join("grandchild.pid");
        let cmd = format!(
            "trap '' TERM; (trap '' TERM; exec sleep 30) & echo $! > '{}'; while true; do echo tick; sleep 0.05; done",
            grandchild_pid_file.display()
        );
        let options = CommandOptions {
            capture_stdout: true,
            capture_stderr: true,
            stdin_null: true,
            timeout: Some(Duration::from_millis(300)),
            ..Default::default()
        };

        let result = execute(&cmd, &options).unwrap();
        assert!(!result.success);
        assert_eq!(
            result.termination_reason,
            Some(TerminationReason::Timeout(Duration::from_millis(300)))
        );
        assert!(result.duration < Duration::from_secs(5));

        let grandchild_pid: u32 = std::fs::read_to_string(&grandchild_pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let dead_deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < dead_deadline
            && crate::runner::run_lock::is_process_alive(grandchild_pid)
        {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(
            !crate::runner::run_lock::is_process_alive(grandchild_pid),
            "grandchild process {grandchild_pid} should have been terminated"
        );
    }

    #[cfg(unix)]
    #[test]
    fn execute_streaming_stops_silent_command_past_watchdog_and_kills_tree() {
        use std::sync::{Arc, Mutex};

        let temp = tempfile::TempDir::new().unwrap();
        let grandchild_pid_file = temp.path().join("watchdog_grandchild.pid");
        let cmd = format!(
            "echo starting; (exec sleep 30) & echo $! > '{}'; wait",
            grandchild_pid_file.display()
        );

        let lines = Arc::new(Mutex::new(Vec::new()));
        let lines_clone = Arc::clone(&lines);
        let callback: OutputCallback = Box::new(move |line| {
            lines_clone.lock().unwrap().push(line);
        });

        let options = CommandOptions {
            stdin_null: true,
            timeout: Some(Duration::from_secs(10)),
            no_output_timeout: Some(Duration::from_millis(300)),
            ..Default::default()
        };

        let result = execute_streaming(&cmd, &options, callback).unwrap();
        assert!(!result.success);
        assert_eq!(
            result.termination_reason,
            Some(TerminationReason::NoOutput(Duration::from_millis(300)))
        );
        assert!(result.duration < Duration::from_secs(5));
        assert!(result.stdout.contains("starting"));

        let grandchild_pid: u32 = std::fs::read_to_string(&grandchild_pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let dead_deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < dead_deadline
            && crate::runner::run_lock::is_process_alive(grandchild_pid)
        {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(!crate::runner::run_lock::is_process_alive(grandchild_pid));
    }

    #[cfg(unix)]
    #[test]
    fn watchdog_resets_on_partial_stdout_and_stderr_output() {
        let cmd =
            "printf '.'; sleep 0.12; printf '.' >&2; sleep 0.12; printf '.'; sleep 0.12; echo done";
        let options = CommandOptions {
            capture_stdout: true,
            capture_stderr: true,
            stdin_null: true,
            timeout: Some(Duration::from_secs(5)),
            no_output_timeout: Some(Duration::from_millis(300)),
            ..Default::default()
        };

        let result = execute(cmd, &options).unwrap();
        assert!(result.success, "expected success, got {:?}", result);
        assert_eq!(result.termination_reason, None);
        assert!(result.stdout.contains("done"));
    }

    #[cfg(unix)]
    #[test]
    fn closed_stdio_hanging_command_still_hits_timeout() {
        let cmd = "exec >/dev/null 2>&1; sleep 30";
        let options = CommandOptions {
            capture_stdout: true,
            capture_stderr: true,
            stdin_null: true,
            timeout: Some(Duration::from_millis(250)),
            ..Default::default()
        };

        let result = execute(cmd, &options).unwrap();
        assert!(!result.success);
        assert_eq!(
            result.termination_reason,
            Some(TerminationReason::Timeout(Duration::from_millis(250)))
        );
        assert!(result.duration < Duration::from_secs(5));
    }

    #[cfg(unix)]
    #[test]
    fn uncaptured_execute_enforces_wall_clock_timeout() {
        let options = CommandOptions {
            capture_stdout: false,
            capture_stderr: false,
            stdin_null: true,
            timeout: Some(Duration::from_millis(250)),
            ..Default::default()
        };

        let result = execute("sleep 30", &options).unwrap();
        assert!(!result.success);
        assert_eq!(
            result.termination_reason,
            Some(TerminationReason::Timeout(Duration::from_millis(250)))
        );
        assert!(result.duration < Duration::from_secs(5));
    }
}
