import { describe, expect, it } from "vitest";
import { JamClient, type JamNative, type JamPeer, type JamSocket } from "./jam";

/** A stand-in for the sync server's jam routing (server/src/jam.ts). */
class FakeServer {
  sockets = new Map<string, FakeSocket>();
  room = new Map<string, { socket: FakeSocket; name: string }>();

  peerOf(socket: FakeSocket): JamPeer | null {
    for (const [id, e] of this.room) {
      if (e.socket === socket) return { id, name: e.name, canPlay: socket.canPlay };
    }
    return null;
  }

  receive(from: FakeSocket, payload: string) {
    const m = JSON.parse(payload);
    if (m.jam === "join") {
      const peers = [...this.room.entries()].map(([id, e]) => ({ id, name: e.name, canPlay: e.socket.canPlay }));
      const self = { id: m.peer, name: m.name, canPlay: from.canPlay };
      for (const e of this.room.values()) e.socket.deliver({ jam: "peer", peer: self });
      this.room.set(m.peer, { socket: from, name: m.name });
      from.deliver({ jam: "joined", self, peers, iceServers: [{ urls: ["stun:x"] }] });
    } else if (m.jam === "signal") {
      const target = this.room.get(m.to);
      const fromPeer = this.peerOf(from);
      if (target && fromPeer) target.socket.deliver({ jam: "signal", from: fromPeer, data: m.data });
    } else if (m.jam === "leave") {
      const me = this.peerOf(from);
      if (!me) return;
      this.room.delete(me.id);
      for (const e of this.room.values()) e.socket.deliver({ jam: "left", peer: me.id });
    }
  }

  /** The socket dropped: the server forgets its jam membership. */
  drop(socket: FakeSocket) {
    const me = this.peerOf(socket);
    if (me) {
      this.room.delete(me.id);
      for (const e of this.room.values()) e.socket.deliver({ jam: "left", peer: me.id });
    }
  }
}

type Handler = (arg: { payload: string }) => void;

class FakeSocket implements JamSocket {
  handlers = new Map<string, Set<Handler>>();
  constructor(
    private server: FakeServer,
    readonly canPlay: boolean,
  ) {}
  sendStateless(payload: string) {
    queueMicrotask(() => this.server.receive(this, payload));
  }
  // biome-ignore lint/suspicious/noExplicitAny: matches the provider's loose signature
  on(event: string, cb: any) {
    if (!this.handlers.has(event)) this.handlers.set(event, new Set());
    this.handlers.get(event)!.add(cb);
    return this as never;
  }
  // biome-ignore lint/suspicious/noExplicitAny: matches the provider's loose signature
  off(event: string, cb: any) {
    this.handlers.get(event)?.delete(cb);
    return this as never;
  }
  deliver(m: object) {
    queueMicrotask(() => {
      for (const cb of this.handlers.get("stateless") ?? []) cb({ payload: JSON.stringify(m) });
    });
  }
  emit(event: string) {
    for (const cb of this.handlers.get(event) ?? []) cb({ payload: "" });
  }
}

/** Records what the Rust side was asked to do. */
function fakeNative(name: string) {
  const calls: string[] = [];
  const native: JamNative = {
    jamStart: async (c) => void calls.push(`start canPlay=${c.canPlay} ice=${c.iceServers.length}`),
    jamStop: async () => void calls.push("stop"),
    jamOffer: async (p) => {
      calls.push(`offer→${p.name}`);
      return `offer from ${name}`;
    },
    jamAnswer: async (p, offer) => {
      calls.push(`answer→${p.name} (${offer}) canPlay=${p.canPlay}`);
      return `answer from ${name}`;
    },
    jamAccept: async (_id, answer) => void calls.push(`accept ${answer}`),
    jamRemove: async (id) => void calls.push(`remove ${id.slice(0, 4)}`),
    jamSettings: async (s) => void calls.push(`settings ${JSON.stringify(s)}`),
    jamPlay: async (s) => void calls.push(`play ${s}`),
    jamPause: async () => void calls.push("pause"),
    jamStats: async () => null,
  };
  return { native, calls };
}

const settle = () => new Promise((r) => setTimeout(r, 20));
const options = () => ({ mode: "tight" as const, sendInput: false, gain: 1 });

function player(server: FakeServer, name: string, canPlay = true) {
  const socket = new FakeSocket(server, canPlay);
  const { native, calls } = fakeNative(name);
  const client = new JamClient(socket, native, () => name, options);
  socket.emit("synced");
  return { socket, client, calls };
}

describe("jam signaling client", () => {
  it("the newcomer offers to everyone already there; they answer", async () => {
    const server = new FakeServer();
    const ana = player(server, "Ana");
    const ben = player(server, "Ben");
    const vic = player(server, "Vic", false);

    ana.client.join();
    await settle();
    expect(ana.client.snapshot.status).toBe("on");
    expect(ana.calls).toEqual(["start canPlay=true ice=1"]);

    ben.client.join();
    await settle();
    expect(ben.calls).toEqual(["start canPlay=true ice=1", "offer→Ana", "accept answer from Ana"]);
    expect(ana.calls.slice(1, 2)).toEqual([expect.stringMatching(/^remove /)]);
    expect(ana.calls[2]).toBe("answer→Ben (offer from Ben) canPlay=true");
    expect(ana.client.snapshot.peers.map((p) => p.name)).toEqual(["Ben"]);

    // A viewer joins as a listener; everyone learns they can't play.
    vic.client.join();
    await settle();
    expect(vic.calls[0]).toBe("start canPlay=false ice=1");
    expect(vic.calls.filter((c) => c.startsWith("offer"))).toEqual(["offer→Ana", "offer→Ben"]);
    expect(ana.calls.at(-1)).toBe("answer→Vic (offer from Vic) canPlay=false");
    expect(vic.client.snapshot.self?.canPlay).toBe(false);

    await ben.client.leave();
    await settle();
    expect(ben.calls.at(-1)).toBe("stop");
    expect(ana.client.snapshot.peers.map((p) => p.name)).toEqual(["Vic"]);
    expect(ana.calls.at(-1)).toMatch(/^remove /);
  });

  it("rejoins after the socket reconnects, keeping the audio running", async () => {
    const server = new FakeServer();
    const ana = player(server, "Ana");
    const ben = player(server, "Ben");
    ana.client.join();
    await settle();
    ben.client.join();
    await settle();

    server.drop(ben.socket);
    ben.socket.emit("synced");
    await settle();
    expect(ben.client.snapshot.status).toBe("on");
    // Not restarted: settings updated, then a fresh offer.
    expect(ben.calls.slice(3)).toEqual(['settings {"canPlay":true}', "offer→Ana", "accept answer from Ana"]);
  });

  it("play and pause go to the shared transport", async () => {
    const server = new FakeServer();
    const ana = player(server, "Ana");
    ana.client.join();
    await settle();
    await ana.client.play(12.5);
    await ana.client.pause();
    expect(ana.calls.slice(-2)).toEqual(["play 12.5", "pause"]);
  });
});
