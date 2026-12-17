//! Platform resource probes for free disk space and system load average.

use std::io;
use std::path::{Path, PathBuf};

/// Abstraction over OS-level disk and load queries for testability.
pub trait ResourceProbe {
    /// Return available free bytes for unprivileged users on the filesystem containing `path`.
    fn free_disk_bytes(&self, path: &Path) -> io::Result<u64>;

    /// Return the 1-minute system load average.
    fn load_average_1m(&self) -> io::Result<f64>;
}

/// Live OS resource probe backed by platform syscalls.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemResourceProbe;

impl ResourceProbe for SystemResourceProbe {
    fn free_disk_bytes(&self, path: &Path) -> io::Result<u64> {
        free_disk_bytes(path)
    }

    fn load_average_1m(&self) -> io::Result<f64> {
        system_load_average()
    }
}

/// Query free disk space available to unprivileged users on the filesystem containing `path`.
pub fn free_disk_bytes(path: &Path) -> io::Result<u64> {
    let target = existing_ancestor(path);
    free_disk_bytes_platform(&target)
}

/// Query the 1-minute system load average.
pub fn system_load_average() -> io::Result<f64> {
    system_load_average_platform()
}

fn existing_ancestor(path: &Path) -> PathBuf {
    let mut current = path.to_path_buf();
    while !current.exists() {
        if !current.pop() {
            return PathBuf::from(".");
        }
    }
    if current.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        current
    }
}

#[cfg(unix)]
fn free_disk_bytes_platform(path: &Path) -> io::Result<u64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let c_path = CString::new(path.as_os_str().as_bytes()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("path '{}' contains an interior NUL byte", path.display()),
        )
    })?;

    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }

    let block_size = if stat.f_frsize > 0 {
        u128::from(stat.f_frsize)
    } else {
        u128::from(stat.f_bsize)
    };
    let available_blocks = u128::from(stat.f_bavail);
    let total_bytes = available_blocks.saturating_mul(block_size);
    Ok(u64::try_from(total_bytes).unwrap_or(u64::MAX))
}

#[cfg(windows)]
fn free_disk_bytes_platform(path: &Path) -> io::Result<u64> {
    use std::os::windows::ffi::OsStrExt;

    extern "system" {
        fn GetDiskFreeSpaceExW(
            lpDirectoryName: *const u16,
            lpFreeBytesAvailableToCaller: *mut u64,
            lpTotalNumberOfBytes: *mut u64,
            lpTotalNumberOfFreeBytes: *mut u64,
        ) -> i32;
    }

    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut free_available: u64 = 0;
    let mut total_bytes: u64 = 0;
    let mut total_free: u64 = 0;

    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free_available,
            &mut total_bytes,
            &mut total_free,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(free_available)
}

#[cfg(not(any(unix, windows)))]
fn free_disk_bytes_platform(_path: &Path) -> io::Result<u64> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "free disk space check is not supported on this platform",
    ))
}

#[cfg(unix)]
fn system_load_average_platform() -> io::Result<f64> {
    let mut load = [0.0f64; 1];
    let count = unsafe { libc::getloadavg(load.as_mut_ptr(), 1) };
    if count < 1 || !load[0].is_finite() || load[0] < 0.0 {
        return Err(io::Error::other(
            "failed to read 1-minute system load average",
        ));
    }
    Ok(load[0])
}

#[cfg(not(unix))]
fn system_load_average_platform() -> io::Result<f64> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "system load average check is not supported on this platform",
    ))
}
