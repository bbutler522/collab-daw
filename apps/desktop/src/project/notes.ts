// Comments on the timeline and the project chat, as the UI reads them.
// The edits themselves are in noteOps.ts.

import * as Y from "yjs";
import { type NoteAuthor, type NoteOp, applyNoteOp } from "./noteOps";
import type { Id } from "./types";

export type { NoteAuthor, NoteOp } from "./noteOps";

export interface CommentReply {
  author: NoteAuthor;
  text: string;
  createdAt: number;
  editedAt?: number;
}

export interface Comment extends CommentReply {
  tick: number;
  /** null: about the whole song at that point, not one track. */
  trackId: Id | null;
  resolved: boolean;
  replies: Record<Id, CommentReply>;
}

export interface ChatMessage {
  author: NoteAuthor;
  text: string;
  createdAt: number;
}

export interface NotesJSON {
  comments: Record<Id, Comment>;
  chat: Record<Id, ChatMessage>;
}

const comments = (doc: Y.Doc) => doc.getMap<Y.Map<unknown>>("comments");
const chat = (doc: Y.Doc) => doc.getMap<ChatMessage>("chat");

export function notesJSON(doc: Y.Doc): NotesJSON {
  return {
    comments: comments(doc).toJSON() as Record<Id, Comment>,
    chat: chat(doc).toJSON() as Record<Id, ChatMessage>,
  };
}

/** Fills a fresh document's notes from a saved file. */
export function loadNotes(doc: Y.Doc, saved: Partial<NotesJSON> | undefined) {
  if (!saved) return;
  doc.transact(() => {
    for (const [id, c] of Object.entries(saved.comments ?? {})) {
      const m = new Y.Map<unknown>();
      for (const [k, v] of Object.entries(c)) {
        if (k === "replies") continue;
        m.set(k, v);
      }
      const replies = new Y.Map<unknown>();
      for (const [rid, r] of Object.entries(c.replies ?? {})) {
        const rm = new Y.Map<unknown>();
        for (const [k, v] of Object.entries(r)) rm.set(k, v);
        replies.set(rid, rm);
      }
      m.set("replies", replies);
      comments(doc).set(id, m);
    }
    for (const [id, msg] of Object.entries(saved.chat ?? {})) chat(doc).set(id, msg);
  });
}

/** True when a transaction only touched comments or chat (nothing the engine plays). */
export function onlyNotesChanged(doc: Y.Doc, tr: Y.Transaction): boolean {
  // biome-ignore lint/suspicious/noExplicitAny: Yjs types are invariant in their event type
  const notes = new Set<any>([comments(doc), chat(doc)]);
  if (tr.changed.size === 0) return false;
  for (const type of tr.changed.keys()) {
    // biome-ignore lint/suspicious/noExplicitAny: walking up to the root type
    let root: any = type;
    while (root._item?.parent instanceof Y.AbstractType) root = root._item.parent;
    if (!notes.has(root)) return false;
  }
  return true;
}

export type CommentEntry = [Id, Comment];

/** Comments in timeline order (then oldest first). */
export function sortedComments(notes: NotesJSON): CommentEntry[] {
  return Object.entries(notes.comments).sort(
    ([a, ca], [b, cb]) => ca.tick - cb.tick || ca.createdAt - cb.createdAt || a.localeCompare(b),
  );
}

export const sortedReplies = (c: Comment): [Id, CommentReply][] =>
  Object.entries(c.replies ?? {}).sort(([a, ra], [b, rb]) => ra.createdAt - rb.createdAt || a.localeCompare(b));

export const sortedChat = (notes: NotesJSON): [Id, ChatMessage][] =>
  Object.entries(notes.chat).sort(([a, ma], [b, mb]) => ma.createdAt - mb.createdAt || a.localeCompare(b));

/** Chat messages from others since `seenAt`. */
export const unreadChat = (notes: NotesJSON, seenAt: number, me: string) =>
  Object.values(notes.chat).filter((m) => m.createdAt > seenAt && m.author.id !== me).length;

/** An id the server accepts (see noteOps' ID pattern). */
export const noteId = (): Id => crypto.randomUUID();

/**
 * Where edits go: straight into the document when we may write it, or to
 * the sync server to apply for us when we're a viewer.
 */
export interface NoteTarget {
  doc: Y.Doc;
  readOnly: boolean;
  author: NoteAuthor;
  /** Sends an edit to the server (only in a shared project). */
  send?(op: NoteOp, author: NoteAuthor): void;
}

/** Applies or sends an edit. Returns false if it can't be made here. */
export function sendNote(target: NoteTarget, op: NoteOp): boolean {
  if (!target.readOnly) {
    let ok = false;
    // Not LOCAL_ORIGIN: comments and chat aren't undone with Ctrl+Z.
    target.doc.transact(() => {
      ok = applyNoteOp(target.doc, op, target.author, Date.now());
    });
    return ok;
  }
  if (!target.send) return false;
  target.send(op, target.author);
  return true;
}

/** "Today 14:05", "Mar 3 09:12". */
export function formatWhen(ms: number, now = Date.now()): string {
  const d = new Date(ms);
  const time = d.toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit" });
  const today = new Date(now);
  if (d.toDateString() === today.toDateString()) return time;
  return `${d.toLocaleDateString(undefined, { month: "short", day: "numeric" })} ${time}`;
}
