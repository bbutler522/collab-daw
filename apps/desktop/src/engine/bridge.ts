// The only place the UI talks to the Rust side.
//
// Outside Tauri (plain `npm run dev` in a browser) a silent stand-in keeps
// the UI usable for layout work: the transport runs on a timer and audio
// import is unavailable.

import { invoke, isTauri } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type { Asset, Note, Peaks, ProjectJSON } from "../project/types";

export interface TransportState {
  playing: boolean;
  frame: number;
  seconds: number;
  peakL: number;
  peakR: number;
  recording: boolean;
  countingIn: boolean;
  /** Count-in time left. */
  countInSeconds: number;
  /** Where the current take started (meaningful while recording). */
  recordStartSeconds: number;
  inputPeakL: number;
  inputPeakR: number;
  /** Output plus input latency the devices report. */
  latencyMs: number;
  /** Peak level per track id (and "master") since the last update. */
  meters: Record<string, number>;
}

export const STOPPED: TransportState = {
  playing: false,
  frame: 0,
  seconds: 0,
  peakL: 0,
  peakR: 0,
  recording: false,
  countingIn: false,
  countInSeconds: 0,
  recordStartSeconds: 0,
  inputPeakL: 0,
  inputPeakR: 0,
  latencyMs: 0,
  meters: {},
};

export interface InputDevice {
  id: string;
  name: string;
  /** Most channels the device offers. */
  channels: number;
  isDefault: boolean;
}

/** The input that's open. */
export interface InputStatus {
  id: string;
  name: string;
  channels: number;
}

/** A track to record onto, and which input channels (zero-based). */
export interface TakeTarget {
  trackId: string;
  channels: number[];
  /** File name for the take. */
  name: string;
}

export interface RecordedTake {
  trackId: string;
  asset: Asset;
  peaks: Peaks;
  startTick: number;
  lengthTicks: number;
}

export interface RecordedMidiTake {
  trackId: string;
  startTick: number;
  lengthTicks: number;
  notes: Note[];
}

export interface StoppedTakes {
  audio: RecordedTake[];
  midi: RecordedMidiTake[];
}

export interface MidiInput {
  /** The port name. */
  id: string;
  name: string;
}

export interface AudioInfo {
  device: string | null;
  sampleRate: number;
  error: string | null;
}

export interface LoadedAudio {
  asset: Asset;
  peaks: Peaks;
}

/** Where assets are uploaded to and downloaded from: the sync server. */
export interface AssetServer {
  /** The sync server URL (ws:// or wss://); assets use the same host over HTTP. */
  url: string;
  token: string | null;
}

/** Error text from the Rust side when an asset needs downloading first. */
export const isNotCached = (e: unknown) => /not in the local cache/.test(String(e));
/** Error text when nobody has uploaded the asset yet. */
export const isNotOnServer = (e: unknown) => /not on the server/.test(String(e));

export interface EngineBridge {
  readonly native: boolean;
  audioInfo(): Promise<AudioInfo>;
  /** Copies a file into the asset cache and decodes it. */
  importAudio(path: string): Promise<LoadedAudio>;
  /** Decodes an asset already in this machine's cache; rejects if it isn't. */
  loadCachedAudio(sha256: string, name: string): Promise<LoadedAudio>;
  /** Downloads an asset from the sync server into the cache. */
  fetchAsset(server: AssetServer, sha256: string, name: string): Promise<void>;
  /** Uploads a cached asset; resolves true if bytes were sent, false if the server had it. */
  uploadAsset(server: AssetServer, sha256: string): Promise<boolean>;
  /** A waveform, from the cache or (with a server) downloaded. */
  loadPeaks(peaksKey: string, server: AssetServer | null): Promise<Peaks>;
  listInputDevices(): Promise<InputDevice[]>;
  /** Opens an input; null closes it. */
  setInputDevice(id: string | null): Promise<InputStatus | null>;
  setMetronome(enabled: boolean, volume: number): Promise<void>;
  /**
   * Records audio onto `targets` and live MIDI onto the instrument tracks
   * in `midiTargets`, from the playhead, after a count-in if stopped.
   */
  startRecording(
    targets: TakeTarget[],
    midiTargets: string[],
    countInBars: number,
    offsetMs: number,
  ): Promise<void>;
  /** Stops recording (and the transport, with `pause`); returns the takes. */
  stopRecording(pause: boolean): Promise<StoppedTakes>;
  listMidiInputs(): Promise<MidiInput[]>;
  /** Opens a MIDI input by port name; null closes it. */
  setMidiInput(id: string | null): Promise<MidiInput | null>;
  /** Plays (velocity > 0) or releases a note on the MIDI target track. */
  midiNote(pitch: number, velocity: number): Promise<void>;
  /** The instrument track live notes play. */
  setMidiTarget(trackId: string | null): Promise<void>;
  updateProject(project: ProjectJSON): Promise<void>;
  play(): Promise<void>;
  pause(): Promise<void>;
  seek(seconds: number): Promise<void>;
  onTransport(cb: (t: TransportState) => void): () => void;
  readProjectFile(path: string): Promise<string>;
  writeProjectFile(path: string, contents: string): Promise<void>;
}

const tauriBridge: EngineBridge = {
  native: true,
  audioInfo: () => invoke("audio_info"),
  importAudio: (path) => invoke("import_audio", { path }),
  loadCachedAudio: (sha256, name) => invoke("load_cached_audio", { sha256, name }),
  fetchAsset: (server, sha256, name) =>
    invoke("fetch_asset", { server: server.url, token: server.token, sha256, name }),
  uploadAsset: (server, sha256) =>
    invoke("upload_asset", { server: server.url, token: server.token, sha256 }),
  loadPeaks: (peaksKey, server) =>
    invoke("load_peaks", { peaksKey, server: server?.url ?? null, token: server?.token ?? null }),
  listInputDevices: () => invoke("list_input_devices"),
  setInputDevice: (id) => invoke("set_input_device", { id }),
  setMetronome: (enabled, volume) => invoke("set_metronome", { enabled, volume }),
  startRecording: (targets, midiTargets, countInBars, offsetMs) =>
    invoke("start_recording", { targets, midiTargets, countInBars, offsetMs }),
  stopRecording: (pause) => invoke("stop_recording", { pause }),
  listMidiInputs: () => invoke("list_midi_inputs"),
  setMidiInput: (id) => invoke("set_midi_input", { id }),
  midiNote: (pitch, velocity) => invoke("midi_note", { pitch, velocity }),
  setMidiTarget: (trackId) => invoke("set_midi_target", { trackId }),
  updateProject: (project) => invoke("update_project", { project }),
  play: () => invoke("play"),
  pause: () => invoke("pause"),
  seek: (seconds) => invoke("seek", { seconds }),
  onTransport(cb) {
    const unlisten = listen<TransportState>("transport", (e) => cb(e.payload));
    return () => void unlisten.then((f) => f());
  },
  readProjectFile: (path) => invoke("read_project_file", { path }),
  writeProjectFile: (path, contents) => invoke("write_project_file", { path, contents }),
};

function browserBridge(): EngineBridge {
  let playing = false;
  let base = 0;
  let startedAt = 0;
  const now = () => (playing ? base + (performance.now() - startedAt) / 1000 : base);
  const unavailable = () => Promise.reject(new Error("Audio needs the desktop app"));
  return {
    native: false,
    audioInfo: async () => ({ device: null, sampleRate: 48000, error: "Browser preview: no audio" }),
    importAudio: unavailable,
    loadCachedAudio: unavailable,
    fetchAsset: unavailable,
    uploadAsset: unavailable,
    loadPeaks: unavailable,
    listInputDevices: async () => [],
    setInputDevice: unavailable,
    setMetronome: async () => {},
    startRecording: unavailable,
    stopRecording: async () => ({ audio: [], midi: [] }),
    listMidiInputs: async () => [],
    setMidiInput: unavailable,
    midiNote: async () => {},
    setMidiTarget: async () => {},
    updateProject: async () => {},
    play: async () => {
      if (!playing) {
        startedAt = performance.now();
        playing = true;
      }
    },
    pause: async () => {
      base = now();
      playing = false;
    },
    seek: async (seconds) => {
      base = seconds;
      startedAt = performance.now();
    },
    onTransport(cb) {
      const id = setInterval(() => {
        const s = now();
        cb({ ...STOPPED, playing, frame: Math.round(s * 48000), seconds: s });
      }, 33);
      return () => clearInterval(id);
    },
    readProjectFile: unavailable,
    writeProjectFile: unavailable,
  };
}

export const engine: EngineBridge = isTauri() ? tauriBridge : browserBridge();
