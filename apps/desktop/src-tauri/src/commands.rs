//! Commands the web UI can invoke.

use crate::state::{ActiveTake, AppState, AudioInfo, Input, InputStatus, TakeTarget};
use daw_assets::{AssetCache, AssetClient, Uploaded};
use daw_engine::input_device::{self, InputDeviceInfo};
use daw_engine::recording::{self, RecordMarks};
use daw_engine::{Engine, Peaks};
use daw_model::{Asset, Project};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;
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

/// The document's key for a peaks file.
fn peaks_key(sha256: &str) -> String {
    format!("peaks/{sha256}")
}

/// Stores a peaks file in the cache (content-addressed like audio) and
/// returns its key.
fn cache_peaks(cache: &AssetCache, peaks: &Peaks) -> CmdResult<String> {
    let bytes = peaks.to_bytes();
    let (sha, _) = cache
        .insert_from(&mut bytes.as_slice(), None, "waveform.peaks")
        .map_err(err)?;
    Ok(peaks_key(&sha))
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
    prepared.asset.peaks_key = Some(cache_peaks(&state.cache, &prepared.peaks)?);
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

/// Reads a waveform from the cache, downloading it first if a server is
/// given and it isn't cached. Much smaller than the audio, so the UI asks
/// for it first.
#[tauri::command]
pub async fn load_peaks(
    state: State<'_, AppState>,
    peaks_key: String,
    server: Option<String>,
    token: Option<String>,
) -> CmdResult<Peaks> {
    let sha = peaks_key
        .strip_prefix("peaks/")
        .ok_or_else(|| format!("{peaks_key} is not a peaks key"))?
        .to_owned();
    let cache = state.cache.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let path = match (cache.find(&sha).map_err(err)?, server) {
            (Some(path), _) => path,
            (None, Some(server)) => AssetClient::new(&server, token)
                .download(&cache, &sha, "waveform.peaks")
                .map_err(err)?,
            (None, None) => return Err(format!("asset {sha} is not in the local cache")),
        };
        Peaks::from_bytes(&std::fs::read(path).map_err(err)?).map_err(err)
    })
    .await
    .map_err(err)?
}

// ------------------------------------------------------------- recording

#[tauri::command]
pub fn list_input_devices() -> Vec<InputDeviceInfo> {
    input_device::list_input_devices()
}

/// Opens an input (`None` closes it). Fails while recording.
#[tauri::command]
pub fn set_input_device(
    state: State<'_, AppState>,
    id: Option<String>,
) -> CmdResult<Option<InputStatus>> {
    if state.take().is_some() {
        return Err("can't change the input while recording".into());
    }
    let mut input = state.input();
    // Close the old stream first: some devices only open once.
    *input = None;
    state.recorder.clear_source();
    let Some(id) = id else {
        return Ok(None);
    };
    let shared = Arc::clone(state.engine().input());
    let base = shared.captured_frames.load(Ordering::Acquire);
    let rate = state.info.sample_rate;
    let (handle, ring) = input_device::open_input(Some(&id), rate, shared).map_err(err)?;
    state
        .recorder
        .set_source(ring, usize::from(handle.channels), rate, base);
    let status = InputStatus {
        id,
        name: handle.name.clone(),
        channels: handle.channels,
    };
    *input = Some(Input {
        _handle: handle,
        status: status.clone(),
    });
    Ok(Some(status))
}

#[tauri::command]
pub fn set_metronome(state: State<'_, AppState>, enabled: bool, volume: f32) -> CmdResult<()> {
    state
        .engine()
        .set_metronome(enabled, volume.clamp(0.0, 1.0))
        .map_err(err)
}

/// Starts recording onto `targets` at the playhead, after `count_in_bars`
/// of clicks if the transport is stopped. `offset_ms` is added to the
/// measured latency.
#[tauri::command]
pub fn start_recording(
    state: State<'_, AppState>,
    targets: Vec<TakeTarget>,
    count_in_bars: u32,
    offset_ms: f64,
) -> CmdResult<()> {
    if targets.is_empty() {
        return Err("arm a track to record".into());
    }
    let mut take = state.take();
    if take.is_some() {
        return Err("already recording".into());
    }
    let channels = match state.input().as_ref() {
        Some(input) => usize::from(input.status.channels),
        None => return Err("choose an audio input first".into()),
    };
    if let Some(t) = targets
        .iter()
        .find(|t| t.channels.iter().any(|&c| c >= channels))
    {
        return Err(format!("{}: input channel not on this device", t.name));
    }
    std::fs::create_dir_all(&state.takes_dir).map_err(err)?;
    let raw_path = state.takes_dir.join(format!("take-{}.raw", unique()));

    let mut engine = state.engine();
    // The recorder starts first, from the current input frame, so the
    // frame the audio thread marks as the start is always in the file.
    let from = engine.input().captured_frames.load(Ordering::Acquire);
    state.recorder.start(from, raw_path.clone()).map_err(err)?;
    let count_in = engine.count_in(count_in_bars);
    let started_before = match engine.record(count_in) {
        Ok(n) => n,
        Err(e) => {
            let _ = state.recorder.stop(0, Duration::ZERO);
            let _ = std::fs::remove_file(&raw_path);
            return Err(err(e));
        }
    };
    *take = Some(ActiveTake {
        started_before,
        raw_path,
        targets,
        offset_ms,
    });
    Ok(())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordedTake {
    track_id: String,
    asset: Asset,
    peaks: Peaks,
    start_tick: i64,
    length_ticks: i64,
}

/// Stops recording (and the transport, with `pause`) and turns the take
/// into one FLAC asset per target. Returns nothing if recording never got
/// past the count-in.
#[tauri::command]
pub async fn stop_recording(
    state: State<'_, AppState>,
    pause: bool,
) -> CmdResult<Vec<RecordedTake>> {
    let Some(take) = state.take().take() else {
        return Ok(Vec::new());
    };
    let rate = state.info.sample_rate;
    let (marks, latency, tempo) = {
        let mut engine = state.engine();
        let marks = engine.finish_recording(take.started_before, pause);
        let latency = i64::from(engine.measured_latency_frames())
            + (take.offset_ms * f64::from(rate) / 1000.0).round() as i64;
        (marks, latency, engine.tempo())
    };
    let marks: Option<RecordMarks> = match marks {
        Ok(m) => m,
        Err(e) => {
            let _ = state.recorder.stop(0, Duration::ZERO);
            return Err(err(e));
        }
    };
    let Some(marks) = marks else {
        let _ = state.recorder.stop(0, Duration::ZERO);
        let _ = std::fs::remove_file(&take.raw_path);
        return Ok(Vec::new());
    };
    // Wait for the input that lines up with the last recorded frame.
    let until = marks.start_input_frame as i64
        + latency.max(0)
        + (marks.stop_frame - marks.start_frame) as i64;
    let recorder_result = state
        .recorder
        .stop(until.max(0) as u64, Duration::from_millis(1500));
    let raw = recorder_result.map_err(err)?;
    let dropped = state
        .engine()
        .input()
        .dropped_frames
        .swap(0, Ordering::Relaxed);
    if dropped > 0 {
        log::warn!("{dropped} input frames were dropped while recording");
    }
    let Some(plan) = recording::plan_take(marks, latency, raw.first_input_frame, &tempo, rate)
    else {
        let _ = std::fs::remove_file(&raw.path);
        return Ok(Vec::new());
    };

    let mut results = Vec::new();
    for target in &take.targets {
        let flac = state.takes_dir.join(format!("take-{}.flac", unique()));
        let (raw_c, flac_c, channels, cache) = (
            raw.clone(),
            flac.clone(),
            target.channels.clone(),
            state.cache.clone(),
        );
        let cached = tauri::async_runtime::spawn_blocking(move || -> CmdResult<PathBuf> {
            recording::encode_take_flac(&raw_c, &plan, &channels, &flac_c).map_err(err)?;
            let (_, cached) = cache.import_file(&flac_c).map_err(err)?;
            let _ = std::fs::remove_file(&flac_c);
            Ok(cached)
        })
        .await
        .map_err(err)??;
        let loaded = decode_into_engine(&state, cached, target.name.clone()).await?;
        results.push(RecordedTake {
            track_id: target.track_id.clone(),
            asset: loaded.asset,
            peaks: loaded.peaks,
            start_tick: plan.start_tick,
            length_ticks: plan.length_ticks,
        });
    }
    let _ = std::fs::remove_file(&raw.path);
    Ok(results)
}

fn unique() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    format!("{nanos:x}")
}

/// Deletes raw takes left behind by a crash.
pub fn clean_takes_dir(dir: &Path) {
    if let Ok(entries) = std::fs::read_dir(dir) {
        for e in entries.flatten() {
            let _ = std::fs::remove_file(e.path());
        }
    }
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
