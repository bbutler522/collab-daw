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

#[derive(Debug, Clone, Default)]
pub struct Arrangement {
    pub sample_rate: u32,
    pub tracks: Vec<RtTrack>,
    pub end_frame: u64,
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
    fn pan_law() {
        assert_eq!(pan_gains(0.0), (1.0, 1.0));
        assert_eq!(pan_gains(-1.0), (1.0, 0.0));
        assert_eq!(pan_gains(0.5), (0.5, 1.0));
    }
}
