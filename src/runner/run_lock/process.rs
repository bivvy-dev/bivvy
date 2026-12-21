//! Process liveness inspection, process-tree termination, and cancel signal guards.

#[cfg(unix)]
use std::collections::{HashMap, HashSet, VecDeque};
#[cfg(unix)]
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};
#[cfg(unix)]
use std::sync::Mutex;
#[cfg(unix)]
use std::time::{Duration, Instant};

#[cfg(unix)]
const CHILD_TERM_GRACE_PERIOD: Duration = Duration::from_millis(200);

#[cfg(unix)]
const CHILD_TERM_POLL_INTERVAL: Duration = Duration::from_millis(20);

#[cfg(unix)]
struct SignalCancelState {
    cancelled: AtomicBool,
    ignore_next_sigterm: AtomicBool,
}

#[cfg(unix)]
impl SignalCancelState {
    const fn new() -> Self {
        Self {
            cancelled: AtomicBool::new(false),
            ignore_next_sigterm: AtomicBool::new(false),
        }
    }

    fn on_signal(&self, sig: libc::c_int) -> bool {
        if sig == libc::SIGTERM && self.ignore_next_sigterm.swap(false, Ordering::SeqCst) {
            return false;
        }
        self.cancelled.store(true, Ordering::SeqCst);
        true
    }

    fn begin_teardown(&self, expect_companion_sigterm: bool) {
        self.ignore_next_sigterm
            .store(expect_companion_sigterm, Ordering::SeqCst);
        self.cancelled.store(false, Ordering::SeqCst);
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    fn reset(&self) {
        self.cancelled.store(false, Ordering::SeqCst);
        self.ignore_next_sigterm.store(false, Ordering::SeqCst);
    }
}

#[cfg(unix)]
static SIGNAL_STATE: SignalCancelState = SignalCancelState::new();

#[cfg(unix)]
struct SignalGuardRegistry {
    guard_count: AtomicUsize,
    active_child_pgid: AtomicI32,
}

#[cfg(unix)]
impl SignalGuardRegistry {
    const fn new() -> Self {
        Self {
            guard_count: AtomicUsize::new(0),
            active_child_pgid: AtomicI32::new(0),
        }
    }

    fn register(&self) -> bool {
        let is_first = self.guard_count.fetch_add(1, Ordering::SeqCst) == 0;
        if is_first {
            self.active_child_pgid.store(0, Ordering::SeqCst);
        }
        is_first
    }

    fn unregister(&self) -> bool {
        let is_last = self.guard_count.fetch_sub(1, Ordering::SeqCst) == 1;
        if is_last {
            self.active_child_pgid.store(0, Ordering::SeqCst);
        }
        is_last
    }

    fn set_active_child_pgid(&self, pgid: Option<u32>) {
        let value = pgid
            .and_then(|id| i32::try_from(id).ok())
            .filter(|&id| id > 1)
            .unwrap_or(0);
        self.active_child_pgid.store(value, Ordering::SeqCst);
    }

    fn active_child_pgid(&self) -> i32 {
        self.active_child_pgid.load(Ordering::SeqCst)
    }
}

#[cfg(unix)]
static SIGNAL_GUARDS: SignalGuardRegistry = SignalGuardRegistry::new();

#[cfg(unix)]
struct SavedSignals {
    sigterm: libc::sigaction,
    sigint: libc::sigaction,
}

#[cfg(unix)]
static SAVED_SIGNALS: Mutex<Option<SavedSignals>> = Mutex::new(None);

#[cfg(unix)]
extern "C" fn handle_cancel_signal(sig: libc::c_int) {
    if !SIGNAL_STATE.on_signal(sig) {
        return;
    }
    let pgid = SIGNAL_GUARDS.active_child_pgid();
    if pgid > 1 {
        unsafe {
            libc::kill(-pgid, libc::SIGKILL);
        }
    }
}

/// Scoped guard that intercepts `SIGTERM` and `SIGINT` while a locked step runs.
///
/// Receiving either signal records cancellation and immediately kills the active
/// child process group so the running step unblocks, removes its lock, and
/// records itself as cancelled.
#[derive(Debug)]
pub struct CancelSignalGuard {
    _private: (),
}

impl CancelSignalGuard {
    /// Install the cancellation signal handler for the lifetime of this guard.
    pub fn install() -> Self {
        #[cfg(unix)]
        {
            let mut saved = SAVED_SIGNALS
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if SIGNAL_GUARDS.register() {
                SIGNAL_STATE.reset();
                let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
                action.sa_sigaction = handle_cancel_signal as *const () as usize;
                action.sa_flags = 0;
                unsafe {
                    libc::sigemptyset(&mut action.sa_mask);
                    let mut old_term: libc::sigaction = std::mem::zeroed();
                    let mut old_int: libc::sigaction = std::mem::zeroed();
                    libc::sigaction(libc::SIGTERM, &action, &mut old_term);
                    libc::sigaction(libc::SIGINT, &action, &mut old_int);
                    *saved = Some(SavedSignals {
                        sigterm: old_term,
                        sigint: old_int,
                    });
                }
            }
        }
        Self { _private: () }
    }
}

impl Drop for CancelSignalGuard {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            let mut saved = SAVED_SIGNALS
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if SIGNAL_GUARDS.unregister() {
                if let Some(prev) = saved.take() {
                    unsafe {
                        libc::sigaction(libc::SIGTERM, &prev.sigterm, std::ptr::null_mut());
                        libc::sigaction(libc::SIGINT, &prev.sigint, std::ptr::null_mut());
                    }
                }
                SIGNAL_STATE.reset();
            }
        }
    }
}

/// Record the currently running child process group for immediate signal cleanup.
pub(crate) fn set_active_child_pgid(pgid: Option<u32>) {
    #[cfg(unix)]
    {
        SIGNAL_GUARDS.set_active_child_pgid(pgid);
    }
    #[cfg(not(unix))]
    {
        let _ = pgid;
    }
}

/// Return whether the cancellation signal handler has fired.
pub(crate) fn is_signal_cancelled() -> bool {
    #[cfg(unix)]
    {
        SIGNAL_STATE.is_cancelled()
    }
    #[cfg(not(unix))]
    {
        false
    }
}

/// Reset signal cancellation state before running post-cancel teardown hooks so
/// a subsequent `SIGINT` or `SIGTERM` can terminate a hung teardown command.
///
/// When `expect_companion_sigterm` is true, one pending `SIGTERM` from
/// `bivvy cancel` is ignored so it does not kill the teardown hook that just
/// started after the main command was terminated via process-tree kill.
pub(crate) fn begin_cancelled_teardown(expect_companion_sigterm: bool) {
    #[cfg(unix)]
    {
        SIGNAL_STATE.begin_teardown(expect_companion_sigterm);
    }
    #[cfg(not(unix))]
    {
        let _ = expect_companion_sigterm;
    }
}

/// Return whether the given process ID refers to a live (non-zombie) process.
pub fn is_process_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        let Ok(raw_pid) = i32::try_from(pid) else {
            return false;
        };
        if raw_pid <= 0 {
            return false;
        }
        let rc = unsafe { libc::kill(raw_pid as libc::pid_t, 0) };
        if rc == 0 {
            return !is_zombie(pid);
        }
        std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
    #[cfg(not(unix))]
    {
        if pid == 0 {
            return false;
        }
        let output = std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .output();
        match output {
            Ok(out) if out.status.success() => {
                let text = String::from_utf8_lossy(&out.stdout);
                text.contains(&format!("\"{pid}\""))
            }
            _ => false,
        }
    }
}

#[cfg(target_os = "linux")]
fn is_zombie(pid: u32) -> bool {
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    let Some(after_comm) = stat.rfind(')') else {
        return false;
    };
    stat[after_comm + 1..].trim_start().starts_with('Z')
}

#[cfg(all(unix, not(target_os = "linux")))]
fn is_zombie(pid: u32) -> bool {
    let output = std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .output();
    match output {
        Ok(out) if out.status.success() => {
            let stat = String::from_utf8_lossy(&out.stdout);
            stat.trim().starts_with('Z')
        }
        _ => false,
    }
}

/// Send `SIGKILL` to an entire Unix process group, ignoring our own group.
pub fn kill_process_group(pgid: u32) {
    #[cfg(unix)]
    {
        signal_process_group(pgid, libc::SIGKILL);
    }
    #[cfg(not(unix))]
    {
        let _ = pgid;
    }
}

#[cfg(unix)]
fn signal_process_group(pgid: u32, signal: libc::c_int) {
    let Ok(raw_pgid) = i32::try_from(pgid) else {
        return;
    };
    if raw_pgid <= 1 {
        return;
    }
    let own_pgid = unsafe { libc::getpgrp() };
    if raw_pgid == own_pgid {
        return;
    }
    unsafe {
        libc::kill(-raw_pgid as libc::pid_t, signal);
    }
}

/// Send `SIGTERM` to a single process ID.
pub fn signal_process_term(pid: u32) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        let Ok(raw_pid) = i32::try_from(pid) else {
            return Ok(());
        };
        if raw_pid <= 1 || pid == std::process::id() {
            return Ok(());
        }
        let rc = unsafe { libc::kill(raw_pid as libc::pid_t, libc::SIGTERM) };
        if rc == 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ESRCH) {
            return Ok(());
        }
        Err(err)
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        Ok(())
    }
}

/// Send `SIGKILL` to a single process ID, refusing to kill init or self.
pub fn kill_process_immediate(pid: u32) {
    #[cfg(unix)]
    {
        let Ok(raw_pid) = i32::try_from(pid) else {
            return;
        };
        if raw_pid <= 1 || pid == std::process::id() {
            return;
        }
        unsafe {
            libc::kill(raw_pid as libc::pid_t, libc::SIGKILL);
        }
    }
    #[cfg(not(unix))]
    {
        if pid > 1 && pid != std::process::id() {
            if let Err(err) = std::process::Command::new("taskkill")
                .args(["/F", "/T", "/PID", &pid.to_string()])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
            {
                tracing::warn!("Failed to invoke taskkill for pid {pid}: {err}");
            }
        }
    }
}

/// Stop a spawned child process and its entire descendant tree without touching
/// unrelated sibling processes of the current process.
///
/// On Unix, sends `SIGTERM` to the isolated process group (when provided) and
/// every discovered descendant, waits briefly for graceful exit, then sends
/// `SIGKILL` to the process group, child, and any remaining descendants.
/// On non-Unix platforms, terminates the process tree forcefully.
pub fn terminate_child_process_tree(child_pid: u32, child_pgid: Option<u32>) {
    #[cfg(unix)]
    {
        if child_pid <= 1 || child_pid == std::process::id() {
            return;
        }
        let initial_descendants = collect_descendants(&[child_pid], child_pgid);
        if let Some(pgid) = child_pgid {
            signal_process_group(pgid, libc::SIGTERM);
        }
        let _ = signal_process_term(child_pid);
        for &pid in &initial_descendants {
            let _ = signal_process_term(pid);
        }

        let deadline = Instant::now() + CHILD_TERM_GRACE_PERIOD;
        while Instant::now() < deadline {
            let any_alive = is_process_alive(child_pid)
                || initial_descendants.iter().any(|&pid| is_process_alive(pid));
            if !any_alive {
                break;
            }
            std::thread::sleep(CHILD_TERM_POLL_INTERVAL);
        }

        let remaining_descendants = collect_descendants(&[child_pid], child_pgid);
        if let Some(pgid) = child_pgid {
            kill_process_group(pgid);
        }
        kill_process_immediate(child_pid);
        let mut to_kill: HashSet<u32> = HashSet::new();
        to_kill.extend(initial_descendants);
        to_kill.extend(remaining_descendants);
        for pid in to_kill {
            if pid != child_pid {
                kill_process_immediate(pid);
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = child_pgid;
        kill_process_immediate(child_pid);
    }
}

/// Stop every child and descendant process belonging to a locked run immediately.
pub fn kill_process_tree(root_pid: u32, child_pid: Option<u32>, child_pgid: Option<u32>) {
    #[cfg(unix)]
    {
        let mut roots = vec![root_pid];
        if let Some(cpid) = child_pid {
            roots.push(cpid);
        }
        let descendants = collect_descendants(&roots, child_pgid);
        if let Some(pgid) = child_pgid {
            kill_process_group(pgid);
        }
        if let Some(cpid) = child_pid {
            kill_process_immediate(cpid);
        }
        for pid in descendants {
            if pid != root_pid {
                kill_process_immediate(pid);
            }
        }
    }
    #[cfg(not(unix))]
    {
        if let Some(cpid) = child_pid {
            kill_process_immediate(cpid);
        } else {
            let _ = (root_pid, child_pgid);
        }
    }
}

#[cfg(unix)]
#[derive(Debug, Clone, Copy)]
struct ProcEntry {
    pid: u32,
    ppid: u32,
    pgid: u32,
}

#[cfg(unix)]
fn collect_descendants(roots: &[u32], target_pgid: Option<u32>) -> Vec<u32> {
    let entries = list_processes();
    descendants_from_entries(&entries, roots, target_pgid, std::process::id())
}

#[cfg(unix)]
fn descendants_from_entries(
    entries: &[ProcEntry],
    roots: &[u32],
    target_pgid: Option<u32>,
    self_pid: u32,
) -> Vec<u32> {
    let mut children_by_ppid: HashMap<u32, Vec<u32>> = HashMap::new();
    let mut ppid_by_pid: HashMap<u32, u32> = HashMap::new();
    for entry in entries {
        children_by_ppid
            .entry(entry.ppid)
            .or_default()
            .push(entry.pid);
        ppid_by_pid.insert(entry.pid, entry.ppid);
    }

    let mut protected: HashSet<u32> = HashSet::from([0, 1, self_pid]);
    let mut cursor = self_pid;
    while let Some(&parent) = ppid_by_pid.get(&cursor) {
        if !protected.insert(parent) {
            break;
        }
        cursor = parent;
    }

    let mut seen: HashSet<u32> = HashSet::new();
    let mut queue: VecDeque<u32> = VecDeque::new();
    for &root in roots {
        if root > 1 && seen.insert(root) {
            queue.push_back(root);
        }
    }

    if let Some(pgid) = target_pgid {
        if pgid > 1 {
            for entry in entries {
                if entry.pgid == pgid && !protected.contains(&entry.pid) && seen.insert(entry.pid) {
                    queue.push_back(entry.pid);
                }
            }
        }
    }

    let mut result = Vec::new();
    while let Some(pid) = queue.pop_front() {
        if !roots.contains(&pid) && !protected.contains(&pid) {
            result.push(pid);
        }
        if let Some(children) = children_by_ppid.get(&pid) {
            for &child in children {
                if !protected.contains(&child) && seen.insert(child) {
                    queue.push_back(child);
                }
            }
        }
    }
    result
}

#[cfg(unix)]
fn list_processes() -> Vec<ProcEntry> {
    #[cfg(target_os = "linux")]
    {
        let mut entries = Vec::new();
        if let Ok(read_dir) = std::fs::read_dir("/proc") {
            for entry in read_dir.flatten() {
                let name = entry.file_name();
                let Some(pid) = name.to_str().and_then(|s| s.parse::<u32>().ok()) else {
                    continue;
                };
                if let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) {
                    if let Some(parsed) = parse_linux_proc_stat(pid, &stat) {
                        entries.push(parsed);
                    }
                }
            }
        }
        entries
    }
    #[cfg(not(target_os = "linux"))]
    {
        let output = std::process::Command::new("ps")
            .args(["-eo", "pid=,ppid=,pgid="])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .output();
        match output {
            Ok(out) if out.status.success() => {
                parse_ps_output(&String::from_utf8_lossy(&out.stdout))
            }
            _ => Vec::new(),
        }
    }
}

#[cfg(all(unix, not(target_os = "linux")))]
fn parse_ps_output(text: &str) -> Vec<ProcEntry> {
    text.lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let pid = parts.next()?.parse().ok()?;
            let ppid = parts.next()?.parse().ok()?;
            let pgid = parts.next()?.parse().ok()?;
            Some(ProcEntry { pid, ppid, pgid })
        })
        .collect()
}

#[cfg(all(unix, target_os = "linux"))]
fn parse_linux_proc_stat(pid: u32, stat: &str) -> Option<ProcEntry> {
    let after_comm = stat.rfind(')')?;
    let mut fields = stat[after_comm + 1..].split_whitespace();
    let _state = fields.next()?;
    let ppid = fields.next()?.parse().ok()?;
    let pgid = fields.next()?.parse().ok()?;
    Some(ProcEntry { pid, ppid, pgid })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_process_is_alive() {
        assert!(is_process_alive(std::process::id()));
    }

    #[test]
    fn invalid_pids_are_not_alive() {
        assert!(!is_process_alive(0));
        assert!(!is_process_alive(u32::MAX));
    }

    #[cfg(unix)]
    #[test]
    fn exited_child_is_not_alive() {
        let mut child = std::process::Command::new("/bin/sh")
            .args(["-c", "exit 0"])
            .spawn()
            .unwrap();
        let pid = child.id();
        let _ = child.wait().unwrap();
        assert!(!is_process_alive(pid));
    }

    #[cfg(unix)]
    #[test]
    fn unreaped_exited_child_is_a_zombie_and_not_alive() {
        let mut child = std::process::Command::new("/bin/sh")
            .args(["-c", "exit 0"])
            .spawn()
            .unwrap();
        let pid = child.id();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !is_zombie(pid) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let became_zombie = is_zombie(pid);
        let alive_while_zombie = is_process_alive(pid);
        child.wait().unwrap();
        assert!(became_zombie);
        assert!(!alive_while_zombie);
    }

    #[cfg(unix)]
    #[test]
    fn running_process_is_not_a_zombie() {
        assert!(!is_zombie(std::process::id()));
    }

    #[cfg(unix)]
    #[test]
    fn descendants_from_entries_finds_nested_children_and_pgid_members() {
        let entries = vec![
            ProcEntry {
                pid: 100,
                ppid: 1,
                pgid: 100,
            },
            ProcEntry {
                pid: 101,
                ppid: 100,
                pgid: 101,
            },
            ProcEntry {
                pid: 102,
                ppid: 101,
                pgid: 101,
            },
            ProcEntry {
                pid: 103,
                ppid: 1,
                pgid: 101,
            },
            ProcEntry {
                pid: 200,
                ppid: 1,
                pgid: 200,
            },
            ProcEntry {
                pid: 201,
                ppid: 200,
                pgid: 200,
            },
        ];

        let descendants = descendants_from_entries(&entries, &[100], Some(101), 201);
        assert!(descendants.contains(&101));
        assert!(descendants.contains(&102));
        assert!(descendants.contains(&103));
        assert!(!descendants.contains(&100));
        assert!(!descendants.contains(&200));
        assert!(!descendants.contains(&201));
    }

    #[cfg(unix)]
    #[test]
    fn descendants_never_includes_self_or_ancestors() {
        let entries = vec![
            ProcEntry {
                pid: 10,
                ppid: 1,
                pgid: 10,
            },
            ProcEntry {
                pid: 20,
                ppid: 10,
                pgid: 10,
            },
            ProcEntry {
                pid: 30,
                ppid: 20,
                pgid: 10,
            },
            ProcEntry {
                pid: 40,
                ppid: 10,
                pgid: 10,
            },
        ];

        let descendants = descendants_from_entries(&entries, &[10], Some(10), 30);
        assert!(!descendants.contains(&30));
        assert!(!descendants.contains(&20));
        assert!(!descendants.contains(&10));
        assert!(descendants.contains(&40));
    }

    #[cfg(all(unix, not(target_os = "linux")))]
    #[test]
    fn parse_ps_output_parses_columns() {
        let parsed = parse_ps_output("  101   100   101\n  102 101 101\nbad line\n");
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].pid, 101);
        assert_eq!(parsed[0].ppid, 100);
        assert_eq!(parsed[0].pgid, 101);
        assert_eq!(parsed[1].pid, 102);
    }

    #[test]
    fn cancel_signal_guard_installs_and_restores() {
        let guard1 = CancelSignalGuard::install();
        let guard2 = CancelSignalGuard::install();
        set_active_child_pgid(Some(99999));
        set_active_child_pgid(None);
        begin_cancelled_teardown(true);
        assert!(!is_signal_cancelled());
        drop(guard2);
        drop(guard1);
        assert!(!is_signal_cancelled());
    }

    #[cfg(unix)]
    #[test]
    fn terminate_child_process_tree_kills_grandchild_without_touching_sibling() {
        use std::os::unix::process::CommandExt;

        let temp = tempfile::TempDir::new().unwrap();
        let grandchild_pid_file = temp.path().join("grandchild.pid");

        let mut sibling = std::process::Command::new("/bin/sh")
            .args(["-c", "sleep 30"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let sibling_pid = sibling.id();

        let script = format!(
            "trap '' TERM; (trap '' TERM; exec sleep 30) & echo $! > '{}'; wait",
            grandchild_pid_file.display()
        );
        let mut target_cmd = std::process::Command::new("/bin/sh");
        target_cmd
            .args(["-c", &script])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        unsafe {
            target_cmd.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut target = target_cmd.spawn().unwrap();
        let target_pid = target.id();

        let wait_deadline = Instant::now() + Duration::from_secs(5);
        let grandchild_pid: u32 = loop {
            if let Ok(text) = std::fs::read_to_string(&grandchild_pid_file) {
                if let Ok(pid) = text.trim().parse::<u32>() {
                    break pid;
                }
            }
            assert!(
                Instant::now() < wait_deadline,
                "timed out waiting for grandchild pid file"
            );
            std::thread::sleep(Duration::from_millis(20));
        };

        assert!(is_process_alive(target_pid));
        assert!(is_process_alive(grandchild_pid));
        assert!(is_process_alive(sibling_pid));

        terminate_child_process_tree(target_pid, Some(target_pid));
        let _ = target.wait();

        let dead_deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < dead_deadline
            && (is_process_alive(target_pid) || is_process_alive(grandchild_pid))
        {
            std::thread::sleep(Duration::from_millis(20));
        }

        assert!(!is_process_alive(target_pid));
        assert!(!is_process_alive(grandchild_pid));
        assert!(is_process_alive(sibling_pid));

        let _ = sibling.kill();
        let _ = sibling.wait();
    }

    #[cfg(unix)]
    #[test]
    fn signal_cancel_state_ignores_single_companion_sigterm_only() {
        let state = SignalCancelState::new();
        assert!(state.on_signal(libc::SIGTERM));
        assert!(state.is_cancelled());

        state.begin_teardown(true);
        assert!(!state.is_cancelled());
        assert!(!state.on_signal(libc::SIGTERM));
        assert!(!state.is_cancelled());
        assert!(state.on_signal(libc::SIGTERM));
        assert!(state.is_cancelled());
    }

    #[cfg(unix)]
    #[test]
    fn signal_cancel_state_never_ignores_sigint_and_respects_false_flag() {
        let state = SignalCancelState::new();
        state.begin_teardown(true);
        assert!(state.on_signal(libc::SIGINT));
        assert!(state.is_cancelled());

        state.begin_teardown(false);
        assert!(!state.is_cancelled());
        assert!(state.on_signal(libc::SIGTERM));
        assert!(state.is_cancelled());

        state.begin_teardown(true);
        state.reset();
        assert!(!state.is_cancelled());
        assert!(state.on_signal(libc::SIGTERM));
        assert!(state.is_cancelled());
    }

    #[cfg(unix)]
    #[test]
    fn nested_cancel_signal_guards_preserve_active_child_pgid_until_last_drop() {
        let registry = SignalGuardRegistry::new();
        assert!(registry.register());
        assert!(!registry.register());
        registry.set_active_child_pgid(Some(4242));
        assert_eq!(registry.active_child_pgid(), 4242);

        assert!(!registry.unregister());
        assert_eq!(
            registry.active_child_pgid(),
            4242,
            "dropping a nested guard must not clear another active step's child pgid"
        );

        assert!(registry.unregister());
        assert_eq!(
            registry.active_child_pgid(),
            0,
            "dropping the last guard must clear ACTIVE_CHILD_PGID"
        );
    }

    #[cfg(unix)]
    #[test]
    fn first_guard_registration_clears_stale_child_pgid() {
        let registry = SignalGuardRegistry::new();
        registry.set_active_child_pgid(Some(4242));
        assert!(registry.register());
        assert_eq!(registry.active_child_pgid(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn active_child_pgid_ignores_missing_reserved_and_out_of_range_ids() {
        let registry = SignalGuardRegistry::new();
        for pgid in [None, Some(0), Some(1), Some(u32::MAX)] {
            registry.set_active_child_pgid(Some(4242));
            registry.set_active_child_pgid(pgid);
            assert_eq!(registry.active_child_pgid(), 0, "pgid {pgid:?}");
        }
        registry.set_active_child_pgid(Some(2));
        assert_eq!(registry.active_child_pgid(), 2);
    }
}
