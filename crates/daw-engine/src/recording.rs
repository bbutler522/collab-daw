//! Turning a raw take into a clip: latency compensation, grid alignment and
//! FLAC encoding.
//!
//! # Lining a take up with the timeline
//!
//! When the renderer starts recording it notes two numbers on the same
//! audio block: the timeline frame `S` it is about to play, and how many
//! input frames have arrived so far, `c` ([`RecordMarks`]). Frame `S` comes
//! out of the speakers one output latency later, and what the performer
//! plays in time with it reaches us one input latency after that. So the
//! input frame that belongs at timeline frame `S` is
//!
//! ```text
//! c + output latency + input latency + manual offset
//! ```
//!
//! Latencies come from the device timestamps cpal reports; the manual offset
//! covers converter delay that drivers don't report (measure it once with a
//! loopback cable).
//!
//! Clips start on whole ticks, so the take is trimmed a few more frames to
//! start exactly where its first tick lands. The file then lines up with
//! the timeline to the frame, at least to within one device buffer of
//! scheduling jitter between the input and output callbacks.

use crate::recorder::RawTake;
use daw_model::TempoMap;
use flacenc::component::BitRepr;
use flacenc::error::Verify;
use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::Path;

/// Where recording started and stopped, as published by the renderer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordMarks {
    /// Timeline frame of the first recorded block.
    pub start_frame: u64,
    /// `captured_frames` on that block.
    pub start_input_frame: u64,
    /// Timeline frame where the transport stopped.
    pub stop_frame: u64,
}

/// How to cut a raw take into a clip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TakePlan {
    /// Frames to drop from the start of the raw take. Negative means pad
    /// with that much silence (the take started a little late).
    pub skip_frames: i64,
    /// Frames in the finished file.
    pub frames: u64,
    pub start_tick: i64,
    pub length_ticks: i64,
}

/// Works out the clip for a take. `latency_frames` is the total
/// compensation (output + input + manual offset; may be negative). Returns
/// `None` if nothing usable was recorded.
pub fn plan_take(
    marks: RecordMarks,
    latency_frames: i64,
    raw_first_input_frame: u64,
    tempo: &TempoMap,
    sample_rate: u32,
) -> Option<TakePlan> {
    let sr = f64::from(sample_rate);
    let s = marks.start_frame as i64;
    let e = marks.stop_frame as i64;
    // First whole tick at or after S, and the frame the engine will start a
    // clip there (Arrangement::compile rounds the same way).
    let exact = tempo.seconds_to_tick(s as f64 / sr);
    let start_tick = (exact - 1e-6).ceil() as i64;
    let t = (tempo.tick_to_seconds(start_tick) * sr).round() as i64;
    if e <= t {
        return None;
    }
    let input_at_t = marks.start_input_frame as i64 + latency_frames + (t - s);
    let end_tick = (tempo.seconds_to_tick(e as f64 / sr) - 1e-6).ceil() as i64;
    Some(TakePlan {
        skip_frames: input_at_t - raw_first_input_frame as i64,
        frames: (e - t) as u64,
        start_tick,
        length_ticks: (end_tick - start_tick).max(1),
    })
}

/// Bit depth of recorded FLAC files.
pub const RECORD_BITS: usize = 24;

/// Reads `channels` (indexes into the raw take's channels) of a raw take,
/// cut according to `plan`, as 24-bit integers for the FLAC encoder.
struct TakeSource {
    reader: BufReader<File>,
    raw_channels: usize,
    select: Vec<usize>,
    sample_rate: u32,
    /// Silence still to emit before the first raw frame.
    pad: u64,
    /// Frames still to emit, padding included.
    remaining: u64,
    /// Raw frames left in the file.
    raw_left: u64,
    frame_bytes: Vec<u8>,
    out: Vec<i32>,
}

fn to_i24(s: f32) -> i32 {
    const MAX: f32 = 8_388_607.0;
    (s.clamp(-1.0, 1.0) * MAX).round() as i32
}

impl flacenc::source::Source for TakeSource {
    fn channels(&self) -> usize {
        self.select.len()
    }

    fn bits_per_sample(&self) -> usize {
        RECORD_BITS
    }

    fn sample_rate(&self) -> usize {
        self.sample_rate as usize
    }

    fn read_samples<F: flacenc::source::Fill>(
        &mut self,
        block_size: usize,
        dest: &mut F,
    ) -> Result<usize, flacenc::error::SourceError> {
        let n = (block_size as u64).min(self.remaining) as usize;
        self.out.clear();
        for _ in 0..n {
            if self.pad > 0 || self.raw_left == 0 {
                self.pad = self.pad.saturating_sub(1);
                self.out.extend(std::iter::repeat_n(0, self.select.len()));
                continue;
            }
            self.reader
                .read_exact(&mut self.frame_bytes)
                .map_err(flacenc::error::SourceError::from_io_error)?;
            self.raw_left -= 1;
            for &ch in &self.select {
                let b = &self.frame_bytes[ch * 4..ch * 4 + 4];
                self.out
                    .push(to_i24(f32::from_le_bytes([b[0], b[1], b[2], b[3]])));
            }
        }
        self.remaining -= n as u64;
        dest.fill_interleaved(&self.out)?;
        Ok(n)
    }

    fn len_hint(&self) -> Option<usize> {
        Some(self.remaining as usize)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum EncodeError {
    #[error("could not read the take: {0}")]
    Io(#[from] io::Error),
    #[error("input channel {0} is not on this device")]
    NoSuchChannel(usize),
    #[error("could not encode FLAC: {0}")]
    Flac(String),
}

/// Encodes the planned part of a raw take as a 24-bit FLAC file. `channels`
/// picks which input channels go into it (one for mono, two for stereo).
pub fn encode_take_flac(
    take: &RawTake,
    plan: &TakePlan,
    channels: &[usize],
    out_path: &Path,
) -> Result<(), EncodeError> {
    if channels.is_empty() {
        return Err(EncodeError::NoSuchChannel(0));
    }
    if let Some(&bad) = channels.iter().find(|&&c| c >= take.channels) {
        return Err(EncodeError::NoSuchChannel(bad));
    }
    let mut reader = BufReader::with_capacity(1 << 18, File::open(&take.path)?);
    let frame_len = take.channels * 4;
    let skip = plan.skip_frames.max(0) as u64;
    let skip_bytes = skip.min(take.frames) * frame_len as u64;
    io::copy(&mut (&mut reader).take(skip_bytes), &mut io::sink())?;

    let config = flacenc::config::Encoder::default()
        .into_verified()
        .map_err(|e| EncodeError::Flac(format!("{e:?}")))?;
    // Symphonia (our decoder) fails on the short final block flacenc
    // writes, so round the file up to whole blocks of silence. The clip's
    // length, not the file's, decides what plays.
    let block = config.block_size as u64;
    let padded_frames = plan.frames.div_ceil(block) * block;

    let source = TakeSource {
        reader,
        raw_channels: take.channels,
        select: channels.to_vec(),
        sample_rate: take.sample_rate,
        pad: (-plan.skip_frames).max(0) as u64,
        remaining: padded_frames,
        raw_left: take.frames.saturating_sub(skip),
        frame_bytes: vec![0; frame_len],
        out: Vec::new(),
    };
    debug_assert_eq!(source.frame_bytes.len(), source.raw_channels * 4);

    let stream = flacenc::encode_with_fixed_block_size(&config, source, config.block_size)
        .map_err(|e| EncodeError::Flac(e.to_string()))?;
    let mut sink = flacenc::bitsink::ByteSink::new();
    stream
        .write(&mut sink)
        .map_err(|e| EncodeError::Flac(e.to_string()))?;
    std::fs::write(out_path, sink.as_slice())?;
    Ok(())
}

/// Encodes planar audio (one `Vec` per channel, equal lengths) as 24-bit
/// FLAC, padded with silence to whole FLAC blocks like takes are.
pub fn encode_flac(
    channels: &[Vec<f32>],
    sample_rate: u32,
    out_path: &Path,
) -> Result<(), EncodeError> {
    let n_ch = channels.len();
    if n_ch == 0 {
        return Err(EncodeError::NoSuchChannel(0));
    }
    let frames = channels.iter().map(Vec::len).min().unwrap_or(0);
    let mut samples = vec![0i32; frames * n_ch];
    for (ch, data) in channels.iter().enumerate() {
        for (i, &v) in data.iter().take(frames).enumerate() {
            samples[i * n_ch + ch] = (v.clamp(-1.0, 1.0) * 8_388_607.0).round() as i32;
        }
    }
    encode_flac_samples(samples, n_ch, 24, sample_rate, out_path)
}

/// Encodes interleaved integer samples of `bits` bits as FLAC. The end is
/// padded with silence to a whole block, because symphonia rejects the
/// short last block flacenc writes.
pub fn encode_flac_samples(
    mut samples: Vec<i32>,
    n_ch: usize,
    bits: u32,
    sample_rate: u32,
    out_path: &Path,
) -> Result<(), EncodeError> {
    if n_ch == 0 {
        return Err(EncodeError::NoSuchChannel(0));
    }
    let frames = (samples.len() / n_ch) as u64;
    let config = flacenc::config::Encoder::default()
        .into_verified()
        .map_err(|e| EncodeError::Flac(format!("{e:?}")))?;
    let block = config.block_size as u64;
    let padded = frames.max(1).div_ceil(block) * block;
    samples.resize(padded as usize * n_ch, 0);
    let source = flacenc::source::MemSource::from_samples(
        &samples,
        n_ch,
        bits as usize,
        sample_rate as usize,
    );
    let stream = flacenc::encode_with_fixed_block_size(&config, source, config.block_size)
        .map_err(|e| EncodeError::Flac(e.to_string()))?;
    let mut sink = flacenc::bitsink::ByteSink::new();
    stream
        .write(&mut sink)
        .map_err(|e| EncodeError::Flac(e.to_string()))?;
    std::fs::write(out_path, sink.as_slice())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use daw_model::TempoPoint;

    #[test]
    fn encodes_planar_audio() {
        let dir = std::env::temp_dir().join(format!("daw-flac-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("planar.flac");
        let l: Vec<f32> = (0..5000).map(|i| (i as f32 / 5000.0) - 0.5).collect();
        let r: Vec<f32> = l.iter().map(|v| -v).collect();
        encode_flac(&[l.clone(), r], 8_000, &out).unwrap();
        let d = crate::decode::decode_file(&out).unwrap();
        assert_eq!(
            (d.sample_rate, d.num_channels(), d.frames()),
            (8_000, 2, 8_192)
        );
        assert!((d.channels[0][1234] - l[1234]).abs() < 1e-4);
        assert!((d.channels[1][1234] + l[1234]).abs() < 1e-4);
        std::fs::remove_file(out).unwrap();
    }

    fn tempo_120() -> TempoMap {
        TempoMap::new(
            960,
            &[TempoPoint {
                tick: 0,
                bpm: 120.0,
                time_sig: [4, 4],
            }],
        )
    }

    #[test]
    fn compensates_latency_and_aligns_to_ticks() {
        // 48 kHz, 120 BPM: one tick is exactly 25 frames.
        let marks = RecordMarks {
            start_frame: 48_010, // 10 frames past beat 2
            start_input_frame: 1_000,
            stop_frame: 96_000,
        };
        let plan = plan_take(marks, 300, 900, &tempo_120(), 48_000).unwrap();
        // First whole tick after frame 48 010 is tick 1921, at frame 48 025.
        assert_eq!(plan.start_tick, 1921);
        // Input frame for timeline 48 010 is 1000 + 300; 15 frames later for
        // 48 025; the raw take began at input frame 900.
        assert_eq!(plan.skip_frames, 1_000 + 300 + 15 - 900);
        assert_eq!(plan.frames, 96_000 - 48_025);
        assert_eq!(plan.length_ticks, 3840 - 1921);
    }

    #[test]
    fn negative_skip_pads_and_short_takes_are_dropped() {
        let marks = RecordMarks {
            start_frame: 0,
            start_input_frame: 100,
            stop_frame: 4_800,
        };
        // A manual offset bigger than the measured latency, pulling earlier
        // than the take's first frame.
        let plan = plan_take(marks, -150, 100, &tempo_120(), 48_000).unwrap();
        assert_eq!(plan.start_tick, 0);
        assert_eq!(plan.skip_frames, -150);

        let empty = RecordMarks {
            start_frame: 1_000,
            start_input_frame: 0,
            stop_frame: 1_000,
        };
        assert_eq!(plan_take(empty, 0, 0, &tempo_120(), 48_000), None);
    }

    #[test]
    fn encodes_selected_channels_to_flac_that_decodes_back() {
        let dir = std::env::temp_dir().join(format!("daw-recording-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let raw_path = dir.join("take.raw");
        // Three input channels; channel 1 carries a ramp, the others noise.
        let frames = 5_000u64;
        let mut bytes = Vec::new();
        for i in 0..frames {
            for v in [0.9f32, (i as f32 / frames as f32) - 0.5, -0.9] {
                bytes.extend_from_slice(&v.to_le_bytes());
            }
        }
        std::fs::write(&raw_path, bytes).unwrap();
        let take = RawTake {
            path: raw_path,
            channels: 3,
            sample_rate: 8_000,
            first_input_frame: 0,
            frames,
        };
        let plan = TakePlan {
            skip_frames: 1_000,
            frames: 4_500, // runs 500 frames past the take: padded with silence
            start_tick: 0,
            length_ticks: 1,
        };
        let out = dir.join("take.flac");
        encode_take_flac(&take, &plan, &[1], &out).unwrap();

        let decoded = crate::decode::decode_file(&out).unwrap();
        assert_eq!(decoded.sample_rate, 8_000);
        assert_eq!(decoded.num_channels(), 1);
        // Rounded up to whole FLAC blocks of 4096.
        assert_eq!(decoded.frames(), 8_192);
        let expected = 1_000.0 / frames as f32 - 0.5;
        assert!((decoded.channels[0][0] - expected).abs() < 1e-4);
        assert!(decoded.channels[0][3_990] > 0.4);
        assert!(decoded.channels[0][4_000..].iter().all(|&s| s == 0.0));

        assert!(matches!(
            encode_take_flac(&take, &plan, &[3], &out),
            Err(EncodeError::NoSuchChannel(3))
        ));
    }
}
