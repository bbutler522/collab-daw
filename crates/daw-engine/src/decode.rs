//! File decoding and hashing.

use crate::AudioData;
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;
use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;

#[derive(Debug, thiserror::Error)]
pub enum DecodeError {
    #[error("could not read file: {0}")]
    Io(#[from] io::Error),
    #[error("unsupported or corrupt audio file: {0}")]
    Format(String),
    #[error("file has no audio track")]
    NoAudioTrack,
}

impl From<SymphoniaError> for DecodeError {
    fn from(e: SymphoniaError) -> Self {
        match e {
            SymphoniaError::IoError(io) => DecodeError::Io(io),
            other => DecodeError::Format(other.to_string()),
        }
    }
}

/// SHA-256 of the file's bytes, lowercase hex. This is the asset id.
pub fn hash_file(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// Decodes a whole file (WAV, AIFF, FLAC, MP3, AAC, Ogg Vorbis, ...) into
/// memory at its native sample rate.
///
/// Milestone 1 decodes fully up front. Long files will move to a disk thread
/// that streams ahead of the playhead (see the architecture doc).
pub fn decode_file(path: &Path) -> Result<AudioData, DecodeError> {
    let file = Box::new(File::open(path)?);
    let mss = MediaSourceStream::new(file, Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }

    let mut format = symphonia::default::get_probe().probe(
        &hint,
        mss,
        FormatOptions::default(),
        MetadataOptions::default(),
    )?;
    let track = format
        .default_track(TrackType::Audio)
        .ok_or(DecodeError::NoAudioTrack)?;
    let track_id = track.id;
    let params = track
        .codec_params
        .as_ref()
        .and_then(|p| p.audio())
        .ok_or(DecodeError::NoAudioTrack)?;
    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(params, &AudioDecoderOptions::default())?;

    let mut interleaved: Vec<f32> = Vec::new();
    let mut packet_buf: Vec<f32> = Vec::new();
    let mut spec: Option<(u32, usize)> = None;

    loop {
        let packet = match format.next_packet() {
            Ok(Some(p)) => p,
            Ok(None) => break,
            // Some formats signal the end with an unexpected EOF.
            Err(SymphoniaError::IoError(e)) if e.kind() == io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(e.into()),
        };
        if packet.track_id != track_id {
            continue;
        }
        match decoder.decode(&packet) {
            Ok(buf) => {
                let s = buf.spec();
                spec.get_or_insert((s.rate(), s.channels().count()));
                packet_buf.resize(buf.samples_interleaved(), 0.0);
                buf.copy_to_slice_interleaved(&mut packet_buf);
                interleaved.extend_from_slice(&packet_buf);
            }
            // A corrupt packet is skipped, as players do.
            Err(SymphoniaError::DecodeError(e)) => log::warn!("skipping bad packet: {e}"),
            Err(e) => return Err(e.into()),
        }
    }

    let (rate, channels) = spec.ok_or(DecodeError::NoAudioTrack)?;
    Ok(AudioData::from_interleaved(rate, channels, &interleaved))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Write;

    /// Writes a 16-bit PCM WAV file.
    pub fn write_wav(path: &Path, rate: u32, channels: u16, samples: &[i16]) {
        let data_len = (samples.len() * 2) as u32;
        let mut f = File::create(path).unwrap();
        let block_align = channels * 2;
        f.write_all(b"RIFF").unwrap();
        f.write_all(&(36 + data_len).to_le_bytes()).unwrap();
        f.write_all(b"WAVEfmt ").unwrap();
        f.write_all(&16u32.to_le_bytes()).unwrap();
        f.write_all(&1u16.to_le_bytes()).unwrap();
        f.write_all(&channels.to_le_bytes()).unwrap();
        f.write_all(&rate.to_le_bytes()).unwrap();
        f.write_all(&(rate * u32::from(block_align)).to_le_bytes())
            .unwrap();
        f.write_all(&block_align.to_le_bytes()).unwrap();
        f.write_all(&16u16.to_le_bytes()).unwrap();
        f.write_all(b"data").unwrap();
        f.write_all(&data_len.to_le_bytes()).unwrap();
        for s in samples {
            f.write_all(&s.to_le_bytes()).unwrap();
        }
    }

    pub fn temp_path(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("daw-engine-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(name)
    }

    #[test]
    fn decodes_stereo_wav() {
        let path = temp_path("stereo.wav");
        // 4 frames: left ramps up, right is negated.
        write_wav(
            &path,
            22_050,
            2,
            &[0, 0, 16384, -16384, -16384, 16384, 32767, -32767],
        );
        let audio = decode_file(&path).unwrap();
        assert_eq!(audio.sample_rate, 22_050);
        assert_eq!(audio.num_channels(), 2);
        assert_eq!(audio.frames(), 4);
        assert!((audio.channels[0][1] - 0.5).abs() < 1e-3);
        assert!((audio.channels[1][1] + 0.5).abs() < 1e-3);
    }

    #[test]
    fn hash_is_stable_sha256() {
        let path = temp_path("hash.bin");
        std::fs::write(&path, b"abc").unwrap();
        assert_eq!(
            hash_file(&path).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn rejects_non_audio() {
        let path = temp_path("not-audio.wav");
        std::fs::write(&path, b"definitely not a wav file").unwrap();
        assert!(decode_file(&path).is_err());
    }
}
