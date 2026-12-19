// Comments and chat: the edits people make, as messages.
//
// The same file is apps/desktop/src/project/noteOps.ts and
// server/src/noteOps.ts (a server test checks they match), because the edits arrive two ways: owners and editors
// apply them to their own document, while viewers, whose connection is
// read-only, send them to the server, which checks them and applies them
// for them. Either way the same rules hold, the author comes from who sent
// the edit (never from the message), and only an author can change or
// delete what they wrote. Anyone in the project can resolve a comment.
//
// Layout in the project document (outside undo and versions):
//   comments: Y.Map<id, Y.Map>  { tick, trackId, author, text, createdAt,
//                                 resolved, editedAt?, replies: Y.Map<id,
//                                 Y.Map { author, text, createdAt, editedAt? }> }
//   chat: Y.Map<id, ChatMessage>

import * as Y from "yjs";

export interface NoteAuthor {
  /** The account's user id (or this machine's id in a local project). */
  id: string;
  name: string;
  color: string;
}

export type NoteOp =
  | { op: "comment"; id: string; tick: number; trackId: string | null; text: string }
  | { op: "reply"; commentId: string; id: string; text: string }
  | { op: "resolve"; commentId: string; resolved: boolean }
  | { op: "edit"; commentId: string; replyId?: string; text: string }
  | { op: "delete"; commentId: string; replyId?: string }
  | { op: "chat"; id: string; text: string }
  | { op: "unsend"; id: string };

export const MAX_NOTE_TEXT = 2000;
const ID = /^[A-Za-z0-9_-]{8,64}$/;
const COLOR = /^#[0-9a-fA-F]{6}$/;

const commentsOf = (doc: Y.Doc) => doc.getMap<Y.Map<unknown>>("comments");
const chatOf = (doc: Y.Doc) => doc.getMap<unknown>("chat");

const isId = (v: unknown): v is string => typeof v === "string" && ID.test(v);

function cleanText(v: unknown): string | null {
  if (typeof v !== "string") return null;
  // Keep newlines and tabs; drop other control characters.
  // eslint-disable-next-line no-control-regex
  const s = v.replace(/[\u0000-\u0008\u000b-\u001f\u007f]/g, "").trim();
  return s && s.length <= MAX_NOTE_TEXT ? s : null;
}

/** A display name and color fit to store. */
export function cleanAuthor(id: string, name: unknown, color: unknown): NoteAuthor {
  // eslint-disable-next-line no-control-regex
  const n = typeof name === "string" ? name.replace(/[\u0000-\u001f]/g, "").trim().slice(0, 64) : "";
  return { id, name: n || "Someone", color: typeof color === "string" && COLOR.test(color) ? color : "#94a3b8" };
}

/** Checks a message's shape; null if it isn't a well-formed edit. */
export function parseNoteOp(v: unknown): NoteOp | null {
  if (typeof v !== "object" || v === null) return null;
  const m = v as Record<string, unknown>;
  switch (m.op) {
    case "comment": {
      const text = cleanText(m.text);
      const tick = typeof m.tick === "number" && Number.isFinite(m.tick) ? Math.max(0, Math.round(m.tick)) : null;
      const trackId = m.trackId === null || isId(m.trackId) ? (m.trackId as string | null) : undefined;
      if (!isId(m.id) || text === null || tick === null || trackId === undefined) return null;
      return { op: "comment", id: m.id, tick, trackId, text };
    }
    case "reply": {
      const text = cleanText(m.text);
      if (!isId(m.commentId) || !isId(m.id) || text === null) return null;
      return { op: "reply", commentId: m.commentId, id: m.id, text };
    }
    case "resolve":
      if (!isId(m.commentId) || typeof m.resolved !== "boolean") return null;
      return { op: "resolve", commentId: m.commentId, resolved: m.resolved };
    case "edit": {
      const text = cleanText(m.text);
      if (!isId(m.commentId) || (m.replyId !== undefined && !isId(m.replyId)) || text === null) return null;
      return { op: "edit", commentId: m.commentId, ...(m.replyId ? { replyId: m.replyId as string } : {}), text };
    }
    case "delete":
      if (!isId(m.commentId) || (m.replyId !== undefined && !isId(m.replyId))) return null;
      return { op: "delete", commentId: m.commentId, ...(m.replyId ? { replyId: m.replyId as string } : {}) };
    case "chat": {
      const text = cleanText(m.text);
      if (!isId(m.id) || text === null) return null;
      return { op: "chat", id: m.id, text };
    }
    case "unsend":
      return isId(m.id) ? { op: "unsend", id: m.id } : null;
    default:
      return null;
  }
}

const authorId = (m: Y.Map<unknown> | undefined) => (m?.get("author") as NoteAuthor | undefined)?.id;

/**
 * Applies an edit by `author` at time `now` (ms). Returns false if it was
 * refused: someone else's text, or a comment or id that doesn't fit.
 * Call inside a transaction.
 */
export function applyNoteOp(doc: Y.Doc, op: NoteOp, author: NoteAuthor, now: number): boolean {
  const comments = commentsOf(doc);
  switch (op.op) {
    case "comment": {
      if (comments.has(op.id)) return false;
      const c = new Y.Map<unknown>();
      c.set("tick", op.tick);
      c.set("trackId", op.trackId);
      c.set("author", author);
      c.set("text", op.text);
      c.set("createdAt", now);
      c.set("resolved", false);
      c.set("replies", new Y.Map());
      comments.set(op.id, c);
      return true;
    }
    case "reply": {
      const replies = comments.get(op.commentId)?.get("replies");
      if (!(replies instanceof Y.Map) || replies.has(op.id)) return false;
      const r = new Y.Map<unknown>();
      r.set("author", author);
      r.set("text", op.text);
      r.set("createdAt", now);
      replies.set(op.id, r);
      return true;
    }
    case "resolve": {
      const c = comments.get(op.commentId);
      if (!c) return false;
      if (c.get("resolved") !== op.resolved) c.set("resolved", op.resolved);
      return true;
    }
    case "edit":
    case "delete": {
      const c = comments.get(op.commentId);
      if (!c) return false;
      const replies = c.get("replies") as Y.Map<Y.Map<unknown>> | undefined;
      const target = op.replyId ? replies?.get(op.replyId) : c;
      if (!target || authorId(target) !== author.id) return false;
      if (op.op === "delete") {
        if (op.replyId) replies!.delete(op.replyId);
        else comments.delete(op.commentId);
      } else {
        target.set("text", op.text);
        target.set("editedAt", now);
      }
      return true;
    }
    case "chat": {
      const chat = chatOf(doc);
      if (chat.has(op.id)) return false;
      chat.set(op.id, { author, text: op.text, createdAt: now });
      return true;
    }
    case "unsend": {
      const chat = chatOf(doc);
      const msg = chat.get(op.id) as { author?: NoteAuthor } | undefined;
      if (!msg || msg.author?.id !== author.id) return false;
      chat.delete(op.id);
      return true;
    }
  }
}
