//! Small cross-platform advisory file lock used for short critical sections around a durable
//! store (never held for the lifetime of a user-facing operation).
//!
//! Unix uses `flock(LOCK_EX | LOCK_NB)`; Windows uses `LockFileEx` with
//! `LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY`. The lock is released by the OS when the
//! file handle closes or the process ends, so a crashed process never leaves an unreleasable OS
//! lock; durable operation markers record higher-level ownership separately.

use std::fs::{File, OpenOptions};
use std::io;
use std::path::Path;

/// A held exclusive advisory lock on an already-open lock file.
pub struct ExclusiveFileLock {
    file: File,
}

impl std::fmt::Debug for ExclusiveFileLock {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ExclusiveFileLock")
    }
}

impl ExclusiveFileLock {
    /// Try to take the exclusive lock without blocking.
    ///
    /// Returns `WouldBlock` when another process (or another handle in this process) currently
    /// holds the lock. A missing parent directory is created.
    pub fn try_acquire(path: &Path) -> io::Result<Self> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        lock_exclusive(&file)?;
        Ok(Self { file })
    }

    /// Poll for the lock for at most `timeout_ms`, sleeping `poll_ms` between attempts.
    pub fn acquire_with_timeout(path: &Path, timeout_ms: u64, poll_ms: u64) -> io::Result<Self> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
        loop {
            match Self::try_acquire(path) {
                Ok(lock) => return Ok(lock),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    if std::time::Instant::now() >= deadline {
                        return Err(error);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(poll_ms.max(1)));
                }
                Err(error) => return Err(error),
            }
        }
    }

    /// Underlying file, for lease metadata written while the lock is held.
    pub fn file(&self) -> &File {
        &self.file
    }
}

impl Drop for ExclusiveFileLock {
    fn drop(&mut self) {
        let _ = unlock_exclusive(&self.file);
    }
}

#[cfg(unix)]
fn lock_exclusive(file: &File) -> io::Result<()> {
    use std::os::unix::io::AsRawFd;
    // SAFETY: the descriptor is owned by `file` for the duration of the call.
    let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if result == 0 {
        Ok(())
    } else {
        let error = io::Error::last_os_error();
        if matches!(
            error.raw_os_error(),
            Some(code) if code == libc::EWOULDBLOCK || code == libc::EAGAIN
        ) {
            Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "lock is held by another process",
            ))
        } else {
            Err(error)
        }
    }
}

#[cfg(unix)]
fn unlock_exclusive(file: &File) -> io::Result<()> {
    use std::os::unix::io::AsRawFd;
    // SAFETY: the descriptor is owned by `file` for the duration of the call.
    let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(windows)]
fn lock_exclusive(file: &File) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{ERROR_LOCK_VIOLATION, GetLastError};
    use windows_sys::Win32::Storage::FileSystem::{
        LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, LockFileEx,
    };
    use windows_sys::Win32::System::IO::OVERLAPPED;
    let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
    // SAFETY: the handle is owned by `file` and `overlapped` is a valid writable structure.
    let ok = unsafe {
        LockFileEx(
            file.as_raw_handle(),
            LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
            0,
            u32::MAX,
            u32::MAX,
            &mut overlapped,
        )
    };
    if ok != 0 {
        Ok(())
    } else {
        // SAFETY: GetLastError reads the calling thread's last error, set by LockFileEx.
        let code = unsafe { GetLastError() };
        if code == ERROR_LOCK_VIOLATION {
            Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "lock is held by another process",
            ))
        } else {
            Err(io::Error::from_raw_os_error(code as i32))
        }
    }
}

#[cfg(windows)]
fn unlock_exclusive(file: &File) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::UnlockFileEx;
    use windows_sys::Win32::System::IO::OVERLAPPED;
    let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
    // SAFETY: the handle is owned by `file` and `overlapped` is a valid writable structure.
    let ok = unsafe { UnlockFileEx(file.as_raw_handle(), 0, u32::MAX, u32::MAX, &mut overlapped) };
    if ok != 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(any(unix, windows)))]
fn lock_exclusive(_file: &File) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "advisory locks are unsupported on this platform",
    ))
}

#[cfg(not(any(unix, windows)))]
fn unlock_exclusive(_file: &File) -> io::Result<()> {
    Ok(())
}

/// Current OS boot identifier, stable within one boot and different after reboot/hibernation
/// restore onto another OS. Linux reads the kernel boot id; Windows computes the boot time from
/// `GetTickCount64`; other platforms use a fallback marker.
pub fn boot_tag() -> String {
    #[cfg(target_os = "linux")]
    {
        if let Ok(value) = std::fs::read_to_string("/proc/sys/kernel/random/boot_id") {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return format!("linux:{trimmed}");
            }
        }
        format!(
            "portable-boot:{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_secs())
                .unwrap_or(0)
        )
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::SystemInformation::GetTickCount64;
        // SAFETY: GetTickCount64 has no preconditions and always returns the uptime in ms.
        let uptime_ms = unsafe { GetTickCount64() };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_secs())
            .unwrap_or(0);
        format!("windows-boot:{}", now.saturating_sub(uptime_ms / 1000))
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        format!(
            "portable-boot:{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_secs())
                .unwrap_or(0)
        )
    }
}

/// Best-effort host label for diagnostics and lease metadata (never used as an authorization
/// identity).
pub fn host_label() -> String {
    for key in ["COMPUTERNAME", "HOSTNAME"] {
        if let Ok(value) = std::env::var(key) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    "unknown-host".to_string()
}

/// Whether a PID belongs to a process that is still running, using the shared process identity
/// observer. Access denial/unknown is treated conservatively as alive so a permission boundary
/// never deletes another process's lease.
pub fn process_is_alive(pid: u32) -> bool {
    if pid == std::process::id() {
        return true;
    }
    !matches!(
        crate::process_identity::ProcessIdentity::capture(pid).status(),
        crate::process_identity::ProcessStatus::Exited { .. }
            | crate::process_identity::ProcessStatus::Replaced
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exclusive_lock_is_held_until_dropped_and_then_reacquired() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.lock");
        let first = ExclusiveFileLock::try_acquire(&path).unwrap();
        let second = ExclusiveFileLock::try_acquire(&path).unwrap_err();
        assert_eq!(second.kind(), io::ErrorKind::WouldBlock);
        drop(first);
        let again = ExclusiveFileLock::try_acquire(&path).unwrap();
        drop(again);
    }

    #[test]
    fn boot_tag_and_host_are_non_empty_and_current_process_is_alive() {
        assert!(!boot_tag().is_empty());
        assert!(!host_label().is_empty());
        assert!(process_is_alive(std::process::id()));
    }
}
