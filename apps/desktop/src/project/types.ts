// The JSON shape of the project document (what `docToJSON` returns).
// Mirrors crates/daw-model/src/lib.rs; keep the two in sync.

export const TICKS_PER_QUARTER = 960;
/**
 * 2: `Asset.storageKey` is the object storage key `assets/<sha256>`, the
 *    same on every machine (1 stored a local file path).
 */
export const SCHEMA_VERSION = 2;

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

export interface ClipSource {
  kind: "audio";
  assetId: Id;
}

export interface Clip {
  startTick: number;
  lengthTicks: number;
  /** Left trim into the source, in ticks at the tempo where the clip starts. */
  offsetTicks: number;
  gainDb: number;
  source: ClipSource;
}

export interface Track {
  name: string;
  kind: "audio";
  color: string;
  /** Fractional sort key. */
  order: number;
  volumeDb: number;
  pan: number;
  mute: boolean;
  solo: boolean;
  clips: Record<Id, Clip>;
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
}

/** Waveform overview returned by the engine. */
export interface Peaks {
  samplesPerPeak: number;
  sampleRate: number;
  min: number[];
  max: number[];
}

export const assetSeconds = (a: Asset) => a.durationSamples / a.sampleRate;
