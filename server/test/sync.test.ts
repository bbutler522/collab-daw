import { afterEach, describe, expect, it } from "vitest";
import * as Y from "yjs";
import { connect, startServer, synced, until } from "./helpers.js";

type Started = Awaited<ReturnType<typeof startServer>>;
const cleanup: Array<() => unknown> = [];
afterEach(async () => {
  while (cleanup.length) await cleanup.pop()!();
});

async function server(overrides = {}, dir?: string): Promise<Started> {
  const s = await startServer(overrides, dir);
  return s;
}

describe("document sync", () => {
  it("relays edits between clients live", async () => {
    const s = await server();
    cleanup.push(() => s.stop());
    const a = connect(s.app, "song-1");
    const b = connect(s.app, "song-1");
    cleanup.push(() => a.provider.destroy(), () => b.provider.destroy());
    await Promise.all([synced(a.provider), synced(b.provider)]);

    a.doc.getMap("tracks").set("t1", new Y.Map([["name", "Drums"]]) as Y.Map<unknown>);
    await until(() => b.doc.getMap("tracks").has("t1"));
    expect((b.doc.getMap("tracks").get("t1") as Y.Map<unknown>).get("name")).toBe("Drums");

    // Concurrent edits to different keys both survive.
    a.doc.getMap("meta").set("name", "Song");
    b.doc.getMap("meta").set("ticksPerQuarter", 960);
    await until(() => a.doc.getMap("meta").size === 2 && b.doc.getMap("meta").size === 2);
    expect(a.doc.getMap("meta").toJSON()).toEqual(b.doc.getMap("meta").toJSON());
  });

  it("keeps projects separate", async () => {
    const s = await server();
    cleanup.push(() => s.stop());
    const a = connect(s.app, "song-a");
    const b = connect(s.app, "song-b");
    cleanup.push(() => a.provider.destroy(), () => b.provider.destroy());
    await Promise.all([synced(a.provider), synced(b.provider)]);
    a.doc.getMap("meta").set("name", "A");
    await new Promise((r) => setTimeout(r, 200));
    expect(b.doc.getMap("meta").has("name")).toBe(false);
  });

  it("relays presence (awareness)", async () => {
    const s = await server();
    cleanup.push(() => s.stop());
    const a = connect(s.app, "song-1");
    const b = connect(s.app, "song-1");
    cleanup.push(() => a.provider.destroy(), () => b.provider.destroy());
    await Promise.all([synced(a.provider), synced(b.provider)]);

    a.provider.setAwarenessField("user", { name: "Ana", color: "#f00" });
    a.provider.setAwarenessField("playhead", { tick: 1920, playing: true });
    const remote = () =>
      [...b.provider.awareness!.getStates().entries()].find(([id]) => id === a.doc.clientID)?.[1];
    await until(() => remote()?.playhead?.tick === 1920);
    expect(remote()?.user).toEqual({ name: "Ana", color: "#f00" });
  });

  it("persists documents across restarts", async () => {
    const s = await server();
    const dir = s.dir;
    const a = connect(s.app, "keep-me");
    await synced(a.provider);
    a.doc.getMap("meta").set("name", "Persistent");
    // Wait for the edit to reach the server, then let the provider leave,
    // which stores the document immediately.
    await until(() => a.provider.unsyncedChanges === 0);
    a.provider.destroy();
    await s.stop(true);

    const s2 = await server({}, dir);
    cleanup.push(() => s2.stop());
    const b = connect(s2.app, "keep-me");
    cleanup.push(() => b.provider.destroy());
    await synced(b.provider);
    expect(b.doc.getMap("meta").get("name")).toBe("Persistent");
  });

  it("rejects a wrong token and bad project names", async () => {
    const s = await server({ token: "secret" });
    cleanup.push(() => s.stop());

    const failed = (name: string, token: string | null) =>
      new Promise<boolean>((resolve) => {
        const c = connect(s.app, name, token);
        cleanup.push(() => c.provider.destroy());
        c.provider.on("authenticationFailed", () => resolve(true));
        c.provider.on("synced", () => resolve(false));
      });

    expect(await failed("song-1", "wrong")).toBe(true);
    expect(await failed("../etc", "secret")).toBe(true);
    expect(await failed("song-1", "secret")).toBe(false);
  });
});
