//! User-session working-set trimming and optional privileged memory list purge.

use serde::{Deserialize, Serialize};

#[cfg(not(windows))]
use crate::error::ActionError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MemoryReleaseMode {
    #[default]
    Standard,
    Deep,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct MemoryReleaseSettings {
    pub automatic: bool,
    pub mode: MemoryReleaseMode,
    pub threshold_percent: u8,
    pub interval_minutes: u32,
    pub skip_foreground: bool,
    pub exclusions: Vec<String>,
}

impl Default for MemoryReleaseSettings {
    fn default() -> Self {
        Self {
            automatic: false,
            mode: MemoryReleaseMode::Standard,
            threshold_percent: 80,
            interval_minutes: 15,
            skip_foreground: true,
            exclusions: Vec::new(),
        }
    }
}

impl MemoryReleaseSettings {
    pub fn sanitized(mut self) -> Self {
        self.threshold_percent = self.threshold_percent.clamp(50, 95);
        self.interval_minutes = self.interval_minutes.clamp(1, 240);
        let mut deduped: Vec<String> = Vec::with_capacity(self.exclusions.len());
        for path in self.exclusions {
            let trimmed = path.trim();
            if trimmed.is_empty() {
                continue;
            }
            let normalized = normalize_path(trimmed);
            if !deduped
                .iter()
                .any(|existing| normalize_path(existing) == normalized)
            {
                deduped.push(trimmed.to_owned());
            }
        }
        self.exclusions = deduped;
        self
    }
}

#[derive(Debug, Clone, Default)]
pub struct MemoryReleaseOptions {
    pub mode: MemoryReleaseMode,
    pub excluded_paths: Vec<String>,
    pub skip_foreground: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MemoryReleaseStatus {
    Completed,
    Busy,
    ElevationRequired,
    Unsupported,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct MemoryReleaseReport {
    pub status: MemoryReleaseStatus,
    pub mode: MemoryReleaseMode,
    pub via_service: bool,
    pub before_used_bytes: Option<u64>,
    pub after_used_bytes: Option<u64>,
    pub reduced_bytes: Option<u64>,
    pub before_standby_bytes: Option<u64>,
    pub after_standby_bytes: Option<u64>,
    pub standby_reduced_bytes: Option<u64>,
    pub trimmed_processes: u32,
    pub skipped_processes: u32,
    pub detail: Option<String>,
}

impl Default for MemoryReleaseReport {
    fn default() -> Self {
        Self {
            status: MemoryReleaseStatus::Failed,
            mode: MemoryReleaseMode::Standard,
            via_service: false,
            before_used_bytes: None,
            after_used_bytes: None,
            reduced_bytes: None,
            before_standby_bytes: None,
            after_standby_bytes: None,
            standby_reduced_bytes: None,
            trimmed_processes: 0,
            skipped_processes: 0,
            detail: None,
        }
    }
}

impl MemoryReleaseReport {
    pub fn status(mode: MemoryReleaseMode, status: MemoryReleaseStatus) -> Self {
        Self {
            status,
            mode,
            ..Default::default()
        }
    }
}

fn normalize_path(path: &str) -> String {
    path.strip_prefix(r"\\?\")
        .unwrap_or(path)
        .replace('/', r"\")
        .to_lowercase()
}

#[cfg(windows)]
mod native {
    use std::collections::HashSet;
    use std::sync::{Mutex, TryLockError};
    use std::time::{Duration, Instant};

    use windows::Win32::Foundation::{HANDLE, MAX_PATH};
    use windows::Win32::Security::{
        EqualSid, GetTokenInformation, PSID, TOKEN_QUERY, TOKEN_USER, TokenUser,
    };
    use windows::Win32::System::ProcessStatus::{
        EmptyWorkingSet, EnumProcesses, GetPerformanceInfo, PERFORMANCE_INFORMATION,
    };
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    use windows::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentProcessId, OpenProcess, OpenProcessToken, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA, QueryFullProcessImageNameW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    use windows::core::PWSTR;

    use super::{
        MemoryReleaseMode, MemoryReleaseOptions, MemoryReleaseReport, MemoryReleaseStatus,
        normalize_path,
    };
    use crate::error::ActionError;
    use crate::nt;
    use crate::privilege;
    use crate::util::OwnedHandle;

    static RELEASE_LOCK: Mutex<()> = Mutex::new(());

    #[derive(Clone, Copy)]
    struct MemorySample {
        used_bytes: u64,
        standby_bytes: Option<u64>,
    }

    fn read_memory_sample() -> Option<MemorySample> {
        let mut status = MEMORYSTATUSEX {
            dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        unsafe { GlobalMemoryStatusEx(&mut status) }.ok()?;
        let used_bytes = status.ullTotalPhys.saturating_sub(status.ullAvailPhys);

        let mut perf = PERFORMANCE_INFORMATION {
            cb: std::mem::size_of::<PERFORMANCE_INFORMATION>() as u32,
            ..Default::default()
        };
        let standby_bytes = if unsafe { GetPerformanceInfo(&mut perf, perf.cb) }.is_ok() {
            nt::query_standby_bytes(perf.PageSize as u64, status.ullTotalPhys)
        } else {
            None
        };
        Some(MemorySample {
            used_bytes,
            standby_bytes,
        })
    }

    fn observe_window(
        samples: usize,
        interval: Duration,
        wait_first: bool,
    ) -> Option<MemorySample> {
        let mut list = Vec::with_capacity(samples);
        for index in 0..samples {
            if wait_first || index > 0 {
                std::thread::sleep(interval);
            }
            if let Some(sample) = read_memory_sample() {
                list.push(sample);
            }
        }
        if list.is_empty() {
            return None;
        }
        list.sort_by_key(|s| s.used_bytes);
        let mid_used = list[list.len() / 2].used_bytes;
        let mut standbys: Vec<u64> = list.iter().filter_map(|s| s.standby_bytes).collect();
        standbys.sort_unstable();
        let mid_standby = (!standbys.is_empty()).then(|| standbys[standbys.len() / 2]);
        Some(MemorySample {
            used_bytes: mid_used,
            standby_bytes: mid_standby,
        })
    }

    fn token_user_sid(process: HANDLE) -> Option<Vec<u8>> {
        let mut token = HANDLE::default();
        unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) }.ok()?;
        let token = OwnedHandle(token);
        let mut needed = 0u32;
        let _ = unsafe { GetTokenInformation(token.0, TokenUser, None, 0, &mut needed) };
        if needed == 0 {
            return None;
        }
        let mut buf = vec![0u8; needed as usize];
        unsafe {
            GetTokenInformation(
                token.0,
                TokenUser,
                Some(buf.as_mut_ptr().cast()),
                needed,
                &mut needed,
            )
        }
        .ok()?;
        Some(buf)
    }

    fn same_user_sid(expected_buf: &[u8], other_buf: &[u8]) -> bool {
        if expected_buf.len() < std::mem::size_of::<TOKEN_USER>()
            || other_buf.len() < std::mem::size_of::<TOKEN_USER>()
        {
            return false;
        }
        let expected: &TOKEN_USER = unsafe { &*expected_buf.as_ptr().cast() };
        let other: &TOKEN_USER = unsafe { &*other_buf.as_ptr().cast() };
        let expected_sid: PSID = expected.User.Sid;
        let other_sid: PSID = other.User.Sid;
        unsafe { EqualSid(expected_sid, other_sid) }.is_ok()
    }

    fn process_image_path(process: HANDLE) -> Option<String> {
        let mut buf = vec![0u16; MAX_PATH as usize * 4];
        let mut len = buf.len() as u32;
        unsafe {
            QueryFullProcessImageNameW(
                process,
                PROCESS_NAME_WIN32,
                PWSTR(buf.as_mut_ptr()),
                &mut len,
            )
        }
        .ok()?;
        Some(String::from_utf16_lossy(&buf[..len as usize]))
    }

    fn foreground_image_path() -> Option<String> {
        let hwnd = unsafe { GetForegroundWindow() };
        if hwnd.0.is_null() {
            return None;
        }
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if pid == 0 {
            return None;
        }
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
        let handle = OwnedHandle(handle);
        process_image_path(handle.0).map(|p| normalize_path(&p))
    }

    fn enum_pids() -> Result<Vec<u32>, ActionError> {
        let mut cap = 1024usize;
        for _ in 0..5 {
            let mut pids = vec![0u32; cap];
            let mut bytes_returned = 0u32;
            unsafe {
                EnumProcesses(
                    pids.as_mut_ptr(),
                    (pids.len() * std::mem::size_of::<u32>()) as u32,
                    &mut bytes_returned,
                )
            }?;
            let count = bytes_returned as usize / std::mem::size_of::<u32>();
            if count < pids.len() {
                pids.truncate(count);
                return Ok(pids);
            }
            cap *= 2;
        }
        Err(ActionError::Failed)
    }

    pub fn trim_user_working_sets(
        excluded_paths: &[String],
        skip_foreground: bool,
    ) -> Result<(u32, u32), ActionError> {
        let foreground = skip_foreground.then(foreground_image_path).flatten();
        trim_pids(enum_pids()?, excluded_paths, foreground)
    }

    pub(super) fn trim_pids(
        pids: impl IntoIterator<Item = u32>,
        excluded_paths: &[String],
        foreground: Option<String>,
    ) -> Result<(u32, u32), ActionError> {
        let owner_sid =
            token_user_sid(unsafe { GetCurrentProcess() }).ok_or(ActionError::Failed)?;
        let mut excluded: HashSet<String> =
            excluded_paths.iter().map(|p| normalize_path(p)).collect();
        excluded.extend(foreground);

        let self_pid = unsafe { GetCurrentProcessId() };
        let started = Instant::now();
        let mut trimmed = 0u32;
        let mut skipped = 0u32;

        for pid in pids {
            if started.elapsed() > Duration::from_secs(10) {
                break;
            }
            if pid == 0 || pid == 4 || pid == self_pid {
                skipped += 1;
                continue;
            }
            let Ok(handle) = (unsafe {
                OpenProcess(
                    PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_QUOTA,
                    false,
                    pid,
                )
            }) else {
                skipped += 1;
                continue;
            };
            let process = OwnedHandle(handle);
            let Some(other_sid) = token_user_sid(process.0) else {
                skipped += 1;
                continue;
            };
            if !same_user_sid(&owner_sid, &other_sid) {
                skipped += 1;
                continue;
            }
            if !excluded.is_empty() {
                let Some(path) = process_image_path(process.0) else {
                    skipped += 1;
                    continue;
                };
                if excluded.contains(&normalize_path(&path)) {
                    skipped += 1;
                    continue;
                }
            }
            if unsafe { EmptyWorkingSet(process.0) }.is_ok() {
                trimmed += 1;
            } else {
                skipped += 1;
            }
        }
        Ok((trimmed, skipped))
    }

    pub fn purge_system_memory_lists() -> Result<(), ActionError> {
        let _ = privilege::enable_profile_single_process_privilege();
        let _ = privilege::enable_increase_quota_privilege();
        let _ = nt::set_system_memory_list_command(nt::MEMORY_EMPTY_WORKING_SETS);
        let _ = nt::set_system_memory_list_command(nt::MEMORY_FLUSH_MODIFIED_LIST);
        nt::set_system_memory_list_command(nt::MEMORY_PURGE_STANDBY_LIST).map_err(|status| {
            if status == nt::STATUS_PRIVILEGE_NOT_HELD || status == nt::STATUS_ACCESS_DENIED {
                ActionError::AccessDenied
            } else {
                ActionError::Os {
                    code: status as u32,
                }
            }
        })
    }

    pub fn execute_release<F>(options: &MemoryReleaseOptions, deep_runner: F) -> MemoryReleaseReport
    where
        F: FnOnce() -> Result<bool, ActionError>,
    {
        let _guard = match RELEASE_LOCK.try_lock() {
            Ok(guard) => guard,
            Err(TryLockError::WouldBlock) => {
                return MemoryReleaseReport::status(options.mode, MemoryReleaseStatus::Busy);
            }
            Err(TryLockError::Poisoned(err)) => err.into_inner(),
        };

        let before = observe_window(3, Duration::from_millis(80), false);
        let (trimmed, skipped) =
            match trim_user_working_sets(&options.excluded_paths, options.skip_foreground) {
                Ok(counts) => counts,
                Err(error) => {
                    return MemoryReleaseReport {
                        status: MemoryReleaseStatus::Failed,
                        mode: options.mode,
                        detail: Some(error.diagnostic().into_owned()),
                        ..Default::default()
                    };
                }
            };

        let mut via_service = false;
        let mut status = MemoryReleaseStatus::Completed;
        let mut detail = None;

        if options.mode == MemoryReleaseMode::Deep {
            match deep_runner() {
                Ok(used_service) => {
                    via_service = used_service;
                }
                Err(ActionError::AccessDenied) => {
                    status = MemoryReleaseStatus::ElevationRequired;
                    detail = Some(ActionError::AccessDenied.diagnostic().into_owned());
                }
                Err(error) => {
                    status = MemoryReleaseStatus::Failed;
                    detail = Some(error.diagnostic().into_owned());
                }
            }
        }

        let after = observe_window(3, Duration::from_millis(350), true);
        let before_used_bytes = before.map(|s| s.used_bytes);
        let after_used_bytes = after.map(|s| s.used_bytes);
        let reduced_bytes = before_used_bytes
            .zip(after_used_bytes)
            .map(|(b, a)| b.saturating_sub(a));
        let before_standby_bytes = before.and_then(|s| s.standby_bytes);
        let after_standby_bytes = after.and_then(|s| s.standby_bytes);
        let standby_reduced_bytes = before_standby_bytes
            .zip(after_standby_bytes)
            .map(|(b, a)| b.saturating_sub(a));

        MemoryReleaseReport {
            status,
            mode: options.mode,
            via_service,
            before_used_bytes,
            after_used_bytes,
            reduced_bytes,
            before_standby_bytes,
            after_standby_bytes,
            standby_reduced_bytes,
            trimmed_processes: trimmed,
            skipped_processes: skipped,
            detail,
        }
    }
}

#[cfg(windows)]
pub use native::{execute_release, purge_system_memory_lists, trim_user_working_sets};

#[cfg(not(windows))]
pub fn purge_system_memory_lists() -> Result<(), ActionError> {
    Err(ActionError::UnsupportedPlatform)
}

#[cfg(not(windows))]
pub fn execute_release<F>(options: &MemoryReleaseOptions, _deep_runner: F) -> MemoryReleaseReport
where
    F: FnOnce() -> Result<bool, ActionError>,
{
    MemoryReleaseReport::status(options.mode, MemoryReleaseStatus::Unsupported)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_sanitize_clamps_and_deduplicates_paths() {
        let settings = MemoryReleaseSettings {
            automatic: true,
            mode: MemoryReleaseMode::Deep,
            threshold_percent: 10,
            interval_minutes: 0,
            skip_foreground: false,
            exclusions: vec![
                "  C:/Windows/explorer.exe ".into(),
                "".into(),
                r"\\?\c:\windows\EXPLORER.EXE".into(),
                r"D:\Apps\test.exe".into(),
            ],
        }
        .sanitized();
        assert_eq!(settings.threshold_percent, 50);
        assert_eq!(settings.interval_minutes, 1);
        assert_eq!(settings.exclusions.len(), 2);
    }

    #[cfg(windows)]
    #[test]
    fn trimming_only_the_owned_child_honours_self_exclusions_and_foreground() {
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};

        let exe = std::env::current_exe().unwrap();
        let mut child = Command::new(&exe)
            .args(["--exact", "process::tests::liveness_child", "--ignored"])
            .creation_flags(0x08000000)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let pids = [std::process::id(), child.id()];
        let path = exe.to_string_lossy().into_owned();
        let excluded = native::trim_pids(pids, std::slice::from_ref(&path), None);
        let foreground = native::trim_pids(pids, &[], Some(normalize_path(&path)));
        let standard = native::trim_pids(pids, &[], None);
        drop(child.stdin.take());
        assert!(child.wait().unwrap().success());
        assert_eq!(excluded.unwrap(), (0, 2));
        assert_eq!(foreground.unwrap(), (0, 2));
        assert_eq!(standard.unwrap(), (1, 1));
    }
}
