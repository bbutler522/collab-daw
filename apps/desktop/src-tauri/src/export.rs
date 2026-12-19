//! Exporting the song to audio files, and bouncing it into the project.
//! Renders run on a blocking thread with their own engine and plugin
//! instances (see `daw_engine::export`), so playback carries on.

use crate::commands::{decode_into_engine, unique, CmdResult, LoadedAudio};
use crate::state::AppState;
use daw_engine::export::{self, Analysis, FileFormat, OfflinePlugins, RenderRange, SampleFormat};
use daw_engine::AudioData;
use daw_model::Project;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tauri::{AppHandle, Emitter, State};

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// One export at a time; `export_cancel` stops it.
#[derive(Default)]
pub struct Exports {
    running: AtomicBool,
    cancel: Arc<AtomicBool>,
}

struct Running<'a>(&'a Exports);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.0.running.store(false, Ordering::SeqCst);
    }
}

impl Exports {
    fn start(&self) -> CmdResult<Running<'_>> {
        if self.running.swap(true, Ordering::SeqCst) {
            return Err("an export is already running".into());
        }
        self.cancel.store(false, Ordering::SeqCst);
        Ok(Running(self))
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RangeRequest {
    pub start_tick: i64,
    pub end_tick: Option<i64>,
    pub tail: bool,
}

impl From<&RangeRequest> for RenderRange {
    fn from(r: &RangeRequest) -> Self {
        RenderRange {
            start_tick: r.start_tick,
            end_tick: r.end_tick,
            tail: r.tail,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportRequest {
    /// The mixdown's file, if wanted.
    pub mix_path: Option<PathBuf>,
    /// The folder for stems, if wanted.
    pub stems_dir: Option<PathBuf>,
    /// Tracks to render stems of.
    #[serde(default)]
    pub stems: Vec<String>,
    /// Run stems through the master's effects.
    #[serde(default = "yes")]
    pub master_fx_on_stems: bool,
    pub range: RangeRequest,
    pub file_format: FileFormat,
    pub sample_format: SampleFormat,
    /// `None`: the engine's rate.
    pub sample_rate: Option<u32>,
    /// Peak-normalize the mix to this many dBFS (stems get the same gain).
    pub normalize_db: Option<f32>,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportedFile {
    pub path: PathBuf,
    /// The track it's a stem of; `None` for the mix.
    pub track_id: Option<String>,
    #[serde(flatten)]
    pub analysis: Analysis,
    pub seconds: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportResult {
    pub files: Vec<ExportedFile>,
    pub sample_rate: u32,
    /// Ways the files differ from what plays here.
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Progress {
    /// What's rendering: "Mix" or a track name.
    label: String,
    /// Overall, 0..1.
    fraction: f64,
}

fn offline_plugins(state: &AppState) -> (HashMap<String, Arc<AudioData>>, OfflinePlugins) {
    let engine = state.engine();
    let cache = state.cache.clone();
    let plugins = OfflinePlugins {
        host: state.plugins.host.clone(),
        registry: engine.plugins().registry().values().cloned().collect(),
        resolve_state: Arc::new(move |key: &str| {
            let sha = key.strip_prefix("state/")?;
            cache.find(sha).ok().flatten()
        }),
    };
    (engine.assets().clone(), plugins)
}

/// Renders the mix and/or stems to files. Emits `export-progress`.
#[tauri::command]
pub async fn export_audio(
    app: AppHandle,
    state: State<'_, AppState>,
    exports: State<'_, Exports>,
    project: Project,
    request: ExportRequest,
) -> CmdResult<ExportResult> {
    if request.mix_path.is_none() && (request.stems_dir.is_none() || request.stems.is_empty()) {
        return Err("choose a mix file or some stems to export".into());
    }
    let _running = exports.start()?;
    let cancel = Arc::clone(&exports.cancel);
    let (assets, plugins) = offline_plugins(&state);
    let engine_rate = state.info.sample_rate;
    tauri::async_runtime::spawn_blocking(move || {
        run_export(
            &app,
            &project,
            &request,
            &assets,
            &plugins,
            engine_rate,
            &cancel,
        )
    })
    .await
    .map_err(err)?
}

fn run_export(
    app: &AppHandle,
    project: &Project,
    req: &ExportRequest,
    assets: &HashMap<String, Arc<AudioData>>,
    plugins: &OfflinePlugins,
    engine_rate: u32,
    cancel: &AtomicBool,
) -> CmdResult<ExportResult> {
    let out_rate = req.sample_rate.unwrap_or(engine_rate);
    if !(8_000..=384_000).contains(&out_rate) {
        return Err(format!("{out_rate} Hz isn't a sample rate we can export"));
    }
    if req.file_format == FileFormat::Flac && req.sample_format == SampleFormat::Float32 {
        return Err("FLAC can't hold 32-bit float; choose WAV or 16/24-bit".into());
    }
    let stems: Vec<(String, Project)> = match &req.stems_dir {
        Some(_) => req
            .stems
            .iter()
            .filter_map(|id| {
                export::stem_project(project, id, req.master_fx_on_stems).map(|p| (id.clone(), p))
            })
            .collect(),
        None => Vec::new(),
    };
    // Stems come out exactly as long as the mix, so they line up in any
    // DAW; with stems alone the mix is still rendered, for its length.
    let render_mix = req.mix_path.is_some() || !stems.is_empty();
    let jobs = usize::from(render_mix) + stems.len();
    let range = RenderRange::from(&req.range);
    let mut files = Vec::new();
    let mut warnings = Vec::new();

    let mut render = |label: &str, job: usize, p: &Project| -> CmdResult<[Vec<f32>; 2]> {
        let emit = |fraction: f64| {
            let _ = app.emit(
                "export-progress",
                Progress {
                    label: label.to_string(),
                    fraction: (job as f64 + fraction) / jobs as f64,
                },
            );
        };
        emit(0.0);
        let mut manager = plugins.load(p, engine_rate, cancel)?;
        for w in export::warnings(p, assets, &manager) {
            if !warnings.contains(&w) {
                warnings.push(w);
            }
        }
        let rendered = export::render(p, assets, engine_rate, &manager, range, cancel, &mut |f| {
            emit(f * 0.95)
        });
        manager.shutdown();
        export::resample(rendered?, engine_rate, out_rate)
    };

    let write = |path: &PathBuf, channels: &[Vec<f32>]| -> CmdResult<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(err)?;
        }
        export::write_audio(path, channels, out_rate, req.file_format, req.sample_format)
    };
    let file = |path: PathBuf, track_id: Option<String>, channels: &[Vec<f32>]| ExportedFile {
        path,
        track_id,
        analysis: export::analyze(channels, out_rate),
        seconds: channels[0].len() as f64 / f64::from(out_rate),
    };

    let mut gain = 1.0f32;
    let mut length = None;
    if render_mix {
        let mut mix = render("Mix", 0, project)?;
        length = Some(mix[0].len());
        if let Some(path) = &req.mix_path {
            if let Some(target) = req.normalize_db {
                gain = export::normalize_gain(&mix, target);
                export::apply_gain(&mut mix, gain);
            }
            write(path, &mix)?;
            files.push(file(path.clone(), None, &mix));
        }
    }
    if let Some(dir) = &req.stems_dir {
        let song = export::safe_file_name(&project.meta.name);
        let mut used = Vec::new();
        for (i, (id, p)) in stems.iter().enumerate() {
            let name = export::safe_file_name(&project.tracks[id].name);
            let mut stem = render(&name, i + 1, p)?;
            if let Some(len) = length {
                for c in stem.iter_mut() {
                    c.resize(len, 0.0);
                }
            }
            export::apply_gain(&mut stem, gain);
            // Two tracks with one name get numbered files.
            let mut base = format!("{song} - {name}");
            let mut n = 2;
            while used.contains(&base.to_lowercase()) {
                base = format!("{song} - {name} {n}");
                n += 1;
            }
            used.push(base.to_lowercase());
            let path = dir.join(format!("{base}.{}", req.file_format.extension()));
            write(&path, &stem)?;
            files.push(file(path, Some(id.clone()), &stem));
        }
    }
    Ok(ExportResult {
        files,
        sample_rate: out_rate,
        warnings,
    })
}

#[tauri::command]
pub fn export_cancel(exports: State<'_, Exports>) {
    exports.cancel.store(true, Ordering::SeqCst);
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Bounce {
    #[serde(flatten)]
    loaded: LoadedAudio,
    warnings: Vec<String>,
}

/// Renders the mix over `range` into a new asset (FLAC in the cache), for
/// the UI to place on a new track. Collaborators get it like any audio.
#[tauri::command]
pub async fn bounce_mix(
    app: AppHandle,
    state: State<'_, AppState>,
    exports: State<'_, Exports>,
    project: Project,
    range: RangeRequest,
    name: String,
) -> CmdResult<Bounce> {
    let _running = exports.start()?;
    let cancel = Arc::clone(&exports.cancel);
    let (assets, plugins) = offline_plugins(&state);
    let rate = state.info.sample_rate;
    let flac = state.takes_dir.join(format!("bounce-{}.flac", unique()));
    let cache = state.cache.clone();
    let (cached, warnings) = tauri::async_runtime::spawn_blocking(move || -> CmdResult<_> {
        let manager = plugins.load(&project, rate, &cancel)?;
        let warnings = export::warnings(&project, &assets, &manager);
        let emit = |fraction: f64| {
            let _ = app.emit(
                "export-progress",
                Progress {
                    label: "Bounce".into(),
                    fraction,
                },
            );
        };
        let rendered = export::render(
            &project,
            &assets,
            rate,
            &manager,
            RenderRange::from(&range),
            &cancel,
            &mut |f| emit(f),
        );
        let mut manager = manager;
        manager.shutdown();
        let channels = rendered?;
        if let Some(dir) = flac.parent() {
            std::fs::create_dir_all(dir).map_err(err)?;
        }
        daw_engine::recording::encode_flac(&channels, rate, &flac).map_err(err)?;
        let (_, cached) = cache.import_file(&flac).map_err(err)?;
        let _ = std::fs::remove_file(&flac);
        Ok((cached, warnings))
    })
    .await
    .map_err(err)??;
    let loaded = decode_into_engine(&state, cached, format!("{name}.flac")).await?;
    Ok(Bounce { loaded, warnings })
}
