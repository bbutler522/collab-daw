import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import type { HocuspocusProvider } from "@hocuspocus/provider";
import { afterAll, afterEach, describe, expect, it } from "vitest";
import * as Y from "yjs";
import { applyNoteOp, cleanAuthor, parseNoteOp } from "../src/noteOps.js";
import { admin, connect, createProject, createUser, startServer, synced, until } from "./helpers.js";

const cleanup: Array<() => unknown> = [];
afterEach(async () => {
  while (cleanup.length) await cleanup.pop()!();
});
afterAll(() => admin.end());

const ID = (n: number) => `id-${String(n).padStart(8, "0")}`;

describe("note edits", () => {
  it("is the same file as the app's", () => {
    const read = (p: string) => readFileSync(fileURLToPath(new URL(p, import.meta.url)), "utf8");
    expect(read("../src/noteOps.ts")).toBe(read("../../apps/desktop/src/project/noteOps.ts"));
  });

  it("checks messages and lets only authors change their words", () => {
    expect(parseNoteOp({ op: "comment", id: "short", tick: 0, trackId: null, text: "hi" })).toBeNull();
    expect(parseNoteOp({ op: "comment", id: ID(1), tick: -4, trackId: null, text: "  " })).toBeNull();
    expect(parseNoteOp({ op: "chat", id: ID(1), text: "x".repeat(2001) })).toBeNull();
    expect(parseNoteOp({ op: "nope" })).toBeNull();

    const doc = new Y.Doc();
    const ann = cleanAuthor("ann", "Ann\u0007", "#ff0000");
    const bob = cleanAuthor("bob", "", "red");
    expect(ann.name).toBe("Ann");
    expect(bob).toEqual({ id: "bob", name: "Someone", color: "#94a3b8" });
    const op = (v: object) => parseNoteOp(v)!;
    expect(applyNoteOp(doc, op({ op: "comment", id: ID(1), tick: 960.4, trackId: null, text: "Too loud" }), ann, 1)).toBe(true);
    expect(applyNoteOp(doc, op({ op: "comment", id: ID(1), tick: 0, trackId: null, text: "again" }), bob, 2)).toBe(false);
    expect(applyNoteOp(doc, op({ op: "reply", commentId: ID(1), id: ID(2), text: "Fixed" }), bob, 3)).toBe(true);
    expect(applyNoteOp(doc, op({ op: "edit", commentId: ID(1), text: "Way too loud" }), bob, 4)).toBe(false);
    expect(applyNoteOp(doc, op({ op: "edit", commentId: ID(1), text: "Way too loud" }), ann, 4)).toBe(true);
    expect(applyNoteOp(doc, op({ op: "delete", commentId: ID(1), replyId: ID(2) }), ann, 5)).toBe(false);
    expect(applyNoteOp(doc, op({ op: "resolve", commentId: ID(1), resolved: true }), bob, 6)).toBe(true);
    const c = doc.getMap("comments").toJSON()[ID(1)];
    expect(c).toMatchObject({ tick: 960, text: "Way too loud", resolved: true, editedAt: 4, author: ann });
    expect(c.replies[ID(2)]).toMatchObject({ text: "Fixed", author: bob, createdAt: 3 });

    expect(applyNoteOp(doc, op({ op: "chat", id: ID(3), text: "hello\nthere" }), bob, 7)).toBe(true);
    expect(applyNoteOp(doc, op({ op: "unsend", id: ID(3) }), ann, 8)).toBe(false);
    expect(applyNoteOp(doc, op({ op: "unsend", id: ID(3) }), bob, 8)).toBe(true);
    expect(doc.getMap("chat").size).toBe(0);
  });
});

describe("viewers' comments", () => {
  it("are applied by the server under the viewer's own id", async () => {
    const s = await startServer();
    cleanup.push(() => s.stop());
    const [owner, viewer] = [await createUser("owner"), await createUser("viewer")];
    const project = await createProject(owner, [[viewer, "viewer"]]);
    const a = connect(s.app, project, owner.token);
    const v = connect(s.app, project, viewer.token);
    cleanup.push(() => a.provider.destroy(), () => v.provider.destroy());
    await Promise.all([synced(a.provider), synced(v.provider)]);
    const refused: unknown[] = [];
    v.provider.on("stateless", ({ payload }: { payload: string }) => {
      const m = JSON.parse(payload);
      if (m.notes === "refused") refused.push(m);
    });
    const send = (notes: object) =>
      (v.provider as HocuspocusProvider).sendStateless(JSON.stringify({ notes, name: "Vic", color: "#22c55e" }));

    // A direct edit from a viewer is dropped; a note message isn't.
    v.doc.getMap("tracks").set("sneaky", new Y.Map());
    send({ op: "comment", id: ID(10), tick: 3840, trackId: null, text: "Love this part", author: { id: owner.id } });
    send({ op: "chat", id: ID(11), text: "hi all" });
    await until(() => a.doc.getMap("chat").size === 1 && a.doc.getMap("comments").size === 1);
    const comment = a.doc.getMap("comments").toJSON()[ID(10)];
    expect(comment.author).toEqual({ id: viewer.id, name: "Vic", color: "#22c55e" });
    expect(comment.createdAt).toBeGreaterThan(0);
    expect(a.doc.getMap("tracks").has("sneaky")).toBe(false);
    // ...and it reaches the viewer too.
    await until(() => v.doc.getMap("chat").size === 1);

    // The owner's comment can't be deleted by the viewer, but can be resolved.
    applyNoteOp(a.doc, parseNoteOp({ op: "comment", id: ID(12), tick: 0, trackId: null, text: "Mine" })!, cleanAuthor(owner.id, "O", "#000000"), 1);
    await until(() => v.doc.getMap("comments").size === 2);
    send({ op: "delete", commentId: ID(12) });
    send({ op: "resolve", commentId: ID(12), resolved: true });
    await until(() => (a.doc.getMap("comments").get(ID(12)) as Y.Map<unknown>).get("resolved") === true);
    expect(a.doc.getMap("comments").has(ID(12))).toBe(true);
    await until(() => refused.length === 1);
  });
});
