//! The project document, as the engine sees it.
//!
//! The source of truth is a Yjs document owned by the UI (see
//! `apps/desktop/src/project/doc.ts` and the architecture doc's "Project data
//! model"). These types mirror the JSON shape of that document's `toJSON()`,
//! so the engine can deserialize a snapshot directly. In milestone 2 the
//! engine will hold its own `yrs` replica instead of receiving snapshots; the
//! types here stay the same.
//!
//! The document only *describes* the song and *references* audio by content
//! hash. It never holds samples.
//!
//! Shape rules (they keep CRDT merges sane):
//! * Collections are maps keyed by stable ids, not arrays of objects.
//! * Track order is a fractional `order` key, so concurrent reorders merge.
//! * Musical positions are in ticks (960 per quarter note), so edits survive
//!   tempo changes; the engine converts to samples with the tempo map.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub mod automation;
pub use automation::AutomationPoint;
pub mod devices;
pub mod tempo;
pub use tempo::{TempoMap, TempoPoint};

pub type Id = String;

/// Current schema version. Bump on breaking changes and add a forward
/// migration where projects are loaded (`apps/desktop/src/project/doc.ts`,
/// `migrateJSON`). 2: `Asset::storage_key` is `assets/<sha256>`.
/// 3: mixer (buses, sends, inserts, master), instrument tracks and MIDI
/// clips. All new fields are optional, so schema 2 documents read as-is.
/// 4: third-party plugins (`plugin` and `stateKey` on inserts and
/// instruments) and frozen renders (`Track::freeze`). Also optional.
/// 5: automation (`Track::automation`, `Master::automation`). Optional.
/// 6: markers and the loop range (`Project::markers`, `Project::loop_range`).
/// Optional.
/// 7: tempo changes in the UI and audio that follows the tempo
/// (`Clip::stretch`). Optional.
pub const SCHEMA_VERSION: u32 = 7;
pub const TICKS_PER_QUARTER: u32 = 960;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    pub meta: Meta,
    pub tempo_map: Vec<TempoPoint>,
    #[serde(default)]
    pub tracks: BTreeMap<Id, Track>,
    #[serde(default)]
    pub assets: BTreeMap<Id, Asset>,
    #[serde(default)]
    pub master: Master,
    /// Named positions on the timeline, by id.
    #[serde(default)]
    pub markers: BTreeMap<Id, Marker>,
    /// The shared loop range. Whether playback loops is each person's choice.
    #[serde(default, rename = "loop", skip_serializing_if = "Option::is_none")]
    pub loop_range: Option<LoopRange>,
}

/// A named position on the timeline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Marker {
    pub tick: i64,
    #[serde(default)]
    pub name: String,
}

/// A range of ticks to loop (or export). Valid when `end_tick > start_tick`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoopRange {
    pub start_tick: i64,
    pub end_tick: i64,
}

impl LoopRange {
    /// The range, if it is a usable one.
    pub fn valid(self) -> Option<Self> {
        (self.end_tick > self.start_tick && self.start_tick >= 0).then_some(self)
    }
}

/// The master bus: everything ends up here.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Master {
    #[serde(default)]
    pub volume_db: f32,
    #[serde(default)]
    pub inserts: BTreeMap<Id, Insert>,
    /// Automation points by id (see [`automation`]).
    #[serde(default)]
    pub automation: BTreeMap<Id, automation::AutomationPoint>,
}

impl Default for Master {
    fn default() -> Self {
        Self {
            volume_db: 0.0,
            inserts: BTreeMap::new(),
            automation: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Meta {
    pub name: String,
    pub ticks_per_quarter: u32,
    pub schema_version: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TrackKind {
    /// Plays audio clips.
    Audio,
    /// Plays MIDI clips through its instrument.
    Instrument,
    /// Mixes what other tracks route or send to it. Has no clips.
    Bus,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Track {
    pub name: String,
    pub kind: TrackKind,
    pub color: String,
    /// Fractional sort key (lower first, ties broken by id).
    pub order: f64,
    pub volume_db: f32,
    /// -1.0 (left) ..= 1.0 (right)
    pub pan: f32,
    pub mute: bool,
    pub solo: bool,
    #[serde(default)]
    pub clips: BTreeMap<Id, Clip>,
    /// The bus this track feeds. `None` (or a track that isn't a bus) means
    /// the master.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<Id>,
    #[serde(default)]
    pub sends: BTreeMap<Id, TrackSend>,
    /// Insert effects, run in `order`.
    #[serde(default)]
    pub inserts: BTreeMap<Id, Insert>,
    /// What an instrument track plays its MIDI through.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instrument: Option<Instrument>,
    /// A render of this track through its plugins, for machines that lack
    /// one of them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub freeze: Option<Freeze>,
    /// Automation points by id (see [`automation`]).
    #[serde(default)]
    pub automation: BTreeMap<Id, automation::AutomationPoint>,
}

/// A third-party plugin, named the same way on every machine. Each machine
/// finds its own copy through its plugin scan; the path is never stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginRef {
    /// `clap` or `vst3`.
    pub format: String,
    /// CLAP: the plugin's reverse-DNS id. VST3: the class id, 32 hex digits.
    pub id: String,
    /// For showing to people who don't have it.
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub vendor: String,
}

impl PluginRef {
    /// `format:id`, as plugin scans key them.
    pub fn key(&self) -> String {
        format!("{}:{}", self.format, self.id)
    }
}

/// The insert and instrument `kind` for a hosted plugin.
pub const PLUGIN_KIND: &str = "plugin";

/// The plugin slot id of a track's instrument (inserts use their own id).
pub fn instrument_slot(track_id: &str) -> String {
    format!("instrument:{track_id}")
}

/// A track rendered through its plugins, so collaborators without one of
/// them still hear it. It covers the track's source (clips or instrument)
/// and its inserts up to and including `through_insert`; later inserts,
/// the fader and sends still run live. A machine that has every plugin in
/// that range ignores it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Freeze {
    /// The rendered audio, starting at tick 0.
    pub asset_id: Id,
    /// The last insert the render includes, `None` for the instrument only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub through_insert: Option<Id>,
    /// Fingerprint of everything the render depends on, so the UI can tell
    /// when it's out of date.
    #[serde(default)]
    pub hash: String,
}

/// A copy of a track's signal sent to a bus, for example to share a reverb.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackSend {
    /// The bus track it goes to.
    pub target: Id,
    pub level_db: f32,
    /// Taken before the fader and pan instead of after.
    #[serde(default)]
    pub pre_fader: bool,
}

/// One effect slot. `kind` names a built-in effect in `devices.json`;
/// hosted plugins will add their own kinds in milestone 5.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Insert {
    /// Fractional sort key, so concurrent reorders merge.
    pub order: f64,
    pub kind: String,
    #[serde(default)]
    pub bypass: bool,
    /// Parameter values by id. Each is its own CRDT entry, so two people
    /// turning different knobs of one effect both win. For a plugin, the
    /// ids are its parameter ids in decimal, and the values are what the
    /// plugin uses (plain values for CLAP, 0..1 for VST3).
    #[serde(default)]
    pub params: BTreeMap<String, f64>,
    /// Set when `kind` is [`PLUGIN_KIND`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin: Option<PluginRef>,
    /// The plugin's full saved state, `state/<sha256>`, in the same
    /// content-addressed storage as audio. Parameters in `params` apply on
    /// top of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Instrument {
    pub kind: String,
    #[serde(default)]
    pub params: BTreeMap<String, f64>,
    /// Set when `kind` is [`PLUGIN_KIND`]; see [`Insert::plugin`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin: Option<PluginRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_key: Option<String>,
}

/// A plugin used somewhere in a project.
#[derive(Debug, Clone, PartialEq)]
pub struct PluginSlot<'a> {
    /// The insert id, or [`instrument_slot`] of the track.
    pub slot: String,
    /// The track it's on; `None` for the master.
    pub track: Option<&'a Id>,
    pub plugin: &'a PluginRef,
    pub params: &'a BTreeMap<String, f64>,
    pub state_key: Option<&'a str>,
}

/// A MIDI note inside a clip. `start_tick` is measured from the start of
/// the clip's source, like audio, so trimming the clip's left edge
/// (`offset_ticks`) hides notes rather than moving them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Note {
    /// MIDI note number, 0..=127 (60 is middle C).
    pub pitch: f32,
    pub start_tick: i64,
    pub length_ticks: i64,
    /// 1..=127
    pub velocity: f32,
}

impl Track {
    /// Inserts in processing order. Ties break by id so every peer agrees.
    pub fn ordered_inserts(&self) -> Vec<(&Id, &Insert)> {
        ordered_inserts(&self.inserts)
    }
}

/// Inserts sorted by `order`, ties broken by id.
pub fn ordered_inserts(inserts: &BTreeMap<Id, Insert>) -> Vec<(&Id, &Insert)> {
    let mut list: Vec<_> = inserts.iter().collect();
    list.sort_by(|a, b| a.1.order.total_cmp(&b.1.order).then_with(|| a.0.cmp(b.0)));
    list
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Clip {
    pub start_tick: i64,
    pub length_ticks: i64,
    /// How far into the source the clip begins (left trim), measured in ticks
    /// at the tempo where the clip starts.
    pub offset_ticks: i64,
    pub gain_db: f32,
    pub source: ClipSource,
    /// Audio only: follow the song's tempo, time-stretched without changing
    /// pitch. Without it the audio plays at its own speed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stretch: Option<Stretch>,
}

/// How an audio clip follows the tempo.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Stretch {
    /// The tempo the audio was played at. A tick of the clip is a tick at
    /// this tempo in the source, so `offset_ticks` and `length_ticks` count
    /// source time at this tempo.
    pub bpm: f64,
}

impl Clip {
    pub fn end_tick(&self) -> i64 {
        self.start_tick + self.length_ticks
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ClipSource {
    #[serde(rename_all = "camelCase")]
    Audio { asset_id: Id },
    Midi {
        #[serde(default)]
        notes: BTreeMap<Id, Note>,
    },
}

/// An audio file, identified by the SHA-256 of its bytes. The same file
/// imported by two collaborators dedupes to one asset, and the hash is its
/// object storage key.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Asset {
    pub name: String,
    pub sha256: String,
    pub duration_samples: u64,
    pub sample_rate: u32,
    pub channels: u16,
    /// Object storage key, `assets/<sha256>`. Each machine resolves it
    /// through its local asset cache (`daw-assets`), never a local path.
    pub storage_key: String,
    /// Waveform overview, `peaks/<sha256 of the peaks file>`, stored in the
    /// same content-addressed storage as audio. Small, so collaborators fetch
    /// it first and draw the clip before the audio arrives. Missing on assets
    /// added before milestone 3; any machine with the audio fills it in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peaks_key: Option<String>,
}

impl Asset {
    pub fn duration_secs(&self) -> f64 {
        self.duration_samples as f64 / self.sample_rate as f64
    }
}

impl Project {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            meta: Meta {
                name: name.into(),
                ticks_per_quarter: TICKS_PER_QUARTER,
                schema_version: SCHEMA_VERSION,
            },
            tempo_map: vec![TempoPoint {
                tick: 0,
                bpm: 120.0,
                time_sig: [4, 4],
            }],
            tracks: BTreeMap::new(),
            assets: BTreeMap::new(),
            master: Master::default(),
            markers: BTreeMap::new(),
            loop_range: None,
        }
    }

    pub fn tempo(&self) -> TempoMap {
        TempoMap::new(self.meta.ticks_per_quarter, &self.tempo_map)
    }

    /// Tracks in display order. Ties break by id so every peer agrees.
    pub fn ordered_tracks(&self) -> Vec<(&Id, &Track)> {
        let mut tracks: Vec<_> = self.tracks.iter().collect();
        tracks.sort_by(|a, b| a.1.order.total_cmp(&b.1.order).then_with(|| a.0.cmp(b.0)));
        tracks
    }

    /// The end of the last clip, in ticks.
    pub fn end_tick(&self) -> i64 {
        self.tracks
            .values()
            .flat_map(|t| t.clips.values())
            .map(Clip::end_tick)
            .max()
            .unwrap_or(0)
    }

    /// Every hosted plugin in the project: instruments and track and master
    /// inserts.
    pub fn plugin_slots(&self) -> Vec<PluginSlot<'_>> {
        fn inserts<'a>(
            track: Option<&'a Id>,
            map: &'a BTreeMap<Id, Insert>,
            out: &mut Vec<PluginSlot<'a>>,
        ) {
            for (id, ins) in map {
                if let Some(plugin) = ins.plugin.as_ref().filter(|_| ins.kind == PLUGIN_KIND) {
                    out.push(PluginSlot {
                        slot: id.clone(),
                        track,
                        plugin,
                        params: &ins.params,
                        state_key: ins.state_key.as_deref(),
                    });
                }
            }
        }
        let mut out = Vec::new();
        for (track_id, track) in &self.tracks {
            if let Some(instr) = &track.instrument {
                if let Some(plugin) = instr.plugin.as_ref().filter(|_| instr.kind == PLUGIN_KIND) {
                    if track.kind == TrackKind::Instrument {
                        out.push(PluginSlot {
                            slot: instrument_slot(track_id),
                            track: Some(track_id),
                            plugin,
                            params: &instr.params,
                            state_key: instr.state_key.as_deref(),
                        });
                    }
                }
            }
            inserts(Some(track_id), &track.inserts, &mut out);
        }
        inserts(None, &self.master.inserts, &mut out);
        out
    }

    /// Clips whose asset is not in the document. A merged CRDT document can
    /// legitimately contain these for a moment, so the engine skips them
    /// rather than failing; this is for diagnostics and tests.
    pub fn dangling_clips(&self) -> Vec<&Id> {
        self.tracks
            .values()
            .flat_map(|t| t.clips.iter())
            .filter(|(_, c)| match &c.source {
                ClipSource::Audio { asset_id } => !self.assets.contains_key(asset_id),
                ClipSource::Midi { .. } => false,
            })
            .map(|(id, _)| id)
            .collect()
    }
}

/// Converts decibels to a linear gain factor. -96 dB and below is silence.
pub fn db_to_gain(db: f32) -> f32 {
    if db <= -96.0 {
        0.0
    } else {
        10f32.powf(db / 20.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The JSON a Y.Doc produces for a small project (see doc.ts `toJSON`).
    const DOC_JSON: &str = r##"{
        "meta": { "name": "Song", "ticksPerQuarter": 960, "schemaVersion": 2 },
        "tempoMap": [ { "tick": 0, "bpm": 120, "timeSig": [4, 4] } ],
        "tracks": {
            "t1": {
                "name": "Drums", "kind": "audio", "color": "#f59e0b", "order": 1,
                "volumeDb": -3, "pan": 0, "mute": false, "solo": false,
                "clips": {
                    "c1": {
                        "startTick": 3840, "lengthTicks": 1920, "offsetTicks": 0, "gainDb": 0,
                        "source": { "kind": "audio", "assetId": "abc" }
                    }
                }
            }
        },
        "assets": {
            "abc": {
                "name": "kick.wav", "sha256": "abc", "durationSamples": 96000,
                "sampleRate": 48000, "channels": 2, "storageKey": "assets/abc"
            }
        }
    }"##;

    #[test]
    fn parses_yjs_snapshot() {
        let p: Project = serde_json::from_str(DOC_JSON).unwrap();
        let clip = &p.tracks["t1"].clips["c1"];
        assert_eq!(clip.end_tick(), 5760);
        assert_eq!(
            clip.source,
            ClipSource::Audio {
                asset_id: "abc".into()
            }
        );
        assert_eq!(p.assets["abc"].duration_secs(), 2.0);
        assert!(p.dangling_clips().is_empty());
        assert_eq!(p.end_tick(), 5760);

        let round: Project = serde_json::from_str(&serde_json::to_string(&p).unwrap()).unwrap();
        assert_eq!(round, p);
    }

    #[test]
    fn parses_markers_and_loop() {
        let json = r#"{
            "meta": { "name": "Song", "ticksPerQuarter": 960, "schemaVersion": 6 },
            "tempoMap": [ { "tick": 0, "bpm": 120, "timeSig": [4, 4] } ],
            "markers": { "m1": { "tick": 7680, "name": "Chorus" } },
            "loop": { "startTick": 3840, "endTick": 7680 }
        }"#;
        let p: Project = serde_json::from_str(json).unwrap();
        assert_eq!(p.markers["m1"].name, "Chorus");
        let range = p.loop_range.and_then(LoopRange::valid).unwrap();
        assert_eq!((range.start_tick, range.end_tick), (3840, 7680));
        let backwards = LoopRange {
            start_tick: 10,
            end_tick: 10,
        };
        assert_eq!(backwards.valid(), None);
        assert_eq!(Project::new("x").loop_range, None);
    }

    #[test]
    fn parses_schema_3_mixer_and_midi() {
        // The shape doc.ts writes for an instrument track feeding a bus.
        let json = r##"{
            "meta": { "name": "Song", "ticksPerQuarter": 960, "schemaVersion": 3 },
            "tempoMap": [ { "tick": 0, "bpm": 120, "timeSig": [4, 4] } ],
            "tracks": {
                "k": {
                    "name": "Keys", "kind": "instrument", "color": "#fff", "order": 1,
                    "volumeDb": 0, "pan": 0, "mute": false, "solo": false, "output": "b",
                    "sends": { "s": { "target": "b", "levelDb": -6, "preFader": true } },
                    "inserts": { "i": { "order": 1, "kind": "eq", "bypass": false, "params": { "lowGain": 3 } } },
                    "instrument": { "kind": "synth", "params": { "cutoff": 800 } },
                    "clips": { "c": { "startTick": 0, "lengthTicks": 3840, "offsetTicks": 0, "gainDb": 0,
                        "source": { "kind": "midi", "notes": {
                            "n": { "pitch": 60, "startTick": 0, "lengthTicks": 480, "velocity": 100 } } } } }
                },
                "b": { "name": "Bus", "kind": "bus", "color": "#fff", "order": 2, "volumeDb": 0,
                       "pan": 0, "mute": false, "solo": false, "output": null, "clips": {} }
            },
            "assets": {},
            "master": { "volumeDb": -1, "inserts": {} }
        }"##;
        let p: Project = serde_json::from_str(json).unwrap();
        let k = &p.tracks["k"];
        assert_eq!(k.kind, TrackKind::Instrument);
        assert_eq!(k.output.as_deref(), Some("b"));
        assert!(k.sends["s"].pre_fader);
        assert_eq!(k.inserts["i"].params["lowGain"], 3.0);
        let ClipSource::Midi { notes } = &k.clips["c"].source else {
            panic!("midi clip")
        };
        assert_eq!(notes["n"].pitch, 60.0);
        assert_eq!(p.tracks["b"].output, None);
        assert_eq!(p.master.volume_db, -1.0);
        assert!(p.dangling_clips().is_empty());
    }

    #[test]
    fn reports_dangling_clips() {
        let mut p: Project = serde_json::from_str(DOC_JSON).unwrap();
        p.assets.clear();
        assert_eq!(p.dangling_clips(), vec!["c1"]);
    }

    #[test]
    fn ordered_tracks_breaks_ties_by_id() {
        let mut p: Project = serde_json::from_str(DOC_JSON).unwrap();
        let t = p.tracks["t1"].clone();
        p.tracks.insert("t0".into(), t.clone());
        let mut later = t;
        later.order = 0.5;
        p.tracks.insert("t9".into(), later);
        let ids: Vec<_> = p
            .ordered_tracks()
            .iter()
            .map(|(id, _)| id.as_str())
            .collect();
        assert_eq!(ids, ["t9", "t0", "t1"]);
    }

    #[test]
    fn db_conversion() {
        assert_eq!(db_to_gain(0.0), 1.0);
        assert!((db_to_gain(-6.0) - 0.501).abs() < 0.001);
        assert_eq!(db_to_gain(-120.0), 0.0);
    }
}
