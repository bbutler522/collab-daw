import { describe, expect, it } from "vitest";
import * as Y from "yjs";
import { addTrack, createProjectDoc, createUndoManager, setDocReadOnly } from "./doc";
import { cleanAuthor } from "./noteOps";
import {
  type NoteTarget,
  loadNotes,
  notesJSON,
  onlyNotesChanged,
  sendNote,
  sortedChat,
  sortedComments,
  sortedReplies,
  unreadChat,
} from "./notes";

const ann = cleanAuthor("ann", "Ann", "#ff0000");
const bob = cleanAuthor("bob", "Bob", "#00ff00");
const id = (n: number) => `id-${String(n).padStart(8, "0")}`;

describe("comments and chat", () => {
  it("writes locally, outside undo, and round-trips through a saved file", () => {
    const doc = createProjectDoc();
    const undo = createUndoManager(doc);
    const target: NoteTarget = { doc, readOnly: false, author: ann };
    expect(sendNote(target, { op: "comment", id: id(2), tick: 3840, trackId: null, text: "Later" })).toBe(true);
    expect(sendNote(target, { op: "comment", id: id(1), tick: 960, trackId: null, text: "Earlier" })).toBe(true);
    expect(sendNote({ ...target, author: bob }, { op: "reply", commentId: id(1), id: id(3), text: "Ok" })).toBe(true);
    expect(sendNote(target, { op: "chat", id: id(4), text: "hi" })).toBe(true);
    expect(sendNote({ ...target, author: bob }, { op: "delete", commentId: id(1) })).toBe(false);
    expect(undo.undoStack.length).toBe(0);

    const json = notesJSON(doc);
    expect(sortedComments(json).map(([, c]) => c.text)).toEqual(["Earlier", "Later"]);
    expect(sortedReplies(json.comments[id(1)]).map(([, r]) => r.author.name)).toEqual(["Bob"]);
    const copy = new Y.Doc();
    loadNotes(copy, JSON.parse(JSON.stringify(json)));
    expect(notesJSON(copy)).toEqual(json);
    // Replies stay editable maps after loading.
    expect(sendNote({ doc: copy, readOnly: false, author: bob }, { op: "edit", commentId: id(1), replyId: id(3), text: "Done" })).toBe(true);
    expect(sortedChat(notesJSON(copy)).map(([, m]) => m.text)).toEqual(["hi"]);
  });

  it("sends a viewer's edits to the server instead", () => {
    const doc = createProjectDoc();
    setDocReadOnly(doc, true);
    const sent: unknown[] = [];
    const target: NoteTarget = { doc, readOnly: true, author: bob, send: (op) => sent.push(op) };
    expect(sendNote(target, { op: "chat", id: id(1), text: "hello" })).toBe(true);
    expect(sent).toEqual([{ op: "chat", id: id(1), text: "hello" }]);
    expect(notesJSON(doc).chat).toEqual({});
    expect(sendNote({ ...target, send: undefined }, { op: "chat", id: id(2), text: "x" })).toBe(false);
  });

  it("tells note-only transactions apart and counts unread chat", () => {
    const doc = createProjectDoc();
    const seen: boolean[] = [];
    doc.on("afterTransaction", (tr: Y.Transaction) => seen.push(onlyNotesChanged(doc, tr)));
    const target: NoteTarget = { doc, readOnly: false, author: ann };
    sendNote(target, { op: "comment", id: id(1), tick: 0, trackId: null, text: "a" });
    sendNote({ ...target, author: bob }, { op: "reply", commentId: id(1), id: id(2), text: "b" });
    addTrack(doc, { name: "T" });
    expect(seen).toEqual([true, true, false]);

    doc.transact(() => {
      doc.getMap("chat").set(id(3), { author: bob, text: "new", createdAt: 200 });
      doc.getMap("chat").set(id(4), { author: ann, text: "mine", createdAt: 300 });
      doc.getMap("chat").set(id(5), { author: bob, text: "old", createdAt: 50 });
    });
    expect(unreadChat(notesJSON(doc), 100, "ann")).toBe(1);
  });
});
