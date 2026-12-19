// Choices for exporting audio, and the request the Rust side takes.
// Mirrors apps/desktop/src-tauri/src/export.rs and crates/daw-engine/src/export.rs.
import type { TempoMap } from "./tempo";
import type { Id, LoopRange, ProjectJSON } from "./types";

export type FileFormat = "wav" | "flac";
export type SampleFormat = "int16" | "int24" | "float32";

export interface RangeRequest {
  startTick: number;
  /** null: to the end of the last clip. */
  endTick: number | null;
  /** Keep going past the end until reverb and delay tails die away. */
  tail: boolean;
}

export interface ExportRequest {
  mixPath: string | null;
  stemsDir: string | null;
  stems: Id[];
  masterFxOnStems: boolean;
  range: RangeRequest;
  fileFormat: FileFormat;
  sampleFormat: SampleFormat;
  /** null: the audio device's rate. */
  sampleRate: number | null;
  /** Peak-normalize the mix to this many dBFS; stems get the same gain. */
  normalizeDb: number | null;
}

export interface ExportedFile {
  path: string;
  trackId: Id | null;
  peakDb: number | null;
  lufs: number | null;
  seconds: number;
}

export interface ExportResult {
  files: ExportedFile[];
  sampleRate: number;
  warnings: string[];
}

export interface ExportProgress {
  label: string;
  fraction: number;
}

/** What the person picked in the Export panel. Kept on this machine. */
export interface ExportSettings {
  what: "mix" | "stems" | "both";
  range: "song" | "bars" | "loop";
  fromBar: number;
  toBar: number;
  fileFormat: FileFormat;
  sampleFormat: SampleFormat;
  /** 0: the device's rate. */
  sampleRate: number;
  normalize: boolean;
  masterFxOnStems: boolean;
}

export const DEFAULT_EXPORT_SETTINGS: ExportSettings = {
  what: "mix",
  range: "song",
  fromBar: 1,
  toBar: 9,
  fileFormat: "wav",
  sampleFormat: "int24",
  sampleRate: 0,
  normalize: false,
  masterFxOnStems: true,
};

/** Peak target when normalizing, dBFS. */
export const NORMALIZE_DB = -1;

/** Source tracks worth a stem: unmuted (respecting solo), with clips. Mirrors `stem_tracks`. */
export function stemTracks(project: ProjectJSON): Id[] {
  const sources = Object.entries(project.tracks)
    .filter(([, t]) => t.kind !== "bus" && Object.keys(t.clips).length > 0)
    .sort(([a, ta], [b, tb]) => ta.order - tb.order || (a < b ? -1 : 1));
  const anySolo = Object.values(project.tracks).some((t) => t.solo && t.kind !== "bus");
  return sources.filter(([, t]) => (anySolo ? t.solo : !t.mute)).map(([id]) => id);
}

/** The end of the last clip, in ticks. */
export const songEndTick = (project: ProjectJSON) =>
  Math.max(
    0,
    ...Object.values(project.tracks).flatMap((t) => Object.values(t.clips).map((c) => c.startTick + c.lengthTicks)),
  );

/**
 * The render range for the settings (bars are 1-based, `toBar` exclusive).
 * "loop" without a usable loop range falls back to the whole song.
 */
export function rangeFor(
  s: Pick<ExportSettings, "range" | "fromBar" | "toBar">,
  tempo: TempoMap,
  loop?: LoopRange,
): RangeRequest {
  if (s.range === "loop" && loop && loop.endTick > loop.startTick) {
    return { startTick: loop.startTick, endTick: loop.endTick, tail: false };
  }
  if (s.range !== "bars") return { startTick: 0, endTick: null, tail: true };
  const perBar = tempo.ticksPerBar();
  const from = Math.max(1, Math.floor(s.fromBar));
  const to = Math.max(from + 1, Math.floor(s.toBar));
  return { startTick: (from - 1) * perBar, endTick: (to - 1) * perBar, tail: false };
}

/** A file-system-safe name. Mirrors `safe_file_name`. */
export function safeFileName(name: string): string {
  // eslint-disable-next-line no-control-regex
  const cleaned = name.replace(/[/\\:*?"<>|\u0000-\u001f]/g, "-").trim().replace(/^\.+|\.+$/g, "").trim();
  return cleaned ? cleaned.slice(0, 120) : "Untitled";
}

export const fileExtension = (f: FileFormat) => (f === "wav" ? "wav" : "flac");

/** FLAC holds integers only. */
export const sampleFormatsFor = (f: FileFormat): SampleFormat[] =>
  f === "flac" ? ["int16", "int24"] : ["int16", "int24", "float32"];

export const SAMPLE_FORMAT_LABELS: Record<SampleFormat, string> = {
  int16: "16-bit (dithered)",
  int24: "24-bit",
  float32: "32-bit float",
};

/** "−14.2 LUFS · peak −1.0 dBFS", with a clipping note above 0 dBFS in fixed-point files. */
export function describeLevels(f: ExportedFile, sampleFormat: SampleFormat): string {
  const parts: string[] = [];
  if (f.lufs !== null) parts.push(`${f.lufs.toFixed(1)} LUFS`);
  if (f.peakDb === null || !Number.isFinite(f.peakDb)) parts.push("silent");
  else {
    parts.push(`peak ${f.peakDb > 0 ? "+" : ""}${f.peakDb.toFixed(1)} dBFS`);
    if (f.peakDb > 0 && sampleFormat !== "float32") parts.push("clipped: turn on Normalize or lower the master");
  }
  return parts.join(" · ");
}
