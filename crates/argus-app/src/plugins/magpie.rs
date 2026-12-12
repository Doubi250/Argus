//! Built-in Magpie local gateway plugin provider.
//!
//! Queries `/v1/magpie/quotas?kept=1` (always with `?kept=1`), and optionally
//! `/v1/magpie/trace`, `/v1/magpie/usage/requests?period=today&limit=1`, and
//! `/v1/magpie/concurrency`.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use argus_core::plugins::{ExternalItem, ExternalLevel, ExternalTone, MagpiePluginConfig};
use argus_core::tr;
use serde::Deserialize;

use crate::ports::PluginHttpClient;

mod routes;

const TIMEOUT: Duration = Duration::from_secs(4);
const PROVIDER_ID: &str = "magpie";
const PROVIDER_NAME: &str = "Magpie";

pub(super) mod quotas;

fn null_as_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Option::unwrap_or_default)
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct QuotaList {
    #[serde(default, deserialize_with = "null_as_default")]
    data: Vec<serde_json::Value>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct QuotaEntry {
    provider: String,
    name: String,
    plan: Option<String>,
    user: Option<String>,
    alias: Option<String>,
    #[serde(default, deserialize_with = "null_as_default")]
    windows: Vec<QuotaWindow>,
    balance: Option<serde_json::Value>,
    error: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct QuotaWindow {
    name: String,
    used: Option<f64>,
    remaining: Option<f64>,
    resets_at: Option<serde_json::Value>,
    unlimited: Option<bool>,
    display: Option<String>,
    text: Option<String>,
    limit: Option<f64>,
    unit: Option<String>,
    aside: Option<bool>,
    balance: Option<serde_json::Value>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct UsageResponse {
    total: u64,
    #[serde(default, deserialize_with = "null_as_default")]
    rows: Vec<UsageRow>,
    #[serde(default, deserialize_with = "null_as_default")]
    series: Vec<UsageBucket>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct UsageRow {
    model: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct UsageBucket {
    calls: u64,
    errors: u64,
    input: u64,
    output: u64,
    cache_read: u64,
    cache_write: u64,
    reasoning: u64,
    cost: f64,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ConcurrencyResponse {
    // An explicitly empty array is an observation. Missing/null is not.
    active: Option<Vec<serde_json::Value>>,
    requests: Option<u64>,
    tools: Option<u64>,
    waiting: Option<u64>,
    error: Option<serde_json::Value>,
    ok: Option<bool>,
    success: Option<bool>,
}

fn concurrency_sample(body: &str) -> Result<ConcurrencyResponse, String> {
    let sample: ConcurrencyResponse = serde_json::from_str(body).map_err(|e| e.to_string())?;
    let error = sample.error.as_ref().is_some_and(|e| match e {
        serde_json::Value::Bool(flag) => *flag,
        serde_json::Value::String(message) => !message.trim().is_empty(),
        serde_json::Value::Number(code) => code.as_u64() != Some(0),
        _ => true,
    });
    if error || sample.ok == Some(false) || sample.success == Some(false) {
        return Err("Magpie concurrency endpoint reported an error".into());
    }
    Ok(sample)
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct TraceResponse {
    totals: TraceTotals,
    #[serde(default, deserialize_with = "null_as_default")]
    routes: Vec<TraceRoute>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct TraceTotals {
    requests: u64,
    rerouted: u64,
    errors: u64,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct TraceRoute {
    agent: String,
    model: String,
    provider: String,
    group: Option<TraceGroup>,
    #[serde(default, deserialize_with = "null_as_default")]
    order: Vec<TraceOrderEntry>,
    #[serde(default, deserialize_with = "null_as_default")]
    tries: Vec<TraceTry>,
    done: bool,
    status: u16,
    ms: u64,
    tokens: u64,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct TraceGroup {
    name: String,
    routing: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct TraceOrderEntry {
    id: String,
    provider: String,
    name: String,
    model: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct TraceTry {
    id: String,
    model: String,
    status: u16,
    ms: u64,
    fail: Option<String>,
}

/// Polls configured Magpie endpoints and returns `(items, overall_error)`.
pub fn poll_magpie(
    config: &MagpiePluginConfig,
    http: &dyn PluginHttpClient,
) -> (Vec<ExternalItem>, Option<String>) {
    let base = config.base_url.trim_end_matches('/');
    let mut items = Vec::new();
    let mut errors = Vec::new();

    let mut timed_out = false;
    let concurrency = if config.show_route || config.show_concurrency {
        let url = format!("{base}/v1/magpie/concurrency");
        match http.get_text_classified(&url, &[], TIMEOUT) {
            Ok(body) => concurrency_sample(&body)
                .map_err(|error| errors.push(error))
                .ok(),
            Err(err) => {
                timed_out = err.timed_out;
                errors.push(err.message);
                None
            }
        }
    } else {
        None
    };

    if config.show_route {
        let url = format!("{base}/v1/magpie/trace");
        // Historical traces and live concurrency can fail independently.
        let trace = http
            .get_text(&url, &[], TIMEOUT)
            .and_then(|json| serde_json::from_str(&json).map_err(|e| e.to_string()))
            .map_err(|error| errors.push(error))
            .ok();
        let live = concurrency.as_ref().map_or_else(
            || routes::Live::unavailable(timed_out),
            routes::Live::from_sample,
        );
        // Keep the status row even if both endpoints fail. Never reuse a
        // previous count or infer activity from a historical trace.
        items.push(route_item(trace.unwrap_or_default(), live));
    }

    if config.show_today_usage {
        let url = format!("{base}/v1/magpie/usage/requests?period=today&limit=1");
        match http.get_text(&url, &[], TIMEOUT) {
            Ok(body) => match parse_today_usage(&body, config.show_usage_cost) {
                Ok(item) => items.push(item),
                Err(err) => errors.push(err),
            },
            Err(err) => errors.push(err),
        }
    }

    if config.show_concurrency
        && let Some(sample) = concurrency.as_ref()
    {
        match concurrency_item(sample) {
            Ok(item) => items.push(item),
            Err(err) => errors.push(err),
        }
    }

    // Always pass ?kept=1 so Magpie never refreshes upstream quota endpoints unexpectedly.
    let quotas_url = format!("{base}/v1/magpie/quotas?kept=1");
    match http.get_text(&quotas_url, &[], TIMEOUT) {
        Ok(body) => match parse_quotas(&body, config.show_remaining, &config.include_accounts) {
            Ok(quota_items) => items.extend(quota_items),
            Err(err) => errors.push(err),
        },
        Err(err) => errors.push(err),
    }

    let summary_error = if items.is_empty() && !errors.is_empty() {
        Some(errors.remove(0))
    } else {
        errors.into_iter().next()
    };
    (items, summary_error)
}

fn route_provider_name(route: &TraceRoute) -> String {
    if let Some(matched) = route.order.iter().find(|entry| {
        !entry.name.trim().is_empty()
            && (entry.provider == route.provider || entry.id == route.provider)
    }) {
        return matched.name.trim().to_owned();
    }
    if !route.provider.trim().is_empty() {
        return title_case_provider(route.provider.trim());
    }
    if let Some(group) = route.group.as_ref().filter(|g| !g.name.trim().is_empty()) {
        return group.name.trim().to_owned();
    }
    if let Some(last) = route.model.rsplit('/').next().filter(|s| !s.is_empty()) {
        return last.to_owned();
    }
    String::new()
}

pub fn parse_route(
    trace_json: &str,
    concurrency_json: Option<&str>,
) -> Result<ExternalItem, String> {
    let trace = serde_json::from_str(trace_json).map_err(|e| e.to_string())?;
    let live = match concurrency_json.map(concurrency_sample) {
        Some(Ok(sample)) => routes::Live::from_sample(&sample),
        Some(Err(_)) => routes::Live::unavailable(false),
        None => routes::Live::default(),
    };
    Ok(route_item(trace, live))
}

fn route_item(trace: TraceResponse, live: routes::Live) -> ExternalItem {
    let latest = trace.routes.iter().rev().find(|route| route.done);
    let level = match latest {
        _ if live.waiting > 0 => ExternalLevel::High,
        _ if live.count.is_some_and(|n| n > 0) => ExternalLevel::Normal,
        Some(route) if routes::failed(route) && (route.status == 0 || route.status >= 500) => {
            ExternalLevel::Critical
        }
        Some(route) if routes::failed(route) || route.tries.len() > 1 => ExternalLevel::High,
        _ => ExternalLevel::Normal,
    };

    let mut details = live.details();
    routes::append_recent(&mut details, &trace.routes);
    if let Some(route) = latest {
        let prov = route_provider_name(route);
        let model = route.model.trim();
        let last_route = match (prov.is_empty(), model.is_empty()) {
            (false, false) => format!("{prov} · {model}"),
            (false, true) => prov,
            (true, false) => model.to_owned(),
            (true, true) => String::new(),
        };
        if !last_route.is_empty() {
            details.push((tr!("plugins.magpie.detail.lastRoute"), last_route));
        }
        if let Some(group) = route.group.as_ref().filter(|g| !g.name.trim().is_empty()) {
            let group_text = if group.routing.trim().is_empty() {
                group.name.trim().to_owned()
            } else {
                format!("{} ({})", group.name.trim(), group.routing.trim())
            };
            details.push((tr!("plugins.magpie.detail.routeGroup"), group_text));
        }
        if route.ms > 0 || route.tokens > 0 {
            let metric_text = match (route.ms > 0, route.tokens > 0) {
                (true, true) => {
                    format!("{} ms · {}", route.ms, format_compact_tokens(route.tokens))
                }
                (true, false) => format!("{} ms", route.ms),
                (false, true) => format_compact_tokens(route.tokens),
                (false, false) => String::new(),
            };
            details.push((tr!("plugins.magpie.detail.latencyTokens"), metric_text));
        }
        if route.tries.len() > 1 {
            let timeline = route
                .tries
                .iter()
                .map(|attempt| {
                    let who = if !attempt.id.trim().is_empty() {
                        attempt.id.trim()
                    } else {
                        attempt.model.trim()
                    };
                    if attempt.status > 0 {
                        format!("{who}({})", attempt.status)
                    } else if attempt
                        .fail
                        .as_deref()
                        .is_some_and(|f| !f.trim().is_empty())
                    {
                        format!("{who}(ERR)")
                    } else {
                        who.to_owned()
                    }
                })
                .collect::<Vec<_>>()
                .join(" → ");
            details.push((tr!("plugins.magpie.detail.routeTries"), timeline));
        }
    }
    if trace.totals.requests > 0 || trace.totals.rerouted > 0 || trace.totals.errors > 0 {
        details.push((
            tr!("plugins.magpie.detail.routeTotals"),
            tr!(
                "plugins.magpie.detail.routeTotalsValue",
                requests = trace.totals.requests,
                rerouted = trace.totals.rerouted,
                errors = trace.totals.errors
            ),
        ));
    }

    let history_value = live.count.map(|n| (n as f32 / 4.0).min(1.));
    let tooltip = details.first().map(|(_, state)| state.clone());
    ExternalItem {
        id: "magpie:route".into(),
        provider: PROVIDER_ID.into(),
        provider_name: PROVIDER_NAME.into(),
        label: tr!("plugins.magpie.routeShort"),
        name: tr!("plugins.magpie.routeName"),
        value: live.count.map(|n| n.to_string()).unwrap_or_default(),
        widest: "88".into(),
        tone: ExternalTone::Plugin,
        level,
        tooltip,
        details,
        history_value,
        history: Vec::new(),
        magpie_quota: None,
    }
}

pub fn format_compact_tokens(tokens: u64) -> String {
    if tokens >= 1_000_000_000 {
        format!("{:.2}B", tokens as f64 / 1_000_000_000.0)
    } else if tokens >= 1_000_000 {
        format!("{:.1}M", tokens as f64 / 1_000_000.0)
    } else if tokens >= 1_000 {
        format!("{:.1}K", tokens as f64 / 1_000.0)
    } else {
        tokens.to_string()
    }
}

pub fn parse_today_usage(json: &str, show_cost: bool) -> Result<ExternalItem, String> {
    let parsed: UsageResponse = serde_json::from_str(json).map_err(|e| e.to_string())?;
    let mut calls = 0u64;
    let mut errors = 0u64;
    let mut input = 0u64;
    let mut output = 0u64;
    let mut cache_read = 0u64;
    let mut cache_write = 0u64;
    let mut reasoning = 0u64;
    let mut cost = 0.0f64;

    for b in &parsed.series {
        calls = calls.saturating_add(b.calls);
        errors = errors.saturating_add(b.errors);
        input = input.saturating_add(b.input);
        output = output.saturating_add(b.output);
        cache_read = cache_read.saturating_add(b.cache_read);
        cache_write = cache_write.saturating_add(b.cache_write);
        reasoning = reasoning.saturating_add(b.reasoning);
        if b.cost.is_finite() {
            cost += b.cost;
        }
    }
    if calls == 0 {
        calls = parsed.total;
    }

    let total_tokens = input
        .saturating_add(output)
        .saturating_add(cache_read)
        .saturating_add(cache_write)
        .saturating_add(reasoning);
    let compact = format_compact_tokens(total_tokens);
    let value = if show_cost && cost > 0.0 {
        format!("{compact} ${cost:.2}")
    } else {
        compact
    };

    let mut details = vec![
        (
            tr!("plugins.magpie.detail.requests"),
            tr!("plugins.magpie.detail.requestsValue", calls = calls),
        ),
        (
            tr!("plugins.magpie.detail.tokens"),
            format_compact_tokens(total_tokens),
        ),
        (
            tr!("plugins.magpie.detail.inputOutput"),
            tr!(
                "plugins.magpie.detail.tokensPair",
                input = format_compact_tokens(input),
                output = format_compact_tokens(output)
            ),
        ),
    ];
    if cache_read > 0 {
        details.push((
            tr!("plugins.magpie.detail.cacheRead"),
            format_compact_tokens(cache_read),
        ));
    }
    if errors > 0 {
        details.push((tr!("plugins.magpie.detail.errors"), errors.to_string()));
    }
    if show_cost || cost > 0.0 {
        details.push((tr!("plugins.magpie.detail.cost"), format!("${cost:.4}")));
    }
    if let Some(model) = parsed
        .rows
        .first()
        .and_then(|row| row.model.as_deref())
        .map(str::trim)
        .filter(|m| !m.is_empty())
    {
        details.push((tr!("plugins.magpie.detail.lastModel"), model.to_owned()));
    }

    Ok(ExternalItem {
        id: "magpie:today".into(),
        provider: PROVIDER_ID.into(),
        provider_name: PROVIDER_NAME.into(),
        label: PROVIDER_NAME.into(),
        name: tr!("plugins.magpie.todayName"),
        value,
        widest: if show_cost {
            "888.8M $88.88".into()
        } else {
            "888.8M".into()
        },
        tone: ExternalTone::Plugin,
        level: if errors > 0 && calls > 0 && errors * 4 >= calls {
            ExternalLevel::High
        } else {
            ExternalLevel::Normal
        },
        tooltip: Some(format!("{PROVIDER_NAME} · {calls}")),
        details,
        history_value: None,
        history: Vec::new(),
        magpie_quota: None,
    })
}

pub fn parse_concurrency(json: &str) -> Result<ExternalItem, String> {
    concurrency_item(&concurrency_sample(json)?)
}

fn concurrency_item(parsed: &ConcurrencyResponse) -> Result<ExternalItem, String> {
    let requests = match (parsed.requests, parsed.active.as_ref()) {
        (Some(count), _) => count,
        (None, Some(active)) => active.len() as u64,
        (None, None) => return Err("Magpie concurrency sample has no request count or list".into()),
    };
    let tools = parsed.tools.unwrap_or(0);
    let waiting = parsed.waiting.unwrap_or(0);
    let value = if waiting > 0 {
        format!("{requests}+{waiting}")
    } else {
        requests.to_string()
    };

    Ok(ExternalItem {
        id: "magpie:concurrency".into(),
        provider: PROVIDER_ID.into(),
        provider_name: PROVIDER_NAME.into(),
        label: tr!("plugins.magpie.concurrencyShort"),
        name: tr!("plugins.magpie.concurrencyName"),
        value,
        widest: "88+88".into(),
        tone: ExternalTone::Plugin,
        level: if waiting > 0 {
            ExternalLevel::High
        } else {
            ExternalLevel::Normal
        },
        tooltip: None,
        details: vec![
            (
                tr!("plugins.magpie.detail.activeRequests"),
                requests.to_string(),
            ),
            (tr!("plugins.magpie.detail.activeTools"), tools.to_string()),
            (tr!("plugins.magpie.detail.waiting"), waiting.to_string()),
        ],
        history_value: None,
        history: Vec::new(),
        magpie_quota: None,
    })
}

fn title_case_provider(provider: &str) -> String {
    let mut chars = provider.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

fn clipped_label(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        text.to_owned()
    } else {
        text.chars().take(max_chars).collect()
    }
}

fn account_matches(
    filter: &[String],
    key: &str,
    provider: &str,
    name: &str,
    user: Option<&str>,
    alias: Option<&str>,
) -> bool {
    if filter.is_empty() {
        return true;
    }
    let key_l = key.to_ascii_lowercase();
    let prov_l = provider.to_ascii_lowercase();
    let name_l = name.to_ascii_lowercase();
    let user_l = user.unwrap_or_default().trim().to_ascii_lowercase();
    let alias_l = alias.unwrap_or_default().trim().to_ascii_lowercase();
    filter.iter().any(|pattern| {
        let p = pattern.trim().to_ascii_lowercase();
        !p.is_empty()
            && (key_l == p
                || prov_l == p
                || name_l == p
                || key_l.contains(&p)
                || (!user_l.is_empty() && (user_l == p || user_l.contains(&p)))
                || (!alias_l.is_empty() && (alias_l == p || alias_l.contains(&p))))
    })
}

fn format_balance_value(value: &serde_json::Value, unit: Option<&str>) -> Option<String> {
    match value {
        serde_json::Value::String(s) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        }
        serde_json::Value::Number(n) => {
            let val = n.as_f64().filter(|v| v.is_finite())?;
            if let Some(unit) = unit.map(str::trim).filter(|u| !u.is_empty()) {
                if val.fract().abs() < 1e-6 {
                    Some(format!("{val:.0} {unit}"))
                } else {
                    Some(format!("{val:.2} {unit}"))
                }
            } else {
                Some(format!("${val:.2}"))
            }
        }
        _ => None,
    }
}

fn compact_balance_display(full: &str) -> String {
    let trimmed = full.trim();
    let cut_at = [" (", "（"]
        .iter()
        .filter_map(|sep| trimmed.find(sep))
        .min()
        .unwrap_or(trimmed.len());
    let head = trimmed[..cut_at].trim();
    let base = if head.is_empty() { trimmed } else { head };
    clipped_label(base, 14)
}

fn window_is_balance_placeholder(window: &QuotaWindow) -> bool {
    window
        .balance
        .as_ref()
        .and_then(|v| format_balance_value(v, window.unit.as_deref()))
        .is_some()
        && window.limit.is_none()
        && window.used.unwrap_or(0.0) <= 0.0
        && window.unlimited != Some(true)
}

fn entry_balance_full(entry: &QuotaEntry) -> Option<String> {
    entry
        .balance
        .as_ref()
        .and_then(|v| format_balance_value(v, None))
        .or_else(|| {
            entry.windows.iter().find_map(|w| {
                w.balance
                    .as_ref()
                    .and_then(|v| format_balance_value(v, w.unit.as_deref()))
            })
        })
}

fn short_account_tag(user: Option<&str>, alias: Option<&str>) -> Option<String> {
    let raw = user
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| alias.map(str::trim).filter(|s| !s.is_empty()))?;
    let trimmed = if let Some((head, _)) = raw.split_once('@') {
        let head = head.trim();
        if head.is_empty() { raw } else { head }
    } else if let Some((head, _)) = raw.split_once('$') {
        let head = head.trim();
        if head.is_empty() { raw } else { head }
    } else {
        raw
    };
    Some(trimmed.to_owned())
}

fn window_used_percent(window: &QuotaWindow) -> Option<f64> {
    if window.unlimited == Some(true) {
        return Some(0.0);
    }
    if window_is_balance_placeholder(window) {
        return None;
    }
    if let Some(used) = window.used.filter(|v| v.is_finite()) {
        return Some(used.clamp(0.0, 100.0));
    }
    window
        .remaining
        .filter(|v| v.is_finite())
        .map(|rem| (100.0 - rem).clamp(0.0, 100.0))
}

fn reset_time(value: &serde_json::Value) -> Option<i64> {
    let target_unix_secs: i64 = match value {
        serde_json::Value::String(s) => {
            time::OffsetDateTime::parse(s.trim(), &time::format_description::well_known::Rfc3339)
                .ok()?
                .unix_timestamp()
        }
        serde_json::Value::Number(n) => {
            let raw = n.as_i64()?;
            if raw > 10_000_000_000 {
                raw / 1000
            } else {
                raw
            }
        }
        _ => return None,
    };
    Some(target_unix_secs)
}

fn format_reset_hint(value: &serde_json::Value) -> Option<String> {
    let target_unix_secs = reset_time(value)?;
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let delta = target_unix_secs.saturating_sub(now_secs);
    if delta <= 0 {
        return None;
    }
    let minutes = (delta / 60).max(1);
    if minutes < 60 {
        Some(tr!(
            "plugins.magpie.detail.resetInMinutes",
            minutes = minutes
        ))
    } else if minutes < 24 * 60 {
        Some(tr!(
            "plugins.magpie.detail.resetInHours",
            hours = minutes / 60,
            minutes = minutes % 60
        ))
    } else {
        Some(tr!(
            "plugins.magpie.detail.resetInDays",
            days = minutes / (24 * 60),
            hours = (minutes % (24 * 60)) / 60
        ))
    }
}

pub fn parse_quotas(
    json: &str,
    show_remaining: bool,
    include_accounts: &[String],
) -> Result<Vec<ExternalItem>, String> {
    let parsed: QuotaList = serde_json::from_str(json).map_err(|e| e.to_string())?;
    let mut entries = Vec::with_capacity(parsed.data.len());
    let mut first_entry_err = None;
    for raw in parsed.data {
        match serde_json::from_value::<QuotaEntry>(raw) {
            Ok(entry) => entries.push(entry),
            Err(err) => {
                if first_entry_err.is_none() {
                    first_entry_err = Some(err.to_string());
                }
            }
        }
    }
    if entries.is_empty()
        && let Some(err) = first_entry_err
    {
        return Err(err);
    }

    let now = super::epoch_ms() / 1000;
    let mut provider_counts: HashMap<String, usize> = HashMap::new();
    let mut base_key_counts: HashMap<String, usize> = HashMap::new();
    for entry in &entries {
        let provider_raw = entry.provider.trim();
        if provider_raw.is_empty() {
            continue;
        }
        let usable = entry
            .windows
            .iter()
            .any(|w| window_used_percent(w).is_some())
            || entry_balance_full(entry).is_some();
        if usable || entry.error.as_deref().is_some_and(|e| !e.trim().is_empty()) {
            *provider_counts
                .entry(provider_raw.to_ascii_lowercase())
                .or_insert(0) += 1;
            let name_raw = entry.name.trim();
            let base_key = if name_raw.is_empty() || name_raw.eq_ignore_ascii_case(provider_raw) {
                provider_raw.to_owned()
            } else {
                format!("{provider_raw}:{name_raw}")
            };
            *base_key_counts
                .entry(base_key.to_ascii_lowercase())
                .or_insert(0) += 1;
        }
    }

    let mut used_keys: HashSet<String> = HashSet::new();
    let mut items = Vec::new();
    for entry in entries {
        let provider_raw = entry.provider.trim();
        if provider_raw.is_empty() {
            continue;
        }
        let name_raw = entry.name.trim();
        let base_key = if name_raw.is_empty() || name_raw.eq_ignore_ascii_case(provider_raw) {
            provider_raw.to_owned()
        } else {
            format!("{provider_raw}:{name_raw}")
        };
        let duplicated_base = base_key_counts
            .get(&base_key.to_ascii_lowercase())
            .copied()
            .unwrap_or(0)
            > 1;
        let acct_tag = if duplicated_base {
            short_account_tag(entry.user.as_deref(), entry.alias.as_deref())
        } else {
            None
        };
        let candidate_key = match &acct_tag {
            Some(tag) => format!("{base_key}:{tag}"),
            None => base_key,
        };
        let mut account_key = candidate_key.clone();
        if !used_keys.insert(account_key.to_ascii_lowercase()) {
            let mut suffix = 2usize;
            loop {
                let next = format!("{candidate_key}#{suffix}");
                if used_keys.insert(next.to_ascii_lowercase()) {
                    account_key = next;
                    break;
                }
                suffix += 1;
            }
        }
        if !account_matches(
            include_accounts,
            &account_key,
            provider_raw,
            name_raw,
            entry.user.as_deref(),
            entry.alias.as_deref(),
        ) {
            continue;
        }

        let percent_windows: Vec<(&QuotaWindow, f64)> = entry
            .windows
            .iter()
            .filter_map(|w| window_used_percent(w).map(|used| (w, used)))
            .collect();
        let balance_full = entry_balance_full(&entry);

        if percent_windows.is_empty() && balance_full.is_none() {
            continue;
        }

        let has_meaningful_percent = percent_windows.iter().any(|(w, used)| {
            *used > 0.0 || w.limit.is_some() || w.unlimited == Some(true) || w.aside != Some(true)
        });

        let prov_title = title_case_provider(provider_raw);
        let multiple = provider_counts
            .get(&provider_raw.to_ascii_lowercase())
            .copied()
            .unwrap_or(0)
            > 1;
        let label = if let Some(tag) = acct_tag.as_deref() {
            clipped_label(tag, 10)
        } else if multiple && !name_raw.is_empty() {
            clipped_label(name_raw, 10)
        } else {
            clipped_label(&prov_title, 10)
        };
        let base_title = if name_raw.is_empty() || name_raw.eq_ignore_ascii_case(provider_raw) {
            tr!("plugins.magpie.quotaLabel", provider = prov_title.clone())
        } else {
            format!("{prov_title} ({name_raw})")
        };
        let display_title = match acct_tag.as_deref() {
            Some(tag) => format!("{base_title} · {tag}"),
            None => base_title,
        };

        let (value, widest, level, history_value) = if (has_meaningful_percent
            || balance_full.is_none())
            && let Some((_, max_used)) = percent_windows
                .iter()
                .max_by(|a, b| a.1.total_cmp(&b.1))
                .copied()
        {
            let shown = if show_remaining {
                (100.0 - max_used).clamp(0.0, 100.0)
            } else {
                max_used
            };
            let level = if max_used >= 90.0 {
                ExternalLevel::Critical
            } else if max_used >= 75.0 {
                ExternalLevel::High
            } else {
                ExternalLevel::Normal
            };
            (
                format!("{shown:.0}%"),
                "100%".into(),
                level,
                Some((shown / 100.0).clamp(0.0, 1.0) as f32),
            )
        } else if let Some(bal) = balance_full.as_deref() {
            let compact = compact_balance_display(bal);
            let widest = if compact.chars().count() > 7 {
                compact.clone()
            } else {
                "$888.88".into()
            };
            (compact, widest, ExternalLevel::Normal, None)
        } else {
            continue;
        };

        let mut details = Vec::new();
        if let Some(plan) = entry
            .plan
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            details.push((tr!("plugins.magpie.detail.plan"), plan.to_owned()));
        }
        if let Some(user) = entry
            .user
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            details.push((tr!("plugins.magpie.detail.user"), user.to_owned()));
        }
        if let Some(bal) = balance_full {
            details.push((tr!("plugins.magpie.detail.balance"), bal));
        }
        for window in &entry.windows {
            let win_name = if window.name.trim().is_empty() {
                "Quota".to_owned()
            } else {
                window.name.trim().to_owned()
            };
            let text = if window.unlimited == Some(true) {
                tr!("plugins.magpie.detail.unlimited")
            } else if let Some(custom_text) = window
                .display
                .as_deref()
                .or(window.text.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                custom_text.to_owned()
            } else if let Some(bal) = window
                .balance
                .as_ref()
                .and_then(|v| format_balance_value(v, window.unit.as_deref()))
            {
                bal
            } else if let Some(used) = window_used_percent(window) {
                let pct = if show_remaining {
                    tr!(
                        "plugins.magpie.detail.remaining",
                        value = format!("{:.0}%", (100.0 - used).clamp(0.0, 100.0))
                    )
                } else {
                    tr!("plugins.magpie.detail.used", value = format!("{used:.0}%"))
                };
                if let Some(reset) = window.resets_at.as_ref().and_then(format_reset_hint) {
                    format!("{pct} · {reset}")
                } else {
                    pct
                }
            } else {
                continue;
            };
            details.push((win_name, text));
        }

        let mut tooltip_parts = Vec::new();
        if let Some((_, max_used)) = percent_windows
            .iter()
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .copied()
        {
            let shown = if show_remaining {
                tr!(
                    "plugins.magpie.detail.remainingShort",
                    value = format!("{:.0}%", (100.0 - max_used).clamp(0.0, 100.0))
                )
            } else {
                tr!(
                    "plugins.magpie.detail.usedShort",
                    value = format!("{max_used:.0}%")
                )
            };
            tooltip_parts.push(shown);
        }
        if let Some(err) = entry
            .error
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            tooltip_parts.push(err.to_owned());
        }

        let magpie_quota = quotas::account(&entry, show_remaining, now);
        items.push(ExternalItem {
            id: format!("magpie:quota:{account_key}"),
            provider: PROVIDER_ID.into(),
            provider_name: PROVIDER_NAME.into(),
            label,
            name: display_title,
            value,
            widest,
            tone: ExternalTone::Plugin,
            level,
            tooltip: (!tooltip_parts.is_empty()).then(|| tooltip_parts.join(" · ")),
            details,
            history_value,
            history: Vec::new(),
            magpie_quota,
        });
    }

    Ok(items)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_today_usage_and_cost() {
        let payload = r#"{
            "period": "today",
            "total": 3,
            "rows": [{ "model": "claude-sonnet-4-5" }],
            "series": [
                { "calls": 2, "errors": 0, "input": 1000000, "output": 500000, "cache_read": 2500000, "cost": 1.25 },
                { "calls": 1, "errors": 1, "input": 200000, "output": 50000, "cache_read": 0, "cost": 0.25 }
            ]
        }"#;
        let item = parse_today_usage(payload, false).unwrap();
        assert_eq!(item.id, "magpie:today");
        assert_eq!(item.value, "4.2M");
        assert_eq!(item.level, ExternalLevel::High);
        assert!(item.details.iter().any(|(_, v)| v == "claude-sonnet-4-5"));

        let with_cost = parse_today_usage(payload, true).unwrap();
        assert_eq!(with_cost.value, "4.2M $1.50");
    }

    #[test]
    fn parses_concurrency_payload() {
        let payload = r#"{"active": [{}, {}], "requests": 2, "tools": 3, "waiting": 1}"#;
        let item = parse_concurrency(payload).unwrap();
        assert_eq!(item.id, "magpie:concurrency");
        assert_eq!(item.value, "2+1");
        assert_eq!(item.level, ExternalLevel::High);
    }

    #[test]
    fn parses_quotas_remaining_and_disambiguates_multiple_accounts() {
        let payload = r#"{
            "object": "list",
            "data": [
                {
                    "provider": "claude",
                    "name": "work",
                    "plan": "Max",
                    "windows": [
                        { "name": "5h", "used": 80.0, "remaining": 20.0 }
                    ]
                },
                {
                    "provider": "claude",
                    "name": "personal",
                    "windows": [
                        { "name": "5h", "used": 95.0 }
                    ]
                },
                {
                    "provider": "deepseek",
                    "name": "",
                    "balance": 12.345
                },
                {
                    "provider": "broken",
                    "name": "offline",
                    "error": "timeout"
                }
            ]
        }"#;
        let used = parse_quotas(payload, false, &[]).unwrap();
        assert_eq!(used.len(), 3);
        assert_eq!(used[0].id, "magpie:quota:claude:work");
        assert_eq!(used[0].label, "work");
        assert_eq!(used[0].value, "80%");
        assert_eq!(used[0].level, ExternalLevel::High);
        assert_eq!(used[0].history_value, Some(0.8));

        assert_eq!(used[1].id, "magpie:quota:claude:personal");
        assert_eq!(used[1].value, "95%");
        assert_eq!(used[1].level, ExternalLevel::Critical);

        assert_eq!(used[2].id, "magpie:quota:deepseek");
        assert_eq!(used[2].value, "$12.35");

        let remaining = parse_quotas(payload, true, &["personal".into()]).unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].value, "5%");
        assert_eq!(remaining[0].history_value, Some(0.05));
    }

    #[test]
    fn poll_magpie_always_requests_kept_one_on_quotas() {
        struct RecordingHttp(std::sync::Mutex<Vec<String>>);
        impl PluginHttpClient for RecordingHttp {
            fn get_text(
                &self,
                url: &str,
                _headers: &[(String, String)],
                _timeout: Duration,
            ) -> Result<String, String> {
                self.0.lock().unwrap().push(url.to_owned());
                if url.contains("/quotas") {
                    Ok(r#"{"object":"list","data":[]}"#.into())
                } else {
                    Ok(r#"{"total":0,"series":[],"rows":[]}"#.into())
                }
            }
        }
        let http = RecordingHttp(std::sync::Mutex::new(Vec::new()));
        let cfg = MagpiePluginConfig::default();
        let (items, err) = poll_magpie(&cfg, &http);
        assert_eq!(err, None);
        let urls = http.0.lock().unwrap().clone();
        assert!(urls.iter().any(|u| u.ends_with("/v1/magpie/quotas?kept=1")));
        assert!(urls.iter().any(|u| u.ends_with("/v1/magpie/trace")));
        assert!(urls.iter().any(|u| u.ends_with("/v1/magpie/concurrency")));
        assert_eq!(
            items.first().map(|item| item.id.as_str()),
            Some("magpie:route")
        );
    }

    #[test]
    fn parses_route_idle_active_waiting_rerouted_and_error() {
        let idle = parse_route(
            r#"{"totals":{"requests":0,"rerouted":0,"errors":0},"routes":[]}"#,
            None,
        )
        .unwrap();
        assert_eq!(idle.id, "magpie:route");
        assert_eq!(idle.level, ExternalLevel::Normal);

        let completed_payload = r#"{
            "totals": {"requests": 12, "rerouted": 1, "errors": 0},
            "routes": [{
                "model": "claude-sonnet-4-5",
                "provider": "anthropic",
                "group": {"name": "default", "routing": "failover"},
                "order": [{"id": "anthropic", "provider": "anthropic", "name": "Anthropic"}],
                "tries": [{"id": "anthropic", "status": 200, "ms": 240}],
                "done": true,
                "status": 200,
                "ms": 255,
                "tokens": 1800
            }]
        }"#;
        let ok_route = parse_route(
            completed_payload,
            Some(r#"{"active":[],"requests":0,"waiting":0}"#),
        )
        .unwrap();
        assert_eq!(ok_route.value, "0");
        assert!(
            ok_route
                .details
                .iter()
                .any(|(_, text)| text.contains("255 ms"))
        );
        assert_eq!(ok_route.level, ExternalLevel::Normal);

        let active_route = parse_route(
            completed_payload,
            Some(r#"{"active":[{"provider":"codex"}],"requests":2,"waiting":0}"#),
        )
        .unwrap();
        assert_eq!(active_route.value, "1");
        assert!(active_route.details.iter().any(|(key, _)| key == "codex"));
        assert_eq!(active_route.level, ExternalLevel::Normal);

        let waiting_route = parse_route(
            completed_payload,
            Some(r#"{"active":[{"provider":"codex"}],"requests":2,"waiting":1}"#),
        )
        .unwrap();
        assert_eq!(waiting_route.value, "1");
        assert_eq!(waiting_route.level, ExternalLevel::High);

        let rerouted_payload = r#"{
            "totals": {"requests": 5, "rerouted": 1, "errors": 0},
            "routes": [{
                "model": "claude-sonnet-4-5",
                "provider": "backup",
                "order": [{"id": "backup", "provider": "backup", "name": "Backup"}],
                "tries": [
                    {"id": "primary", "status": 429, "ms": 80},
                    {"id": "backup", "status": 200, "ms": 310}
                ],
                "done": true,
                "status": 200,
                "ms": 390,
                "tokens": 500
            }]
        }"#;
        let rerouted = parse_route(rerouted_payload, None).unwrap();
        assert!(rerouted.value.is_empty());
        assert!(
            rerouted
                .details
                .iter()
                .any(|(_, text)| text.contains("primary(429)"))
        );
        assert_eq!(rerouted.level, ExternalLevel::High);

        let error_payload = r#"{
            "totals": {"requests": 5, "rerouted": 0, "errors": 1},
            "routes": [{
                "model": "gpt-5",
                "provider": "openai",
                "order": [{"id": "openai", "provider": "openai", "name": "OpenAI"}],
                "tries": [{"id": "openai", "status": 500, "ms": 120, "fail": "upstream error"}],
                "done": true,
                "status": 500,
                "ms": 120
            }]
        }"#;
        let errored = parse_route(error_payload, None).unwrap();
        assert!(errored.value.is_empty());
        assert!(errored.details.iter().any(|(_, text)| text.contains("500")));
        assert_eq!(errored.level, ExternalLevel::Critical);
    }

    #[test]
    fn route_badge_counts_only_distinct_live_targets_and_keeps_details() {
        let history = r#"{"routes":[
            {"provider":"past","done":true,"status":503},
            {"provider":"delayed","done":false}
        ]}"#;
        let live = r#"{"requests":3,"waiting":1,"active":[
            {"provider":"primary","model":"model-a"},
            {"provider":" Primary ","model":"model-b"},
            {"group":{"name":"backup"}},
            {"provider":"queued","state":"waiting"},
            {"provider":"offline","state":"stopped"},
            {"provider":"bad","status":502},
            {"provider":"cancelled","state":"cancelled"},
            {"provider":"worker","type":"tool"},
            {"provider":"old","done":true}
        ]}"#;
        let item = parse_route(history, Some(live)).unwrap();
        assert_eq!(item.value, "2");
        for name in ["primary", "backup", "queued", "offline", "bad"] {
            assert_eq!(item.details.iter().filter(|(k, _)| k == name).count(), 1);
        }
        assert!(
            item.details
                .iter()
                .any(|(k, v)| k == "primary" && v.contains('2'))
        );
        assert!(item.details.iter().any(|(_, v)| v.contains("503")));
        assert!(
            item.details
                .iter()
                .any(|(k, v)| k == "bad" && v.contains("502"))
        );
        assert!(
            !item
                .details
                .iter()
                .any(|(k, _)| k == "worker" || k == "old")
        );
        let idle = parse_route(
            history,
            Some(r#"{"requests":0,"waiting":2,"active":[{"provider":"stale"}]}"#),
        )
        .unwrap();
        assert_eq!(idle.value, "0");
        for unavailable in [
            None,
            Some("invalid"),
            Some(r#"{"requests":4,"active":null}"#),
        ] {
            assert!(parse_route(history, unavailable).unwrap().value.is_empty());
        }
    }

    #[test]
    fn only_live_evidence_can_produce_idle_and_an_unknown_is_not_a_zero_sample() {
        let history = r#"{"routes":[{"provider":"last","done":true,"status":200},{"provider":"outdated","done":false}]}"#;
        for sample in [
            r#"{"requests":0}"#,
            r#"{"active":[]}"#,
            r#"{"active":null,"requests":0,"waiting":2}"#,
            r#"{"active":[{"state":"waiting","provider":"queued"}]}"#,
        ] {
            let route = parse_route(history, Some(sample)).unwrap();
            assert_eq!(route.value, "0", "{sample}");
            assert_eq!(route.history_value, Some(0.));
            assert_eq!(
                route.details[0].1,
                tr!("plugins.magpie.detail.routeStateIdle")
            );
        }
        for sample in [
            None,
            Some("{}"),
            Some(r#"{"active":null}"#),
            Some(r#"{"requests":3,"active":[]}"#),
            Some(r#"{"active":[{}]}"#),
            Some(r#"{"active":[{"provider":"known"},{}]}"#),
        ] {
            let route = parse_route(history, sample).unwrap();
            assert!(route.value.is_empty(), "{sample:?}");
            assert_eq!(route.history_value, None);
            assert_eq!(
                route.details[0].1,
                tr!("plugins.magpie.detail.routeStateUnknown")
            );
        }
        for sample in [
            "{",
            r#"{"error":"busy","requests":0,"active":[]}"#,
            r#"{"ok":false,"active":[]}"#,
            r#"{"success":false,"requests":0}"#,
        ] {
            let route = parse_route(history, Some(sample)).unwrap();
            assert!(route.value.is_empty());
            assert_eq!(
                route.details[0].1,
                tr!("plugins.magpie.detail.routeStateUnavailable")
            );
        }
    }

    #[test]
    fn a_transport_timeout_is_distinct_from_a_failure_even_without_trace() {
        use crate::ports::PluginHttpFailure;

        struct NoRoute(bool);
        impl PluginHttpClient for NoRoute {
            fn get_text(
                &self,
                url: &str,
                _: &[(String, String)],
                _: Duration,
            ) -> Result<String, String> {
                if url.ends_with("/trace") {
                    Err("no trace".into())
                } else if url.contains("/usage/") {
                    Ok(r#"{"series":[{"input":1600000}]}"#.into())
                } else {
                    Ok(r#"{"data":[]}"#.into())
                }
            }

            fn get_text_classified(
                &self,
                url: &str,
                _: &[(String, String)],
                _: Duration,
            ) -> Result<String, PluginHttpFailure> {
                assert!(url.ends_with("/concurrency"));
                Err(PluginHttpFailure {
                    // Deliberately identical diagnostics. Only the
                    // transport can tell whether it really timed out.
                    message: "timeout or failure".into(),
                    timed_out: self.0,
                })
            }
        }
        for (timeout, expected) in [
            (true, tr!("plugins.magpie.detail.routeStateTimeout")),
            (false, tr!("plugins.magpie.detail.routeStateUnavailable")),
        ] {
            let (items, error) = poll_magpie(&MagpiePluginConfig::default(), &NoRoute(timeout));
            assert!(error.is_some());
            let route = items.iter().find(|item| item.id == "magpie:route").unwrap();
            assert_eq!(route.details[0].1, expected);
            assert!(route.value.is_empty());
            assert_eq!(route.history_value, None);
            assert!(
                items
                    .iter()
                    .any(|item| item.id == "magpie:today" && item.value == "1.6M")
            );
        }
    }

    #[test]
    fn failed_trace_keeps_live_route_and_todays_usage() {
        struct OnlyLive;
        impl PluginHttpClient for OnlyLive {
            fn get_text(
                &self,
                url: &str,
                _: &[(String, String)],
                _: Duration,
            ) -> Result<String, String> {
                if url.ends_with("/trace") {
                    Err("trace unavailable".into())
                } else if url.ends_with("/concurrency") {
                    Ok(r#"{"requests":2,"active":[{"provider":"one"},{"provider":"one"}]}"#.into())
                } else if url.contains("/usage/") {
                    Ok(r#"{"series":[{"input":1600000}]}"#.into())
                } else {
                    Ok(r#"{"data":[]}"#.into())
                }
            }
        }
        let (items, error) = poll_magpie(&MagpiePluginConfig::default(), &OnlyLive);
        assert!(error.is_some());
        assert!(
            items
                .iter()
                .any(|item| item.id == "magpie:route" && item.value == "1")
        );
        assert!(
            items
                .iter()
                .any(|item| item.id == "magpie:today" && item.value == "1.6M")
        );
    }

    #[test]
    fn parses_string_balances_multi_accounts_null_slices_and_skips_bad_entries() {
        let payload = r#"{
            "object": "list",
            "data": [
                {
                    "provider": "qwenwork",
                    "name": "QwenWork",
                    "user": "6892",
                    "balance": "347.51 credits (monthly 47.51 · long-term 300)",
                    "windows": [
                        { "name": "Credits", "used": 0, "remaining": 100, "display": "347.51 credits", "unit": "credits", "balance": 347.5116 }
                    ]
                },
                {
                    "provider": "autoclaw-cn",
                    "name": "AutoClaw 国内 (Zhipu)",
                    "balance": "5,400 积分",
                    "windows": [
                        { "name": "每日签到", "used": 0, "remaining": 100, "display": "今日已签 ✓ +200", "aside": true },
                        { "name": "积分余额", "used": 0, "remaining": 100, "balance": 5400 }
                    ]
                },
                {
                    "provider": "anyrouter",
                    "name": "AnyRouter",
                    "balance": "$433.675532",
                    "windows": [
                        { "name": "累计消耗", "used": 0, "remaining": 100, "display": "$141.324468", "aside": true },
                        { "name": "余额", "used": 0, "remaining": 100, "display": "$433.675532", "balance": 433.675532 }
                    ]
                },
                {
                    "provider": "opendesign",
                    "name": "Open Design",
                    "balance": "$0.41",
                    "windows": [
                        { "name": "7 days", "used": 3, "remaining": 97, "limit": 150000 }
                    ]
                },
                {
                    "provider": "deepseek",
                    "name": "DeepSeek",
                    "balance": "¥11.71",
                    "windows": null
                },
                {
                    "provider": "google",
                    "name": "Google Gemini",
                    "balance": "≈$20.00",
                    "windows": []
                },
                {
                    "provider": "codex",
                    "name": "ChatGPT",
                    "user": "alice@example.com",
                    "windows": [{ "name": "5 hours", "used": 1, "remaining": 99 }]
                },
                {
                    "provider": "codex",
                    "name": "ChatGPT",
                    "user": "bob@example.com",
                    "windows": [{ "name": "5 hours", "used": 5, "remaining": 95 }]
                },
                {
                    "provider": 12345
                }
            ]
        }"#;

        let items = parse_quotas(payload, false, &[]).unwrap();
        let by_id: HashMap<&str, &ExternalItem> =
            items.iter().map(|i| (i.id.as_str(), i)).collect();

        let qwen = by_id["magpie:quota:qwenwork"];
        assert_eq!(qwen.value, "347.51 credits");
        assert!(
            qwen.details
                .iter()
                .any(|(_, v)| v == "347.51 credits (monthly 47.51 · long-term 300)")
        );

        assert_eq!(
            by_id["magpie:quota:autoclaw-cn:AutoClaw 国内 (Zhipu)"].value,
            "5,400 积分"
        );
        assert_eq!(by_id["magpie:quota:anyrouter"].value, "$433.675532");

        let opendesign = by_id["magpie:quota:opendesign:Open Design"];
        assert_eq!(opendesign.value, "3%");
        assert!(opendesign.details.iter().any(|(_, v)| v == "$0.41"));

        assert_eq!(by_id["magpie:quota:deepseek"].value, "¥11.71");
        assert_eq!(by_id["magpie:quota:google:Google Gemini"].value, "≈$20.00");

        let alice = by_id["magpie:quota:codex:ChatGPT:alice"];
        let bob = by_id["magpie:quota:codex:ChatGPT:bob"];
        assert_eq!(alice.label, "alice");
        assert_eq!(bob.label, "bob");
        assert_eq!(alice.value, "1%");
        assert_eq!(bob.value, "5%");

        // Null sequence tolerance across the other Magpie endpoints as well.
        parse_route(
            r#"{"totals":{"requests":0},"routes":null}"#,
            Some(r#"{"active":null,"requests":0,"waiting":0}"#),
        )
        .unwrap();
        parse_today_usage(r#"{"total":0,"rows":null,"series":null}"#, false).unwrap();
    }
}
