//! Third-party plugins in the app: scanning, editors, state capture and
//! frozen renders. The engine's `PluginManager` does the hosting; this
//! wires it to the asset cache and the UI.

use crate::commands::{decode_into_engine, unique, CmdResult, LoadedAudio};
use crate::state::AppState;
use daw_assets::AssetCache;
use daw_engine::freeze;
use daw_engine::plugins::{params_for_doc, SlotInfo};
use daw_model::Project;
use daw_plugin_ipc::scan::{standard_dirs, ScanCache, ScanFailure};
use daw_plugin_ipc::{ParamInfo, PluginFormat, PluginInfo};
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use tauri::{AppHandle, Emitter, Manager, State};

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// The document's key for a saved plugin state.
pub fn state_key(sha256: &str) -> String {
    format!("state/{sha256}")
}

/// Plugin scanning state, kept beside the engine.
pub struct Plugins {
    /// The host binary; plugins are unavailable without it.
    pub host: Option<PathBuf>,
    cache_path: PathBuf,
    cache: Mutex<ScanCache>,
    failures: Mutex<Vec<ScanFailure>>,
    scanning: AtomicBool,
}

impl Plugins {
    pub fn new(data_dir: &Path) -> Self {
        let cache_path = data_dir.join("plugin-scan.json");
        let host = daw_plugin_ipc::find_host_binary();
        if host.is_none() {
            log::warn!(
                "{} not found next to the app; plugins are unavailable",
                daw_plugin_ipc::HOST_BINARY
            );
        }
        let cache = ScanCache::load(&cache_path);
        let failures = cache.report().failures;
        Self {
            host,
            cache_path,
            cache: Mutex::new(cache),
            failures: Mutex::new(failures),
            scanning: AtomicBool::new(false),
        }
    }

    /// What the last scan found (available before any rescan).
    pub fn known(&self) -> Vec<PluginInfo> {
        lock(&self.cache).report().plugins
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Points the engine at the host binary, the last scan, and the asset
/// cache for saved states.
pub fn configure_engine(state: &AppState, temp_dir: PathBuf) {
    if let Err(e) = std::fs::create_dir_all(&temp_dir) {
        log::warn!("couldn't create {}: {e}", temp_dir.display());
    }
    let mut engine = state.engine();
    let manager = engine.plugins_mut();
    manager.set_host(state.plugins.host.clone());
    manager.set_temp_dir(temp_dir);
    manager.set_state_resolver(state_resolver(state.cache.clone()));
    manager.set_registry(state.plugins.known());
}

fn state_resolver(cache: AssetCache) -> daw_engine::plugins::StateResolver {
    Box::new(move |key: &str| {
        let sha = key.strip_prefix("state/")?;
        cache.find(sha).ok().flatten()
    })
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginList {
    /// False when the host binary is missing (a broken install).
    host_found: bool,
    scanning: bool,
    plugins: Vec<PluginInfo>,
    failures: Vec<ScanFailure>,
}

fn list(state: &AppState) -> PluginList {
    PluginList {
        host_found: state.plugins.host.is_some(),
        scanning: state.plugins.scanning.load(Ordering::Acquire),
        plugins: state.plugins.known(),
        failures: lock(&state.plugins.failures).clone(),
    }
}

/// The plugins found by the last scan.
#[tauri::command]
pub fn plugin_list(state: State<'_, AppState>) -> PluginList {
    list(&state)
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ScanProgress {
    path: PathBuf,
}

/// Looks for new and changed plugins in the standard folders (`force`
/// rescans everything). Emits `plugin-scan` with each file and
/// `plugin-list` when done. Each file is opened in its own process, so a
/// plugin that crashes while scanning is just reported.
#[tauri::command]
pub async fn plugin_rescan(app: AppHandle, force: bool) -> CmdResult<PluginList> {
    rescan(app, force).await
}

pub async fn rescan(app: AppHandle, force: bool) -> CmdResult<PluginList> {
    let state = app.state::<AppState>();
    let Some(host) = state.plugins.host.clone() else {
        return Ok(list(&state));
    };
    if state.plugins.scanning.swap(true, Ordering::AcqRel) {
        return Err("already scanning".into());
    }
    let worker = app.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let state = worker.state::<AppState>();
        let dirs = [PluginFormat::Clap, PluginFormat::Vst3]
            .map(|f| (f, standard_dirs(f)))
            .to_vec();
        // Scan a copy so listing stays responsive meanwhile.
        let mut cache = lock(&state.plugins.cache).clone();
        let progress = |path: &Path| {
            let _ = worker.emit(
                "plugin-scan",
                ScanProgress {
                    path: path.to_path_buf(),
                },
            );
        };
        let report = cache.refresh(&host, &dirs, force, &progress);
        if let Err(e) = cache.save(&state.plugins.cache_path) {
            log::warn!("couldn't save the plugin scan: {e}");
        }
        *lock(&state.plugins.cache) = cache;
        *lock(&state.plugins.failures) = report.failures;
        state.engine().plugins_mut().set_registry(report.plugins);
    })
    .await;
    state.plugins.scanning.store(false, Ordering::Release);
    result.map_err(err)?;
    let out = list(&state);
    let _ = app.emit("plugin-list", &out);
    Ok(out)
}

/// Every plugin slot in the project and where it's at.
#[tauri::command]
pub fn plugin_slots(state: State<'_, AppState>) -> Vec<SlotInfo> {
    state.engine().plugins().slots()
}

/// The plugin's parameters, fresh from it.
#[tauri::command]
pub fn plugin_params(state: State<'_, AppState>, slot: String) -> CmdResult<Vec<ParamInfo>> {
    state.engine().plugins_mut().params(&slot)
}

/// Opens the plugin's own window. Returns false if it has none.
#[tauri::command]
pub fn plugin_open_editor(
    state: State<'_, AppState>,
    slot: String,
    title: String,
) -> CmdResult<bool> {
    state.engine().plugins().open_editor(&slot, &title)
}

#[tauri::command]
pub fn plugin_close_editor(state: State<'_, AppState>, slot: String) -> CmdResult<()> {
    state.engine().plugins().close_editor(&slot)
}

/// Restarts a crashed or failed plugin from the document's state.
#[tauri::command]
pub fn plugin_reload(state: State<'_, AppState>, slot: String) {
    state.engine().reload_plugin(&slot);
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedState {
    /// `state/<sha256>`: put it in the document and upload the blob.
    state_key: String,
    sha256: String,
    /// The parameters as the document stores them, read at the same time.
    params: BTreeMap<String, f64>,
}

/// Captures the plugin's full state into the asset cache. The UI writes
/// the key (and the parameters) into the document, which is how
/// collaborators' copies of the plugin follow along.
#[tauri::command]
pub async fn plugin_save_state(state: State<'_, AppState>, slot: String) -> CmdResult<SavedState> {
    let file = state.engine().plugins().save_state(&slot)?;
    let cache = state.cache.clone();
    let stored = tauri::async_runtime::spawn_blocking(move || {
        let result = std::fs::File::open(&file)
            .map_err(err)
            .and_then(|mut f| cache.insert_from(&mut f, None, "plugin.state").map_err(err));
        let _ = std::fs::remove_file(&file);
        result
    })
    .await
    .map_err(err)??;
    let sha256 = stored.0;
    let key = state_key(&sha256);
    let mut engine = state.engine();
    let manager = engine.plugins_mut();
    manager.state_saved(&slot, &key);
    let params = manager.params(&slot).map(|p| params_for_doc(&p))?;
    Ok(SavedState {
        state_key: key,
        sha256,
        params,
    })
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FrozenTrack {
    #[serde(flatten)]
    loaded: LoadedAudio,
    /// The last insert the render covers (`None`: the instrument only).
    through_insert: Option<String>,
}

/// Renders a track through its plugins into a new asset, for
/// collaborators who don't have them. Uses fresh offline instances, so
/// playback isn't disturbed. The UI stores the result as the track's
/// `freeze`.
#[tauri::command]
pub async fn freeze_track(
    state: State<'_, AppState>,
    project: Project,
    track_id: String,
) -> CmdResult<FrozenTrack> {
    let host = state
        .plugins
        .host
        .clone()
        .ok_or("the plugin host is missing from this install")?;
    let (assets, registry) = {
        let engine = state.engine();
        (
            engine.assets().clone(),
            engine
                .plugins()
                .registry()
                .values()
                .cloned()
                .collect::<Vec<_>>(),
        )
    };
    let rate = state.info.sample_rate;
    let resolver = state_resolver(state.cache.clone());
    let name = project
        .tracks
        .get(&track_id)
        .map(|t| format!("{} (frozen).flac", t.name))
        .unwrap_or_else(|| "Frozen track.flac".into());
    let flac = state.takes_dir.join(format!("freeze-{}.flac", unique()));
    let cache = state.cache.clone();
    let (cached, through_insert) =
        tauri::async_runtime::spawn_blocking(move || -> CmdResult<(PathBuf, Option<String>)> {
            let frozen = freeze::render_track(
                &project, &track_id, &assets, rate, &host, registry, resolver,
            )?;
            if let Some(dir) = flac.parent() {
                std::fs::create_dir_all(dir).map_err(err)?;
            }
            daw_engine::recording::encode_flac(&frozen.channels, frozen.sample_rate, &flac)
                .map_err(err)?;
            let (_, cached) = cache.import_file(&flac).map_err(err)?;
            let _ = std::fs::remove_file(&flac);
            Ok((cached, frozen.through_insert))
        })
        .await
        .map_err(err)??;
    let loaded = decode_into_engine(&state, cached, name).await?;
    Ok(FrozenTrack {
        loaded,
        through_insert,
    })
}

/// What the event thread forwards besides each `PluginEvent`.
#[derive(Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginSummary {
    /// Tracks playing their frozen render here.
    pub frozen: Vec<String>,
    /// Slots that missed real-time deadlines since the last summary.
    pub late: Vec<(String, u32)>,
}

/// Collects plugin events and forwards them to the UI. Call regularly.
pub fn pump(app: &AppHandle, last: &mut PluginSummary) {
    let state = app.state::<AppState>();
    let (events, summary) = {
        let mut engine = state.engine();
        let events = engine.poll_plugins();
        let summary = PluginSummary {
            frozen: engine.frozen_tracks().to_vec(),
            late: engine.plugins().take_late_blocks(),
        };
        (events, summary)
    };
    for e in events {
        let _ = app.emit("plugin", e);
    }
    if summary != *last {
        let _ = app.emit("plugin-summary", &summary);
        *last = PluginSummary {
            late: Vec::new(),
            ..summary
        };
    }
}
