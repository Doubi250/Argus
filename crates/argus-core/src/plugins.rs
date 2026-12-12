//! External metric plugin types, configuration schemas, and runtime snapshot
//! models.

use serde::{Deserialize, Serialize};

/// Visual color palette for an external reading in the taskbar and desktop
/// monitors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ExternalTone {
    Plain,
    Cpu,
    Memory,
    Gpu,
    Disk,
    Network,
    Battery,
    #[default]
    Plugin,
}

/// Threshold/alert severity for an external reading.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ExternalLevel {
    #[default]
    Normal,
    High,
    Critical,
}

/// One external reading produced by a plugin provider.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ExternalItem {
    /// Stable unique identifier (used as `external@<id>`).
    pub id: String,
    /// Provider identifier (e.g. `magpie`, `weather`).
    pub provider: String,
    /// Display name of the provider.
    pub provider_name: String,
    /// Short label for taskbar display.
    pub label: String,
    /// Full display name for pickers and detail cards.
    pub name: String,
    /// Current formatted text value.
    pub value: String,
    /// Widest representative text used for taskbar width reservation.
    pub widest: String,
    pub tone: ExternalTone,
    pub level: ExternalLevel,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tooltip: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub details: Vec<(String, String)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_value: Option<f32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history: Vec<f32>,
    /// Typed quota data for the built-in provider only. Do not recover it
    /// from translated or rounded detail strings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub magpie_quota: Option<Box<MagpieQuota>>,
}

/// The two independent quota periods for one Magpie account. The normal
/// per-account reading stays available to the picker and desktop monitor.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct MagpieQuota {
    pub provider: String,
    pub remaining: bool,
    /// Start a fresh series on login changes even when the picker ID stays
    /// the same. Never persist account fingerprints.
    #[serde(skip)]
    pub series_key: u64,
    pub five_hours: Option<QuotaPeriod>,
    pub seven_days: Option<QuotaPeriod>,
    /// In-memory observations of this account's 7d window, never its 5h
    /// window. An hour without a sample has no point at all.
    #[serde(skip)]
    pub weekly: std::sync::Arc<[(u8, f32)]>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct QuotaPeriod {
    pub used_percent: f64,
    pub limit: Option<f64>,
    pub unit: String,
    pub reset_at: Option<i64>,
    pub reset_hint: Option<String>,
}

/// Runtime status summary for a configured or file-loaded plugin provider.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PluginProviderStatus {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub item_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Origin of this provider: `builtin`, `settings`, or `file`.
    pub source: String,
}

/// Latest polled state published by the plugin manager.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ExternalSnapshot {
    pub items: Vec<ExternalItem>,
    pub providers: Vec<PluginProviderStatus>,
    pub updated_at_ms: i64,
}

pub const DEFAULT_MAGPIE_URL: &str = "http://127.0.0.1:3425";
pub const DEFAULT_MAGPIE_POLL_SECONDS: u32 = 15;
pub const DEFAULT_CUSTOM_POLL_SECONDS: u32 = 15;
pub const DEFAULT_PLUGIN_TIMEOUT_SECONDS: u32 = 5;

fn default_true() -> bool {
    true
}

fn default_magpie_url() -> String {
    DEFAULT_MAGPIE_URL.to_owned()
}

fn default_custom_poll() -> u32 {
    DEFAULT_CUSTOM_POLL_SECONDS
}

fn default_timeout_seconds() -> u32 {
    DEFAULT_PLUGIN_TIMEOUT_SECONDS
}

/// Settings for the built-in Magpie local gateway telemetry provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct MagpiePluginConfig {
    pub enabled: bool,
    pub base_url: String,
    pub poll_seconds: u32,
    #[serde(default = "default_true")]
    pub show_route: bool,
    pub show_remaining: bool,
    pub show_today_usage: bool,
    pub show_usage_cost: bool,
    pub show_concurrency: bool,
    pub include_accounts: Vec<String>,
}

impl Default for MagpiePluginConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            base_url: default_magpie_url(),
            poll_seconds: DEFAULT_MAGPIE_POLL_SECONDS,
            show_route: true,
            show_remaining: false,
            show_today_usage: true,
            show_usage_cost: false,
            show_concurrency: false,
            include_accounts: Vec::new(),
        }
    }
}

impl MagpiePluginConfig {
    pub fn sanitized(mut self) -> Self {
        self.poll_seconds = self.poll_seconds.clamp(2, 300);
        let trimmed = self.base_url.trim().trim_end_matches('/');
        if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            self.base_url = trimmed.to_owned();
        } else {
            self.base_url = default_magpie_url();
        }
        let mut deduped: Vec<String> = Vec::with_capacity(self.include_accounts.len());
        for account in self.include_accounts {
            let clean = account.trim();
            if clean.is_empty() {
                continue;
            }
            if !deduped
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(clean))
            {
                deduped.push(clean.to_owned());
            }
        }
        self.include_accounts = deduped;
        self
    }
}

/// Transport definition for an external JSON metric provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum CustomProviderKind {
    Command {
        program: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        cwd: Option<String>,
        #[serde(default = "default_timeout_seconds")]
        timeout_seconds: u32,
    },
    HttpJson {
        url: String,
        #[serde(default)]
        headers: Vec<(String, String)>,
        #[serde(default = "default_timeout_seconds")]
        timeout_seconds: u32,
    },
}

/// Configuration for a user-supplied custom plugin provider (in settings or
/// `<config_dir>/plugins/*.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomPluginProvider {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_custom_poll")]
    pub poll_seconds: u32,
    pub kind: CustomProviderKind,
}

impl CustomPluginProvider {
    pub fn sanitized(mut self) -> Option<Self> {
        let id = self.id.trim().to_owned();
        if id.is_empty() {
            return None;
        }
        self.id = id;
        let name = self.name.trim().to_owned();
        self.name = if name.is_empty() {
            self.id.clone()
        } else {
            name
        };
        self.poll_seconds = self.poll_seconds.clamp(3, 3600);
        match &mut self.kind {
            CustomProviderKind::Command {
                program,
                cwd,
                timeout_seconds,
                ..
            } => {
                *program = program.trim().to_owned();
                if program.is_empty() {
                    return None;
                }
                *cwd = cwd
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                *timeout_seconds = (*timeout_seconds).clamp(1, 30);
            }
            CustomProviderKind::HttpJson {
                url,
                timeout_seconds,
                ..
            } => {
                *url = url.trim().to_owned();
                if !(url.starts_with("http://") || url.starts_with("https://")) {
                    return None;
                }
                *timeout_seconds = (*timeout_seconds).clamp(1, 30);
            }
        }
        Some(self)
    }
}

/// Top-level external plugin settings persisted in `settings.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PluginsSettings {
    pub enabled: bool,
    pub magpie: MagpiePluginConfig,
    pub providers: Vec<CustomPluginProvider>,
}

impl Default for PluginsSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            magpie: MagpiePluginConfig::default(),
            providers: Vec::new(),
        }
    }
}

impl PluginsSettings {
    pub fn sanitized(mut self) -> Self {
        self.magpie = self.magpie.sanitized();
        let mut seen_ids: Vec<String> = Vec::with_capacity(self.providers.len());
        let mut clean = Vec::with_capacity(self.providers.len());
        for provider in self.providers {
            let Some(valid) = provider.sanitized() else {
                continue;
            };
            if valid.id.eq_ignore_ascii_case("magpie")
                || seen_ids.iter().any(|id| id.eq_ignore_ascii_case(&valid.id))
            {
                continue;
            }
            seen_ids.push(valid.id.clone());
            clean.push(valid);
        }
        self.providers = clean;
        self
    }
}

/// Overall plugin subsystem status reported to the settings UI.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PluginsStatus {
    pub plugins_dir: String,
    pub enabled: bool,
    pub item_count: usize,
    pub updated_at_ms: i64,
    pub providers: Vec<PluginProviderStatus>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_sanitize_clamps_urls_polls_and_dedupes() {
        let dirty = PluginsSettings {
            enabled: true,
            magpie: MagpiePluginConfig {
                enabled: true,
                base_url: "ftp://invalid".into(),
                poll_seconds: 1,
                show_route: true,
                show_remaining: false,
                show_today_usage: true,
                show_usage_cost: false,
                show_concurrency: false,
                include_accounts: vec!["claude".into(), "  Claude ".into(), String::new()],
            },
            providers: vec![
                CustomPluginProvider {
                    id: "magpie".into(),
                    name: "Dup".into(),
                    enabled: true,
                    poll_seconds: 10,
                    kind: CustomProviderKind::Command {
                        program: "pwsh".into(),
                        args: vec![],
                        cwd: None,
                        timeout_seconds: 5,
                    },
                },
                CustomPluginProvider {
                    id: "weather".into(),
                    name: "  ".into(),
                    enabled: true,
                    poll_seconds: 0,
                    kind: CustomProviderKind::HttpJson {
                        url: " https://example.com/metrics.json ".into(),
                        headers: vec![],
                        timeout_seconds: 99,
                    },
                },
                CustomPluginProvider {
                    id: "bad-http".into(),
                    name: "Bad".into(),
                    enabled: true,
                    poll_seconds: 10,
                    kind: CustomProviderKind::HttpJson {
                        url: "file:///etc/passwd".into(),
                        headers: vec![],
                        timeout_seconds: 5,
                    },
                },
            ],
        };
        let clean = dirty.sanitized();
        assert_eq!(clean.magpie.base_url, DEFAULT_MAGPIE_URL);
        assert_eq!(clean.magpie.poll_seconds, 2);
        assert_eq!(clean.magpie.include_accounts, vec!["claude"]);
        assert_eq!(clean.providers.len(), 1);
        assert_eq!(clean.providers[0].id, "weather");
        assert_eq!(clean.providers[0].name, "weather");
        assert_eq!(clean.providers[0].poll_seconds, 3);
        match &clean.providers[0].kind {
            CustomProviderKind::HttpJson {
                url,
                timeout_seconds,
                ..
            } => {
                assert_eq!(url, "https://example.com/metrics.json");
                assert_eq!(*timeout_seconds, 30);
            }
            _ => panic!("expected HttpJson"),
        }
    }

    #[test]
    fn magpie_url_strips_trailing_slashes_and_roundtrips() {
        let cfg = MagpiePluginConfig {
            base_url: " http://127.0.0.1:3425/ ".into(),
            ..Default::default()
        }
        .sanitized();
        assert_eq!(cfg.base_url, "http://127.0.0.1:3425");
        let json = serde_json::to_string(&cfg).unwrap();
        let parsed: MagpiePluginConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, cfg);
    }
}
