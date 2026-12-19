// The JSON shape of the project document (what `docToJSON` returns).
// Mirrors crates/daw-model/src/lib.rs; keep the two in sync.

export const TICKS_PER_QUARTER = 960;
/**
 * 2: `Asset.storageKey` is the object storage key `assets/<sha256>`, the
 *    same on every machine (1 stored a local file path).
 * 3: mixer (buses, sends, inserts, master), instrument tracks, MIDI clips
 *    and saved versions. Every new field is optional, so 2 reads as-is.
 * 4: third-party plugins (inserts and instruments of kind "plugin", with
 *    a `plugin` reference and a `stateKey`) and frozen renders
 *    (`Track.freeze`). Also optional fields only.
 * 5: automation (`Track.automation`, `Master.automation`). Optional.
 */
export const SCHEMA_VERSION = 7;

export type Id = string;

export interface Meta {
  name: string;
  ticksPerQuarter: number;
  schemaVersion: number;
}

export interface TempoPoint {
  tick: number;
  bpm: number;
  timeSig: [number, number];
}

export interface AudioSource {
  kind: "audio";
  assetId: Id;
}

/** A MIDI note. `startTick` counts from the start of the clip's source. */
export interface Note {
  /** MIDI note number, 0..127 (60 is middle C). */
  pitch: number;
  startTick: number;
  lengthTicks: number;
  /** 1..127 */
  velocity: number;
}

export interface MidiSource {
  kind: "midi";
  notes: Record<Id, Note>;
}

export type ClipSource = AudioSource | MidiSource;

export interface Clip {
  startTick: number;
  lengthTicks: number;
  /** Left trim into the source, in ticks at the tempo where the clip starts. */
  offsetTicks: number;
  gainDb: number;
  source: ClipSource;
  /**
   * Audio only (schema 7): follow the song's tempo, time-stretched at the
   * same pitch. `bpm` is the tempo the audio was played at; then a tick of
   * the clip (and of `offsetTicks`) is a tick at that tempo in the source.
   */
  stretch?: { bpm: number };
}

export type TrackKind = "audio" | "instrument" | "bus";

/** A copy of a track's signal sent to a bus. */
export interface Send {
  /** The bus track it goes to. */
  target: Id;
  levelDb: number;
  /** Taken before the fader instead of after. */
  preFader: boolean;
}

/** `kind` of an insert or instrument that is a third-party plugin. */
export const PLUGIN_KIND = "plugin";

export type PluginFormat = "clap" | "vst3";

/** Which third-party plugin a slot holds. The same on every machine. */
export interface PluginRef {
  format: PluginFormat;
  /** CLAP plugin id, or VST3 class id (32 hex digits). */
  id: string;
  /** Shown where the plugin isn't installed. */
  name: string;
  vendor: string;
}

/**
 * An effect slot. `kind` is a built-in effect from devices.json, or
 * "plugin" with `plugin` set.
 */
export interface Insert {
  order: number;
  kind: string;
  bypass: boolean;
  /**
   * Values by parameter id; missing ones use the default. A plugin's are
   * keyed by its own parameter ids (decimal), in its own units (CLAP) or
   * 0..1 (VST3).
   */
  params: Record<string, number>;
  plugin?: PluginRef;
  /**
   * The plugin's full saved state, `state/<sha256>`, in the same storage
   * as audio. `params` apply on top of it.
   */
  stateKey?: string;
}

export interface Instrument {
  /** A built-in instrument from devices.json, or "plugin". */
  kind: string;
  params: Record<string, number>;
  plugin?: PluginRef;
  stateKey?: string;
}

/**
 * A track bounced through its plugins, for machines that lack one of them.
 * It replaces the track's clips and instrument, and its inserts up to and
 * including `throughInsert`; later inserts, the fader and sends stay live.
 */
export interface Freeze {
  /** The rendered audio: an asset in the document, from the song's start. */
  assetId: Id;
  /** The last insert it includes; null for the instrument only. */
  throughInsert: Id | null;
  /** `freezeHash` of what it was rendered from; stale when that changes. */
  hash: string;
}

/**
 * One automation point. Points are keyed by their own id and name their
 * lane, so two people drawing in a new lane at once never collide. Lane
 * keys: `volume`, `pan`, `send/<sendId>`, `insert/<insertId>/<paramId>`,
 * `instrument/<paramId>`. See crates/daw-model/src/automation.rs.
 */
export interface AutomationPoint {
  lane: string;
  tick: number;
  value: number;
}

export interface Master {
  volumeDb: number;
  inserts: Record<Id, Insert>;
  automation?: Record<Id, AutomationPoint>;
}

export interface Track {
  name: string;
  kind: TrackKind;
  color: string;
  /** Fractional sort key. */
  order: number;
  volumeDb: number;
  pan: number;
  mute: boolean;
  solo: boolean;
  clips: Record<Id, Clip>;
  /** The bus this track feeds; null or missing is the master. */
  output?: Id | null;
  sends?: Record<Id, Send>;
  inserts?: Record<Id, Insert>;
  instrument?: Instrument;
  freeze?: Freeze | null;
  automation?: Record<Id, AutomationPoint>;
}

export interface Asset {
  name: string;
  sha256: string;
  durationSamples: number;
  sampleRate: number;
  channels: number;
  /** Object storage key, `assets/<sha256>`. Each machine resolves it through its own cache. */
  storageKey: string;
  /**
   * Waveform overview, `peaks/<sha256 of the peaks file>`, in the same
   * storage. Fetched before the audio so clips draw right away. Missing on
   * assets from before milestone 3 until a machine with the audio adds it.
   */
  peaksKey?: string;
}

/** A named position on the timeline. */
export interface Marker {
  tick: number;
  name: string;
}

/** The shared loop range, in ticks. Whether playback loops is each person's choice. */
export interface LoopRange {
  startTick: number;
  endTick: number;
}

export interface ProjectJSON {
  meta: Meta;
  tempoMap: TempoPoint[];
  tracks: Record<Id, Track>;
  assets: Record<Id, Asset>;
  master: Master;
  /** Added in schema 6. */
  markers?: Record<Id, Marker>;
  loop?: LoopRange;
}

/** A named snapshot of the project, stored in the document itself. */
export interface Version {
  name: string;
  /** Milliseconds since the epoch. */
  createdAt: number;
  author: string;
  /** The project at that moment, as JSON (a ProjectJSON). */
  project: string;
}

/** Waveform overview returned by the engine. */
export interface Peaks {
  samplesPerPeak: number;
  sampleRate: number;
  min: number[];
  max: number[];
}

export const assetSeconds = (a: Asset) => a.durationSamples / a.sampleRate;
