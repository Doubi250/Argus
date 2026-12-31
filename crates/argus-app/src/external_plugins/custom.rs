//! Disk manifest discovery and execution of custom JSON plugin providers
//! (`Command` and `HttpJson`).

use std::fs;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use argus_core::plugins::{
    CustomPluginProvider, CustomProviderKind, ExternalItem, ExternalLevel, ExternalTone,
    PluginProviderStatus,
};
use serde::Deserialize;

use crate::ports::PluginHttpClient;

const MAX_PLUGIN_BYTES: usize = 1024 * 1024;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct RawExternalItem {
    id: String,
    label: Option<String>,
    name: Option<String>,
    value: String,
    widest: Option<String>,
    tone: Option<ExternalTone>,
    level: Option<ExternalLevel>,
    tooltip: Option<String>,
    details: Vec<(String, String)>,
    history_value: Option<f32>,
    history: Vec<f32>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawPluginPayload {
    List(Vec<RawExternalItem>),
    Envelope { items: Vec<RawExternalItem> },
    Single(RawExternalItem),
}

/// Loads extra `*.json` custom provider manifests from `<config_dir>/plugins`.
pub fn load_disk_manifests(dir: &Path) -> (Vec<CustomPluginProvider>, Vec<PluginProviderStatus>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return (Vec::new(), Vec::new());
    };
    let mut files = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|path| {
            path.is_file()
                && path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
        })
        .collect::<Vec<_>>();
    files.sort();

    let mut providers = Vec::new();
    let mut invalid = Vec::new();
    for path in files {
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("plugin")
            .to_owned();
        let raw = match fs::read_to_string(&path) {
            Ok(raw) => raw,
            Err(err) => {
                invalid.push(PluginProviderStatus {
                    id: stem.clone(),
                    name: stem,
                    enabled: true,
                    item_count: 0,
                    error: Some(err.to_string()),
                    source: "file".into(),
                });
                continue;
            }
        };
        let parsed: CustomPluginProvider = match serde_json::from_str(&raw) {
            Ok(provider) => provider,
            Err(err) => {
                invalid.push(PluginProviderStatus {
                    id: stem.clone(),
                    name: stem,
                    enabled: true,
                    item_count: 0,
                    error: Some(err.to_string()),
                    source: "file".into(),
                });
                continue;
            }
        };
        match parsed.sanitized() {
            Some(clean) if !clean.id.eq_ignore_ascii_case("magpie") => providers.push(clean),
            Some(dup) => invalid.push(PluginProviderStatus {
                id: dup.id,
                name: dup.name,
                enabled: dup.enabled,
                item_count: 0,
                error: Some("reserved provider id: magpie".into()),
                source: "file".into(),
            }),
            None => invalid.push(PluginProviderStatus {
                id: stem.clone(),
                name: stem,
                enabled: true,
                item_count: 0,
                error: Some("invalid custom provider manifest".into()),
                source: "file".into(),
            }),
        }
    }
    (providers, invalid)
}

/// Runs a single custom plugin provider and parses its JSON output.
pub fn poll_custom_provider(
    provider: &CustomPluginProvider,
    http: &dyn PluginHttpClient,
) -> Result<Vec<ExternalItem>, String> {
    let raw = match &provider.kind {
        CustomProviderKind::HttpJson {
            url,
            headers,
            timeout_seconds,
        } => http.get_text(
            url,
            headers,
            Duration::from_secs(u64::from((*timeout_seconds).clamp(1, 30))),
        )?,
        CustomProviderKind::Command {
            program,
            args,
            cwd,
            timeout_seconds,
        } => run_command(
            program,
            args,
            cwd.as_deref(),
            Duration::from_secs(u64::from((*timeout_seconds).clamp(1, 30))),
        )?,
    };
    parse_custom_output(&provider.id, &provider.name, &raw)
}

fn read_capped(mut reader: impl Read) -> Vec<u8> {
    let mut buf = Vec::new();
    let _ = reader
        .by_ref()
        .take(MAX_PLUGIN_BYTES as u64)
        .read_to_end(&mut buf);
    buf
}

fn run_command(
    program: &str,
    args: &[String],
    cwd: Option<&str>,
    timeout: Duration,
) -> Result<String, String> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(dir) = cwd.map(str::trim).filter(|s| !s.is_empty()) {
        cmd.current_dir(dir);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let out_thread = std::thread::spawn(move || stdout.map(read_capped).unwrap_or_default());
    let err_thread = std::thread::spawn(move || stderr.map(read_capped).unwrap_or_default());

    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if start.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = out_thread.join();
                    let _ = err_thread.join();
                    return Err(format!("timeout after {}s", timeout.as_secs()));
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(err) => {
                let _ = child.kill();
                let _ = out_thread.join();
                let _ = err_thread.join();
                return Err(err.to_string());
            }
        }
    };

    let out_bytes = out_thread.join().unwrap_or_default();
    let err_bytes = err_thread.join().unwrap_or_default();
    if !status.success() {
        let stderr_text = String::from_utf8_lossy(&err_bytes).trim().to_owned();
        return Err(if stderr_text.is_empty() {
            format!("exit status: {status}")
        } else {
            stderr_text
        });
    }
    String::from_utf8(out_bytes).map_err(|e| e.to_string())
}

pub fn parse_custom_output(
    provider_id: &str,
    provider_name: &str,
    raw: &str,
) -> Result<Vec<ExternalItem>, String> {
    let payload: RawPluginPayload = serde_json::from_str(raw.trim()).map_err(|e| e.to_string())?;
    let raw_items = match payload {
        RawPluginPayload::List(items) => items,
        RawPluginPayload::Envelope { items } => items,
        RawPluginPayload::Single(item) => vec![item],
    };

    let prefix = format!("{provider_id}:");
    let mut items = Vec::with_capacity(raw_items.len());
    for raw_item in raw_items {
        let raw_id = raw_item.id.trim();
        if raw_id.is_empty() {
            continue;
        }
        let id = if raw_id.starts_with(&prefix) {
            raw_id.to_owned()
        } else {
            format!("{prefix}{raw_id}")
        };
        let value = raw_item.value.trim().to_owned();
        if value.is_empty() {
            continue;
        }
        let label = raw_item
            .label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| raw_id.strip_prefix(&prefix).unwrap_or(raw_id).to_owned());
        let name = raw_item
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| label.clone());
        let widest = raw_item
            .widest
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| value.clone());
        let history_value = raw_item
            .history_value
            .filter(|v| v.is_finite())
            .map(|v| v.clamp(0.0, 1.0));
        let history = raw_item
            .history
            .into_iter()
            .filter(|v| v.is_finite())
            .map(|v| v.clamp(0.0, 1.0))
            .collect::<Vec<_>>();

        items.push(ExternalItem {
            id,
            provider: provider_id.to_owned(),
            provider_name: provider_name.to_owned(),
            label,
            name,
            value,
            widest,
            tone: raw_item.tone.unwrap_or(ExternalTone::Plugin),
            level: raw_item.level.unwrap_or(ExternalLevel::Normal),
            tooltip: raw_item
                .tooltip
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty()),
            details: raw_item.details,
            history_value,
            history,
            magpie_quota: None,
        });
    }
    Ok(items)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_list_envelope_and_single_outputs() {
        let list = r#"[
            {"id":"temp","label":"Room","value":"23.5 C","widest":"88.8 C","tone":"cpu","historyValue":0.4},
            {"id":"weather:hum","value":"55%"}
        ]"#;
        let items = parse_custom_output("weather", "Weather", list).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].id, "weather:temp");
        assert_eq!(items[0].tone, ExternalTone::Cpu);
        assert_eq!(items[0].history_value, Some(0.4));
        assert_eq!(items[1].id, "weather:hum");
        assert_eq!(items[1].label, "hum");

        let envelope = r#"{"items":[{"id":"ping","value":"12 ms","level":"high"}]}"#;
        let env_items = parse_custom_output("net", "Ping", envelope).unwrap();
        assert_eq!(env_items.len(), 1);
        assert_eq!(env_items[0].id, "net:ping");
        assert_eq!(env_items[0].level, ExternalLevel::High);

        let single = r#"{"id":"usd","label":"USD/CNY","value":"7.24"}"#;
        let single_items = parse_custom_output("fx", "FX", single).unwrap();
        assert_eq!(single_items.len(), 1);
        assert_eq!(single_items[0].id, "fx:usd");
    }

    #[test]
    fn loads_valid_and_reports_invalid_disk_manifests() {
        let dir = std::env::temp_dir().join(format!("argus-plugin-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("01-good.json"),
            r#"{"id":"sample","name":"Sample","pollSeconds":10,"kind":{"type":"httpJson","url":"http://127.0.0.1:9999/metrics"}}"#,
        )
        .unwrap();
        fs::write(dir.join("02-bad.json"), r#"{ invalid"#).unwrap();

        let (providers, invalid) = load_disk_manifests(&dir);
        assert_eq!(providers.len(), 1);
        assert_eq!(providers[0].id, "sample");
        assert_eq!(invalid.len(), 1);
        assert!(invalid[0].error.is_some());

        let _ = fs::remove_dir_all(&dir);
    }
}
