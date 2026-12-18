//! The render-ready form of a project.
//!
//! [`Arrangement::compile`] turns the document (ticks, decibels, ids) into
//! what the audio thread needs (sample frames, linear gains, direct pointers
//! to decoded audio). It runs on a control thread and the result is handed to
//! the renderer whole, so the audio thread never sees a half-applied edit.

use crate::AudioData;
use daw_model::{db_to_gain, ClipSource, Project};
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct RtClip {
    /// First timeline frame of the clip.
    pub start: u64,
    /// Number of frames the clip plays.
    pub len: u64,
    /// First source frame played.
    pub src_offset: u64,
    pub gain: f32,
    /// Short fade in and out at the clip edges so cuts don't click.
    pub declick_frames: u64,
    pub audio: Arc<AudioData>,
}

impl RtClip {
    pub fn end(&self) -> u64 {
        self.start + self.len
    }
}

#[derive(Debug, Clone)]
pub struct RtTrack {
    pub gain_l: f32,
    pub gain_r: f32,
    /// Sorted by start frame.
    pub clips: Vec<RtClip>,
}

/// A stretch of constant tempo and meter, for the metronome. Beat 0 of a
/// segment is a downbeat.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClickSegment {
    pub start_frame: f64,
    pub frames_per_beat: f64,
    pub beats_per_bar: u32,
}

/// Calls `f(frame, is_downbeat)` for every beat in `[from, to)` of `segments`
/// (sorted by start). Beats land on the nearest whole frame.
#[inline]
pub fn for_each_beat(segments: &[ClickSegment], from: u64, to: u64, mut f: impl FnMut(u64, bool)) {
    for (i, seg) in segments.iter().enumerate() {
        let seg_end = segments
            .get(i + 1)
            .map_or(f64::INFINITY, |next| next.start_frame);
        if seg_end <= from as f64 - 0.5
            || seg.start_frame >= to as f64
            || seg.frames_per_beat <= 0.0
        {
            continue;
        }
        let rel = (from as f64 - 0.5 - seg.start_frame).max(0.0);
        let mut k = (rel / seg.frames_per_beat).floor() as u64;
        loop {
            let exact = seg.start_frame + k as f64 * seg.frames_per_beat;
            if exact >= seg_end - 0.5 {
                break;
            }
            let frame = exact.round() as u64;
            if frame >= to {
                break;
            }
            if frame >= from {
                f(frame, k.is_multiple_of(u64::from(seg.beats_per_bar.max(1))));
            }
            k += 1;
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Arrangement {
    pub sample_rate: u32,
    pub tracks: Vec<RtTrack>,
    pub end_frame: u64,
    /// Beat grid for the metronome.
    pub clicks: Vec<ClickSegment>,
}

/// The metronome grid of a tempo map: one segment per tempo point, with
/// beats in the time signature's unit (eighths in 6/8).
pub fn click_segments(project: &Project, sample_rate: u32) -> Vec<ClickSegment> {
    let tempo = project.tempo();
    let sr = f64::from(sample_rate);
    let mut points: Vec<_> = project
        .tempo_map
        .iter()
        .filter(|p| p.bpm.is_finite() && p.bpm > 0.0)
        .copied()
        .collect();
    points.sort_by_key(|p| p.tick);
    points.dedup_by_key(|p| p.tick);
    if points.first().is_none_or(|p| p.tick > 0) {
        let mut first = points.first().copied().unwrap_or(daw_model::TempoPoint {
            tick: 0,
            bpm: 120.0,
            time_sig: [4, 4],
        });
        first.tick = 0;
        first.time_sig = [4, 4];
        points.insert(0, first);
    }
    points
        .iter()
        .map(|p| {
            let [num, den] = p.time_sig;
            let den = if den == 0 { 4 } else { den };
            ClickSegment {
                start_frame: tempo.tick_to_seconds(p.tick) * sr,
                frames_per_beat: 60.0 / p.bpm * 4.0 / f64::from(den) * sr,
                beats_per_bar: num.max(1),
            }
        })
        .collect()
}

/// Balance-style pan: centre is unity on both sides, so a stereo file is not
/// quieter at centre than when panned.
pub fn pan_gains(pan: f32) -> (f32, f32) {
    let pan = pan.clamp(-1.0, 1.0);
    ((1.0 - pan).min(1.0), (1.0 + pan).min(1.0))
}

impl Arrangement {
    /// Compiles `project` against decoded assets.
    ///
    /// `assets` must already be resampled to `sample_rate`. Clips whose asset
    /// isn't loaded yet are skipped rather than failing the whole compile: in
    /// a shared project that is normal while a file downloads.
    pub fn compile(
        project: &Project,
        assets: &HashMap<String, Arc<AudioData>>,
        sample_rate: u32,
    ) -> Self {
        let sr = f64::from(sample_rate);
        let tempo = project.tempo();
        let any_solo = project.tracks.values().any(|t| t.solo);
        let declick = u64::from(sample_rate / 500); // 2 ms

        let mut tracks = Vec::new();
        let mut end_frame = 0;
        for (_, track) in project.ordered_tracks() {
            if track.mute || (any_solo && !track.solo) {
                continue;
            }
            let volume = db_to_gain(track.volume_db);
            let (pl, pr) = pan_gains(track.pan);

            let mut clips: Vec<RtClip> = track
                .clips
                .values()
                .filter_map(|clip| {
                    let ClipSource::Audio { asset_id } = &clip.source;
                    let audio = assets.get(asset_id)?;
                    if clip.length_ticks <= 0 {
                        return None;
                    }
                    let start_secs = tempo.tick_to_seconds(clip.start_tick);
                    let end_secs = tempo.tick_to_seconds(clip.end_tick());
                    let offset_secs = clip.offset_ticks.max(0) as f64
                        * tempo.seconds_per_tick_at(clip.start_tick);

                    let mut start = (start_secs * sr).round();
                    let mut src_offset = (offset_secs * sr).round();
                    let mut len = ((end_secs - start_secs) * sr).round();
                    // A clip dragged before zero plays from where it crosses zero.
                    if start < 0.0 {
                        src_offset -= start;
                        len += start;
                        start = 0.0;
                    }
                    let available = audio.frames() as f64 - src_offset;
                    let len = len.min(available);
                    if len <= 0.0 {
                        return None;
                    }
                    let len = len as u64;
                    Some(RtClip {
                        start: start as u64,
                        len,
                        src_offset: src_offset as u64,
                        gain: db_to_gain(clip.gain_db),
                        declick_frames: declick.min(len / 2),
                        audio: Arc::clone(audio),
                    })
                })
                .collect();
            clips.sort_by_key(|c| c.start);
            if let Some(end) = clips.iter().map(RtClip::end).max() {
                end_frame = end_frame.max(end);
            }
            tracks.push(RtTrack {
                gain_l: volume * pl,
                gain_r: volume * pr,
                clips,
            });
        }

        Self {
            sample_rate,
            tracks,
            end_frame,
            clicks: click_segments(project, sample_rate),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use daw_model::{Asset, Clip, Track, TrackKind};

    pub fn project_with_clip(start_tick: i64, length_ticks: i64, offset_ticks: i64) -> Project {
        let mut p = Project::new("test");
        p.assets.insert(
            "a".into(),
            Asset {
                name: "a.wav".into(),
                sha256: "a".into(),
                duration_samples: 1000,
                sample_rate: 1000,
                channels: 1,
                storage_key: String::new(),
                peaks_key: None,
            },
        );
        let mut track = Track {
            name: "T".into(),
            kind: TrackKind::Audio,
            color: "#fff".into(),
            order: 0.0,
            volume_db: 0.0,
            pan: 0.0,
            mute: false,
            solo: false,
            clips: Default::default(),
        };
        track.clips.insert(
            "c".into(),
            Clip {
                start_tick,
                length_ticks,
                offset_ticks,
                gain_db: 0.0,
                source: ClipSource::Audio {
                    asset_id: "a".into(),
                },
            },
        );
        p.tracks.insert("t".into(), track);
        p
    }

    pub fn ramp_assets(frames: usize, rate: u32) -> HashMap<String, Arc<AudioData>> {
        let ramp = (0..frames).map(|i| i as f32).collect();
        HashMap::from([("a".to_string(), Arc::new(AudioData::new(rate, vec![ramp])))])
    }

    #[test]
    fn converts_ticks_to_frames() {
        // 120 BPM, 960 tpq: 960 ticks = 0.5 s = 500 frames at 1 kHz.
        let p = project_with_clip(960, 480, 96);
        let a = Arrangement::compile(&p, &ramp_assets(1000, 1000), 1000);
        let c = &a.tracks[0].clips[0];
        assert_eq!((c.start, c.len, c.src_offset), (500, 250, 50));
        assert_eq!(a.end_frame, 750);
    }

    #[test]
    fn clamps_to_source_length_and_timeline_start() {
        // Clip asks for 2 s of a 1 s file.
        let p = project_with_clip(0, 3840, 0);
        let a = Arrangement::compile(&p, &ramp_assets(1000, 1000), 1000);
        assert_eq!(a.tracks[0].clips[0].len, 1000);

        // Starts 0.25 s before zero.
        let p = project_with_clip(-480, 960, 0);
        let a = Arrangement::compile(&p, &ramp_assets(1000, 1000), 1000);
        let c = &a.tracks[0].clips[0];
        assert_eq!((c.start, c.len, c.src_offset), (0, 250, 250));
    }

    #[test]
    fn skips_missing_assets_and_muted_or_unsoloed_tracks() {
        let p = project_with_clip(0, 960, 0);
        assert!(Arrangement::compile(&p, &HashMap::new(), 1000).tracks[0]
            .clips
            .is_empty());

        let mut muted = p.clone();
        muted.tracks.get_mut("t").unwrap().mute = true;
        assert!(Arrangement::compile(&muted, &ramp_assets(10, 1000), 1000)
            .tracks
            .is_empty());

        let mut soloed = p.clone();
        let mut other = soloed.tracks["t"].clone();
        other.solo = true;
        other.clips.clear();
        soloed.tracks.insert("s".into(), other);
        let a = Arrangement::compile(&soloed, &ramp_assets(10, 1000), 1000);
        assert_eq!(a.tracks.len(), 1);
        assert!(
            a.tracks[0].clips.is_empty(),
            "only the soloed track remains"
        );
    }

    #[test]
    fn beat_grid_follows_tempo_and_meter() {
        let mut p = project_with_clip(0, 960, 0);
        // 120 BPM 4/4 for one bar (2 s), then 60 BPM in 6/8 (eighths, 0.5 s).
        p.tempo_map.push(daw_model::TempoPoint {
            tick: 3840,
            bpm: 60.0,
            time_sig: [6, 8],
        });
        let segs = click_segments(&p, 1000);
        assert_eq!(segs.len(), 2);
        let mut beats = Vec::new();
        for_each_beat(&segs, 0, 4000, |f, down| beats.push((f, down)));
        assert_eq!(
            beats,
            vec![
                (0, true),
                (500, false),
                (1000, false),
                (1500, false),
                (2000, true),
                (2500, false),
                (3000, false),
                (3500, false),
            ]
        );
        // Block boundaries never drop or repeat a beat.
        let mut split = Vec::new();
        for (a, b) in [(0, 499), (499, 501), (501, 2000), (2000, 4000)] {
            for_each_beat(&segs, a, b, |f, down| split.push((f, down)));
        }
        assert_eq!(split, beats);
    }

    #[test]
    fn pan_law() {
        assert_eq!(pan_gains(0.0), (1.0, 1.0));
        assert_eq!(pan_gains(-1.0), (1.0, 0.0));
        assert_eq!(pan_gains(0.5), (0.5, 1.0));
    }
}
