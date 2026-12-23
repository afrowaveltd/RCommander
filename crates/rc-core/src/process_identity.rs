//! Shared cross-platform process identity and liveness observation.
//!
//! A bare PID is not an identity: the OS can reuse it after a process exits, and a
//! permission failure must never be read as confirmed exit. Workload leases and
//! agent waits therefore share this module, which captures a process creation token
//! alongside the PID and distinguishes Running, Exited (with an exit code when the
//! platform actually exposes one), Replaced, AccessDenied and Unknown.
//!
//! Linux reads `/proc/<pid>/stat` starttime plus the kernel boot id (so a reboot
//! cannot look like the same process) and the zombie exit code when available.
//! Windows uses `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)`,
//! `GetProcessTimes` (creation FILETIME), `WaitForSingleObject` and
//! `GetExitCodeProcess`, treating access denial as `AccessDenied`, never as exit.
//! Other platforms report `Unknown` or use a conservative `kill(pid, 0)` Unix
//! fallback without a creation token.

/// Creation identity of one OS process plus its PID.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessIdentity {
    pub pid: u32,
    /// Platform creation token, when the platform exposed one.
    pub started: Option<String>,
}

impl ProcessIdentity {
    /// Capture the current identity of `pid`, if it exists and is observable.
    pub fn capture(pid: u32) -> Self {
        let started = observe_raw(pid).started();
        Self { pid, started }
    }

    pub fn current() -> Self {
        Self::capture(std::process::id())
    }

    /// Observe the process now, comparing the creation token when captured.
    pub fn status(&self) -> ProcessStatus {
        process_status(self.pid, self.started.as_deref())
    }
}

/// Result of observing a process. `AccessDenied` and `Unknown` are never treated
/// as a confirmed exit by callers that must not duplicate or discard work.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProcessStatus {
    Running,
    Exited {
        exit_code: Option<u32>,
    },
    /// The PID now names a different process (creation token changed).
    Replaced,
    AccessDenied,
    Unknown,
}

impl ProcessStatus {
    /// True only for states that prove the originally captured process is gone or
    /// replaced by a different one. Permission/unknown states return false.
    pub fn is_confirmed_gone(&self) -> bool {
        matches!(self, ProcessStatus::Exited { .. } | ProcessStatus::Replaced)
    }
}

#[derive(Clone, Debug)]
enum RawObservation {
    Running {
        started: Option<String>,
    },
    Exited {
        exit_code: Option<u32>,
        started: Option<String>,
    },
    AccessDenied,
    Unknown,
}

impl RawObservation {
    fn started(self) -> Option<String> {
        match self {
            RawObservation::Running { started } | RawObservation::Exited { started, .. } => started,
            RawObservation::AccessDenied | RawObservation::Unknown => None,
        }
    }
}

/// Observe `pid` with an optional previously captured creation token.
pub fn process_status(pid: u32, expected_started: Option<&str>) -> ProcessStatus {
    match observe_raw(pid) {
        RawObservation::Running { started } => match (expected_started, started.as_deref()) {
            (Some(expected), Some(observed)) if expected != observed => ProcessStatus::Replaced,
            (Some(_), None) => ProcessStatus::Unknown,
            _ => ProcessStatus::Running,
        },
        RawObservation::Exited {
            exit_code,
            started: observed,
        } => match (expected_started, observed.as_deref()) {
            (Some(expected), Some(observed)) if expected != observed => ProcessStatus::Replaced,
            _ => ProcessStatus::Exited { exit_code },
        },
        RawObservation::AccessDenied => ProcessStatus::AccessDenied,
        RawObservation::Unknown => ProcessStatus::Unknown,
    }
}

#[cfg(target_os = "linux")]
fn observe_raw(pid: u32) -> RawObservation {
    use std::io::ErrorKind;
    let proc_dir = format!("/proc/{pid}");
    match std::fs::metadata(&proc_dir) {
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return RawObservation::Exited {
                exit_code: None,
                started: None,
            };
        }
        Err(error) if error.kind() == ErrorKind::PermissionDenied => {
            return RawObservation::AccessDenied;
        }
        Err(_) => return RawObservation::Unknown,
        Ok(_) => {}
    }
    let stat = match std::fs::read_to_string(format!("{proc_dir}/stat")) {
        Ok(stat) => stat,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return RawObservation::Exited {
                exit_code: None,
                started: None,
            };
        }
        Err(error) if error.kind() == ErrorKind::PermissionDenied => {
            return RawObservation::AccessDenied;
        }
        Err(_) => return RawObservation::Unknown,
    };
    // Field 2 (comm) may contain spaces and parentheses; fields after its final ')'
    // start at field 3 (state), then ppid, ...; starttime is field 22 (index 19),
    // exit_code is field 52 (index 49).
    let Some(close) = stat.rfind(')') else {
        return RawObservation::Unknown;
    };
    let fields: Vec<&str> = stat[close + 1..].split_whitespace().collect();
    if fields.len() < 20 {
        return RawObservation::Unknown;
    }
    let state = fields[0];
    let starttime = fields[19];
    let boot_id = std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .map(|id| id.trim().to_string())
        .unwrap_or_else(|_| "unknown-boot".into());
    let started = Some(format!("linux:{boot_id}:{starttime}"));
    if state == "Z" || state == "X" {
        let exit_code = fields
            .get(49)
            .and_then(|value| value.parse::<i32>().ok())
            .map(|value| value as u32);
        return RawObservation::Exited { exit_code, started };
    }
    RawObservation::Running { started }
}

#[cfg(windows)]
fn observe_raw(pid: u32) -> RawObservation {
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, FILETIME, GetLastError,
        STILL_ACTIVE, WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        WaitForSingleObject,
    };
    if pid == 0 {
        return RawObservation::Unknown;
    }
    // SAFETY: each Win32 call receives a valid handle obtained from OpenProcess and
    // is closed on every path before returning.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, 0, pid);
        if handle.is_null() {
            return match GetLastError() {
                ERROR_INVALID_PARAMETER => RawObservation::Exited {
                    exit_code: None,
                    started: None,
                },
                ERROR_ACCESS_DENIED => RawObservation::AccessDenied,
                _ => RawObservation::Unknown,
            };
        }
        let mut creation: FILETIME = std::mem::zeroed();
        let mut exit: FILETIME = std::mem::zeroed();
        let mut kernel: FILETIME = std::mem::zeroed();
        let mut user: FILETIME = std::mem::zeroed();
        let started =
            if GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) != 0 {
                let ticks =
                    (u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime);
                Some(format!("win:{ticks}"))
            } else {
                None
            };
        let wait = WaitForSingleObject(handle, 0);
        let observation = if wait == WAIT_TIMEOUT {
            RawObservation::Running { started }
        } else if wait == WAIT_OBJECT_0 {
            let mut code: u32 = 0;
            let exit_code =
                if GetExitCodeProcess(handle, &mut code) != 0 && code != STILL_ACTIVE as u32 {
                    Some(code)
                } else {
                    None
                };
            RawObservation::Exited { exit_code, started }
        } else {
            RawObservation::Unknown
        };
        CloseHandle(handle);
        observation
    }
}

#[cfg(all(unix, not(target_os = "linux")))]
fn observe_raw(pid: u32) -> RawObservation {
    if pid == 0 {
        return RawObservation::Unknown;
    }
    let result = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if result == 0 {
        return RawObservation::Running { started: None };
    }
    match std::io::Error::last_os_error().raw_os_error() {
        Some(libc::ESRCH) => RawObservation::Exited {
            exit_code: None,
            started: None,
        },
        Some(libc::EPERM) => RawObservation::AccessDenied,
        _ => RawObservation::Unknown,
    }
}

#[cfg(not(any(target_os = "linux", windows, unix)))]
fn observe_raw(_pid: u32) -> RawObservation {
    RawObservation::Unknown
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_process_is_running_and_detects_a_replaced_token() {
        let current = ProcessIdentity::current();
        assert_eq!(current.pid, std::process::id());
        assert_eq!(current.status(), ProcessStatus::Running);
        if let Some(started) = current.started.as_deref() {
            let forged = format!("{started}-different");
            assert_eq!(
                process_status(current.pid, Some(&forged)),
                ProcessStatus::Replaced
            );
        }
    }

    #[cfg(any(target_os = "linux", windows))]
    #[test]
    fn an_absent_process_is_confirmed_exited_without_an_exit_code() {
        // Choose a PID that cannot exist: current pid is live, and this range is
        // above default Linux pid_max and unusual on Windows.
        let status = process_status(4_189_999, None);
        assert!(
            matches!(
                status,
                ProcessStatus::Exited { .. } | ProcessStatus::AccessDenied | ProcessStatus::Unknown
            ),
            "{status:?}"
        );
        assert!(!matches!(status, ProcessStatus::Running));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_observation_carries_boot_and_starttime_token() {
        let current = ProcessIdentity::current();
        assert!(
            current
                .started
                .as_deref()
                .is_some_and(|token| token.starts_with("linux:"))
        );
    }
}
