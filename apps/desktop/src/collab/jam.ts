// Live jamming: the signaling half, in the UI.
//
// The audio half runs in Rust (crates/daw-jam): WebRTC connections, Opus,
// clock sync and delay compensation. This side introduces the players to
// each other through the sync server, on the project's own socket, and
// passes each connection's offer and answer along:
//
//   join ──▶ server ──▶ "joined" { peers, iceServers }   (our role decides canPlay)
//   for each peer already there: native.offer ──▶ signal ──▶ they native.answer ──▶ signal ──▶ native.accept
//
// Whoever joins offers to everyone already in the jam, so offers never
// cross. The server stamps each signal with the sender's id, name and
// role-derived `canPlay`; a viewer's audio is ignored even if their app
// sends some.

import type { HocuspocusProvider } from "@hocuspocus/provider";

export type JamMode = "tight" | "bar";

export interface JamPeer {
  id: string;
  name: string;
  canPlay: boolean;
}

export interface IceServer {
  urls: string[];
  username?: string;
  credential?: string;
}

export interface JamPeerStats extends JamPeer {
  state: string;
  rttMs: number | null;
  clockOffsetMs: number | null;
  delayMs: number | null;
  bars: number | null;
  receiving: boolean;
  latePackets: number;
  lostPackets: number;
  peak: number;
}

export interface JamStats {
  mode: JamMode;
  canPlay: boolean;
  sendInput: boolean;
  barMs: number;
  outputLatencyMs: number;
  peers: JamPeerStats[];
}

export interface JamOptions {
  mode: JamMode;
  sendInput: boolean;
  /** Volume of everyone else, linear. */
  gain: number;
}

/** The Rust side, through Tauri (see engine/bridge.ts). */
export interface JamNative {
  jamStart(config: {
    iceServers: IceServer[];
    canPlay: boolean;
    sendInput: boolean;
    mode: JamMode;
    gain: number;
    barSeconds: number;
  }): Promise<void>;
  jamStop(): Promise<void>;
  jamOffer(peer: JamPeer): Promise<string>;
  jamAnswer(peer: JamPeer, offer: string): Promise<string>;
  jamAccept(peerId: string, answer: string): Promise<void>;
  jamRemove(peerId: string): Promise<void>;
  jamSettings(s: Partial<JamOptions> & { canPlay?: boolean }): Promise<void>;
  jamPlay(seconds: number): Promise<void>;
  jamPause(): Promise<void>;
  jamStats(): Promise<JamStats | null>;
}

/** The parts of the provider the jam uses (a fake in tests). */
export type JamSocket = Pick<HocuspocusProvider, "sendStateless" | "on" | "off">;

export type JamStatus = "off" | "joining" | "on";

export interface JamState {
  status: JamStatus;
  self: JamPeer | null;
  /** Everyone else in the jam, as the server lists them. */
  peers: JamPeer[];
  error: string | null;
}

type Signal = { kind: "offer"; sdp: string } | { kind: "answer"; sdp: string };

// biome-ignore lint/suspicious/noExplicitAny: server messages are checked field by field
type ServerMessage = any;

function randomId(): string {
  const bytes = new Uint8Array(12);
  crypto.getRandomValues(bytes);
  return Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
}

export class JamClient {
  private state: JamState = { status: "off", self: null, peers: [], error: null };
  private listeners = new Set<() => void>();
  private peerId = randomId();
  private started = false;
  private wasConnected = false;
  /** Messages are handled one at a time, in order. */
  private queue: Promise<void> = Promise.resolve();

  constructor(
    private socket: JamSocket,
    private native: JamNative,
    private name: () => string,
    private options: () => JamOptions,
  ) {
    socket.on("stateless", this.onStateless);
    socket.on("synced", this.onSynced);
  }

  get snapshot(): JamState {
    return this.state;
  }

  subscribe(cb: () => void): () => void {
    this.listeners.add(cb);
    return () => this.listeners.delete(cb);
  }

  private set(next: Partial<JamState>) {
    this.state = { ...this.state, ...next };
    for (const cb of this.listeners) cb();
  }

  private send(message: object) {
    this.socket.sendStateless(JSON.stringify(message));
  }

  /** Enters the project's jam (starting one if nobody's in it). */
  join() {
    if (this.state.status !== "off") return;
    this.set({ status: "joining", error: null });
    this.send({ jam: "join", peer: this.peerId, name: this.name() });
  }

  async leave() {
    if (this.state.status === "off") return;
    this.send({ jam: "leave" });
    this.set({ status: "off", self: null, peers: [] });
    if (this.started) {
      this.started = false;
      await this.native.jamStop().catch(() => {});
    }
  }

  /** Starts everyone's transport together (players), or just ours (listeners). */
  play(seconds: number) {
    return this.native.jamPlay(seconds);
  }

  pause() {
    return this.native.jamPause();
  }

  destroy() {
    this.socket.off("stateless", this.onStateless);
    this.socket.off("synced", this.onSynced);
    void this.leave();
    this.listeners.clear();
  }

  /** After a reconnect the server has forgotten us: join again. */
  private onSynced = () => {
    if (this.wasConnected && this.state.status !== "off") {
      this.set({ status: "joining" });
      this.send({ jam: "join", peer: this.peerId, name: this.name() });
    }
    this.wasConnected = true;
  };

  private onStateless = ({ payload }: { payload: string }) => {
    let m: ServerMessage;
    try {
      m = JSON.parse(payload);
    } catch {
      return;
    }
    if (!m || typeof m.jam !== "string" || this.state.status === "off") return;
    this.queue = this.queue
      .then(() => this.handle(m))
      .catch((e) => this.set({ error: String(e) }));
  };

  private async handle(m: ServerMessage) {
    switch (m.jam) {
      case "joined": {
        const self = m.self as JamPeer;
        const peers = (m.peers as JamPeer[]) ?? [];
        if (!this.started) {
          const o = this.options();
          await this.native.jamStart({
            iceServers: (m.iceServers as IceServer[]) ?? [],
            canPlay: self.canPlay,
            sendInput: o.sendInput,
            mode: o.mode,
            gain: o.gain,
            barSeconds: 2,
          });
          this.started = true;
        } else {
          await this.native.jamSettings({ canPlay: self.canPlay });
        }
        this.set({ status: "on", self, peers });
        // We're the newcomer: connect to everyone already here.
        await Promise.all(peers.map((p) => this.connect(p)));
        return;
      }
      case "peer": {
        const peer = m.peer as JamPeer;
        this.set({ peers: [...this.state.peers.filter((p) => p.id !== peer.id), peer] });
        // They'll offer; drop any old connection to the same id.
        if (this.started) await this.native.jamRemove(peer.id).catch(() => {});
        return;
      }
      case "left": {
        const id = m.peer as string;
        this.set({ peers: this.state.peers.filter((p) => p.id !== id) });
        if (this.started) await this.native.jamRemove(id).catch(() => {});
        return;
      }
      case "signal": {
        if (!this.started) return;
        const from = m.from as JamPeer;
        const data = m.data as Signal;
        if (data?.kind === "offer") {
          const answer = await this.native.jamAnswer(from, data.sdp);
          this.send({ jam: "signal", to: from.id, data: { kind: "answer", sdp: answer } });
        } else if (data?.kind === "answer") {
          await this.native.jamAccept(from.id, data.sdp);
        }
        return;
      }
      case "error":
        this.set({ error: String(m.message) });
        if (this.state.status === "joining") this.set({ status: "off" });
        return;
    }
  }

  private async connect(peer: JamPeer) {
    const offer = await this.native.jamOffer(peer);
    this.send({ jam: "signal", to: peer.id, data: { kind: "offer", sdp: offer } });
  }
}
