//! Tells a project folder apart from an earlier folder at the same path.

use std::fs::Metadata;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

/// One particular folder on disk, not only its path.
///
/// A folder is recognized by its inode and creation time, and on Windows by its creation
/// time alone. The device number only counts for a folder without a creation time, because
/// it can change when the computer restarts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeInstance {
    path: PathBuf,
    id: String,
    created: Option<SystemTime>,
}

impl WorktreeInstance {
    /// Identify the folder that is at `path` now.
    ///
    /// # Errors
    ///
    /// Returns an error if the folder does not exist or cannot be read.
    pub fn identify(path: &Path) -> io::Result<Self> {
        let path = path.canonicalize()?;
        let metadata = path.metadata()?;
        let id = instance_id(device_and_inode(&metadata), created_nanos(&metadata));
        Ok(Self {
            path,
            id,
            created: metadata.created().ok(),
        })
    }

    /// Return the folder's resolved path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Return a hash that differs for a folder created later at the same path.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Return whether this folder was already there at `time`. A folder whose creation
    /// time is not known counts as there.
    pub fn existed_at(&self, time: SystemTime) -> bool {
        self.created.is_none_or(|created| created <= time)
    }
}

struct DeviceAndInode {
    device: u64,
    inode: u64,
}

#[cfg(unix)]
fn device_and_inode(metadata: &Metadata) -> Option<DeviceAndInode> {
    use std::os::unix::fs::MetadataExt;

    Some(DeviceAndInode {
        device: metadata.dev(),
        inode: metadata.ino(),
    })
}

#[cfg(not(unix))]
fn device_and_inode(_metadata: &Metadata) -> Option<DeviceAndInode> {
    None
}

fn created_nanos(metadata: &Metadata) -> Option<u128> {
    let created = metadata.created().ok()?;
    let since_epoch = created.duration_since(UNIX_EPOCH).ok()?;
    Some(since_epoch.as_nanos())
}

fn instance_id(location: Option<DeviceAndInode>, created_nanos: Option<u128>) -> String {
    let (device, inode) = location
        .map(|location| (location.device, location.inode))
        .unzip();
    let device = device.filter(|_| created_nanos.is_none());
    let mut hasher = Sha256::new();
    hash_part(&mut hasher, device.map(u128::from));
    hash_part(&mut hasher, inode.map(u128::from));
    hash_part(&mut hasher, created_nanos);
    hex::encode(hasher.finalize())
}

fn hash_part(hasher: &mut Sha256, part: Option<u128>) {
    hasher.update([u8::from(part.is_some())]);
    hasher.update(part.unwrap_or_default().to_le_bytes());
}

#[cfg(test)]
pub(super) mod test_support {
    use std::fs;
    use std::path::Path;

    pub(in crate::state) fn replace_folder(folder: &Path, old_folder_destination: &Path) {
        fs::rename(folder, old_folder_destination).unwrap();
        fs::create_dir(folder).unwrap();
        #[cfg(windows)]
        set_created_an_hour_from_now(folder);
    }

    #[cfg(windows)]
    fn set_created_an_hour_from_now(folder: &Path) {
        use std::os::windows::fs::{FileTimesExt, OpenOptionsExt};
        use std::time::{Duration, SystemTime};

        const FILE_WRITE_ATTRIBUTES: u32 = 0x0100;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;

        let created = SystemTime::now() + Duration::from_secs(3600);
        fs::OpenOptions::new()
            .access_mode(FILE_WRITE_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(folder)
            .unwrap()
            .set_times(fs::FileTimes::new().set_created(created))
            .unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::replace_folder;
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn same_folder_keeps_its_id_when_its_contents_change() {
        let temp = TempDir::new().unwrap();
        let before = WorktreeInstance::identify(temp.path()).unwrap();
        fs::write(temp.path().join("new.txt"), "content").unwrap();
        fs::create_dir(temp.path().join("nested")).unwrap();

        let after = WorktreeInstance::identify(temp.path()).unwrap();

        assert_eq!(before, after);
        assert_eq!(before.id().len(), 64);
        assert_eq!(before.path(), temp.path().canonicalize().unwrap());
    }

    #[test]
    fn another_folder_at_the_same_path_has_another_id() {
        let temp = TempDir::new().unwrap();
        let folder = temp.path().join("worktree");
        fs::create_dir(&folder).unwrap();
        let old = WorktreeInstance::identify(&folder).unwrap();
        replace_folder(&folder, &temp.path().join("moved-away"));

        let new = WorktreeInstance::identify(&folder).unwrap();

        assert_eq!(old.path(), new.path());
        assert_ne!(old.id(), new.id());
    }

    #[test]
    fn folder_existed_only_since_it_was_created() {
        let temp = TempDir::new().unwrap();
        let mut folder = WorktreeInstance::identify(temp.path()).unwrap();
        let hour = std::time::Duration::from_secs(3600);
        let created = SystemTime::now() - hour;

        folder.created = Some(created);
        assert!(folder.existed_at(created));
        assert!(folder.existed_at(created + hour));
        assert!(!folder.existed_at(created - hour));

        folder.created = None;
        assert!(folder.existed_at(created - hour));
    }

    #[test]
    fn missing_folder_is_not_found() {
        let temp = TempDir::new().unwrap();

        let error = WorktreeInstance::identify(&temp.path().join("missing")).unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }

    fn at(device: u64, inode: u64) -> Option<DeviceAndInode> {
        Some(DeviceAndInode { device, inode })
    }

    #[test]
    fn another_device_number_keeps_the_id_of_a_folder_with_a_creation_time() {
        let original = instance_id(at(1, 7), Some(100));

        assert_eq!(original.len(), 64);
        assert_eq!(original, instance_id(at(2, 7), Some(100)));
    }

    #[test]
    fn inode_and_creation_time_each_change_the_id() {
        let original = instance_id(at(1, 7), Some(100));

        assert_eq!(original, instance_id(at(1, 7), Some(100)));
        assert_ne!(original, instance_id(at(1, 8), Some(100)));
        assert_ne!(original, instance_id(at(1, 7), Some(200)));
        assert_ne!(original, instance_id(at(1, 7), None));
    }

    #[test]
    fn device_and_inode_are_enough_without_a_creation_time() {
        let original = instance_id(at(1, 7), None);

        assert_eq!(original.len(), 64);
        assert_eq!(original, instance_id(at(1, 7), None));
        assert_ne!(original, instance_id(at(1, 8), None));
        assert_ne!(original, instance_id(at(2, 7), None));
    }

    #[test]
    fn creation_time_is_enough_without_a_device_and_inode() {
        let original = instance_id(None, Some(100));

        assert_eq!(original.len(), 64);
        assert_eq!(original, instance_id(None, Some(100)));
        assert_ne!(original, instance_id(None, Some(200)));
    }
}
