//! A live target is not a request, a tool, a queue entry or a historical trace.

use std::collections::{BTreeMap, HashSet};

use argus_core::tr;
use serde_json::Value;

use super::{ConcurrencyResponse, TraceRoute, route_provider_name};

#[derive(Default)]
pub(super) struct Live {
    pub count: Option<usize>,
    pub waiting: u64,
    requests: Option<u64>,
    targets: BTreeMap<String, Target>,
    failure: Option<String>,
}

#[derive(Default)]
struct Target {
    name: String,
    running: usize,
    status: String,
}

fn target_name(entry: &Value) -> Option<&str> {
    // Do not key by request ID or by a shortened display name.
    ["provider", "group", "model"].into_iter().find_map(|key| {
        let field = entry.get(key)?;
        field
            .as_str()
            .or_else(|| field.get("name")?.as_str())
            .map(str::trim)
            .filter(|name| !name.is_empty())
    })
}

impl Live {
    pub fn unavailable(timed_out: bool) -> Self {
        let failure = if timed_out {
            tr!("plugins.magpie.detail.routeStateTimeout")
        } else {
            tr!("plugins.magpie.detail.routeStateUnavailable")
        };
        Self {
            failure: Some(failure),
            ..Self::default()
        }
    }

    pub fn from_sample(sample: &ConcurrencyResponse) -> Self {
        let mut live = Self {
            waiting: sample.waiting.unwrap_or_default(),
            requests: sample.requests,
            ..Self::default()
        };
        let mut unidentified = false;
        for entry in sample.active.as_deref().unwrap_or_default() {
            let kind = entry["kind"].as_str().or_else(|| entry["type"].as_str());
            if kind.is_some_and(|kind| kind.eq_ignore_ascii_case("tool")) {
                continue;
            }
            let state = entry["state"]
                .as_str()
                .or_else(|| entry["status"].as_str())
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase();
            let http_status = entry["status"].as_u64().unwrap_or_default();
            let inactive = match state.as_str() {
                "queued" | "pending" | "waiting" => Some(tr!("plugins.magpie.detail.waiting")),
                "idle" => Some(tr!("plugins.magpie.detail.routeStateIdle")),
                "stopped" | "disabled" => Some(argus_core::i18n::text("services.state.stopped")),
                "cancelled" | "canceled" => continue,
                _ if http_status >= 400 => Some(tr!(
                    "plugins.magpie.detail.routeStateError",
                    status = http_status
                )),
                "failed" | "error" => Some("ERR".into()),
                _ if entry["waiting"] == true || entry["queued"] == true => {
                    Some(tr!("plugins.magpie.detail.waiting"))
                }
                _ if sample.requests == Some(0)
                    || entry["done"] == true
                    || entry["running"] == false
                    || matches!(state.as_str(), "done" | "completed" | "finished") =>
                {
                    continue;
                }
                _ => None,
            };
            let Some(name) = target_name(entry) else {
                unidentified |= inactive.is_none();
                continue;
            };
            let target = live
                .targets
                .entry(name.to_ascii_lowercase())
                .or_insert_with(|| Target {
                    name: name.to_owned(),
                    ..Target::default()
                });
            if let Some(status) = inactive {
                target.status = status;
            } else {
                target.running += 1;
            }
        }
        let count = live.targets.values().filter(|t| t.running > 0).count();
        // Zero needs affirmative evidence: a zero request count or an
        // actual list with no running target. A partial/error payload,
        // anonymous requests or a positive total alone cannot supply it.
        if sample.requests == Some(0)
            || (!unidentified
                && (count > 0 || (sample.requests.is_none() && sample.active.is_some())))
        {
            live.count = Some(count);
        }
        live
    }

    pub fn details(&self) -> Vec<(String, String)> {
        let state = match self.count {
            Some(0) => tr!("plugins.magpie.detail.routeStateIdle"),
            Some(count) => tr!("plugins.magpie.routeActiveCount", count = count),
            None => self
                .failure
                .clone()
                .unwrap_or_else(|| tr!("plugins.magpie.detail.routeStateUnknown")),
        };
        let mut rows = vec![(tr!("plugins.magpie.detail.routeState"), state)];
        // Show a route once even when several requests are active on it.
        for active in [true, false] {
            for target in self.targets.values().filter(|t| (t.running > 0) == active) {
                let state = if active {
                    tr!(
                        "plugins.magpie.detail.routeStateActive",
                        count = target.running
                    )
                } else {
                    target.status.clone()
                };
                rows.push((target.name.clone(), state));
            }
        }
        if let Some(requests) = self.requests.filter(|n| *n > 0) {
            rows.push((
                tr!("plugins.magpie.detail.activeRequests"),
                requests.to_string(),
            ));
        }
        if self.waiting > 0 {
            rows.push((
                tr!("plugins.magpie.detail.waiting"),
                self.waiting.to_string(),
            ));
        }
        rows
    }
}

pub(super) fn failed(route: &TraceRoute) -> bool {
    route.status >= 400
        || (route.status == 0
            && route
                .tries
                .last()
                .and_then(|attempt| attempt.fail.as_deref())
                .is_some_and(|fail| !fail.trim().is_empty()))
}

/// Only completed observations, newest first. A provider missing from the
/// active set is not evidence it has been disabled or stopped.
pub(super) fn append_recent(rows: &mut Vec<(String, String)>, trace: &[TraceRoute]) {
    let mut seen = HashSet::new();
    for route in trace.iter().rev().filter(|route| route.done) {
        let name = route_provider_name(route);
        if name.is_empty() || !seen.insert(name.to_ascii_lowercase()) {
            continue;
        }
        let result = if failed(route) {
            if route.status == 0 {
                "ERR".into()
            } else {
                tr!(
                    "plugins.magpie.detail.routeStateError",
                    status = route.status
                )
            }
        } else if route.tries.len() > 1 {
            tr!("plugins.magpie.detail.routeStateRerouted")
        } else if route.status > 0 {
            format!("HTTP {}", route.status)
        } else {
            "—".into()
        };
        rows.push((
            format!("{} · {name}", tr!("plugins.magpie.detail.lastRoute")),
            result,
        ));
        if seen.len() == 6 {
            break;
        }
    }
}
