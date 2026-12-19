import { randomUUID } from "node:crypto";
import { afterAll, afterEach, describe, expect, it } from "vitest";
import * as Y from "yjs";
import {
  admin,
  connect,
  createProject,
  createUser,
  outcome,
  setRole,
  sleep,
  startServer,
  synced,
  token,
  until,
} from "./helpers.js";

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

function join(s: Started, project: string, tok: string | null) {
  const c = connect(s.app, project, tok);
  cleanup.push(() => c.provider.destroy());
  return c;
}

const tracks = (doc: Y.Doc) => doc.getMap("tracks");

describe("document sync", () => {
  it("relays edits between members live", async () => {
    const s = await server();
    const ana = await createUser("ana");
    const ben = await createUser("ben");
    const project = await createProject(ana, [[ben, "editor"]]);
    const a = join(s, project, ana.token);
    const b = join(s, project, ben.token);
    await Promise.all([synced(a.provider), synced(b.provider)]);

    tracks(a.doc).set("t1", new Y.Map([["name", "Drums"]]) as Y.Map<unknown>);
    await until(() => tracks(b.doc).has("t1"));
    expect((tracks(b.doc).get("t1") as Y.Map<unknown>).get("name")).toBe("Drums");

    // Concurrent edits to different keys both survive.
    a.doc.getMap("meta").set("name", "Song");
    b.doc.getMap("meta").set("ticksPerQuarter", 960);
    await until(() => a.doc.getMap("meta").size === 2 && b.doc.getMap("meta").size === 2);
    expect(a.doc.getMap("meta").toJSON()).toEqual(b.doc.getMap("meta").toJSON());
  });

  it("keeps projects separate", async () => {
    const s = await server();
    const ana = await createUser("ana");
    const p1 = await createProject(ana);
    const p2 = await createProject(ana);
    const a = join(s, p1, ana.token);
    const b = join(s, p2, ana.token);
    await Promise.all([synced(a.provider), synced(b.provider)]);
    a.doc.getMap("meta").set("name", "A");
    await sleep(200);
    expect(b.doc.getMap("meta").has("name")).toBe(false);
  });

  it("relays presence (awareness)", async () => {
    const s = await server();
    const ana = await createUser("ana");
    const ben = await createUser("ben");
    const project = await createProject(ana, [[ben, "viewer"]]);
    const a = join(s, project, ana.token);
    const b = join(s, project, ben.token);
    await Promise.all([synced(a.provider), synced(b.provider)]);

    a.provider.setAwarenessField("user", { name: "Ana", color: "#f00" });
    a.provider.setAwarenessField("playhead", { tick: 1920, playing: true });
    const remote = () =>
      [...b.provider.awareness!.getStates().entries()].find(([id]) => id === a.doc.clientID)?.[1];
    await until(() => remote()?.playhead?.tick === 1920);
    expect(remote()?.user).toEqual({ name: "Ana", color: "#f00" });

    // A viewer's presence reaches the others too.
    b.provider.setAwarenessField("user", { name: "Ben", color: "#0f0" });
    await until(
      () =>
        [...a.provider.awareness!.getStates().entries()].find(([id]) => id === b.doc.clientID)?.[1]?.user
          ?.name === "Ben",
    );
  });
});

describe("persistence in Postgres", () => {
  it("keeps documents across restarts", async () => {
    const ana = await createUser("ana");
    const project = await createProject(ana);

    const s1 = await startServer();
    const a = connect(s1.app, project, ana.token);
    await synced(a.provider);
    a.doc.getMap("meta").set("name", "Persistent");
    tracks(a.doc).set("t1", new Y.Map([["name", "Bass"]]) as Y.Map<unknown>);
    await until(() => a.provider.unsyncedChanges === 0);
    a.provider.destroy();
    // Destroying flushes pending stores.
    await s1.stop();

    const rows = await admin.query("select count(*)::int as n from public.document_updates where project_id = $1", [
      project,
    ]);
    expect(rows.rows[0].n).toBeGreaterThan(0);

    const s2 = await server();
    const b = join(s2, project, ana.token);
    await synced(b.provider);
    expect(b.doc.getMap("meta").get("name")).toBe("Persistent");
    expect((tracks(b.doc).get("t1") as Y.Map<unknown>).get("name")).toBe("Bass");
  });

  it("appends small updates and compacts them into a snapshot", async () => {
    const ana = await createUser("ana");
    const project = await createProject(ana);
    const s = await server({ compactAfter: 3 });
    const a = join(s, project, ana.token);
    await synced(a.provider);

    const count = async () =>
      (
        await admin.query(
          `select (select count(*)::int from public.document_updates where project_id = $1) as updates,
                  (select count(*)::int from public.documents where project_id = $1) as snapshots`,
          [project],
        )
      ).rows[0] as { updates: number; snapshots: number };

    const document = () => s.app.server.hocuspocus.documents.get(project)!;
    for (let i = 0; i < 2; i++) {
      a.doc.getMap("meta").set(`k${i}`, i);
      await until(() => a.provider.unsyncedChanges === 0);
      await s.app.docs.store(project, document());
    }
    expect(await count()).toEqual({ updates: 2, snapshots: 0 });

    // Storing again with nothing new writes nothing.
    await s.app.docs.store(project, document());
    expect((await count()).updates).toBe(2);

    // The third update reaches compactAfter: one snapshot, empty log.
    a.doc.getMap("meta").set("k2", 2);
    await until(() => a.provider.unsyncedChanges === 0);
    await s.app.docs.store(project, document());
    expect(await count()).toEqual({ updates: 0, snapshots: 1 });

    // Snapshot plus later updates load back to the same state.
    a.doc.getMap("meta").set("k3", 3);
    await until(() => a.provider.unsyncedChanges === 0);
    await s.app.docs.store(project, document());
    expect(await count()).toEqual({ updates: 1, snapshots: 1 });
    const loaded = new Y.Doc();
    Y.applyUpdate(loaded, (await s.app.docs.load(project))!);
    expect(loaded.getMap("meta").toJSON()).toEqual({ k0: 0, k1: 1, k2: 2, k3: 3 });
  });
});

describe("who may connect", () => {
  it("refuses missing, forged, expired and foreign tokens", async () => {
    const s = await server();
    const ana = await createUser("ana");
    const project = await createProject(ana);
    const attempt = (tok: string | null) => outcome(join(s, project, tok).provider);

    expect(await attempt(null)).toBe("denied");
    expect(await attempt("not-a-jwt")).toBe("denied");
    expect(await attempt(await token(ana.id, { secret: "some-other-secret-of-sufficient-length" }))).toBe("denied");
    expect(await attempt(await token(ana.id, { expiresIn: "-5m" }))).toBe("denied");
    expect(await attempt(await token(ana.id, { issuer: "https://elsewhere.supabase.co/auth/v1" }))).toBe("denied");
    expect(await attempt(await token(ana.id, { aud: "anon" }))).toBe("denied");
    expect(await attempt(ana.token)).toBe("synced");
  });

  it("refuses people who aren't members, and unknown or malformed projects", async () => {
    const s = await server();
    const ana = await createUser("ana");
    const eve = await createUser("eve");
    const project = await createProject(ana);
    expect(await outcome(join(s, project, eve.token).provider)).toBe("denied");
    expect(await outcome(join(s, randomUUID(), ana.token).provider)).toBe("denied");
    expect(await outcome(join(s, "../etc", ana.token).provider)).toBe("denied");
  });

  it("gives viewers a read-only connection", async () => {
    const s = await server();
    const ana = await createUser("ana");
    const vic = await createUser("vic");
    const project = await createProject(ana, [[vic, "viewer"]]);
    const a = join(s, project, ana.token);
    const v = join(s, project, vic.token);
    await Promise.all([synced(a.provider), synced(v.provider)]);
    expect(v.provider.authorizedScope).toBe("readonly");
    expect(a.provider.authorizedScope).toBe("read-write");

    // Viewers see edits...
    tracks(a.doc).set("t1", new Y.Map([["name", "Keys"]]) as Y.Map<unknown>);
    await until(() => tracks(v.doc).has("t1"));

    // ...but theirs go nowhere.
    v.doc.getMap("meta").set("name", "Vandalized");
    await sleep(300);
    expect(a.doc.getMap("meta").has("name")).toBe(false);
    expect(s.app.server.hocuspocus.documents.get(project)!.getMap("meta").has("name")).toBe(false);
  });

  it("applies removals and role changes to open connections", async () => {
    const s = await server();
    const ana = await createUser("ana");
    const ben = await createUser("ben");
    const cam = await createUser("cam");
    const project = await createProject(ana, [
      [ben, "editor"],
      [cam, "editor"],
    ]);
    const a = join(s, project, ana.token);
    const b = join(s, project, ben.token);
    const c = join(s, project, cam.token);
    await Promise.all([synced(a.provider), synced(b.provider), synced(c.provider)]);

    // Ben is removed: he is disconnected and refused when he reconnects.
    let refused = false;
    b.provider.on("authenticationFailed", () => {
      refused = true;
    });
    await setRole(project, ben, null);
    await s.app.recheckAccess();
    await until(() => refused);
    tracks(b.doc).set("t9", new Y.Map() as Y.Map<unknown>);
    await sleep(300);
    expect(tracks(a.doc).has("t9")).toBe(false);

    // Cam becomes a viewer: reconnected read-only, so edits stop applying.
    await setRole(project, cam, "viewer");
    await s.app.recheckAccess();
    await until(() => c.provider.authorizedScope === "readonly" && c.provider.isSynced);
    c.doc.getMap("meta").set("name", "After downgrade");
    await sleep(300);
    expect(a.doc.getMap("meta").has("name")).toBe(false);

    // And back to editor: reconnected read-write, and edits flow again.
    await setRole(project, cam, "editor");
    await s.app.recheckAccess();
    await until(() => c.provider.authorizedScope === "read-write");
    c.doc.getMap("meta").set("tempo", 128);
    await until(() => a.doc.getMap("meta").get("tempo") === 128);
  });
});
