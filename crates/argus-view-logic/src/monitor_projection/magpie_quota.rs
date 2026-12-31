//! One two-row taskbar gauge per provider, keeping the original per-account
//! readings for selection, filtering, desktop display and persisted keys.

use super::{Gauge, Part};
use crate::heat::Level;
use argus_core::monitors::{Metric, Reading};
use argus_core::plugins::{ExternalItem, MagpieQuota, QuotaPeriod};
use argus_core::tr;
use std::sync::Arc;

const LABELS: [&str; 2] = ["5h", "7d"];

struct Member<'a> {
    id: &'a str,
    item: Option<&'a ExternalItem>,
}

impl Member<'_> {
    fn quota(&self) -> Option<&MagpieQuota> {
        self.item?.magpie_quota.as_deref()
    }

    fn period(&self, index: usize) -> Option<&QuotaPeriod> {
        let q = self.quota()?;
        if index == 0 {
            q.five_hours.as_ref()
        } else {
            q.seven_days.as_ref()
        }
    }
}

struct Provider<'a> {
    key: &'a str,
    members: Vec<Member<'a>>,
}

fn providers<'a>(selected: &'a [Reading], items: &'a [ExternalItem]) -> Vec<Provider<'a>> {
    let mut groups: Vec<Provider<'a>> = Vec::new();
    for reading in selected {
        if reading.metric != Metric::External {
            continue;
        }
        let Some(id) = reading.device.as_deref() else {
            continue;
        };
        let Some(raw) = id.strip_prefix("magpie:quota:") else {
            continue;
        };
        let key = raw.split(':').next().unwrap_or_default();
        let item = items.iter().find(|item| item.id == id);
        // Balances and unrelated periods must not collapse into quota totals.
        if key.is_empty() || item.is_some_and(|item| item.magpie_quota.is_none()) {
            continue;
        }
        let member = Member { id, item };
        match groups.iter_mut().find(|p| p.key.eq_ignore_ascii_case(key)) {
            Some(group) => group.members.push(member),
            None => groups.push(Provider {
                key,
                members: vec![member],
            }),
        }
    }
    groups.retain(|group| {
        group.members.len() >= 2 && group.members.iter().any(|a| a.quota().is_some())
    });
    groups
}

struct Total {
    text: String,
    used: Option<f64>,
    included: usize,
    weighted: bool,
}

impl Provider<'_> {
    fn source(&self) -> &MagpieQuota {
        self.members
            .iter()
            .find_map(Member::quota)
            .expect("a grouped provider has a live account")
    }

    fn total(&self, index: usize) -> Total {
        let periods: Vec<_> = self
            .members
            .iter()
            .filter_map(|m| m.period(index))
            .collect();
        let included = periods.len();
        let Some(first) = periods.first() else {
            return Total {
                text: tr!("format.missing"),
                used: None,
                included,
                weighted: false,
            };
        };
        // Percentages alone do not establish account capacity. In that case
        // one fully available account counts as one share, never as +100%.
        let weighted = !first.unit.is_empty()
            && periods
                .iter()
                .all(|p| p.unit == first.unit && p.limit.is_some_and(|v| v.is_finite() && v > 0.));
        let scale = if weighted {
            periods.iter().filter_map(|p| p.limit).fold(0_f64, f64::max)
        } else {
            1.
        };
        let (used, capacity) = periods.iter().fold((0., 0.), |(used, capacity), p| {
            let weight = if weighted {
                p.limit.unwrap_or_default() / scale
            } else {
                1.
            };
            (used + p.used_percent * weight, capacity + weight)
        });
        let used = (used / capacity).clamp(0., 100.);
        let shown = if self.source().remaining {
            100. - used
        } else {
            used
        };
        let mut text = if weighted {
            format!("{shown:.0}%")
        } else {
            let shares = format!("{:.2}", shown / 100. * included as f64);
            format!(
                "{}/{included}",
                shares.trim_end_matches('0').trim_end_matches('.')
            )
        };
        if included != self.members.len() {
            text.push('*');
        }
        Total {
            text,
            used: Some(used),
            included,
            weighted,
        }
    }

    fn apply(&self, gauge: &mut Gauge) {
        let source = self.source();
        gauge.short.clone_from(&source.provider);
        gauge.name = tr!("plugins.magpie.quotaLabel", provider = source.provider);
        gauge.parts = LABELS
            .iter()
            .enumerate()
            .map(|(i, label)| {
                let total = self.total(i);
                Part {
                    mark: format!(" {label}"),
                    text: total.text,
                    widest: if total.weighted {
                        "100%*".into()
                    } else {
                        format!("{0}.88/{0}*", self.members.len())
                    },
                    value: total.used,
                    quiet: total.used.is_none(),
                    ..Default::default()
                }
            })
            .collect();
        let used = gauge
            .parts
            .iter()
            .filter_map(|part| part.value)
            .fold(0_f64, f64::max);
        gauge.level = if used >= 90. {
            Level::Critical
        } else if used >= 75. {
            Level::High
        } else {
            Level::Normal
        };
        gauge.external_history.clear();
        gauge.fraction = None;
        gauge.bar = false;
    }
}

/// Never mutate the saved selection or the shared desktop projection. The
/// first selected ID remains the taskbar click, hover and overflow key.
pub fn combine(
    shown: &mut Vec<Gauge>,
    selected: &[Reading],
    items: &[ExternalItem],
) -> Vec<Vec<Reading>> {
    let groups = providers(selected, items);
    if groups.is_empty() {
        return Vec::new();
    }
    shown.retain_mut(|gauge| {
        if gauge.reading.metric != Metric::External {
            return true;
        }
        let Some(id) = gauge.reading.device.as_deref() else {
            return true;
        };
        let Some(group) = groups.iter().find(|g| g.members.iter().any(|m| m.id == id)) else {
            return true;
        };
        if group.members[0].id != id {
            return false;
        }
        group.apply(gauge);
        true
    });
    groups
        .into_iter()
        .map(|group| {
            group
                .members
                .into_iter()
                .map(|member| Reading::of(Metric::External, Some(member.id.to_owned())))
                .collect()
        })
        .collect()
}

#[derive(Clone, PartialEq)]
pub struct Account {
    pub name: String,
    pub periods: [String; 2],
    pub weekly: Arc<[(u8, f32)]>,
}

#[derive(Clone, PartialEq)]
pub struct Card {
    pub title: String,
    pub totals: [(String, String); 2],
    pub accounts: Vec<Account>,
}

fn labeled(remaining: bool, value: &str) -> String {
    if remaining {
        tr!("plugins.magpie.detail.remaining", value = value)
    } else {
        tr!("plugins.magpie.detail.used", value = value)
    }
}

pub fn card(id: &str, selected: &[Reading], items: &[ExternalItem]) -> Option<Card> {
    if !id.starts_with("magpie:quota:") {
        return None;
    }
    let group = providers(selected, items)
        .into_iter()
        .find(|g| g.members[0].id == id)?;
    let source = group.source();
    let totals = std::array::from_fn(|i| {
        let total = group.total(i);
        let measure = if total.weighted {
            tr!("plugins.magpie.quotaSummary.capacityShare")
        } else {
            tr!("plugins.magpie.quotaSummary.accountShares")
        };
        let coverage = tr!(
            "plugins.magpie.quotaSummary.coverage",
            valid = total.included,
            selected = group.members.len()
        );
        let text = if total.used.is_some() {
            labeled(source.remaining, &total.text)
        } else {
            total.text
        };
        (
            format!("{}   {text}", LABELS[i]),
            format!("{measure} · {coverage}"),
        )
    });
    let plan_key = tr!("plugins.magpie.detail.plan");
    let accounts = group
        .members
        .iter()
        .map(|m| {
            let mut name = m.item.map(|item| item.name.clone()).unwrap_or_else(|| {
                m.id.rsplit(':')
                    .next()
                    .unwrap_or_default()
                    .split(['@', '$'])
                    .next()
                    .unwrap_or_default()
                    .to_owned()
            });
            if let Some((_, plan)) = m
                .item
                .and_then(|item| item.details.iter().find(|(k, _)| k == &plan_key))
            {
                name.push_str(" · ");
                name.push_str(plan);
            }
            let periods = std::array::from_fn(|i| {
                let Some(period) = m.period(i) else {
                    return tr!("format.missing");
                };
                let value = if source.remaining {
                    100. - period.used_percent
                } else {
                    period.used_percent
                };
                let mut text = format!("{value:.0}%");
                if let Some(reset) = &period.reset_hint {
                    text.push_str(" · ");
                    text.push_str(reset);
                }
                text
            });
            let weekly = m.quota().map(|q| q.weekly.clone()).unwrap_or_default();
            Account {
                name,
                periods,
                weekly,
            }
        })
        .collect();
    Some(Card {
        title: tr!("plugins.magpie.quotaLabel", provider = source.provider),
        totals,
        accounts,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::monitor_projection::{gauges, taskbar_groups};
    use argus_core::monitors::Thresholds;

    fn account(id: &str, hours: f64, days: Option<f64>) -> ExternalItem {
        let period = |used_percent| QuotaPeriod {
            used_percent,
            ..Default::default()
        };
        ExternalItem {
            id: format!("magpie:quota:codex:{id}"),
            name: id.into(),
            provider: "magpie".into(),
            magpie_quota: Some(Box::new(MagpieQuota {
                provider: "Codex".into(),
                remaining: true,
                five_hours: Some(period(hours)),
                seven_days: days.map(period),
                ..Default::default()
            })),
            ..Default::default()
        }
    }

    fn readings() -> Vec<Reading> {
        [
            "external@magpie:quota:codex:one",
            "cpu",
            "external@magpie:quota:codex:two",
        ]
        .iter()
        .map(|text| Reading::parse(text).unwrap())
        .collect()
    }

    #[test]
    fn two_periods_share_one_taskbar_target_without_touching_pick_order() {
        let selected = readings();
        let items = [
            account("one", 20., Some(100.)),
            account("two", 40., Some(100.)),
        ];
        let mut shown = gauges(None, &selected, false, &Thresholds::default());
        combine(&mut shown, &selected, &items);
        assert_eq!(shown.len(), 2);
        assert_eq!(shown[1].reading, selected[1]);
        let groups = taskbar_groups(&shown, None);
        let cells = &groups[0].cells;
        assert_eq!(cells.len(), 2);
        assert_eq!(cells[0].label, "Codex 5h");
        assert_eq!(cells[1].label, "Codex 7d");
        assert_eq!(cells[0].key, selected[0].text());
        assert_eq!(cells[1].key, cells[0].key);
        assert_eq!(cells[0].value, "1.4/2");
        assert_eq!(cells[1].value, "0/2");
        assert_eq!(cells[1].level, Level::Critical);
        let details = card(&items[0].id, &selected, &items).unwrap();
        assert_eq!(details.accounts.len(), 2);
        assert_eq!(details.accounts[0].periods, ["80%", "0%"]);
        assert_eq!(details.accounts[1].periods, ["60%", "0%"]);
        assert!(card(&items[0].id, &selected[..2], &items).is_none());
    }

    #[test]
    fn totals_aliases_and_details_use_only_the_members_of_each_manual_group() {
        use crate::monitor_groups::bar_shown;
        use crate::monitor_projection::magpie::{members, project};
        use argus_core::monitors::{MonitorGroup, TaskbarMonitor};

        let items = [
            account("one", 20., Some(40.)),
            account("two", 40., Some(60.)),
            account("three", 80., Some(90.)),
            account("four", 90., Some(100.)),
        ];
        let all = items
            .each_ref()
            .map(|item| Reading::of(Metric::External, Some(item.id.clone())));
        let mut bar = TaskbarMonitor::default();
        bar.names.insert(all[0].text(), "Team".into());
        bar.set_groups(vec![
            MonitorGroup::new("left", all[..2].to_vec()),
            MonitorGroup::new("right", all[2..].to_vec()),
        ]);
        let make = |readings: &[Reading]| gauges(None, readings, false, &Thresholds::default());
        let projected = project(&bar, &Default::default(), &items, make);
        let tiles = bar_shown(&projected.gauges, None, &projected.monitor);
        assert_eq!(tiles.len(), 2);
        assert_eq!(tiles[0].cells[0].key, all[0].text());
        assert_eq!(tiles[1].cells[0].key, all[2].text());
        assert_eq!(tiles[0].cells[0].label, "Team 5h");
        assert_eq!(tiles[0].cells[1].label, "Team 7d");
        assert_eq!(tiles[0].cells[0].value, "1.4/2");
        assert_eq!(tiles[1].cells[0].value, "0.3/2");
        assert_eq!(tiles[0].bunch, Some(0));
        assert_eq!(tiles[1].bunch, Some(1));
        for index in [0, 2] {
            let local = members(&bar, &all[index]);
            let summary = card(&items[index].id, local, &items).unwrap();
            assert_eq!(summary.accounts.len(), 2);
            assert_eq!(summary.accounts[0].name, items[index].name);
            assert!(card(&items[2 - index].id, local, &items).is_none());
        }
        assert_eq!(bar.readings(), all);
        bar.set_groups(
            all.iter()
                .map(|r| MonitorGroup::new(r.text(), vec![r.clone()]))
                .collect(),
        );
        let singles = project(&bar, &Default::default(), &items, make);
        assert_eq!(singles.gauges.len(), 4);
        assert!(card(&items[0].id, members(&bar, &all[0]), &items).is_none());
        bar.set_groups(Vec::new());
        let auto = project(&bar, &Default::default(), &items, make);
        assert_eq!(auto.gauges.len(), 1);
        let mut editable = crate::monitor_groups::bar_groups(&auto.monitor, &auto.gauges);
        auto.expand(&mut editable);
        assert_eq!(editable[0].readings, all);
    }

    #[test]
    fn weight_like_units_only_and_report_independent_coverage() {
        let selected = readings();
        let mut items = [account("one", 20., Some(10.)), account("two", 40., None)];
        for (item, limit) in items.iter_mut().zip([100., 300.]) {
            let q = item.magpie_quota.as_mut().unwrap();
            q.remaining = false;
            let window = q.five_hours.as_mut().unwrap();
            window.limit = Some(limit);
            window.unit = "tokens".into();
        }
        let groups = providers(&selected, &items);
        assert_eq!(groups[0].total(0).text, "35%");
        assert_eq!(groups[0].total(1).text, "0.1/1*");
        let q = items[1].magpie_quota.as_mut().unwrap();
        q.five_hours.as_mut().unwrap().unit = "messages".into();
        assert_eq!(providers(&selected, &items)[0].total(0).text, "0.6/2");
        let missing = providers(&selected, &items[1..]);
        assert_eq!(missing[0].total(0).included, 1);
        assert_eq!(missing[0].total(1).used, None);
    }

    #[test]
    fn single_selection_and_string_balances_keep_their_original_projection() {
        let selected = readings();
        let mut items = [account("one", 20., None), account("two", 40., None)];
        items[1].magpie_quota = None;
        let mut shown = gauges(None, &selected, false, &Thresholds::default());
        let before = shown.clone();
        combine(&mut shown, &selected, &items);
        assert_eq!(shown, before);
    }
}
