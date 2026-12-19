// Comments and chat from viewers.
//
// A viewer's connection is read-only: the server drops their document
// updates. Comments and chat are the one thing they may add, so they send
// those edits as stateless messages instead and the server applies them to
// the document, under the viewer's own user id. Owners and editors can
// send them this way too, though they usually write them directly.
//
// Message (JSON): { notes: <NoteOp>, name, color }. Reply on refusal:
// { notes: "refused", op }.

import type { Connection, Document } from "@hocuspocus/server";
import { applyNoteOp, cleanAuthor, parseNoteOp } from "./noteOps.js";

/** Bigger than any edit (2,000 characters plus the envelope). */
const MAX_NOTE_BYTES = 16 * 1024;

interface NoteContext {
  user: { id: string };
}

/** Handles a stateless message; returns false if it isn't a notes message. */
export function handleNote(document: Document, conn: Connection<NoteContext>, payload: string): boolean {
  if (payload.length > MAX_NOTE_BYTES || !payload.includes('"notes"')) return false;
  let msg: { notes?: unknown; name?: unknown; color?: unknown };
  try {
    msg = JSON.parse(payload);
  } catch {
    return false;
  }
  if (typeof msg !== "object" || msg === null || !("notes" in msg)) return false;
  const userId = conn.context?.user?.id;
  if (!userId) return true;
  const op = parseNoteOp(msg.notes);
  let ok = false;
  if (op) {
    const author = cleanAuthor(userId, msg.name, msg.color);
    document.transact(() => {
      ok = applyNoteOp(document, op, author, Date.now());
    });
  }
  if (!ok) conn.sendStateless(JSON.stringify({ notes: "refused", op: op?.op ?? null }));
  return true;
}
