//! Structured, independent windows and a bounded, session-only weekly chart.

use super::{
    QuotaEntry, QuotaWindow, format_reset_hint, reset_time, title_case_provider,
    window_used_percent,
};
use argus_core::plugins::{ExternalItem, MagpieQuota, QuotaPeriod};
use std::collections::{HashMap, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};

#[derive(Clone, Copy)]
enum Span {
    Hours,
    Week,
}

fn span(window: &QuotaWindow) -> Option<Span> {
    if window.aside == Some(true) {
        return None;
    }
    let name = window
        .name
        .to_ascii_lowercase()
        .replace([' ', '-', '_'], "");
    match name.trim() {
        "5h" | "5hr" | "5hrs" | "5hour" | "5hours" | "5小时" | "5小時" => Some(Span::Hours), // i18n-ignore: protocol names
        "7d" | "7day" | "7days" | "weekly" | "1week" | "7天" | "7日" => Some(Span::Week), // i18n-ignore: protocol names
        _ => None,
    }
}

fn period(window: &QuotaWindow, now: i64) -> Option<QuotaPeriod> {
    let reset_at = window
        .resets_at
        .as_ref()
        .and_then(reset_time)
        .filter(|t| *t > 0);
    if window.unlimited == Some(true) || reset_at.is_some_and(|end| end <= now) {
        return None;
    }
    Some(QuotaPeriod {
        used_percent: window_used_percent(window)?,
        limit: window.limit.filter(|v| v.is_finite() && *v > 0.),
        unit: window
            .unit
            .as_deref()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase(),
        reset_at,
        reset_hint: window.resets_at.as_ref().and_then(format_reset_hint),
    })
}

pub(super) fn account(entry: &QuotaEntry, remaining: bool, now: i64) -> Option<Box<MagpieQuota>> {
    let mut key = DefaultHasher::new();
    (&entry.user, &entry.alias, &entry.plan).hash(&mut key);
    let mut quota = MagpieQuota {
        provider: title_case_provider(entry.provider.trim()),
        remaining,
        series_key: key.finish(),
        ..Default::default()
    };
    let mut recognized = false;
    let failed = entry
        .error
        .as_deref()
        .is_some_and(|err| !err.trim().is_empty());
    for window in &entry.windows {
        let slot = match span(window) {
            Some(Span::Hours) => &mut quota.five_hours,
            Some(Span::Week) => &mut quota.seven_days,
            None => continue,
        };
        recognized = true;
        if !failed && slot.is_none() {
            *slot = period(window, now);
        }
    }
    recognized.then(|| Box::new(quota))
}

const HOUR: i64 = 3600;
const WEEK: i64 = 168 * HOUR;

#[derive(Default)]
struct Series {
    key: u64,
    reset: Option<i64>,
    samples: VecDeque<(i64, f32)>,
}

/// Owned by the polling worker. Sampling merged snapshots would duplicate
/// Magpie readings whenever another provider refreshed.
#[derive(Default)]
pub(in crate::external_plugins) struct Week(HashMap<String, Series>);

impl Week {
    pub(in crate::external_plugins) fn update(&mut self, items: &mut [ExternalItem], now: i64) {
        self.0.retain(|_, series| {
            series
                .samples
                .back()
                .is_some_and(|(t, _)| *t <= now && *t > now - WEEK)
        });
        for item in items {
            let Some(quota) = item.magpie_quota.as_deref_mut() else {
                continue;
            };
            let Some(window) = &quota.seven_days else {
                continue;
            };
            let end = window
                .reset_at
                .filter(|&end| end > now && end <= now + WEEK);
            if window.reset_at.is_some() && end.is_none() {
                continue;
            }
            let series = self.0.entry(item.id.clone()).or_default();
            if series.key != quota.series_key || series.reset.is_some_and(|reset| reset <= now) {
                series.samples.clear();
            }
            series.key = quota.series_key;
            series.reset = end;
            // Align known windows to the account's own reset; otherwise
            // display the last seven days. Never stretch startup samples.
            let start = end.map_or((now / HOUR - 167) * HOUR, |end| end - WEEK);
            while series.samples.front().is_some_and(|(t, _)| *t < start) {
                series.samples.pop_front();
            }
            let slot = |t: i64| ((t - start) / HOUR) as u8;
            if series
                .samples
                .back()
                .is_some_and(|(t, _)| slot(*t) == slot(now))
            {
                series.samples.pop_back();
            }
            let used = (window.used_percent * 0.01) as f32;
            series
                .samples
                .push_back((now, if quota.remaining { 1. - used } else { used }));
            // A moving upstream reset can move slot boundaries. Keep a
            // strict bound even if they change on every request.
            while series.samples.len() > 168 {
                series.samples.pop_front();
            }
            quota.weekly = series.samples.iter().map(|&(t, v)| (slot(t), v)).collect();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::external_plugins::magpie::parse_quotas;

    #[test]
    fn independent_windows_and_only_weekly_observations() {
        let json = r#"{"data":[
            {"provider":"codex","name":"one","windows":[
                {"name":"5 hours","used":91},{"name":"7 days","used":25,"limit":200,"unit":"Tokens"}]},
            {"provider":"codex","name":"two","windows":[{"name":"5h","used":83}]},
            {"provider":"codex","name":"three","error":"offline","windows":[{"name":"7d","used":88}]},
            {"provider":"codex","name":"four","windows":[{"name":"7d","used":88,"resetsAt":1}]}
        ]}"#;
        let mut items = parse_quotas(json, true, &[]).unwrap();
        let mut week = Week::default();
        let start = 2 * WEEK;
        for offset in [0, 1, HOUR * 2] {
            week.update(&mut items, start + offset);
        }
        let q = items[0].magpie_quota.as_ref().unwrap();
        assert_eq!(q.five_hours.as_ref().unwrap().used_percent, 91.);
        assert_eq!(q.seven_days.as_ref().unwrap().limit, Some(200.));
        assert_eq!(&*q.weekly, &[(165, 0.75), (167, 0.75)]);
        for item in &items[1..] {
            let q = item.magpie_quota.as_ref().unwrap();
            assert!(q.seven_days.is_none() && q.weekly.is_empty());
        }
    }

    #[test]
    fn weekly_history_respects_individual_resets_and_identity() {
        let json = r#"{"data":[{"provider":"codex","windows":[{"name":"7d","used":50}]}]}"#;
        let mut items = parse_quotas(json, false, &[]).unwrap();
        let mut week = Week::default();
        let now = 2 * WEEK;
        let quota = items[0].magpie_quota.as_mut().unwrap();
        quota.seven_days.as_mut().unwrap().reset_at = Some(now + 2 * HOUR);
        week.update(&mut items, now);
        week.update(&mut items, now + HOUR);
        let q = items[0].magpie_quota.as_mut().unwrap();
        assert_eq!(&*q.weekly, &[(166, 0.5), (167, 0.5)]);
        q.seven_days.as_mut().unwrap().reset_at = Some(now + 2 * HOUR + WEEK);
        week.update(&mut items, now + 2 * HOUR);
        let q = items[0].magpie_quota.as_mut().unwrap();
        assert_eq!(&*q.weekly, &[(0, 0.5)]);
        q.series_key ^= 1;
        week.update(&mut items, now + 3 * HOUR);
        assert_eq!(
            &*items[0].magpie_quota.as_ref().unwrap().weekly,
            &[(1, 0.5)]
        );
    }
}
