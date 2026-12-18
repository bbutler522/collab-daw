// The JSON shape of the project document (what `docToJSON` returns).
// Mirrors crates/daw-model/src/lib.rs; keep the two in sync.

export const TICKS_PER_QUARTER = 960;
/**
 * 2: `Asset.storageKey` is the object storage key `assets/<sha256>`, the
 *    same on every machine (1 stored a local file path).
 * 3: mixer (buses, sends, inserts, master), instrument tracks, MIDI clips
 *    and saved versions. Every new field is optional, so 2 reads as-is.
 */
export const SCHEMA_VERSION = 3;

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

/** An effect slot. `kind` is a built-in effect from devices.json. */
export interface Insert {
  order: number;
  kind: string;
  bypass: boolean;
  /** Values by parameter id; missing ones use the default. */
  params: Record<string, number>;
}

export interface Instrument {
  kind: string;
  params: Record<string, number>;
}

export interface Master {
  volumeDb: number;
  inserts: Record<Id, Insert>;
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

export interface ProjectJSON {
  meta: Meta;
  tempoMap: TempoPoint[];
  tracks: Record<Id, Track>;
  assets: Record<Id, Asset>;
  master: Master;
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
