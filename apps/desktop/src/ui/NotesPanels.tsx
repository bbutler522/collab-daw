// Comments on the timeline and the project chat (bottom panel tabs).

import { useEffect, useLayoutEffect, useRef, useState } from "react";
import {
  type ChatMessage,
  type Comment,
  type NoteTarget,
  type NotesJSON,
  formatWhen,
  noteId,
  sendNote,
  sortedChat,
  sortedComments,
  sortedReplies,
} from "../project/notes";
import type { NoteAuthor } from "../project/noteOps";
import type { TempoMap } from "../project/tempo";
import type { Id, ProjectJSON } from "../project/types";

/** Where a new comment goes, picked with C or the + Comment button. */
export interface CommentDraft {
  tick: number;
  trackId: Id | null;
}

function Author({ a, when, edited }: { a: NoteAuthor; when: number; edited?: number }) {
  return (
    <span className="note-author">
      <span className="dot" style={{ background: a.color }} />
      <b>{a.name}</b>
      <span className="muted">
        {formatWhen(when)}
        {edited ? " · edited" : ""}
      </span>
    </span>
  );
}

/** A textarea that sends on Enter (Shift+Enter for a new line). */
function Composer(props: {
  placeholder: string;
  submitLabel: string;
  initial?: string;
  autoFocus?: boolean;
  onSubmit(text: string): boolean;
  onCancel?(): void;
}) {
  const [text, setText] = useState(props.initial ?? "");
  const submit = () => {
    if (text.trim() && props.onSubmit(text)) setText("");
  };
  return (
    <div className="note-composer">
      <textarea
        value={text}
        placeholder={props.placeholder}
        rows={Math.min(5, Math.max(1, text.split("\n").length))}
        maxLength={2000}
        autoFocus={props.autoFocus}
        onChange={(e) => setText(e.target.value)}
        onKeyDown={(e) => {
          e.stopPropagation();
          if (e.key === "Enter" && !e.shiftKey) {
            e.preventDefault();
            submit();
          } else if (e.key === "Escape") {
            props.onCancel?.();
          }
        }}
      />
      <button className="primary" onClick={submit} disabled={!text.trim()}>
        {props.submitLabel}
      </button>
      {props.onCancel && <button onClick={props.onCancel}>Cancel</button>}
    </div>
  );
}

interface CommentsProps {
  notes: NotesJSON;
  project: ProjectJSON;
  tempo: TempoMap;
  target: NoteTarget;
  /** False when comments can't be sent here (a viewer with no connection). */
  canComment: boolean;
  draft: CommentDraft | null;
  onDraft(d: CommentDraft | null): void;
  /** The comment to show (a pin was clicked). */
  focused: Id | null;
  onFocus(id: Id | null): void;
  onSeekTick(tick: number): void;
  onMessage(text: string): void;
}

export function CommentsPanel(p: CommentsProps) {
  const [showResolved, setShowResolved] = useState(false);
  const [editing, setEditing] = useState<string | null>(null);
  const listRef = useRef<HTMLDivElement>(null);
  const me = p.target.author.id;
  const all = sortedComments(p.notes);
  const open = all.filter(([, c]) => !c.resolved).length;
  const shown = all.filter(([id, c]) => showResolved || !c.resolved || id === p.focused);

  useLayoutEffect(() => {
    if (!p.focused) return;
    listRef.current?.querySelector(`[data-comment="${p.focused}"]`)?.scrollIntoView({ block: "nearest" });
  }, [p.focused]);

  const send = (op: Parameters<typeof sendNote>[1]) => {
    const ok = sendNote(p.target, op);
    if (!ok) p.onMessage("That couldn't be saved here.");
    return ok;
  };

  const where = (c: { tick: number; trackId: Id | null }) =>
    `${p.tempo.formatBarsBeats(c.tick)}${c.trackId ? ` · ${p.project.tracks[c.trackId]?.name ?? "deleted track"}` : ""}`;

  function renderComment(id: Id, c: Comment) {
    return (
      <div
        key={id}
        data-comment={id}
        className={`comment-card${c.resolved ? " resolved" : ""}${p.focused === id ? " focused" : ""}`}
        onClick={() => p.onFocus(id)}
      >
        <div className="comment-head">
          <Author a={c.author} when={c.createdAt} edited={c.editedAt} />
          <button className="link" onClick={() => p.onSeekTick(c.tick)} title="Jump there">
            {where(c)}
          </button>
          <span className="bottom-spacer" />
          {p.canComment && (
            <button
              className="small"
              onClick={(e) => {
                e.stopPropagation();
                send({ op: "resolve", commentId: id, resolved: !c.resolved });
              }}
            >
              {c.resolved ? "Reopen" : "Resolve"}
            </button>
          )}
          {c.author.id === me && p.canComment && (
            <>
              <button className="small" onClick={() => setEditing(id)}>
                Edit
              </button>
              <button className="small" onClick={() => send({ op: "delete", commentId: id })}>
                Delete
              </button>
            </>
          )}
        </div>
        {editing === id ? (
          <Composer
            placeholder="Comment"
            submitLabel="Save"
            initial={c.text}
            autoFocus
            onSubmit={(text) => {
              setEditing(null);
              return send({ op: "edit", commentId: id, text });
            }}
            onCancel={() => setEditing(null)}
          />
        ) : (
          <div className="note-text">{c.text}</div>
        )}
        {sortedReplies(c).map(([rid, r]) => (
          <div key={rid} className="comment-reply">
            <div className="comment-head">
              <Author a={r.author} when={r.createdAt} edited={r.editedAt} />
              {r.author.id === me && p.canComment && (
                <>
                  <button className="link" onClick={() => setEditing(`${id}/${rid}`)}>
                    Edit
                  </button>
                  <button className="link" onClick={() => send({ op: "delete", commentId: id, replyId: rid })}>
                    Delete
                  </button>
                </>
              )}
            </div>
            {editing === `${id}/${rid}` ? (
              <Composer
                placeholder="Reply"
                submitLabel="Save"
                initial={r.text}
                autoFocus
                onSubmit={(text) => {
                  setEditing(null);
                  return send({ op: "edit", commentId: id, replyId: rid, text });
                }}
                onCancel={() => setEditing(null)}
              />
            ) : (
              <div className="note-text">{r.text}</div>
            )}
          </div>
        ))}
        {p.canComment && p.focused === id && (
          <Composer
            placeholder="Reply…"
            submitLabel="Reply"
            onSubmit={(text) => send({ op: "reply", commentId: id, id: noteId(), text })}
          />
        )}
      </div>
    );
  }

  return (
    <div className="notes-panel">
      <div className="notes-bar">
        <span>
          <b>{open}</b> open comment{open === 1 ? "" : "s"}
        </span>
        <label className="check">
          <input type="checkbox" checked={showResolved} onChange={(e) => setShowResolved(e.target.checked)} />
          Show resolved
        </label>
        <span className="bottom-spacer" />
        {!p.draft && p.canComment && (
          <span className="muted">Press C to comment at the playhead, on the selected track.</span>
        )}
      </div>
      {p.draft && (
        <div className="comment-card draft">
          <div className="comment-head">
            <span>New comment at</span>
            <b>{p.tempo.formatBarsBeats(p.draft.tick)}</b>
            <select
              value={p.draft.trackId ?? ""}
              onChange={(e) => p.onDraft({ ...p.draft!, trackId: e.target.value || null })}
              aria-label="Comment on"
            >
              <option value="">Whole song</option>
              {Object.entries(p.project.tracks)
                .sort(([, a], [, b]) => a.order - b.order)
                .map(([tid, t]) => (
                  <option key={tid} value={tid}>
                    {t.name}
                  </option>
                ))}
            </select>
          </div>
          <Composer
            placeholder="What should change here?"
            submitLabel="Comment"
            autoFocus
            onSubmit={(text) => {
              const id = noteId();
              const ok = send({ op: "comment", id, tick: p.draft!.tick, trackId: p.draft!.trackId, text });
              if (ok) {
                p.onDraft(null);
                p.onFocus(id);
              }
              return ok;
            }}
            onCancel={() => p.onDraft(null)}
          />
        </div>
      )}
      <div className="notes-list" ref={listRef}>
        {shown.length === 0 && !p.draft && (
          <div className="empty-hint">
            {all.length === 0
              ? "No comments yet. Leave one on a spot in the song with C; everyone in the project sees it."
              : "Everything's resolved."}
          </div>
        )}
        {shown.map(([id, c]) => renderComment(id, c))}
      </div>
    </div>
  );
}

interface ChatProps {
  notes: NotesJSON;
  target: NoteTarget;
  canChat: boolean;
  onMessage(text: string): void;
}

export function ChatPanel(p: ChatProps) {
  const listRef = useRef<HTMLDivElement>(null);
  const messages = sortedChat(p.notes);
  const me = p.target.author.id;
  // Keep the newest message in view.
  useEffect(() => {
    const el = listRef.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [messages.length]);

  let prev: ChatMessage | null = null;
  return (
    <div className="notes-panel chat">
      <div className="notes-list" ref={listRef}>
        {messages.length === 0 && (
          <div className="empty-hint">
            Chat with everyone in this project. Messages are saved with the project, so people who join later see them.
          </div>
        )}
        {messages.map(([id, m]) => {
          // Consecutive messages from one person within 5 minutes share a header.
          const grouped = prev && prev.author.id === m.author.id && m.createdAt - prev.createdAt < 5 * 60_000;
          prev = m;
          return (
            <div key={id} className={`chat-msg${grouped ? " grouped" : ""}${m.author.id === me ? " mine" : ""}`}>
              {!grouped && <Author a={m.author} when={m.createdAt} />}
              <div className="note-text">
                {m.text}
                {m.author.id === me && p.canChat && (
                  <button
                    className="small link unsend"
                    onClick={() => sendNote(p.target, { op: "unsend", id })}
                    title="Delete this message for everyone"
                  >
                    Unsend
                  </button>
                )}
              </div>
            </div>
          );
        })}
      </div>
      {p.canChat ? (
        <Composer
          placeholder="Message everyone in the project"
          submitLabel="Send"
          onSubmit={(text) => {
            const ok = sendNote(p.target, { op: "chat", id: noteId(), text });
            if (!ok) p.onMessage("That message couldn't be sent.");
            return ok;
          }}
        />
      ) : (
        <div className="muted notes-offline">Reconnect to the project to chat.</div>
      )}
    </div>
  );
}
