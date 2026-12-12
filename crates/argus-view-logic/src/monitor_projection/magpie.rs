//! Project the two existing choices as a single taskbar tile. Keep both
//! saved IDs so toggling one off also restores the other's own position.
use std::collections::BTreeMap;

use argus_core::monitors::{Metric, Reading};
use argus_core::plugins::{ExternalItem, PluginsSettings};
use argus_core::tr;

pub const ROUTE: &str = "magpie:route";
const TODAY: &str = "magpie:today";
const TODAY_KEY: &str = "external@magpie:today";

fn is(reading: &Reading, id: &str) -> bool {
    reading.metric == Metric::External && reading.device.as_deref() == Some(id)
}

pub fn route_enabled(settings: &PluginsSettings) -> bool {
    settings.enabled && settings.magpie.enabled && settings.magpie.show_route
}

/// Keep the earlier slot, and today's key for clicks, hover and cut rows.
/// The original choices, custom names and desktop metrics are untouched.
pub fn readings(selected: &[Reading], show_today: bool) -> impl Iterator<Item = &Reading> {
    let route = selected.iter().position(|r| is(r, ROUTE));
    let today = selected.iter().position(|r| is(r, TODAY));
    let pair = route.zip(today);
    selected.iter().enumerate().filter_map(move |(i, reading)| {
        if let Some((r, t)) = pair {
            if i == r.max(t) {
                return None;
            }
            if i == r.min(t) {
                return Some(&selected[if show_today { t } else { r }]);
            }
        }
        Some(reading)
    })
}

pub fn hover_routes<'a>(
    id: &str,
    selected: &[Reading],
    items: &'a [ExternalItem],
) -> Option<&'a ExternalItem> {
    if id != TODAY || !selected.iter().any(|r| is(r, ROUTE)) {
        return None;
    }
    items.iter().find(|item| item.id == ROUTE)
}

/// When polling has not produced a reading yet, or was just switched off,
/// the merged card still needs a route status. A stale sample must not win
/// over the current settings. Usage-only and quota cards are unaffected.
pub fn hover_rows(
    id: &str,
    selected: &[Reading],
    items: &[ExternalItem],
    enabled: bool,
) -> Option<Vec<(String, String)>> {
    if id != ROUTE && (id != TODAY || !selected.iter().any(|r| is(r, ROUTE))) {
        return None;
    }
    let state = if enabled {
        if id == ROUTE && items.iter().any(|item| item.id == ROUTE) {
            return None; // The standalone card already has its own details.
        }
        if let Some(route) = hover_routes(id, selected, items)
            && !route.details.is_empty()
        {
            return Some(route.details.clone());
        }
        tr!("plugins.magpie.detail.routeStateUnknown")
    } else {
        tr!("plugins.magpie.detail.routeStateDisabled")
    };
    Some(vec![(tr!("plugins.magpie.detail.routeState"), state)])
}

/// Apply a badge to the temporary display names, never to saved aliases.
/// Only the route provider's plain numeric count can become a badge.
pub fn label(selected: &[Reading], items: &[ExternalItem], names: &mut BTreeMap<String, String>) {
    if !selected.iter().any(|r| is(r, TODAY)) || !selected.iter().any(|r| is(r, ROUTE)) {
        return;
    }
    let title = names
        .entry(TODAY_KEY.into())
        .or_insert_with(|| "Magpie".into());
    if let Some(routes) = hover_routes(TODAY, selected, items)
        && let Ok(count) = routes.value.parse::<usize>()
        && count > 0
    {
        title.push('·');
        title.push_str(&count.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn selected() -> Vec<Reading> {
        [
            "external@magpie:route",
            "external@magpie:quota:test",
            TODAY_KEY,
            "cpu",
        ]
        .iter()
        .map(|key| Reading::parse(key).unwrap())
        .collect()
    }

    #[test]
    fn old_choices_share_the_first_slot_without_changing_the_saved_order_or_accounts() {
        let mut original = selected();
        for _ in 0..2 {
            let keys = readings(&original, true)
                .map(Reading::text)
                .collect::<Vec<_>>();
            assert_eq!(keys, [TODAY_KEY, "external@magpie:quota:test", "cpu"]);
            assert_eq!(
                readings(&original, false).next().unwrap().text(),
                "external@magpie:route"
            );
            original.swap(0, 2);
        }
        assert_eq!(original, selected());
        for r in &original {
            assert_eq!(
                readings(std::slice::from_ref(r), true).collect::<Vec<_>>(),
                [r]
            );
        }
    }

    #[test]
    fn disabled_and_missing_routes_get_different_rows_and_never_reuse_the_badge() {
        let selected = selected();
        let mut settings = PluginsSettings::default();
        assert!(route_enabled(&settings));
        let items = [ExternalItem {
            id: ROUTE.into(),
            value: "9".into(),
            details: vec![("example".into(), "9".into())],
            ..Default::default()
        }];
        assert_eq!(
            hover_rows(TODAY, &selected, &items, true).unwrap(),
            items[0].details
        );
        assert_eq!(
            hover_rows(TODAY, &selected, &[], true).unwrap()[0].1,
            tr!("plugins.magpie.detail.routeStateUnknown")
        );
        assert!(hover_rows(TODAY, &selected[1..], &[], true).is_none());
        assert!(hover_rows("magpie:quota:test", &selected, &items, false).is_none());
        for (external, magpie, route) in [
            (false, true, true),
            (true, false, true),
            (true, true, false),
        ] {
            settings.enabled = external;
            settings.magpie.enabled = magpie;
            settings.magpie.show_route = route;
            let enabled = route_enabled(&settings);
            assert!(!enabled);
            for id in [TODAY, ROUTE] {
                let rows = hover_rows(id, &selected, &items, enabled).unwrap();
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0].1, tr!("plugins.magpie.detail.routeStateDisabled"));
            }
            let mut names = BTreeMap::new();
            label(&selected, if enabled { &items } else { &[] }, &mut names);
            assert_eq!(names[TODAY_KEY], "Magpie");
        }
    }

    #[test]
    fn never_shows_a_zero_or_a_route_name_and_keeps_a_custom_usage_label() {
        let selected = selected();
        for (value, expected) in [
            ("0", "Magpie"),
            ("", "Magpie"),
            ("1", "Magpie·1"),
            ("9", "Magpie·9"),
            ("10", "Magpie·10"),
            ("12", "Magpie·12"),
            ("99", "Magpie·99"),
            ("100", "Magpie·100"),
            ("1→sample", "Magpie"),
        ] {
            let items = [ExternalItem {
                id: ROUTE.into(),
                value: value.into(),
                ..Default::default()
            }];
            let mut names = BTreeMap::new();
            label(&selected, &items, &mut names);
            assert_eq!(names[TODAY_KEY], expected);
            assert!(hover_routes(TODAY, &selected, &items).is_some());
            assert!(hover_routes(TODAY, &selected[1..], &items).is_none());
            assert!(hover_routes("magpie:quota:test", &selected, &items).is_none());
        }
        let mut names = BTreeMap::from([(TODAY_KEY.into(), "AI".into())]);
        label(
            &selected,
            &[ExternalItem {
                id: ROUTE.into(),
                value: "2".into(),
                ..Default::default()
            }],
            &mut names,
        );
        assert_eq!(names[TODAY_KEY], "AI·2");
    }
}
