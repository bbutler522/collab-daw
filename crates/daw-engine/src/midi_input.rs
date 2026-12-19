//! MIDI keyboards and controllers through midir (CoreMIDI, WinMM, ALSA).

use crate::midi::parse_message;
use crate::renderer::MidiEvent;
use midir::{MidiInput, MidiInputConnection};
use serde::Serialize;

#[derive(Debug, thiserror::Error)]
pub enum MidiError {
    #[error("MIDI is not available on this system: {0}")]
    Unavailable(String),
    #[error("the MIDI input was not found (unplugged?)")]
    NotFound,
    #[error("couldn't open the MIDI input: {0}")]
    Connect(String),
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MidiInputInfo {
    /// The port name, which is stable across restarts on every platform.
    pub id: String,
    pub name: String,
}

const CLIENT_NAME: &str = "Collab DAW";

/// MIDI input ports. Empty (not an error) where the system has no MIDI.
pub fn list_midi_inputs() -> Vec<MidiInputInfo> {
    let Ok(input) = MidiInput::new(CLIENT_NAME) else {
        return Vec::new();
    };
    input
        .ports()
        .iter()
        .filter_map(|p| input.port_name(p).ok())
        .map(|name| MidiInputInfo {
            id: name.clone(),
            name,
        })
        .collect()
}

/// An open MIDI input. Closes when dropped.
pub struct MidiInputHandle {
    _connection: MidiInputConnection<()>,
    pub name: String,
}

/// Opens the port named `id` and calls `on_event` (on midir's thread) for
/// every note on or off.
pub fn open_midi_input(
    id: &str,
    mut on_event: impl FnMut(MidiEvent) + Send + 'static,
) -> Result<MidiInputHandle, MidiError> {
    let mut input =
        MidiInput::new(CLIENT_NAME).map_err(|e| MidiError::Unavailable(e.to_string()))?;
    input.ignore(midir::Ignore::All);
    let port = input
        .ports()
        .into_iter()
        .find(|p| input.port_name(p).ok().as_deref() == Some(id))
        .ok_or(MidiError::NotFound)?;
    let connection = input
        .connect(
            &port,
            "collab-daw-in",
            move |_, bytes, _| {
                if let Some(ev) = parse_message(bytes) {
                    on_event(ev);
                }
            },
            (),
        )
        .map_err(|e| MidiError::Connect(e.to_string()))?;
    Ok(MidiInputHandle {
        _connection: connection,
        name: id.to_owned(),
    })
}
