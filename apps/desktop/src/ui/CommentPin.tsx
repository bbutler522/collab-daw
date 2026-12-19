import type { Comment } from "../project/notes";

/** A comment's spot on the timeline: the author's color and initial. */
export function CommentPin(p: { comment: Comment; x: number; focused: boolean; onOpen(): void }) {
  const c = p.comment;
  const replies = Object.keys(c.replies ?? {}).length;
  return (
    <button
      className={`comment-pin${p.focused ? " focused" : ""}${c.resolved ? " resolved" : ""}`}
      style={{ left: p.x, ["--pin-color" as string]: c.author.color }}
      onPointerDown={(e) => e.stopPropagation()}
      onDoubleClick={(e) => e.stopPropagation()}
      onClick={(e) => {
        e.stopPropagation();
        p.onOpen();
      }}
      title={`${c.author.name}: ${c.text}${replies ? ` (${replies} repl${replies === 1 ? "y" : "ies"})` : ""}`}
      aria-label={`Comment by ${c.author.name}`}
    >
      {(c.author.name.trim()[0] ?? "?").toUpperCase()}
      {replies > 0 && <span className="pin-count">{replies}</span>}
    </button>
  );
}
