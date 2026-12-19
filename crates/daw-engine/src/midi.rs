//! MIDI messages the engine understands.

use crate::renderer::{MidiEvent, RecordedMidi};
use daw_model::{Note, TempoMap};

/// Parses a raw MIDI message into a note event, on any channel. Note-on
/// with velocity 0 is note-off, as the spec says. Other messages (control
/// changes, clock, sysex) are ignored for now.
pub fn parse_message(bytes: &[u8]) -> Option<MidiEvent> {
    let (&status, data) = bytes.split_first()?;
    let pitch = *data.first()?;
    let velocity = *data.get(1)?;
    if pitch > 127 || velocity > 127 {
        return None;
    }
    match status & 0xF0 {
        0x90 => Some(MidiEvent { pitch, velocity }),
        0x80 => Some(MidiEvent { pitch, velocity: 0 }),
        _ => None,
    }
}

/// A recorded MIDI take, ready to become a clip.
#[derive(Debug, Clone, PartialEq)]
pub struct MidiTake {
    pub start_tick: i64,
    pub length_ticks: i64,
    /// Notes with `start_tick` relative to the clip start.
    pub notes: Vec<Note>,
}

/// Shortest recorded note, so a tap still shows up.
const MIN_NOTE_TICKS: i64 = 10;

/// Turns live MIDI heard between `start_frame` and `stop_frame` into a
/// clip. Each event is moved `latency_frames` earlier: the player pressed
/// the key when they *heard* that point, which was the device's output
/// latency after the engine rendered it. Notes still held at the stop end
/// there. Returns `None` for a take with no notes.
pub fn midi_take(
    events: &[RecordedMidi],
    start_frame: u64,
    stop_frame: u64,
    latency_frames: u64,
    tempo: &TempoMap,
    sample_rate: u32,
) -> Option<MidiTake> {
    let sr = f64::from(sample_rate);
    let to_tick = |frame: u64| tempo.seconds_to_tick(frame as f64 / sr).round() as i64;
    let start_tick = to_tick(start_frame);
    let end_tick = to_tick(stop_frame).max(start_tick + 1);
    let at = |frame: u64| {
        to_tick(
            frame
                .saturating_sub(latency_frames)
                .clamp(start_frame, stop_frame),
        ) - start_tick
    };
    let mut held: Vec<(u8, i64, u8)> = Vec::new();
    let mut notes = Vec::new();
    let mut finish = |pitch: u8, from: i64, velocity: u8, to: i64| {
        notes.push(Note {
            pitch: f32::from(pitch),
            start_tick: from,
            length_ticks: (to - from).max(MIN_NOTE_TICKS),
            velocity: f32::from(velocity.max(1)),
        });
    };
    for e in events {
        let tick = at(e.frame);
        if e.event.velocity > 0 {
            held.push((e.event.pitch, tick, e.event.velocity));
        } else if let Some(i) = held.iter().position(|h| h.0 == e.event.pitch) {
            let (pitch, from, velocity) = held.remove(i);
            finish(pitch, from, velocity, tick);
        }
    }
    for (pitch, from, velocity) in held {
        finish(pitch, from, velocity, end_tick - start_tick);
    }
    if notes.is_empty() {
        return None;
    }
    notes.sort_by_key(|n| (n.start_tick, n.pitch as u8));
    Some(MidiTake {
        start_tick,
        length_ticks: end_tick - start_tick,
        notes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(frame: u64, pitch: u8, velocity: u8) -> RecordedMidi {
        RecordedMidi {
            frame,
            event: MidiEvent { pitch, velocity },
        }
    }

    #[test]
    fn builds_a_clip_from_live_notes() {
        // 120 BPM, 960 tpq at 1 kHz: 1 tick = 0.5208 frames, a beat = 500.
        let tempo = TempoMap::new(960, &[]);
        let events = [
            ev(1100, 60, 90),  // heard at 1000 with 100 frames of latency
            ev(1350, 60, 0),   // released an eighth note later
            ev(1600, 64, 100), // held past the stop
        ];
        let take = midi_take(&events, 1000, 2000, 100, &tempo, 1000).unwrap();
        assert_eq!(take.start_tick, 1920);
        assert_eq!(take.length_ticks, 1920);
        assert_eq!(take.notes.len(), 2);
        assert_eq!(
            (
                take.notes[0].pitch,
                take.notes[0].start_tick,
                take.notes[0].length_ticks
            ),
            (60.0, 0, 480)
        );
        assert_eq!(take.notes[0].velocity, 90.0);
        assert_eq!(
            (take.notes[1].start_tick, take.notes[1].length_ticks),
            (960, 960),
            "held note ends at the stop"
        );
        assert_eq!(midi_take(&[], 0, 100, 0, &tempo, 1000), None);
    }

    #[test]
    fn parses_notes_on_any_channel() {
        assert_eq!(
            parse_message(&[0x93, 60, 100]),
            Some(MidiEvent {
                pitch: 60,
                velocity: 100
            })
        );
        assert_eq!(parse_message(&[0x90, 60, 0]).unwrap().velocity, 0);
        assert_eq!(parse_message(&[0x8F, 61, 64]).unwrap().velocity, 0);
        assert_eq!(parse_message(&[0xB0, 7, 100]), None, "control change");
        assert_eq!(parse_message(&[0x90, 60]), None, "truncated");
        assert_eq!(parse_message(&[]), None);
    }
}
