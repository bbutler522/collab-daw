// The only place the UI talks to the Rust side.
//
// Outside Tauri (plain `npm run dev` in a browser) a silent stand-in keeps
// the UI usable for layout work: the transport runs on a timer and audio
// import is unavailable.

import { invoke, isTauri } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type { JamNative } from "../collab/jam";
import type { ExportProgress, ExportRequest, ExportResult, RangeRequest } from "../project/export";
import type { Asset, Note, Peaks, PluginFormat, ProjectJSON } from "../project/types";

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

// ---------------------------------------------------------------- plugins

/** A plugin found on this machine. */
export interface PluginInfo {
  format: PluginFormat;
  id: string;
  name: string;
  vendor: string;
  version: string;
  path: string;
  /** Takes notes and makes sound (else an effect). */
  instrument: boolean;
  features: string[];
}

export interface ScanFailure {
  path: string;
  error: string;
}

export interface PluginList {
  /** False when the plugin host is missing from the install. */
  hostFound: boolean;
  scanning: boolean;
  plugins: PluginInfo[];
  failures: ScanFailure[];
}

export interface ParamInfo {
  id: number;
  name: string;
  module: string;
  min: number;
  max: number;
  default: number;
  value: number;
  stepped: boolean;
  automatable: boolean;
  hidden: boolean;
}

export type SlotStatus =
  | { state: "loading" }
  | { state: "ready"; hasEditor: boolean; latencyFrames: number }
  | { state: "missing" }
  | { state: "failed"; error: string }
  | { state: "crashed" };

export interface SlotInfo {
  slot: string;
  key: string;
  status: SlotStatus;
  params: ParamInfo[];
}

export type PluginEvent =
  | { type: "status"; slot: string; status: SlotStatus }
  /** The plugin changed one of its parameters itself. */
  | { type: "param"; slot: string; id: number; value: number }
  | { type: "gesture"; slot: string; id: number; begin: boolean }
  /** State beyond the parameters changed. */
  | { type: "stateDirty"; slot: string }
  /** Its parameter list changed. */
  | { type: "paramsChanged"; slot: string }
  | { type: "editorClosed"; slot: string };

export interface PluginSummary {
  /** Tracks playing their frozen render on this machine. */
  frozen: string[];
  /** Slots that missed real-time deadlines, with how many blocks. */
  late: [string, number][];
}

export interface SavedState {
  stateKey: string;
  sha256: string;
  params: Record<string, number>;
}

export interface FrozenTrack extends LoadedAudio {
  throughInsert: string | null;
}

/** A mix bounced into the cache, ready to place on a track. */
export interface BouncedMix extends LoadedAudio {
  warnings: string[];
}

export interface EngineBridge extends JamNative {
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
  /** Loops playback over the project's loop range (or stops looping). */
  setLooping(on: boolean): Promise<void>;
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

  /** Plugins found by the last scan. */
  pluginList(): Promise<PluginList>;
  /** Scans for new and changed plugins (`force`: all of them again). */
  rescanPlugins(force: boolean): Promise<PluginList>;
  pluginSlots(): Promise<SlotInfo[]>;
  pluginParams(slot: string): Promise<ParamInfo[]>;
  /** Opens the plugin's own window; resolves false if it has none. */
  openPluginEditor(slot: string, title: string): Promise<boolean>;
  closePluginEditor(slot: string): Promise<void>;
  /** Restarts a crashed plugin from the document's state. */
  reloadPlugin(slot: string): Promise<void>;
  /** Captures a plugin's full state into the asset cache. */
  savePluginState(slot: string): Promise<SavedState>;
  /** Renders a track through its plugins into a new asset. */
  freezeTrack(project: ProjectJSON, trackId: string): Promise<FrozenTrack>;
  /** Renders the mix and/or stems to files, offline. */
  exportAudio(project: ProjectJSON, request: ExportRequest): Promise<ExportResult>;
  /** Renders the mix over `range` into a new asset. */
  bounceMix(project: ProjectJSON, range: RangeRequest, name: string): Promise<BouncedMix>;
  /** Stops the running export or bounce (it rejects with "export cancelled"). */
  cancelExport(): Promise<void>;
  onExportProgress(cb: (p: ExportProgress) => void): () => void;
  onPluginEvent(cb: (e: PluginEvent) => void): () => void;
  onPluginSummary(cb: (s: PluginSummary) => void): () => void;
  onPluginList(cb: (l: PluginList) => void): () => void;
  /** Each file the scanner is about to open. */
  onPluginScan(cb: (path: string) => void): () => void;
}

function subscribe<T>(event: string, cb: (payload: T) => void): () => void {
  const unlisten = listen<T>(event, (e) => cb(e.payload));
  return () => void unlisten.then((f) => f());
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
  setLooping: (on) => invoke("set_looping", { on }),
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
  pluginList: () => invoke("plugin_list"),
  rescanPlugins: (force) => invoke("plugin_rescan", { force }),
  pluginSlots: () => invoke("plugin_slots"),
  pluginParams: (slot) => invoke("plugin_params", { slot }),
  openPluginEditor: (slot, title) => invoke("plugin_open_editor", { slot, title }),
  closePluginEditor: (slot) => invoke("plugin_close_editor", { slot }),
  reloadPlugin: (slot) => invoke("plugin_reload", { slot }),
  savePluginState: (slot) => invoke("plugin_save_state", { slot }),
  freezeTrack: (project, trackId) => invoke("freeze_track", { project, trackId }),
  exportAudio: (project, request) => invoke("export_audio", { project, request }),
  bounceMix: (project, range, name) => invoke("bounce_mix", { project, range, name }),
  cancelExport: () => invoke("export_cancel"),
  onExportProgress: (cb) => subscribe("export-progress", cb),
  onPluginEvent: (cb) => subscribe("plugin", cb),
  onPluginSummary: (cb) => subscribe("plugin-summary", cb),
  onPluginList: (cb) => subscribe("plugin-list", cb),
  onPluginScan: (cb) => subscribe<{ path: string }>("plugin-scan", (p) => cb(p.path)),
  jamStart: (config) => invoke("jam_start", { config }),
  jamStop: () => invoke("jam_stop"),
  jamOffer: (peer) => invoke("jam_offer", { peer }),
  jamAnswer: (peer, offer) => invoke("jam_answer", { peer, offer }),
  jamAccept: (peerId, answer) => invoke("jam_accept", { peerId, answer }),
  jamRemove: (peerId) => invoke("jam_remove", { peerId }),
  jamSettings: (settings) => invoke("jam_settings", { settings }),
  jamPlay: (seconds) => invoke("jam_play", { seconds }),
  jamPause: () => invoke("jam_pause"),
  jamStats: () => invoke("jam_stats"),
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
    setLooping: async () => {},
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
    pluginList: async () => ({ hostFound: false, scanning: false, plugins: [], failures: [] }),
    rescanPlugins: async () => ({ hostFound: false, scanning: false, plugins: [], failures: [] }),
    pluginSlots: async () => [],
    pluginParams: unavailable,
    openPluginEditor: unavailable,
    closePluginEditor: async () => {},
    reloadPlugin: async () => {},
    savePluginState: unavailable,
    freezeTrack: unavailable,
    exportAudio: unavailable,
    bounceMix: unavailable,
    cancelExport: async () => {},
    onExportProgress: () => () => {},
    onPluginEvent: () => () => {},
    onPluginSummary: () => () => {},
    onPluginList: () => () => {},
    onPluginScan: () => () => {},
    jamStart: () => Promise.reject(new Error("Jamming needs the desktop app")),
    jamStop: async () => {},
    jamOffer: unavailable,
    jamAnswer: unavailable,
    jamAccept: unavailable,
    jamRemove: async () => {},
    jamSettings: async () => {},
    jamPlay: unavailable,
    jamPause: unavailable,
    jamStats: async () => null,
  };
}

export const engine: EngineBridge = isTauri() ? tauriBridge : browserBridge();
