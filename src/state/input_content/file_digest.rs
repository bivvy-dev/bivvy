//! Hashes what single files hold.

use std::collections::HashMap;
use std::fs::{self, File, Metadata};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::state::hashing::{hash_bytes, hash_field};

const READ_BUFFER_BYTES: usize = 64 * 1024;

/// Hashes files without leaving the project folder through a symbolic link.
pub(super) struct ProjectFileHasher<'a> {
    root: &'a Path,
    canonical_root: PathBuf,
    linked_folders: HashMap<PathBuf, bool>,
}

impl<'a> ProjectFileHasher<'a> {
    pub(super) fn new(root: &'a Path) -> Result<Self, String> {
        let canonical_root = root
            .canonicalize()
            .map_err(|err| format!("could not open the project folder: {err}"))?;
        Ok(Self {
            root,
            canonical_root,
            linked_folders: HashMap::new(),
        })
    }

    /// Hash the file at `location`, or return `None` when no file is there.
    pub(super) fn hash(&mut self, label: &str, location: &Path) -> Result<Option<String>, String> {
        if location
            .parent()
            .is_some_and(|folder| self.is_reached_through_link(folder))
        {
            return Ok(None);
        }
        let Some(metadata) =
            existing(fs::symlink_metadata(location)).map_err(|err| read_error(label, &err))?
        else {
            return Ok(None);
        };
        if metadata.is_symlink() {
            self.hash_link(location)
                .map(Some)
                .map_err(|err| read_error(label, &err))
        } else if metadata.is_dir() {
            Ok(None)
        } else {
            hash_regular_file(label, location, &metadata)
        }
    }

    fn is_reached_through_link(&mut self, folder: &Path) -> bool {
        if folder == self.root || !folder.starts_with(self.root) {
            return false;
        }
        if let Some(known) = self.linked_folders.get(folder) {
            return *known;
        }
        let is_link = fs::symlink_metadata(folder).is_ok_and(|metadata| metadata.is_symlink());
        let reached = is_link
            || folder
                .parent()
                .is_some_and(|parent| self.is_reached_through_link(parent));
        self.linked_folders.insert(folder.to_path_buf(), reached);
        reached
    }

    fn hash_link(&self, location: &Path) -> std::io::Result<String> {
        let mut hasher = Sha256::new();
        let target = fs::read_link(location)?;
        hash_bytes(&mut hasher, b"link", target.as_os_str().as_encoded_bytes());
        if let Some(resolved) = link_target(location)? {
            if resolved.starts_with(&self.canonical_root) && resolved.is_file() {
                let metadata = fs::metadata(&resolved)?;
                hash_content(&mut hasher, &resolved, &metadata)?;
            }
        }
        Ok(hex::encode(hasher.finalize()))
    }
}

/// Resolve the link at `location`, or return `None` when its target does not exist.
pub(super) fn link_target(location: &Path) -> std::io::Result<Option<PathBuf>> {
    match location.canonicalize() {
        Ok(target) => Ok(Some(target)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

/// Hash a file outside the project, or return `None` when no file is there.
pub(super) fn hash_outside_file(label: &str, location: &Path) -> Result<Option<String>, String> {
    let Some(metadata) = existing(fs::metadata(location)).map_err(|err| read_error(label, &err))?
    else {
        return Ok(None);
    };
    if metadata.is_dir() {
        return Err(format!(
            "input file '{label}' is a folder outside the project; name each outside file exactly"
        ));
    }
    hash_regular_file(label, location, &metadata)
}

/// Hash the commit a submodule that is not checked out is recorded at.
pub(super) fn hash_submodule_commit(commit: &str) -> String {
    let mut hasher = Sha256::new();
    hash_field(&mut hasher, b"submodule", Some(commit));
    hex::encode(hasher.finalize())
}

/// Turn "nothing is there" into `None` and keep every other error.
pub(super) fn existing(metadata: std::io::Result<Metadata>) -> std::io::Result<Option<Metadata>> {
    match metadata {
        Ok(metadata) => Ok(Some(metadata)),
        Err(err) if matches!(err.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            Ok(None)
        }
        Err(err) => Err(err),
    }
}

pub(super) fn read_error(label: &str, err: &std::io::Error) -> String {
    format!("could not read input file '{label}': {err}")
}

fn hash_regular_file(
    label: &str,
    location: &Path,
    metadata: &Metadata,
) -> Result<Option<String>, String> {
    if !metadata.is_file() {
        return Err(format!(
            "could not read input file '{label}': it is not a regular file"
        ));
    }
    let mut hasher = Sha256::new();
    match hash_content(&mut hasher, location, metadata) {
        Ok(()) => Ok(Some(hex::encode(hasher.finalize()))),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(read_error(label, &err)),
    }
}

fn hash_content(hasher: &mut Sha256, location: &Path, metadata: &Metadata) -> std::io::Result<()> {
    let mut content = Sha256::new();
    let mut file = File::open(location)?;
    let mut buffer = vec![0; READ_BUFFER_BYTES];
    loop {
        match file.read(&mut buffer)? {
            0 => break,
            count => content.update(&buffer[..count]),
        }
    }
    let kind = if is_executable(metadata) {
        "executable"
    } else {
        "file"
    };
    hash_field(hasher, b"kind", Some(kind));
    hash_bytes(hasher, b"content", &content.finalize());
    Ok(())
}

#[cfg(unix)]
fn is_executable(metadata: &Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_metadata: &Metadata) -> bool {
    false
}
