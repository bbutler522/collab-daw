//! The control protocol between the app and a plugin host process.
//!
//! One JSON object per line. The app writes [`Envelope`]s to the host's
//! stdin; the host writes [`Message`]s to its stdout: a [`Message::Reply`]
//! for every request, in any order, and [`Message::Event`]s whenever the
//! plugin does something on its own (a knob turned in its editor, its
//! state changed, its editor closed).
//!
//! Plugin state can be megabytes, so it never goes through JSON: the app
//! names a file and the host reads or writes it.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PluginFormat {
    Clap,
    Vst3,
}

impl PluginFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            PluginFormat::Clap => "clap",
            PluginFormat::Vst3 => "vst3",
        }
    }
}

/// One plugin found by a scan. A file can hold several (a CLAP or VST3
/// bundle may contain a whole product line).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginInfo {
    pub format: PluginFormat,
    /// CLAP: the descriptor's reverse-DNS id. VST3: the class id as 32 hex
    /// digits. Stable across machines, so the project stores it.
    pub id: String,
    pub name: String,
    pub vendor: String,
    pub version: String,
    /// Where it is on this machine. Never stored in the project.
    pub path: PathBuf,
    /// Takes notes and makes sound, rather than processing audio.
    pub instrument: bool,
    #[serde(default)]
    pub features: Vec<String>,
}

impl PluginInfo {
    /// `format:id`, how the project and the scan cache name a plugin.
    pub fn key(&self) -> String {
        plugin_key(self.format, &self.id)
    }
}

pub fn plugin_key(format: PluginFormat, id: &str) -> String {
    format!("{}:{id}", format.as_str())
}

/// A request and the id its reply will carry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Envelope {
    pub id: u64,
    pub request: Request,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Request {
    /// Loads and activates one plugin. Must be the first request.
    #[serde(rename_all = "camelCase")]
    Load {
        format: PluginFormat,
        path: PathBuf,
        id: String,
        sample_rate: f64,
        max_block: u32,
        /// Rendering faster than real time (freezing a track).
        offline: bool,
    },
    /// Lists parameters with their current values.
    Params,
    /// Sets parameters (plain values, as `ParamInfo` describes them).
    /// Applied at the start of the next block. No reply is sent.
    SetParams {
        values: Vec<(u32, f64)>,
    },
    /// Writes the plugin's full state to `path`.
    SaveState {
        path: PathBuf,
    },
    /// Restores the plugin's state from `path`.
    LoadState {
        path: PathBuf,
    },
    /// Opens the plugin's own editor in a window titled `title`.
    OpenEditor {
        title: String,
    },
    CloseEditor,
    /// Stops processing, unloads the plugin and exits.
    Shutdown,
}

impl Request {
    /// Requests the host answers. `SetParams` is fire-and-forget so a
    /// dragged knob never waits on a round trip.
    pub fn expects_reply(&self) -> bool {
        !matches!(self, Request::SetParams { .. })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Message {
    Reply {
        id: u64,
        #[serde(flatten)]
        result: ReplyResult,
    },
    Event {
        event: Event,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ReplyResult {
    Ok(Reply),
    Err(String),
}

impl From<Result<Reply, String>> for ReplyResult {
    fn from(r: Result<Reply, String>) -> Self {
        match r {
            Ok(v) => ReplyResult::Ok(v),
            Err(e) => ReplyResult::Err(e),
        }
    }
}

impl From<ReplyResult> for Result<Reply, String> {
    fn from(r: ReplyResult) -> Self {
        match r {
            ReplyResult::Ok(v) => Ok(v),
            ReplyResult::Err(e) => Err(e),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Reply {
    Done,
    Loaded(LoadedPlugin),
    Params {
        params: Vec<ParamInfo>,
    },
    /// The editor opened; `false` if the plugin has none.
    Editor {
        opened: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoadedPlugin {
    pub name: String,
    pub latency_frames: u32,
    pub has_editor: bool,
    /// Channels of the main audio input and output (0 for none).
    pub input_channels: u32,
    pub output_channels: u32,
    pub accepts_notes: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParamInfo {
    pub id: u32,
    pub name: String,
    /// Group path, e.g. "Filter/Envelope". Empty for none.
    #[serde(default)]
    pub module: String,
    pub min: f64,
    pub max: f64,
    pub default: f64,
    pub value: f64,
    /// Whole steps only (a switch or a list).
    pub stepped: bool,
    pub automatable: bool,
    /// Not meant to be shown (internal or read-only).
    pub hidden: bool,
}

/// Something the plugin did on its own.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Event {
    /// A parameter moved in the plugin's editor (or the plugin changed it).
    ParamChanged {
        id: u32,
        value: f64,
    },
    /// The user grabbed (`true`) or let go of (`false`) a control.
    ParamGesture {
        id: u32,
        begin: bool,
    },
    /// State outside the parameters changed (a preset, a loaded sample).
    StateDirty,
    /// Parameters were added, removed or renamed; ask again.
    ParamsChanged,
    LatencyChanged {
        frames: u32,
    },
    /// The user closed the editor window.
    EditorClosed,
    /// Something worth a line in the app's log.
    Log {
        message: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        let env = Envelope {
            id: 7,
            request: Request::SetParams {
                values: vec![(3, 0.5)],
            },
        };
        let line = serde_json::to_string(&env).unwrap();
        assert_eq!(
            line,
            r#"{"id":7,"request":{"type":"setParams","values":[[3,0.5]]}}"#
        );
        let msg = Message::Reply {
            id: 7,
            result: ReplyResult::Ok(Reply::Editor { opened: true }),
        };
        let line = serde_json::to_string(&msg).unwrap();
        let back: Message = serde_json::from_str(&line).unwrap();
        let Message::Reply { id: 7, result } = back else {
            panic!("{line}")
        };
        assert_eq!(
            Result::<Reply, String>::from(result),
            Ok(Reply::Editor { opened: true })
        );
        let err = Message::Reply {
            id: 1,
            result: ReplyResult::Err("nope".into()),
        };
        let back: Message = serde_json::from_str(&serde_json::to_string(&err).unwrap()).unwrap();
        assert!(matches!(back, Message::Reply { result: ReplyResult::Err(e), .. } if e == "nope"));
    }

    #[test]
    fn keys() {
        assert_eq!(plugin_key(PluginFormat::Vst3, "ABCD"), "vst3:ABCD");
    }
}
