//! Commands the web UI can invoke.

use crate::state::{AppState, AudioInfo};
use daw_assets::{AssetClient, Uploaded};
use daw_engine::{Engine, Peaks};
use daw_model::{Asset, Project};
use serde::Serialize;
use std::path::PathBuf;
use std::sync::Arc;
use tauri::State;

type CmdResult<T> = Result<T, String>;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

#[tauri::command]
pub fn audio_info(state: State<'_, AppState>) -> AudioInfo {
    state.info.clone()
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoadedAudio {
    asset: Asset,
    peaks: Peaks,
}

/// The document's storage key for an asset. The same on every machine;
/// each one resolves it through its own cache.
fn storage_key(sha256: &str) -> String {
    format!("assets/{sha256}")
}

/// Decodes a cached file into the engine and returns its asset record and
/// waveform, named `name`.
async fn decode_into_engine(
    state: &State<'_, AppState>,
    cached: PathBuf,
    name: String,
) -> CmdResult<LoadedAudio> {
    let rate = state.info.sample_rate;
    // Decoding is slow; keep it off the engine lock and the async runtime.
    let mut prepared =
        tauri::async_runtime::spawn_blocking(move || Engine::prepare_asset(&cached, rate))
            .await
            .map_err(err)?
            .map_err(err)?;
    prepared.asset.storage_key = storage_key(&prepared.asset.sha256);
    prepared.asset.name = name;
    state
        .engine()
        .insert_asset(prepared.asset.sha256.clone(), Arc::clone(&prepared.audio));
    Ok(LoadedAudio {
        asset: prepared.asset,
        peaks: prepared.peaks,
    })
}

/// Imports a file from disk: copies it into the asset cache (so the project
/// no longer depends on the original, and collaborators can be sent the
/// exact bytes), then decodes it. Also used to relink milestone 1 projects
/// that stored local paths.
#[tauri::command]
pub async fn import_audio(state: State<'_, AppState>, path: PathBuf) -> CmdResult<LoadedAudio> {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let cache = state.cache.clone();
    let (_, cached) = tauri::async_runtime::spawn_blocking(move || cache.import_file(&path))
        .await
        .map_err(err)?
        .map_err(err)?;
    decode_into_engine(&state, cached, name).await
}

/// Loads an asset that is already in this machine's cache. Fails with
/// "not in the local cache" if it needs fetching first.
#[tauri::command]
pub async fn load_cached_audio(
    state: State<'_, AppState>,
    sha256: String,
    name: String,
) -> CmdResult<LoadedAudio> {
    let cached = state.cache.require(&sha256).map_err(err)?;
    decode_into_engine(&state, cached, name).await
}

/// Downloads an asset from the sync server into the cache (if missing).
#[tauri::command]
pub async fn fetch_asset(
    state: State<'_, AppState>,
    server: String,
    token: Option<String>,
    sha256: String,
    name: String,
) -> CmdResult<()> {
    let cache = state.cache.clone();
    tauri::async_runtime::spawn_blocking(move || {
        AssetClient::new(&server, token).download(&cache, &sha256, &name)
    })
    .await
    .map_err(err)?
    .map_err(err)?;
    Ok(())
}

/// Uploads a cached asset to the sync server's storage, unless it is
/// already there. Returns true if bytes were sent.
#[tauri::command]
pub async fn upload_asset(
    state: State<'_, AppState>,
    server: String,
    token: Option<String>,
    sha256: String,
) -> CmdResult<bool> {
    let cache = state.cache.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        AssetClient::new(&server, token).upload(&cache, &sha256)
    })
    .await
    .map_err(err)?
    .map_err(err)?;
    Ok(result == Uploaded::Sent)
}

/// Receives a snapshot of the shared project document after every change.
#[tauri::command]
pub fn update_project(state: State<'_, AppState>, project: Project) -> CmdResult<()> {
    state.engine().set_project(&project).map_err(err)
}

#[tauri::command]
pub fn play(state: State<'_, AppState>) -> CmdResult<()> {
    state.engine().play().map_err(err)
}

#[tauri::command]
pub fn pause(state: State<'_, AppState>) -> CmdResult<()> {
    state.engine().pause().map_err(err)
}

#[tauri::command]
pub fn seek(state: State<'_, AppState>, seconds: f64) -> CmdResult<()> {
    state.engine().seek_seconds(seconds).map_err(err)
}

const PROJECT_EXTENSION: &str = "cdaw";

fn check_project_path(path: &std::path::Path) -> CmdResult<()> {
    if path.extension().and_then(|e| e.to_str()) == Some(PROJECT_EXTENSION) {
        Ok(())
    } else {
        Err(format!("project files must end in .{PROJECT_EXTENSION}"))
    }
}

#[tauri::command]
pub fn read_project_file(path: PathBuf) -> CmdResult<String> {
    check_project_path(&path)?;
    std::fs::read_to_string(&path).map_err(err)
}

#[tauri::command]
pub fn write_project_file(path: PathBuf, contents: String) -> CmdResult<()> {
    check_project_path(&path)?;
    std::fs::write(&path, contents).map_err(err)
}
