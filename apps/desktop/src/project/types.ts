// The JSON shape of the project document (what `docToJSON` returns).
// Mirrors crates/daw-model/src/lib.rs; keep the two in sync.

export const TICKS_PER_QUARTER = 960;
export const SCHEMA_VERSION = 1;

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
  /** Local file path in milestone 1; an object storage key later. */
  storageKey: string;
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
