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
        service_release(router.route(&PrivilegedOperation::ReleaseMemoryDeep))
    })
}

fn service_release(route: Result<PrivilegedRoute, String>) -> Result<bool, ActionError> {
    match route {
        Ok(PrivilegedRoute::Replied(reply)) => match *reply {
            PrivilegedReply::Done => Ok(true),
            PrivilegedReply::Error(error) => Err(error),
            _ => Err(ActionError::UnexpectedReply),
        },
        Ok(PrivilegedRoute::Absent | PrivilegedRoute::Outdated) => Err(ActionError::AccessDenied),
        Err(message) => {
            log::warn!("memory release service route failed: {message}");
            Err(ActionError::AccessDenied)
        }
    }
}

/// Suspend-aware wall-clock schedule for automatic memory release.
#[derive(Default)]
pub struct ReleaseSchedule {
    last_due: Option<Duration>,
    last_interval_minutes: u32,
}

impl ReleaseSchedule {
    fn should_release(
        &mut self,
        now: Duration,
        settings: &MemoryReleaseSettings,
        sample: impl FnOnce() -> Option<f64>,
    ) -> bool {
        self.due(now, settings)
            && sample().is_some_and(|used| used >= f64::from(settings.threshold_percent))
    }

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
                if !schedule.should_release(now, &cfg, memory_used_percent) {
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
    fn deep_release_requires_a_successful_reply_from_a_compatible_service() {
        for route in [PrivilegedRoute::Absent, PrivilegedRoute::Outdated] {
            assert!(matches!(
                service_release(Ok(route)),
                Err(ActionError::AccessDenied)
            ));
        }
        let replied = |reply| service_release(Ok(PrivilegedRoute::Replied(Box::new(reply))));
        assert!(matches!(replied(PrivilegedReply::Done), Ok(true)));
        assert!(matches!(
            replied(PrivilegedReply::Error(ActionError::NotFound)),
            Err(ActionError::NotFound)
        ));
        assert!(matches!(
            replied(PrivilegedReply::Priority(
                argus_core::actions::Priority::Normal
            )),
            Err(ActionError::UnexpectedReply)
        ));
    }

    #[test]
    fn only_a_due_sample_at_or_above_the_threshold_can_start_a_release() {
        let mut schedule = ReleaseSchedule::default();
        let mut settings = MemoryReleaseSettings {
            automatic: true,
            interval_minutes: 1,
            threshold_percent: 80,
            ..Default::default()
        };
        assert!(!schedule.should_release(Duration::ZERO, &settings, || unreachable!()));
        assert!(!schedule.should_release(Duration::from_secs(60), &settings, || Some(79.9)));
        assert!(!schedule.should_release(Duration::from_secs(119), &settings, || unreachable!()));
        assert!(schedule.should_release(Duration::from_secs(120), &settings, || Some(80.)));
        assert!(!schedule.should_release(Duration::from_secs(180), &settings, || None));
        settings.automatic = false;
        assert!(!schedule.should_release(Duration::from_secs(240), &settings, || unreachable!()));
    }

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
