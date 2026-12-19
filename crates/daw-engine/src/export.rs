//! Exporting: the song, or a range of it, mixed down or as one stem per
//! track, rendered offline (faster than real time) through fresh plugin
//! instances, then measured, optionally normalized and resampled, and
//! written as WAV or FLAC.
//!
//! Rendering never touches the engine that is playing: each render builds
//! its own [`Engine`] and [`PluginManager`], like a frozen render does.

use crate::arrangement::{frozen_slots, Arrangement};
use crate::engine::Engine;
use crate::plugins::{PluginLookup, PluginManager, StateResolver};
use crate::AudioData;
use daw_model::{ClipSource, Id, Project, TrackKind};
use daw_plugin_ipc::PluginInfo;
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const LOAD_WAIT: Duration = Duration::from_secs(90);
/// The longest tail rendered after the end, waiting for silence.
pub const MAX_TAIL_SECONDS: f64 = 15.0;
/// A tail ends after this long below [`SILENCE`].
const SILENT_SECONDS: f64 = 0.5;
/// -90 dBFS.
const SILENCE: f32 = 3.162e-5;

/// Finds a saved plugin state file by its document key, shareable.
pub type SharedStateResolver = Arc<dyn Fn(&str) -> Option<PathBuf> + Send + Sync>;

/// What a render needs to host plugins offline.
#[derive(Clone)]
pub struct OfflinePlugins {
    /// The plugin host binary; `None` renders without plugins.
    pub host: Option<PathBuf>,
    pub registry: Vec<PluginInfo>,
    pub resolve_state: SharedStateResolver,
}

impl OfflinePlugins {
    /// No plugins: renders built-in devices and frozen renders only.
    pub fn none() -> Self {
        Self {
            host: None,
            registry: Vec::new(),
            resolve_state: Arc::new(|_| None),
        }
    }

    fn resolver(&self) -> StateResolver {
        let r = Arc::clone(&self.resolve_state);
        Box::new(move |key| r(key))
    }

    /// Loads every plugin `project` uses into a fresh manager and waits for
    /// them to settle (ready or failed).
    pub fn load(
        &self,
        project: &Project,
        sample_rate: u32,
        cancel: &AtomicBool,
    ) -> Result<PluginManager, String> {
        let mut plugins = PluginManager::new(sample_rate);
        plugins.set_host(self.host.clone());
        plugins.set_offline(true);
        plugins.set_state_resolver(self.resolver());
        plugins.set_registry(self.registry.iter().cloned());
        plugins.sync(project);
        let start = Instant::now();
        while !plugins.settled() {
            if cancel.load(Ordering::Relaxed) {
                plugins.shutdown();
                return Err(CANCELLED.into());
            }
            if start.elapsed() > LOAD_WAIT {
                plugins.shutdown();
                return Err("plugins took too long to load".into());
            }
            let _ = plugins.poll();
            std::thread::sleep(Duration::from_millis(10));
        }
        // Applies state and parameters to the freshly loaded plugins.
        let _ = plugins.poll();
        Ok(plugins)
    }
}

/// The error text of a cancelled render.
pub const CANCELLED: &str = "export cancelled";

/// The part of the song to render, in ticks.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RenderRange {
    pub start_tick: i64,
    /// `None`: to the end of the last clip.
    pub end_tick: Option<i64>,
    /// Keep rendering past the end until the audio dies away (reverb and
    /// delay tails), up to [`MAX_TAIL_SECONDS`].
    pub tail: bool,
}

impl RenderRange {
    pub fn whole_song() -> Self {
        Self {
            start_tick: 0,
            end_tick: None,
            tail: true,
        }
    }
}

/// Things that make an export differ from what the person hears, worth
/// telling them about.
pub fn warnings(
    project: &Project,
    assets: &HashMap<String, Arc<AudioData>>,
    plugins: &PluginManager,
) -> Vec<String> {
    let mut out = Vec::new();
    let waiting = project
        .tracks
        .values()
        .flat_map(|t| t.clips.values())
        .filter(|c| matches!(&c.source, ClipSource::Audio { asset_id } if !assets.contains_key(asset_id)))
        .count();
    if waiting > 0 {
        out.push(format!(
            "{waiting} clip(s) are silent because their audio isn't on this machine yet"
        ));
    }
    for slot in project.plugin_slots() {
        if plugins.plays_live(&slot.slot) {
            continue;
        }
        let track = slot
            .track
            .and_then(|id| project.tracks.get(id).map(|t| (id, t)));
        let frozen = track.is_some_and(|(id, t)| {
            t.freeze
                .as_ref()
                .is_some_and(|f| assets.contains_key(&f.asset_id))
                && frozen_slots(id, t).contains(&slot.slot)
        });
        if frozen {
            continue;
        }
        let place = track.map_or("the master".to_string(), |(_, t)| t.name.clone());
        out.push(format!(
            "{} on {place} isn't available here, so it was left out",
            slot.plugin.name
        ));
    }
    out
}

/// The project as heard with only `track_id` playing: every other source
/// track removed (buses stay, so its sends and group bus are included).
/// `master_fx: false` also drops the master's inserts.
pub fn stem_project(project: &Project, track_id: &str, master_fx: bool) -> Option<Project> {
    let mut p = project.clone();
    p.tracks.get(track_id)?;
    p.tracks
        .retain(|id, t| id == track_id || t.kind == TrackKind::Bus);
    for (id, t) in p.tracks.iter_mut() {
        t.solo = false;
        if id == track_id {
            t.mute = false;
        }
    }
    if !master_fx {
        p.master.inserts.clear();
    }
    Some(p)
}

/// Source tracks worth a stem: unmuted (respecting solo), with clips.
pub fn stem_tracks(project: &Project) -> Vec<Id> {
    let any_solo = project
        .tracks
        .values()
        .any(|t| t.solo && t.kind != TrackKind::Bus);
    project
        .ordered_tracks()
        .into_iter()
        .filter(|(_, t)| t.kind != TrackKind::Bus && !t.clips.is_empty())
        .filter(|(_, t)| if any_solo { t.solo } else { !t.mute })
        .map(|(id, _)| id.clone())
        .collect()
}

/// Renders `project` over `range`, stereo, at `sample_rate`. `progress`
/// gets the fraction done (0..1, approximate while a tail is rendering).
pub fn render(
    project: &Project,
    assets: &HashMap<String, Arc<AudioData>>,
    sample_rate: u32,
    plugins: &PluginManager,
    range: RenderRange,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f64),
) -> Result<[Vec<f32>; 2], String> {
    let sr = f64::from(sample_rate);
    let tempo = project.tempo();
    let arrangement = Arrangement::compile(project, assets, sample_rate, None, plugins);
    let start = (tempo.tick_to_seconds(range.start_tick.max(0)) * sr).round() as u64;
    let end = match range.end_tick {
        Some(t) => (tempo.tick_to_seconds(t) * sr).round() as u64,
        None => arrangement.end_frame,
    };
    if end <= start {
        return Err("there's nothing to export in that range".into());
    }
    let (mut engine, mut renderer) = Engine::new(sample_rate);
    engine.install(arrangement).map_err(|e| e.to_string())?;
    engine.seek_frames(start).map_err(|e| e.to_string())?;
    engine.play().map_err(|e| e.to_string())?;

    let body = (end - start) as usize;
    let max_tail = if range.tail {
        (MAX_TAIL_SECONDS * sr) as usize
    } else {
        0
    };
    let silent_needed = (SILENT_SECONDS * sr) as usize;
    let mut left = Vec::with_capacity(body);
    let mut right = Vec::with_capacity(body);
    let block = crate::renderer::MAX_BLOCK;
    let mut buf = vec![0.0f32; block * 2];
    let mut silent_run = 0usize;
    let report_every = sample_rate as usize;
    let mut next_report = 0usize;
    loop {
        let done = left.len();
        if done >= body {
            let tail = done - body;
            if tail >= max_tail || silent_run >= silent_needed {
                break;
            }
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED.into());
        }
        let n = if done < body {
            (body - done).min(block)
        } else {
            block
        };
        renderer.process(&mut buf[..n * 2], 2);
        for f in buf[..n * 2].as_chunks::<2>().0 {
            left.push(f[0]);
            right.push(f[1]);
            if left.len() > body {
                if f[0].abs() < SILENCE && f[1].abs() < SILENCE {
                    silent_run += 1;
                } else {
                    silent_run = 0;
                }
            }
        }
        engine.collect_garbage();
        if left.len() >= next_report {
            next_report += report_every;
            progress((left.len() as f64 / body as f64).min(1.0));
        }
    }
    // Trim the silence the tail ended on, keeping a short fade-out room.
    if left.len() > body && silent_run > 0 {
        let keep = left.len() - silent_run + silent_run.min((0.1 * sr) as usize);
        left.truncate(keep);
        right.truncate(keep);
    }
    drop(renderer);
    progress(1.0);
    Ok([left, right])
}

// ------------------------------------------------------------- analysis

/// Level measurements of a render.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Analysis {
    /// Highest sample, dBFS (above 0 means it would clip in a fixed-point file).
    pub peak_db: f32,
    /// Integrated loudness (ITU-R BS.1770-4), LUFS. `None` for silence.
    pub lufs: Option<f32>,
}

pub fn to_db(gain: f32) -> f32 {
    if gain <= 0.0 {
        f32::NEG_INFINITY
    } else {
        20.0 * gain.log10()
    }
}

pub fn peak(channels: &[Vec<f32>]) -> f32 {
    channels
        .iter()
        .flat_map(|c| c.iter())
        .fold(0.0f32, |m, v| m.max(v.abs()))
}

pub fn analyze(channels: &[Vec<f32>], sample_rate: u32) -> Analysis {
    Analysis {
        peak_db: to_db(peak(channels)),
        lufs: integrated_loudness(channels, sample_rate),
    }
}

#[derive(Clone, Copy)]
struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
    z: [f64; 2],
}

impl Biquad {
    fn new(b: [f64; 3], a: [f64; 3]) -> Self {
        Self {
            b: [b[0] / a[0], b[1] / a[0], b[2] / a[0]],
            a: [a[1] / a[0], a[2] / a[0]],
            z: [0.0; 2],
        }
    }

    fn run(&mut self, x: f64) -> f64 {
        let y = self.b[0] * x + self.z[0];
        self.z[0] = self.b[1] * x - self.a[0] * y + self.z[1];
        self.z[1] = self.b[2] * x - self.a[1] * y;
        y
    }
}

/// The two K-weighting filters of BS.1770, designed for any rate (the
/// same derivation as libebur128, which matches the standard's 48 kHz
/// coefficients).
fn k_weighting(sample_rate: u32) -> [Biquad; 2] {
    let fs = f64::from(sample_rate);
    // High shelf (head effects).
    let (f0, gain_db, q) = (
        1_681.974_450_955_533,
        3.999_843_853_973_347,
        0.707_175_236_955_419_6,
    );
    let k = (std::f64::consts::PI * f0 / fs).tan();
    let vh = 10f64.powf(gain_db / 20.0);
    let vb = vh.powf(0.499_666_774_154_541_6);
    let shelf = Biquad::new(
        [
            vh + vb * k / q + k * k,
            2.0 * (k * k - vh),
            vh - vb * k / q + k * k,
        ],
        [
            1.0 + k / q + k * k,
            2.0 * (k * k - 1.0),
            1.0 - k / q + k * k,
        ],
    );
    // High pass (RLB).
    let (f0, q) = (38.135_470_876_024_44, 0.500_327_037_323_877_3);
    let k = (std::f64::consts::PI * f0 / fs).tan();
    let hp = Biquad::new(
        [1.0, -2.0, 1.0],
        [
            1.0 + k / q + k * k,
            2.0 * (k * k - 1.0),
            1.0 - k / q + k * k,
        ],
    );
    [shelf, hp]
}

/// Integrated loudness, gated (400 ms blocks, 75 % overlap, absolute gate
/// -70 LUFS, relative gate -10 LU).
pub fn integrated_loudness(channels: &[Vec<f32>], sample_rate: u32) -> Option<f32> {
    let len = channels.iter().map(Vec::len).min()?;
    let step = (sample_rate as usize / 10).max(1);
    let block = step * 4;
    if len < block {
        return None;
    }
    // Mean square of the weighted signal per 100 ms step, summed over channels.
    let steps = len / step;
    let mut power = vec![0.0f64; steps];
    for ch in channels {
        let [mut shelf, mut hp] = k_weighting(sample_rate);
        for (i, p) in power.iter_mut().enumerate() {
            let mut sum = 0.0;
            for &x in &ch[i * step..(i + 1) * step] {
                let y = hp.run(shelf.run(f64::from(x)));
                sum += y * y;
            }
            *p += sum / step as f64;
        }
    }
    let blocks: Vec<f64> = power
        .windows(4)
        .map(|w| w.iter().sum::<f64>() / 4.0)
        .collect();
    let loudness = |z: f64| -0.691 + 10.0 * z.log10();
    let above: Vec<f64> = blocks
        .into_iter()
        .filter(|&z| loudness(z) > -70.0)
        .collect();
    if above.is_empty() {
        return None;
    }
    let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len() as f64;
    let relative = loudness(mean(&above)) - 10.0;
    let gated: Vec<f64> = above
        .into_iter()
        .filter(|&z| loudness(z) > relative)
        .collect();
    if gated.is_empty() {
        return None;
    }
    Some(loudness(mean(&gated)) as f32)
}

/// Multiplies every sample by `gain`.
pub fn apply_gain(channels: &mut [Vec<f32>], gain: f32) {
    if gain != 1.0 {
        for c in channels.iter_mut() {
            for v in c.iter_mut() {
                *v *= gain;
            }
        }
    }
}

/// The gain that brings the peak to `target_db` dBFS (1.0 for silence).
pub fn normalize_gain(channels: &[Vec<f32>], target_db: f32) -> f32 {
    let p = peak(channels);
    if p <= 0.0 {
        1.0
    } else {
        10f32.powf(target_db / 20.0) / p
    }
}

/// Resamples with a windowed-sinc (FFT) resampler. A no-op at the same rate.
pub fn resample(channels: [Vec<f32>; 2], from: u32, to: u32) -> Result<[Vec<f32>; 2], String> {
    use rubato::audioadapter_buffers::direct::SequentialSliceOfVecs;
    use rubato::{Fft, FixedSync, Resampler};
    if from == to {
        return Ok(channels);
    }
    let len = channels[0].len().min(channels[1].len());
    if len == 0 {
        return Ok(channels);
    }
    let mut r = Fft::<f32>::new(from as usize, to as usize, 1024, 2, FixedSync::Input)
        .map_err(|e| e.to_string())?;
    let input = SequentialSliceOfVecs::new(&channels[..], 2, len).map_err(|e| e.to_string())?;
    let out_len = r.process_all_needed_output_len(len);
    let mut out = vec![vec![0.0f32; out_len], vec![0.0f32; out_len]];
    let mut output =
        SequentialSliceOfVecs::new_mut(&mut out[..], 2, out_len).map_err(|e| e.to_string())?;
    let (_, produced) = r
        .process_all_into_buffer(&input, &mut output, len, None)
        .map_err(|e| e.to_string())?;
    let [mut l, mut rr]: [Vec<f32>; 2] = out.try_into().expect("two channels");
    l.truncate(produced);
    rr.truncate(produced);
    Ok([l, rr])
}

// --------------------------------------------------------------- files

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum FileFormat {
    Wav,
    Flac,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SampleFormat {
    Int16,
    Int24,
    Float32,
}

impl FileFormat {
    pub fn extension(self) -> &'static str {
        match self {
            FileFormat::Wav => "wav",
            FileFormat::Flac => "flac",
        }
    }
}

/// Converts to integers, with TPDF dither at 16 bits.
fn quantize(channels: &[Vec<f32>], bits: u32) -> Vec<i32> {
    let n_ch = channels.len();
    let frames = channels.iter().map(Vec::len).min().unwrap_or(0);
    let scale = ((1i64 << (bits - 1)) - 1) as f32;
    let (min, max) = (-(scale as i32) - 1, scale as i32);
    let dither = bits <= 16;
    let mut rng = 0x2545_F491_4F6C_DD1Du64;
    let mut uniform = move || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        (rng >> 40) as f32 / (1u64 << 24) as f32
    };
    let mut out = vec![0i32; frames * n_ch];
    for (ch, data) in channels.iter().enumerate() {
        for (i, &v) in data.iter().take(frames).enumerate() {
            let mut s = v * scale;
            if dither {
                s += uniform() - uniform();
            }
            out[i * n_ch + ch] = (s.round() as i32).clamp(min, max);
        }
    }
    out
}

/// Writes a WAV file: PCM 16/24-bit or IEEE float 32-bit.
pub fn write_wav(
    path: &Path,
    channels: &[Vec<f32>],
    sample_rate: u32,
    format: SampleFormat,
) -> std::io::Result<()> {
    let n_ch = channels.len() as u16;
    let frames = channels.iter().map(Vec::len).min().unwrap_or(0);
    let (bits, tag): (u16, u16) = match format {
        SampleFormat::Int16 => (16, 1),
        SampleFormat::Int24 => (24, 1),
        SampleFormat::Float32 => (32, 3),
    };
    let block_align = n_ch * bits / 8;
    let data_len = frames as u64 * u64::from(block_align);
    if data_len > u64::from(u32::MAX) - 64 {
        return Err(std::io::Error::other(
            "too long for a WAV file (4 GB); choose FLAC",
        ));
    }
    let data_len = data_len as u32;
    let mut out = Vec::with_capacity(data_len as usize + 64);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&tag.to_le_bytes());
    out.extend_from_slice(&n_ch.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate * u32::from(block_align)).to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&bits.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    match format {
        SampleFormat::Float32 => {
            for i in 0..frames {
                for c in channels {
                    out.extend_from_slice(&c[i].to_le_bytes());
                }
            }
        }
        SampleFormat::Int16 => {
            for s in quantize(channels, 16) {
                out.extend_from_slice(&(s as i16).to_le_bytes());
            }
        }
        SampleFormat::Int24 => {
            for s in quantize(channels, 24) {
                out.extend_from_slice(&s.to_le_bytes()[..3]);
            }
        }
    }
    let mut f = std::fs::File::create(path)?;
    f.write_all(&out)?;
    f.sync_all()
}

/// Writes `channels` to `path` in the chosen format. FLAC takes 16 or 24
/// bits only.
pub fn write_audio(
    path: &Path,
    channels: &[Vec<f32>],
    sample_rate: u32,
    file: FileFormat,
    format: SampleFormat,
) -> Result<(), String> {
    match file {
        FileFormat::Wav => {
            write_wav(path, channels, sample_rate, format).map_err(|e| e.to_string())
        }
        FileFormat::Flac => {
            let bits = match format {
                SampleFormat::Int16 => 16,
                SampleFormat::Int24 => 24,
                SampleFormat::Float32 => {
                    return Err("FLAC can't hold 32-bit float; choose WAV".into())
                }
            };
            let samples = quantize(channels, bits);
            crate::recording::encode_flac_samples(samples, channels.len(), bits, sample_rate, path)
                .map_err(|e| e.to_string())
        }
    }
}

/// A file-system-safe version of a track or song name.
pub fn safe_file_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '-',
            c if c.is_control() => '-',
            c => c,
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.').trim();
    if trimmed.is_empty() {
        "Untitled".into()
    } else {
        trimmed.chars().take(120).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arrangement::tests::{project_with_clip, ramp_assets};

    fn sine(freq: f32, amp: f32, rate: u32, secs: f32) -> Vec<f32> {
        (0..(rate as f32 * secs) as usize)
            .map(|i| amp * (2.0 * std::f32::consts::PI * freq * i as f32 / rate as f32).sin())
            .collect()
    }

    #[test]
    fn loudness_of_a_sine_matches_bs1770() {
        // BS.1770: a 997 Hz sine at 0 dBFS in one channel reads -3.01 LUFS,
        // so at -20 dBFS in both it reads -20.
        let s = sine(997.0, 0.1, 48_000, 5.0);
        let lufs = integrated_loudness(&[s.clone(), s], 48_000).unwrap();
        assert!((lufs - -20.0).abs() < 0.05, "{lufs}");
        // At 44.1 kHz too.
        let s = sine(997.0, 0.1, 44_100, 5.0);
        let lufs = integrated_loudness(&[s.clone(), s], 44_100).unwrap();
        assert!((lufs - -20.0).abs() < 0.05, "{lufs}");
        assert_eq!(
            integrated_loudness(&[vec![0.0; 48_000], vec![0.0; 48_000]], 48_000),
            None
        );
    }

    #[test]
    fn normalizes_to_the_target_peak() {
        let mut ch = vec![
            sine(440.0, 0.25, 48_000, 0.5),
            sine(440.0, 0.5, 48_000, 0.5),
        ];
        let g = normalize_gain(&ch, -1.0);
        apply_gain(&mut ch, g);
        assert!((to_db(peak(&ch)) - -1.0).abs() < 0.01);
    }

    #[test]
    fn resamples_keeping_length_and_pitch() {
        let s = sine(1000.0, 0.5, 48_000, 1.0);
        let [l, _] = resample([s.clone(), s], 48_000, 44_100).unwrap();
        assert!((l.len() as i64 - 44_100).abs() < 50, "{}", l.len());
        // Zero crossings per second stay ~2000.
        let mid = &l[4410..39_690];
        let crossings = mid.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
        assert!((crossings as f32 / 0.8 - 1000.0).abs() < 5.0, "{crossings}");
        let p = peak(&[mid.to_vec()]);
        assert!((p - 0.5).abs() < 0.02, "{p}");
    }

    #[test]
    fn writes_readable_wav_and_flac() {
        let dir = std::env::temp_dir().join(format!("daw-export-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let s = sine(440.0, 0.5, 48_000, 0.3);
        let ch = vec![s.clone(), s.iter().map(|v| -v).collect::<Vec<_>>()];
        for (file, format) in [
            (FileFormat::Wav, SampleFormat::Int16),
            (FileFormat::Wav, SampleFormat::Int24),
            (FileFormat::Wav, SampleFormat::Float32),
            (FileFormat::Flac, SampleFormat::Int16),
            (FileFormat::Flac, SampleFormat::Int24),
        ] {
            let path = dir.join(format!("t-{format:?}.{}", file.extension()));
            write_audio(&path, &ch, 48_000, file, format).unwrap();
            let decoded = crate::decode::decode_file(&path).unwrap();
            assert_eq!(decoded.sample_rate, 48_000, "{path:?}");
            assert_eq!(decoded.channels.len(), 2);
            assert!(decoded.channels[0].len() >= s.len());
            let tol = if format == SampleFormat::Int16 {
                1e-3
            } else {
                1e-5
            };
            for i in [10, 1000, 7000] {
                assert!((decoded.channels[0][i] - s[i]).abs() < tol, "{path:?} {i}");
                assert!((decoded.channels[1][i] + s[i]).abs() < tol, "{path:?} {i}");
            }
        }
        assert!(write_audio(
            &dir.join("x.flac"),
            &ch,
            48_000,
            FileFormat::Flac,
            SampleFormat::Float32
        )
        .is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn renders_a_range_and_stops_at_its_end() {
        // A clip at 0 for 960 ticks (0.5 s at 120 bpm) of a ramp.
        let project = project_with_clip(0, 960 * 4, 0);
        let assets = ramp_assets(48_000 * 3, 48_000);
        let plugins = PluginManager::new(48_000);
        let cancel = AtomicBool::new(false);
        let range = RenderRange {
            start_tick: 960,
            end_tick: Some(960 * 2),
            tail: false,
        };
        let [l, r] = render(
            &project,
            &assets,
            48_000,
            &plugins,
            range,
            &cancel,
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(l.len(), 24_000);
        assert_eq!(r.len(), 24_000);
        assert!(peak(&[l]) > 0.0);
    }

    #[test]
    fn whole_song_tail_stops_after_silence() {
        let project = project_with_clip(0, 960, 0);
        let assets = ramp_assets(48_000 * 3, 48_000);
        let plugins = PluginManager::new(48_000);
        let cancel = AtomicBool::new(false);
        let mut reports = Vec::new();
        let [l, _] = render(
            &project,
            &assets,
            48_000,
            &plugins,
            RenderRange::whole_song(),
            &cancel,
            &mut |p| reports.push(p),
        )
        .unwrap();
        // 0.5 s body, no tail to speak of: well under the 15 s cap.
        assert!(l.len() >= 24_000 && l.len() < 48_000 * 2, "{}", l.len());
        assert_eq!(reports.last(), Some(&1.0));
    }

    #[test]
    fn cancelling_stops_a_render() {
        let project = project_with_clip(0, 960, 0);
        let assets = ramp_assets(48_000, 48_000);
        let plugins = PluginManager::new(48_000);
        let cancel = AtomicBool::new(true);
        let e = render(
            &project,
            &assets,
            48_000,
            &plugins,
            RenderRange::whole_song(),
            &cancel,
            &mut |_| {},
        );
        assert_eq!(e.unwrap_err(), CANCELLED);
    }

    #[test]
    fn stems_keep_one_source_and_every_bus() {
        let mut project = project_with_clip(0, 960, 0);
        let src = project.tracks.keys().next().unwrap().clone();
        let mut other = project.tracks[&src].clone();
        other.name = "Other".into();
        other.solo = true;
        project.tracks.insert("other".into(), other);
        let mut bus = project.tracks[&src].clone();
        bus.kind = TrackKind::Bus;
        bus.clips.clear();
        project.tracks.insert("bus".into(), bus);
        // Solo on "other" means only it gets a stem.
        assert_eq!(stem_tracks(&project), vec!["other".to_string()]);
        let stem = stem_project(&project, &src, false).unwrap();
        let mut ids: Vec<_> = stem.tracks.keys().cloned().collect();
        ids.sort();
        let mut want = vec![src.clone(), "bus".to_string()];
        want.sort();
        assert_eq!(ids, want);
        assert!(stem.tracks.values().all(|t| !t.solo));
        assert!(stem_project(&project, "nope", true).is_none());
    }

    #[test]
    fn file_names_are_safe() {
        assert_eq!(safe_file_name("Drums/Bus: 1?"), "Drums-Bus- 1-");
        assert_eq!(safe_file_name("  ..  "), "Untitled");
    }
}
