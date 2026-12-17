//! OS file-lock mechanics for machine-wide weighted run slots and FIFO waiters.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::error::{BivvyError, Result};
use crate::sys::{random_bytes, write_atomic, FileLock};

static WAITER_SEQ: AtomicU64 = AtomicU64::new(0);

/// Metadata recorded for a live run-slot holder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlotHolderInfo {
    /// Unique identifier for this slot acquisition.
    pub holder_id: String,
    /// Process ID holding the slot(s).
    pub pid: u32,
    /// Workflow name running the step.
    pub workflow: String,
    /// Step name holding the slot(s).
    pub step: String,
    /// Number of slots held by this step.
    pub weight: u32,
    /// UTC timestamp when the slot(s) were acquired.
    pub started_at: DateTime<Utc>,
    /// Canonical worktree or project root path.
    pub worktree: PathBuf,
}

struct LockedSlot {
    index: u32,
    file: File,
    meta_path: PathBuf,
}

/// RAII guard owning one or more machine-wide run slots.
///
/// Dropping the guard removes its own sidecar metadata and releases every OS
/// file lock. If the process crashes or is terminated abruptly, the operating
/// system kernel closes the file descriptors and releases the locks
/// automatically.
pub struct SlotGuard {
    slots: Vec<LockedSlot>,
    holder_id: String,
}

impl SlotGuard {
    /// Return the zero-based indices of the held slots.
    pub fn slot_indices(&self) -> Vec<u32> {
        self.slots.iter().map(|s| s.index).collect()
    }

    /// Return the number of held slots.
    pub fn weight(&self) -> u32 {
        self.slots.len() as u32
    }
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        for slot in self.slots.drain(..) {
            if read_holder_meta(&slot.meta_path)
                .is_some_and(|existing| existing.holder_id == self.holder_id)
            {
                remove_file_best_effort(&slot.meta_path);
            }
            let _ = slot.file.unlock();
            drop(slot.file);
        }
    }
}

/// RAII guard for a FIFO waiter lock file under `<slots_dir>/waiters/`.
pub(super) struct WaiterTicket {
    name: String,
    path: PathBuf,
    file: Option<File>,
}

impl WaiterTicket {
    fn create(waiters_dir: &Path) -> Result<Self> {
        fs::create_dir_all(waiters_dir)?;
        let now_nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let pid = std::process::id();

        for _ in 0..32 {
            let seq = WAITER_SEQ.fetch_add(1, Ordering::Relaxed);
            let suffix = generate_unique_id();
            let name = format!("w-{now_nanos:020}-{pid}-{seq:06}-{suffix}.lock");
            let path = waiters_dir.join(&name);
            match OpenOptions::new()
                .create_new(true)
                .read(true)
                .write(true)
                .open(&path)
            {
                Ok(file) => {
                    file.lock()?;
                    return Ok(Self {
                        name,
                        path,
                        file: Some(file),
                    });
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(BivvyError::Io(err)),
            }
        }

        Err(BivvyError::Io(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!(
                "failed to create unique waiter lock in {}",
                waiters_dir.display()
            ),
        )))
    }

    fn release(mut self) {
        self.cleanup();
    }

    fn cleanup(&mut self) {
        if let Some(file) = self.file.take() {
            #[cfg(unix)]
            {
                remove_file_best_effort(&self.path);
                let _ = file.unlock();
                drop(file);
            }
            #[cfg(not(unix))]
            {
                let _ = file.unlock();
                drop(file);
                remove_file_best_effort(&self.path);
            }
        }
    }
}

impl Drop for WaiterTicket {
    fn drop(&mut self) {
        self.cleanup();
    }
}

pub(super) enum TryClaimOutcome {
    Acquired(SlotGuard),
    Busy {
        available: u32,
        holders: Vec<SlotHolderInfo>,
        queued_ahead: usize,
    },
}

pub(super) fn generate_unique_id() -> String {
    let mut buf = [0u8; 8];
    if random_bytes(&mut buf).is_ok() {
        hex::encode(buf)
    } else {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        format!("{:x}-{:x}", std::process::id(), nanos)
    }
}

pub(super) fn try_claim_slots(
    slots_dir: &Path,
    budget: u32,
    weight: u32,
    holder: &SlotHolderInfo,
    waiter: &mut Option<WaiterTicket>,
    register_waiter_if_busy: bool,
) -> Result<TryClaimOutcome> {
    fs::create_dir_all(slots_dir)?;
    let waiters_dir = slots_dir.join("waiters");
    fs::create_dir_all(&waiters_dir)?;

    let _acquire_lock = FileLock::lock_exclusive(&slots_dir.join("acquire.lock"))?;

    let queued_ahead =
        count_live_waiters_ahead(&waiters_dir, waiter.as_ref().map(|w| w.name.as_str()));

    let mut claimed: Vec<LockedSlot> = Vec::with_capacity(weight as usize);
    let mut free_count: u32 = 0;
    let mut holders_by_id: BTreeMap<String, SlotHolderInfo> = BTreeMap::new();

    for index in 0..budget {
        let lock_path = slot_lock_path(slots_dir, index);
        let meta_path = slot_meta_path(slots_dir, index);
        let file = match OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
        {
            Ok(f) => f,
            Err(err) => {
                release_provisional(&mut claimed);
                return Err(BivvyError::Io(err));
            }
        };

        match file.try_lock() {
            Ok(()) => {
                free_count += 1;
                if queued_ahead == 0 && (claimed.len() as u32) < weight {
                    claimed.push(LockedSlot {
                        index,
                        file,
                        meta_path,
                    });
                } else {
                    if meta_path.exists() {
                        remove_file_best_effort(&meta_path);
                    }
                    let _ = file.unlock();
                    drop(file);
                }
            }
            Err(TryLockError::WouldBlock) => {
                if let Some(info) = read_holder_meta(&meta_path) {
                    holders_by_id.entry(info.holder_id.clone()).or_insert(info);
                }
            }
            Err(TryLockError::Error(err)) => {
                release_provisional(&mut claimed);
                return Err(BivvyError::Io(err));
            }
        }
    }

    if queued_ahead == 0 && (claimed.len() as u32) == weight {
        let meta_bytes = serde_json::to_vec_pretty(holder)
            .map_err(|e| anyhow::anyhow!("failed to serialize run slot metadata: {e}"))?;
        let mut written_metas: Vec<PathBuf> = Vec::with_capacity(claimed.len());
        for slot in &claimed {
            if let Err(err) = write_atomic(&slot.meta_path, &meta_bytes) {
                for path in &written_metas {
                    remove_file_best_effort(path);
                }
                release_provisional(&mut claimed);
                return Err(BivvyError::Io(err));
            }
            written_metas.push(slot.meta_path.clone());
        }

        if let Some(ticket) = waiter.take() {
            ticket.release();
        }

        return Ok(TryClaimOutcome::Acquired(SlotGuard {
            slots: claimed,
            holder_id: holder.holder_id.clone(),
        }));
    }

    release_provisional(&mut claimed);

    if register_waiter_if_busy && waiter.is_none() {
        *waiter = Some(WaiterTicket::create(&waiters_dir)?);
    }

    Ok(TryClaimOutcome::Busy {
        available: free_count,
        holders: holders_by_id.into_values().collect(),
        queued_ahead,
    })
}

/// Inspect active slots in `slots_dir` across `0..budget`.
///
/// Returns each locked slot index alongside its holder metadata if readable.
pub fn inspect_active_slots(
    slots_dir: &Path,
    budget: u32,
) -> Result<Vec<(u32, Option<SlotHolderInfo>)>> {
    let mut active = Vec::new();
    for index in 0..budget {
        let lock_path = slot_lock_path(slots_dir, index);
        let meta_path = slot_meta_path(slots_dir, index);
        let file = match File::open(&lock_path) {
            Ok(f) => f,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => return Err(BivvyError::Io(err)),
        };

        match file.try_lock_shared() {
            Ok(()) => {
                let _ = file.unlock();
            }
            Err(TryLockError::WouldBlock) => {
                active.push((index, read_holder_meta(&meta_path)));
            }
            Err(TryLockError::Error(err)) => return Err(BivvyError::Io(err)),
        }
    }
    Ok(active)
}

fn count_live_waiters_ahead(waiters_dir: &Path, own_name: Option<&str>) -> usize {
    let Ok(entries) = fs::read_dir(waiters_dir) else {
        return 0;
    };

    let mut names: Vec<String> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            if name.starts_with("w-") && name.ends_with(".lock") {
                Some(name)
            } else {
                None
            }
        })
        .collect();
    names.sort();

    let mut live_ahead = 0;
    for name in names {
        if own_name == Some(name.as_str()) {
            continue;
        }
        let path = waiters_dir.join(&name);
        let file = match OpenOptions::new().read(true).write(true).open(&path) {
            Ok(f) => f,
            Err(_) => continue,
        };
        match file.try_lock() {
            Ok(()) => {
                #[cfg(unix)]
                {
                    remove_file_best_effort(&path);
                    let _ = file.unlock();
                    drop(file);
                }
                #[cfg(not(unix))]
                {
                    let _ = file.unlock();
                    drop(file);
                    remove_file_best_effort(&path);
                }
            }
            Err(TryLockError::WouldBlock) => {
                let is_ahead = match own_name {
                    Some(mine) => name.as_str() < mine,
                    None => true,
                };
                if is_ahead {
                    live_ahead += 1;
                }
            }
            Err(TryLockError::Error(_)) => {}
        }
    }

    live_ahead
}

fn release_provisional(claimed: &mut Vec<LockedSlot>) {
    for slot in claimed.drain(..) {
        let _ = slot.file.unlock();
        drop(slot.file);
    }
}

fn slot_lock_path(slots_dir: &Path, index: u32) -> PathBuf {
    slots_dir.join(format!("slot-{index}.lock"))
}

fn slot_meta_path(slots_dir: &Path, index: u32) -> PathBuf {
    slots_dir.join(format!("slot-{index}.meta"))
}

fn read_holder_meta(path: &Path) -> Option<SlotHolderInfo> {
    let content = fs::read_to_string(path).ok()?;
    serde_json::from_str(&content).ok()
}

fn remove_file_best_effort(path: &Path) {
    if let Err(err) = fs::remove_file(path) {
        if err.kind() != std::io::ErrorKind::NotFound {
            tracing::debug!("Failed to remove {}: {err}", path.display());
        }
    }
}
