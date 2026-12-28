//! Keeps what was listed and hashed while reading a project folder.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

use super::file_digest::ProjectFileHasher;
use super::project_files::{FileList, ProjectFiles, ScanEnvironment};

/// A project folder whose files are listed once and hashed at most once each.
///
/// It keeps answering with what it read first, so it must be dropped as soon as
/// something may have changed the files.
pub(in crate::state) struct ProjectScan {
    pub(super) files: ProjectFiles,
    listed: OnceLock<FileList>,
    hashes: Mutex<HashMap<PathBuf, Option<String>>>,
}

impl ProjectScan {
    pub(in crate::state) fn open(root: &Path, scan: &ScanEnvironment) -> Result<Self, String> {
        Ok(Self {
            files: ProjectFiles::open(root, scan)?,
            listed: OnceLock::new(),
            hashes: Mutex::new(HashMap::new()),
        })
    }

    /// The project folder's path in its git repository, or `None` at the root or outside one.
    pub(in crate::state) fn subpath(&self) -> Option<&str> {
        self.files.subpath()
    }

    /// List every project file that is not ignored.
    pub(super) fn list(&self) -> Result<&FileList, String> {
        if let Some(listed) = self.listed.get() {
            return Ok(listed);
        }
        let listed = self.files.list()?;
        Ok(self.listed.get_or_init(|| listed))
    }

    /// Hash the file at `location`, or return `None` when no file is there.
    pub(super) fn hash(
        &self,
        hasher: &mut ProjectFileHasher<'_>,
        label: &str,
        location: &Path,
    ) -> Result<Option<String>, String> {
        if let Some(known) = self.hashes().get(location) {
            return Ok(known.clone());
        }
        let hash = hasher.hash(label, location)?;
        self.hashes().insert(location.to_path_buf(), hash.clone());
        Ok(hash)
    }

    fn hashes(&self) -> MutexGuard<'_, HashMap<PathBuf, Option<String>>> {
        self.hashes.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
