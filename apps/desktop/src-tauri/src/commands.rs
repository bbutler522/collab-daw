//! Commands the web UI can invoke.

use crate::state::{AppState, AudioInfo};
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

/// Decodes a file into the engine and returns its asset record and waveform.
/// Used both for importing new files and for loading a saved project's files.
#[tauri::command]
pub async fn load_audio(state: State<'_, AppState>, path: PathBuf) -> CmdResult<LoadedAudio> {
    let rate = state.info.sample_rate;
    // Decoding is slow; keep it off the engine lock and the async runtime.
    let prepared = tauri::async_runtime::spawn_blocking(move || Engine::prepare_asset(&path, rate))
        .await
        .map_err(err)?
        .map_err(err)?;
    state
        .engine()
        .insert_asset(prepared.asset.sha256.clone(), Arc::clone(&prepared.audio));
    Ok(LoadedAudio {
        asset: prepared.asset,
        peaks: prepared.peaks,
    })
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
