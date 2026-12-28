use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::sys::{random_bytes, sync_folder, write_atomic, FileLock};

use super::super::fingerprint::Fingerprint;
use super::{LastRun, StepRecord};

const FORMAT_VERSION: u64 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct SavedResults {
    version: u64,
    #[serde(default)]
    pub(super) sequence: u64,
    #[serde(default)]
    pub(super) steps: BTreeMap<String, BTreeMap<Fingerprint, StepRecord>>,
    #[serde(default)]
    pub(super) last_runs: BTreeMap<String, BTreeMap<String, LastRun>>,
}

impl Default for SavedResults {
    fn default() -> Self {
        Self {
            version: FORMAT_VERSION,
            sequence: 0,
            steps: BTreeMap::new(),
            last_runs: BTreeMap::new(),
        }
    }
}

enum FileContent {
    Missing,
    Results(SavedResults),
    NewerVersion,
    Unreadable,
}

pub(super) fn read_or_empty(path: &Path) -> SavedResults {
    read(path).unwrap_or_else(|error| {
        tracing::warn!(
            "Ignoring recorded step results in {}: {error}",
            path.display()
        );
        SavedResults::default()
    })
}

pub(super) fn read(path: &Path) -> io::Result<SavedResults> {
    let (file, content) = open_current_version(path)?;
    Ok(match content {
        FileContent::Results(results) => results,
        FileContent::Missing => SavedResults::default(),
        FileContent::Unreadable | FileContent::NewerVersion => {
            tracing::warn!(
                "Ignoring recorded step results in {}, which can't be understood",
                file.display()
            );
            SavedResults::default()
        }
    })
}

pub(super) fn update<T>(
    path: &Path,
    change: impl FnOnce(&mut SavedResults) -> io::Result<T>,
) -> io::Result<(SavedResults, T)> {
    let _lock = FileLock::lock_exclusive(&path.with_extension("lock"))?;
    let (file, content) = open_current_version(path)?;
    let mut results = match content {
        FileContent::Results(results) => results,
        FileContent::Missing => SavedResults::default(),
        FileContent::Unreadable | FileContent::NewerVersion => {
            set_aside(&file)?;
            SavedResults::default()
        }
    };

    let value = change(&mut results)?;
    write_atomic(&file, &serde_json::to_vec_pretty(&results)?)?;
    if let Some(folder) = file.parent() {
        if let Err(error) = sync_folder(folder) {
            tracing::warn!(
                "Saved step results to {}, but a power loss could undo it: {error}",
                file.display()
            );
        }
    }
    Ok((results, value))
}

fn open_current_version(path: &Path) -> io::Result<(PathBuf, FileContent)> {
    match read_content(path)? {
        FileContent::NewerVersion => {
            let own_file = path.with_extension(format!("v{FORMAT_VERSION}.json"));
            let content = read_content(&own_file)?;
            Ok((own_file, content))
        }
        content => Ok((path.to_path_buf(), content)),
    }
}

fn read_content(path: &Path) -> io::Result<FileContent> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(FileContent::Missing),
        Err(error) => return Err(error),
    };
    Ok(parse(&bytes))
}

fn parse(bytes: &[u8]) -> FileContent {
    let Ok(value) = serde_json::from_slice::<Value>(bytes) else {
        return FileContent::Unreadable;
    };
    match value.get("version").and_then(Value::as_u64) {
        Some(FORMAT_VERSION) => serde_json::from_value::<SavedResults>(value).map_or(
            FileContent::Unreadable,
            |mut results| {
                results.raise_sequence_to_stored_orders();
                FileContent::Results(results)
            },
        ),
        Some(version) if version > FORMAT_VERSION => FileContent::NewerVersion,
        _ => FileContent::Unreadable,
    }
}

fn set_aside(file: &Path) -> io::Result<()> {
    let mut suffix = [0u8; 8];
    random_bytes(&mut suffix)?;
    let destination = file.with_extension(format!("unreadable-{}.json", hex::encode(suffix)));
    fs::rename(file, &destination)?;
    tracing::warn!(
        "Moved step results that can't be understood to {}",
        destination.display()
    );
    Ok(())
}
