//! Memory release orchestration and automatic threshold-based scheduler.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use argus_core::actions::ActionError;
use argus_core::memory_release::{
    MemoryReleaseMode, MemoryReleaseOptions, MemoryReleaseReport, MemoryReleaseSettings,
    execute_release, purge_system_memory_lists,
};

use crate::ports::{PrivilegeRouter, PrivilegedOperation, PrivilegedReply, PrivilegedRoute};

/// Executes memory release with the given mode and exclusion settings.
pub fn run_release(
    settings: &MemoryReleaseSettings,
    mode: MemoryReleaseMode,
    elevated: bool,
    router: &dyn PrivilegeRouter,
) -> MemoryReleaseReport {
    run_release_with_foreground(settings, mode, false, elevated, router)
}

fn run_release_with_foreground(
    settings: &MemoryReleaseSettings,
    mode: MemoryReleaseMode,
    skip_foreground: bool,
    elevated: bool,
    router: &dyn PrivilegeRouter,
) -> MemoryReleaseReport {
    let options = MemoryReleaseOptions {
        mode,
        excluded_paths: settings.exclusions.clone(),
        skip_foreground,
    };
    execute_release(&options, || {
        if elevated {
            return purge_system_memory_lists().map(|()| false);
        }
        match router.route(&PrivilegedOperation::ReleaseMemoryDeep) {
            Ok(PrivilegedRoute::Replied(reply)) => match *reply {
                PrivilegedReply::Done => Ok(true),
                PrivilegedReply::Error(error) => Err(error),
                _ => Err(ActionError::UnexpectedReply),
            },
            Ok(PrivilegedRoute::Absent | PrivilegedRoute::Outdated) => {
                Err(ActionError::AccessDenied)
            }
            Err(message) => {
                log::warn!("memory release service route failed: {message}");
                Err(ActionError::AccessDenied)
            }
        }
    })
}

/// Suspend-aware wall-clock schedule for automatic memory release.
#[derive(Default)]
pub struct ReleaseSchedule {
    last_due: Option<Duration>,
    last_interval_minutes: u32,
}

impl ReleaseSchedule {
    pub fn due(&mut self, now: Duration, settings: &MemoryReleaseSettings) -> bool {
        if !settings.automatic {
            self.last_due = None;
            return false;
        }
        let interval_minutes = settings.interval_minutes.clamp(1, 240);
        let interval = Duration::from_secs(u64::from(interval_minutes) * 60);
        if self.last_interval_minutes != interval_minutes {
            self.last_interval_minutes = interval_minutes;
            self.last_due = Some(now);
            return false;
        }
        match self.last_due {
            None => {
                self.last_due = Some(now);
                false
            }
            Some(prev) if now < prev => {
                // Clock moved backwards: reset without replaying.
                self.last_due = Some(now);
                false
            }
            Some(prev) if now.saturating_sub(prev) >= interval => {
                self.last_due = Some(now);
                true
            }
            Some(_) => false,
        }
    }
}

#[cfg(windows)]
fn memory_used_percent() -> Option<f64> {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut status = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    unsafe { GlobalMemoryStatusEx(&mut status) }.ok()?;
    (status.ullTotalPhys > 0).then(|| {
        status.ullTotalPhys.saturating_sub(status.ullAvailPhys) as f64 * 100.0
            / status.ullTotalPhys as f64
    })
}

#[cfg(not(windows))]
fn memory_used_percent() -> Option<f64> {
    None
}

/// Spawns the background scheduler that periodically checks whether automatic
/// memory release should run.
pub fn spawn_scheduler(
    get_settings: impl Fn() -> MemoryReleaseSettings + Send + 'static,
    elevated: bool,
    router: Arc<dyn PrivilegeRouter>,
) {
    let _ = std::thread::Builder::new()
        .name("argus-memory-release".into())
        .spawn(move || {
            let mut schedule = ReleaseSchedule::default();
            loop {
                std::thread::sleep(Duration::from_secs(5));
                let cfg = get_settings();
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default();
                if !schedule.due(now, &cfg) {
                    continue;
                }
                let Some(used_percent) = memory_used_percent() else {
                    continue;
                };
                if used_percent < f64::from(cfg.threshold_percent) {
                    continue;
                }
                let report = run_release_with_foreground(
                    &cfg,
                    cfg.mode,
                    cfg.skip_foreground,
                    elevated,
                    router.as_ref(),
                );
                log::info!(
                    "automatic memory release finished: status={:?} mode={:?} reduced={:?} standby_reduced={:?} trimmed={}",
                    report.status,
                    report.mode,
                    report.reduced_bytes,
                    report.standby_reduced_bytes,
                    report.trimmed_processes
                );
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schedule_fires_after_interval_and_resets_across_clock_jump() {
        let mut schedule = ReleaseSchedule::default();
        let cfg = MemoryReleaseSettings {
            automatic: true,
            interval_minutes: 15,
            ..Default::default()
        };
        assert!(!schedule.due(Duration::from_secs(100), &cfg));
        assert!(!schedule.due(Duration::from_secs(999), &cfg));
        assert!(schedule.due(Duration::from_secs(1000), &cfg));
        assert!(!schedule.due(Duration::from_secs(1500), &cfg));
        // Clock moves backwards: resets cleanly without firing.
        assert!(!schedule.due(Duration::from_secs(500), &cfg));
        assert!(!schedule.due(Duration::from_secs(1399), &cfg));
        assert!(schedule.due(Duration::from_secs(1400), &cfg));
    }
}
