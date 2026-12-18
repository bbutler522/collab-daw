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

export interface EngineBridge {
  readonly native: boolean;
  audioInfo(): Promise<AudioInfo>;
  loadAudio(path: string): Promise<LoadedAudio>;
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
  loadAudio: (path) => invoke("load_audio", { path }),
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
    loadAudio: unavailable,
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
