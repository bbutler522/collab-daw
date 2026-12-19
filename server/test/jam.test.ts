import { createHmac, randomBytes } from "node:crypto";
import type { HocuspocusProvider } from "@hocuspocus/provider";
import { afterAll, afterEach, describe, expect, it } from "vitest";
import { iceServers, turnCredentials } from "../src/jam.js";
import { admin, connect, createProject, createUser, setRole, startServer, synced, until } from "./helpers.js";

type Started = Awaited<ReturnType<typeof startServer>>;
const cleanup: Array<() => unknown> = [];
afterEach(async () => {
  while (cleanup.length) await cleanup.pop()!();
});
afterAll(() => admin.end());

async function server(overrides = {}): Promise<Started> {
  const s = await startServer(overrides);
  cleanup.push(() => s.stop());
  return s;
}

// biome-ignore lint/suspicious/noExplicitAny: test messages are loose JSON
type Msg = any;

/** A member's socket with every jam message it receives. */
async function member(s: Started, project: string, tok: string) {
  const c = connect(s.app, project, tok);
  cleanup.push(() => c.provider.destroy());
  const inbox: Msg[] = [];
  c.provider.on("stateless", ({ payload }: { payload: string }) => {
    const m = JSON.parse(payload);
    if (m.jam) inbox.push(m);
  });
  await synced(c.provider);
  const send = (m: object) => (c.provider as HocuspocusProvider).sendStateless(JSON.stringify(m));
  const next = async (kind: string) => {
    await until(() => inbox.some((m) => m.jam === kind));
    const i = inbox.findIndex((m) => m.jam === kind);
    return inbox.splice(i, 1)[0];
  };
  return { ...c, inbox, send, next };
}

const peerId = () => randomBytes(8).toString("hex");

async function people() {
  const owner = await createUser("owner");
  const editor = await createUser("editor");
  const viewer = await createUser("viewer");
  const project = await createProject(owner, [
    [editor, "editor"],
    [viewer, "viewer"],
  ]);
  return { owner, editor, viewer, project };
}

describe("jam signaling", () => {
  it("introduces players, marks roles and relays offers and answers", async () => {
    const s = await server();
    const { owner, editor, viewer, project } = await people();
    const ana = await member(s, project, owner.token);
    const ben = await member(s, project, editor.token);
    const vic = await member(s, project, viewer.token);
    const [a, b, v] = [peerId(), peerId(), peerId()];

    ana.send({ jam: "join", peer: a, name: "Ana" });
    const joined = await ana.next("joined");
    expect(joined.self).toEqual({ id: a, name: "Ana", canPlay: true });
    expect(joined.peers).toEqual([]);
    expect(joined.iceServers).toEqual([{ urls: ["stun:stun.example.test:3478"] }]);

    ben.send({ jam: "join", peer: b, name: "Ben" });
    const benJoined = await ben.next("joined");
    expect(benJoined.peers).toEqual([{ id: a, name: "Ana", canPlay: true }]);
    expect((await ana.next("peer")).peer).toEqual({ id: b, name: "Ben", canPlay: true });

    // A viewer joins as a listener, whatever they claim.
    vic.send({ jam: "join", peer: v, name: "Vic", canPlay: true });
    expect((await vic.next("joined")).self).toEqual({ id: v, name: "Vic", canPlay: false });
    expect((await ana.next("peer")).peer.canPlay).toBe(false);
    expect((await ben.next("peer")).peer.canPlay).toBe(false);

    // The newcomer offers; the server stamps who it's from.
    vic.send({ jam: "signal", to: a, data: { kind: "offer", sdp: "v=0..." } });
    const offer = await ana.next("signal");
    expect(offer.from).toEqual({ id: v, name: "Vic", canPlay: false });
    expect(offer.data).toEqual({ kind: "offer", sdp: "v=0..." });
    ana.send({ jam: "signal", to: v, data: { kind: "answer", sdp: "v=0 answer" } });
    expect((await vic.next("signal")).from.id).toBe(a);
    // Nobody else saw it.
    expect(ben.inbox.filter((m) => m.jam === "signal")).toEqual([]);

    // Leaving and disconnecting both tell the others.
    ben.send({ jam: "leave" });
    expect((await ana.next("left")).peer).toBe(b);
    vic.provider.destroy();
    expect((await ana.next("left")).peer).toBe(v);
    expect(s.app.jams.players(project)).toEqual([{ id: a, name: "Ana", canPlay: true }]);
  });

  it("keeps jams per project and refuses bad or duplicate ids", async () => {
    const s = await server();
    const { owner, editor, project } = await people();
    const other = await createProject(owner);
    const ana = await member(s, project, owner.token);
    const elsewhere = await member(s, other, owner.token);
    const ben = await member(s, project, editor.token);
    const a = peerId();

    ana.send({ jam: "join", peer: a, name: "Ana" });
    await ana.next("joined");
    elsewhere.send({ jam: "join", peer: peerId(), name: "Ana elsewhere" });
    expect((await elsewhere.next("joined")).peers).toEqual([]);

    ben.send({ jam: "join", peer: a, name: "Ben" });
    expect((await ben.next("error")).message).toBe("peer id in use");
    ben.send({ jam: "join", peer: "x", name: "Ben" });
    expect((await ben.next("error")).message).toBe("bad peer id");

    // Signals to someone in another project's jam go nowhere.
    elsewhere.send({ jam: "signal", to: a, data: { kind: "offer" } });
    ben.send({ jam: "signal", to: a, data: { kind: "offer" } });
    await new Promise((r) => setTimeout(r, 200));
    expect(ana.inbox.filter((m) => m.jam === "signal")).toEqual([]);
  });

  it("drops a removed member from the jam", async () => {
    const s = await server();
    const { owner, editor, project } = await people();
    const ana = await member(s, project, owner.token);
    const ben = await member(s, project, editor.token);
    const b = peerId();
    ana.send({ jam: "join", peer: peerId(), name: "Ana" });
    await ana.next("joined");
    ben.send({ jam: "join", peer: b, name: "Ben" });
    await ben.next("joined");

    await setRole(project, editor, null);
    await s.app.recheckAccess();
    expect((await ana.next("left")).peer).toBe(b);
  });

  it("hands out TURN credentials coturn accepts", () => {
    const { username, credential } = turnCredentials("s3cret", "user-1", 3600, 1_700_000_000_000);
    expect(username).toBe("1700003600:user-1");
    expect(credential).toBe(createHmac("sha1", "s3cret").update(username).digest("base64"));
    const servers = iceServers(
      { stunUrls: ["stun:a"], turnUrls: ["turn:t:3478", "turns:t:5349"], turnSecret: "s3cret", turnTtlSeconds: 60, cloudflareTurn: null },
      "user-1",
    );
    expect(servers[0]).toEqual({ urls: ["stun:a"] });
    expect(servers[1].urls).toEqual(["turn:t:3478", "turns:t:5349"]);
    expect(servers[1].username).toMatch(/^\d+:user-1$/);
  });
});
