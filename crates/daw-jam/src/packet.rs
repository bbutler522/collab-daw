//! What travels between peers.
//!
//! Audio goes over an unordered data channel with no retransmits (a late
//! packet is useless), one 10 ms Opus packet per message:
//!
//! ```text
//! byte 0     1 (audio, version 1)
//! byte 1     stream: 0 = the live track, 1 = the input
//! bytes 2-5  sequence number per stream, u32 LE
//! bytes 6-13 when the first frame was played, sender's jam clock µs, i64 LE
//! bytes 14.. Opus packet
//! ```
//!
//! Control messages go over a reliable, ordered channel as JSON.

use serde::{Deserialize, Serialize};

const AUDIO_V1: u8 = 1;
const HEADER: usize = 14;

/// Which of a player's sources a packet carries. Each has its own Opus
/// stream and timestamps: the live track is stamped when it reaches the
/// player's speakers, the input when it was played into the microphone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stream {
    Live = 0,
    Input = 1,
}

impl Stream {
    pub const ALL: [Stream; 2] = [Stream::Live, Stream::Input];

    pub fn index(self) -> usize {
        self as usize
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioPacket<'a> {
    pub stream: Stream,
    pub seq: u32,
    /// Sender's jam clock, µs.
    pub time: i64,
    pub opus: &'a [u8],
}

impl<'a> AudioPacket<'a> {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(HEADER + self.opus.len());
        out.push(AUDIO_V1);
        out.push(self.stream as u8);
        out.extend_from_slice(&self.seq.to_le_bytes());
        out.extend_from_slice(&self.time.to_le_bytes());
        out.extend_from_slice(self.opus);
        out
    }

    pub fn decode(bytes: &'a [u8]) -> Option<Self> {
        if bytes.len() <= HEADER || bytes[0] != AUDIO_V1 {
            return None;
        }
        let stream = match bytes[1] {
            0 => Stream::Live,
            1 => Stream::Input,
            _ => return None,
        };
        Some(Self {
            stream,
            seq: u32::from_le_bytes(bytes[2..6].try_into().ok()?),
            time: i64::from_le_bytes(bytes[6..14].try_into().ok()?),
            opus: &bytes[HEADER..],
        })
    }
}

/// Messages on the control channel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "camelCase")]
pub enum Control {
    /// Clock sync: `t0` is the sender's jam clock.
    Ping {
        id: u32,
        t0: i64,
    },
    /// `t1` is the answerer's jam clock when it answered.
    Pong {
        id: u32,
        t0: i64,
        t1: i64,
    },
    /// Everyone starts the transport from `position` (seconds) when the
    /// sender's jam clock reads `at` (µs), as heard from the speakers.
    Play {
        at: i64,
        position: f64,
    },
    Stop,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_packets_round_trip() {
        let p = AudioPacket {
            stream: Stream::Input,
            seq: 0xdead_beef,
            time: -42,
            opus: &[1, 2, 3],
        };
        let bytes = p.encode();
        assert_eq!(bytes.len(), 17);
        assert_eq!(AudioPacket::decode(&bytes), Some(p));
        assert_eq!(AudioPacket::decode(&bytes[..14]), None, "no payload");
        assert_eq!(AudioPacket::decode(&[9; 20]), None, "unknown version");
    }

    #[test]
    fn control_messages_are_tagged_json() {
        let m = Control::Play {
            at: 5,
            position: 1.5,
        };
        let s = serde_json::to_string(&m).unwrap();
        assert_eq!(s, r#"{"t":"play","at":5,"position":1.5}"#);
        assert_eq!(serde_json::from_str::<Control>(&s).unwrap(), m);
        assert_eq!(
            serde_json::from_str::<Control>(r#"{"t":"stop"}"#).unwrap(),
            Control::Stop
        );
    }
}
