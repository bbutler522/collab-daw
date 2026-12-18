// The only place the UI talks to the Rust side.
//
// Outside Tauri (plain `npm run dev` in a browser) a silent stand-in keeps
// the UI usable for layout work: the transport runs on a timer and audio
// import is unavailable.

import { invoke, isTauri } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type { Asset, Peaks, ProjectJSON } from "../project/types";

export interface TransportState {
  playing: boolean;
  frame: number;
  seconds: number;
  peakL: number;
  peakR: number;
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
        cb({ playing, frame: Math.round(s * 48000), seconds: s, peakL: 0, peakR: 0 });
      }, 33);
      return () => clearInterval(id);
    },
    readProjectFile: unavailable,
    writeProjectFile: unavailable,
  };
}

export const engine: EngineBridge = isTauri() ? tauriBridge : browserBridge();
