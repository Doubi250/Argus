//! Background plugin manager coordinating the built-in Magpie provider
//! and custom JSON providers from `settings.json` and `<config_dir>/plugins`.

pub mod custom;
pub mod magpie;

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use argus_core::plugins::{
    CustomPluginProvider, ExternalItem, ExternalSnapshot, PluginProviderStatus, PluginsSettings,
    PluginsStatus,
};

use crate::ports::PluginHttpClient;

const MAX_HISTORY_SAMPLES: usize = 40;
const IDLE_WAIT: Duration = Duration::from_secs(60);

enum Control {
    Update(PluginsSettings),
    Refresh,
    Shutdown(Sender<()>),
}

/// Manages external plugin polling off the UI and Win32 taskbar threads.
pub struct PluginManager {
    shared: Arc<RwLock<ExternalSnapshot>>,
    plugins_dir: PathBuf,
    enabled_flag: Arc<RwLock<bool>>,
    tx: Option<Sender<Control>>,
}

impl PluginManager {
    /// Inactive manager for `--test` and `--fixture` runs (spawns no threads).
    pub fn inactive(plugins_dir: PathBuf) -> Self {
        Self {
            shared: Arc::new(RwLock::new(ExternalSnapshot::default())),
            plugins_dir,
            enabled_flag: Arc::new(RwLock::new(false)),
            tx: None,
        }
    }

    /// Starts the background polling worker for `initial` settings and `plugins_dir`.
    pub fn spawn(
        initial: PluginsSettings,
        plugins_dir: PathBuf,
        http: Arc<dyn PluginHttpClient>,
    ) -> Self {
        let shared = Arc::new(RwLock::new(ExternalSnapshot::default()));
        let enabled_flag = Arc::new(RwLock::new(initial.enabled));
        let (tx, rx) = mpsc::channel::<Control>();

        let worker_shared = Arc::clone(&shared);
        let worker_dir = plugins_dir.clone();
        if let Err(err) = std::thread::Builder::new()
            .name("argus-plugins".into())
            .spawn(move || worker_loop(initial, worker_dir, http, worker_shared, rx))
        {
            argus_core::diagnostics::warn("plugin manager", err.to_string());
        }

        Self {
            shared,
            plugins_dir,
            enabled_flag,
            tx: Some(tx),
        }
    }

    pub fn source(&self) -> Arc<RwLock<ExternalSnapshot>> {
        Arc::clone(&self.shared)
    }

    pub fn plugins_dir(&self) -> &Path {
        &self.plugins_dir
    }

    pub fn update(&self, settings: PluginsSettings) {
        let clean = settings.sanitized();
        *self.enabled_flag.write().unwrap_or_else(|e| e.into_inner()) = clean.enabled;
        if let Some(tx) = &self.tx {
            let _ = tx.send(Control::Update(clean));
        }
    }

    pub fn refresh(&self) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(Control::Refresh);
        }
    }

    pub fn status(&self) -> PluginsStatus {
        let snap = self.shared.read().unwrap_or_else(|e| e.into_inner());
        let enabled = *self.enabled_flag.read().unwrap_or_else(|e| e.into_inner());
        PluginsStatus {
            plugins_dir: self.plugins_dir.to_string_lossy().into_owned(),
            enabled,
            item_count: snap.items.len(),
            updated_at_ms: snap.updated_at_ms,
            providers: snap.providers.clone(),
        }
    }

    pub fn shutdown(&self) {
        if let Some(tx) = &self.tx {
            let (done_tx, done_rx) = mpsc::channel();
            if tx.send(Control::Shutdown(done_tx)).is_ok() {
                let _ = done_rx.recv_timeout(Duration::from_secs(2));
            }
        }
    }
}

#[derive(Default)]
struct CachedProviderResult {
    items: Vec<ExternalItem>,
    error: Option<String>,
}

fn epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

fn collect_providers(
    settings: &PluginsSettings,
    plugins_dir: &Path,
) -> (
    Vec<(String, CustomPluginProvider)>,
    Vec<PluginProviderStatus>,
) {
    let (disk_providers, invalid_files) = custom::load_disk_manifests(plugins_dir);
    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut active = Vec::new();
    for p in &settings.providers {
        if seen_ids.insert(p.id.to_ascii_lowercase()) {
            active.push(("settings".to_owned(), p.clone()));
        }
    }
    for p in disk_providers {
        if seen_ids.insert(p.id.to_ascii_lowercase()) {
            active.push(("file".to_owned(), p));
        }
    }
    (active, invalid_files)
}

fn worker_loop(
    initial: PluginsSettings,
    plugins_dir: PathBuf,
    http: Arc<dyn PluginHttpClient>,
    shared: Arc<RwLock<ExternalSnapshot>>,
    rx: mpsc::Receiver<Control>,
) {
    let mut settings = initial.sanitized();
    let mut next_due: HashMap<String, Instant> = HashMap::new();
    let mut cached: HashMap<String, CachedProviderResult> = HashMap::new();
    let mut history_ring: HashMap<String, VecDeque<f32>> = HashMap::new();
    let mut weekly = magpie::quotas::Week::default();
    let mut immediate = settings.enabled;

    loop {
        if !settings.enabled {
            let mut snap = shared.write().unwrap_or_else(|e| e.into_inner());
            if !snap.items.is_empty() || !snap.providers.is_empty() {
                *snap = ExternalSnapshot {
                    items: Vec::new(),
                    providers: Vec::new(),
                    updated_at_ms: epoch_ms(),
                };
            }
            drop(snap);
            match rx.recv_timeout(IDLE_WAIT) {
                Ok(Control::Update(next)) => {
                    settings = next;
                    next_due.clear();
                    cached.clear();
                    immediate = settings.enabled;
                }
                Ok(Control::Refresh) => {
                    next_due.clear();
                    immediate = settings.enabled;
                }
                Ok(Control::Shutdown(reply)) => {
                    let _ = reply.send(());
                    return;
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            continue;
        }

        let now = Instant::now();
        let (custom_list, invalid_files) = collect_providers(&settings, &plugins_dir);
        let mut changed = immediate;
        immediate = false;

        if settings.magpie.enabled {
            let key = "builtin:magpie";
            let due = next_due.get(key).is_none_or(|t| now >= *t);
            if due {
                let (mut items, error) = magpie::poll_magpie(&settings.magpie, http.as_ref());
                weekly.update(&mut items, epoch_ms() / 1000);
                cached.insert(key.to_owned(), CachedProviderResult { items, error });
                next_due.insert(
                    key.to_owned(),
                    Instant::now() + Duration::from_secs(u64::from(settings.magpie.poll_seconds)),
                );
                changed = true;
            }
        } else {
            cached.remove("builtin:magpie");
            next_due.remove("builtin:magpie");
        }

        let active_keys: HashSet<String> = custom_list
            .iter()
            .map(|(src, p)| format!("{src}:{}", p.id))
            .collect();
        cached.retain(|k, _| k == "builtin:magpie" || active_keys.contains(k));
        next_due.retain(|k, _| k == "builtin:magpie" || active_keys.contains(k));

        for (source, provider) in &custom_list {
            let key = format!("{source}:{}", provider.id);
            if !provider.enabled {
                cached.remove(&key);
                next_due.remove(&key);
                continue;
            }
            let due = next_due.get(&key).is_none_or(|t| now >= *t);
            if due {
                let res = match custom::poll_custom_provider(provider, http.as_ref()) {
                    Ok(items) => CachedProviderResult { items, error: None },
                    Err(err) => CachedProviderResult {
                        items: Vec::new(),
                        error: Some(err),
                    },
                };
                cached.insert(key.clone(), res);
                next_due.insert(
                    key,
                    Instant::now() + Duration::from_secs(u64::from(provider.poll_seconds)),
                );
                changed = true;
            }
        }

        if changed {
            let mut merged_items = Vec::new();
            let mut statuses = Vec::new();

            if settings.magpie.enabled {
                let res = cached.get("builtin:magpie");
                let count = res.map_or(0, |r| r.items.len());
                let error = res.and_then(|r| r.error.clone());
                if let Some(res) = res {
                    merged_items.extend(res.items.iter().cloned());
                }
                statuses.push(PluginProviderStatus {
                    id: "magpie".into(),
                    name: "Magpie".into(),
                    enabled: true,
                    item_count: count,
                    error,
                    source: "builtin".into(),
                });
            } else {
                statuses.push(PluginProviderStatus {
                    id: "magpie".into(),
                    name: "Magpie".into(),
                    enabled: false,
                    item_count: 0,
                    error: None,
                    source: "builtin".into(),
                });
            }

            for (source, provider) in &custom_list {
                let key = format!("{source}:{}", provider.id);
                let res = cached.get(&key);
                let count = res.map_or(0, |r| r.items.len());
                let error = res.and_then(|r| r.error.clone());
                if provider.enabled
                    && let Some(res) = res
                {
                    merged_items.extend(res.items.iter().cloned());
                }
                statuses.push(PluginProviderStatus {
                    id: provider.id.clone(),
                    name: provider.name.clone(),
                    enabled: provider.enabled,
                    item_count: count,
                    error,
                    source: source.clone(),
                });
            }
            statuses.extend(invalid_files);

            for item in &mut merged_items {
                if item.history.is_empty()
                    && let Some(v) = item.history_value
                {
                    let ring = history_ring.entry(item.id.clone()).or_default();
                    ring.push_back(v.clamp(0.0, 1.0));
                    while ring.len() > MAX_HISTORY_SAMPLES {
                        ring.pop_front();
                    }
                    item.history = ring.iter().copied().collect();
                }
            }

            let mut snap = shared.write().unwrap_or_else(|e| e.into_inner());
            *snap = ExternalSnapshot {
                items: merged_items,
                providers: statuses,
                updated_at_ms: epoch_ms(),
            };
        }

        let wait = next_due
            .values()
            .copied()
            .min()
            .map_or(Duration::from_secs(15), |t| {
                t.saturating_duration_since(Instant::now())
                    .min(Duration::from_secs(15))
            });
        match rx.recv_timeout(wait) {
            Ok(Control::Update(next)) => {
                if next.magpie != settings.magpie || !next.enabled {
                    weekly = magpie::quotas::Week::default();
                }
                settings = next;
                next_due.clear();
                immediate = true;
            }
            Ok(Control::Refresh) => {
                next_due.clear();
                immediate = true;
            }
            Ok(Control::Shutdown(reply)) => {
                let _ = reply.send(());
                return;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}
