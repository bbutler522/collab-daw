import { useRef, useState } from "react";
import type * as Y from "yjs";
import { removeMarker, setLoopRange, updateMarker } from "../project/doc";
import { sectionAround, sortedMarkers, validLoop } from "../project/markers";
import type { TempoMap } from "../project/tempo";
import type { Id, LoopRange, ProjectJSON } from "../project/types";
import { type View, pxToTick, snap, tickToPx } from "./geometry";

export const MARKER_BAR_HEIGHT = 22;
const EDGE_PX = 6;
const DRAG_PX = 3;

interface Props {
  doc: Y.Doc;
  project: ProjectJSON;
  view: View;
  tempo: TempoMap;
  grid: number;
  snapEnabled: boolean;
  width: number;
  looping: boolean;
  onSeekTick(tick: number): void;
  readOnly: boolean;
  /** Comment pins for the whole song. */
  children?: React.ReactNode;
}

type Drag =
  | { kind: "marker"; id: Id; x0: number; orig: number; tick: number; moved: boolean }
  | {
      kind: "loop";
      mode: "new" | "move" | "start" | "end";
      x0: number;
      anchor: number;
      orig: LoopRange;
      range: LoopRange;
      moved: boolean;
    };

/**
 * The strip above the ruler: markers (click to jump, drag to move,
 * double-click to rename) and the shared loop range (drag to set, move or
 * resize; double-click to loop the section between markers).
 */
export function MarkerBar(p: Props) {
  const barRef = useRef<HTMLDivElement>(null);
  const [drag, setDragState] = useState<Drag | null>(null);
  const dragRef = useRef<Drag | null>(null);
  const [editing, setEditingState] = useState<Id | null>(null);
  // Enter, Escape and blur can all end an edit; only the first one counts.
  const editingRef = useRef<Id | null>(null);
  const setEditing = (id: Id | null) => {
    editingRef.current = id;
    setEditingState(id);
  };
  const setDrag = (d: Drag | null) => {
    dragRef.current = d;
    setDragState(d);
  };

  const tickAt = (clientX: number, alt: boolean) => {
    const left = barRef.current?.getBoundingClientRect().left ?? 0;
    return Math.max(0, snap(pxToTick(p.view, clientX - left), p.grid, p.snapEnabled && !alt));
  };

  function track(d: Drag) {
    setDrag(d);
    const move = (e: PointerEvent) => {
      const cur = dragRef.current;
      if (!cur) return;
      const moved = cur.moved || Math.abs(e.clientX - cur.x0) > DRAG_PX;
      const dTicks = snap(pxToTick(p.view, e.clientX - cur.x0), p.grid, p.snapEnabled && !e.altKey);
      if (cur.kind === "marker") {
        setDrag({ ...cur, moved, tick: Math.max(0, cur.orig + dTicks) });
        return;
      }
      const o = cur.orig;
      let range: LoopRange;
      if (cur.mode === "new") {
        const t = tickAt(e.clientX, e.altKey);
        range = { startTick: Math.min(cur.anchor, t), endTick: Math.max(cur.anchor, t) };
      } else if (cur.mode === "move") {
        const d = Math.max(-o.startTick, dTicks);
        range = { startTick: o.startTick + d, endTick: o.endTick + d };
      } else if (cur.mode === "start") {
        range = { startTick: Math.max(0, Math.min(o.startTick + dTicks, o.endTick - 1)), endTick: o.endTick };
      } else {
        range = { startTick: o.startTick, endTick: Math.max(o.startTick + 1, o.endTick + dTicks) };
      }
      setDrag({ ...cur, moved, range });
    };
    const up = () => {
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", up);
      window.removeEventListener("pointercancel", up);
      const cur = dragRef.current;
      setDrag(null);
      if (!cur) return;
      if (cur.kind === "marker") {
        if (!cur.moved) p.onSeekTick(cur.orig);
        else if (cur.tick !== cur.orig) updateMarker(p.doc, cur.id, { tick: cur.tick });
        return;
      }
      if (!cur.moved) return;
      const { startTick, endTick } = cur.range;
      if (endTick > startTick && (startTick !== cur.orig.startTick || endTick !== cur.orig.endTick)) {
        setLoopRange(p.doc, startTick, endTick);
      }
    };
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", up);
    window.addEventListener("pointercancel", up);
  }

  const loop = drag?.kind === "loop" && drag.moved ? drag.range : validLoop(p.project);

  function onBarDown(e: React.PointerEvent) {
    if (e.button !== 0 || p.readOnly) return;
    e.preventDefault();
    const t = tickAt(e.clientX, e.altKey);
    const empty = { startTick: t, endTick: t };
    track({ kind: "loop", mode: "new", x0: e.clientX, anchor: t, orig: empty, range: empty, moved: false });
  }

  function onLoopDown(e: React.PointerEvent, range: LoopRange) {
    if (e.button !== 0 || p.readOnly) return;
    e.stopPropagation();
    e.preventDefault();
    const rect = (e.currentTarget as HTMLElement).getBoundingClientRect();
    const mode =
      e.clientX - rect.left < EDGE_PX ? "start" : rect.right - e.clientX < EDGE_PX ? "end" : "move";
    track({ kind: "loop", mode, x0: e.clientX, anchor: 0, orig: range, range, moved: false });
  }

  function onMarkerDown(e: React.PointerEvent, id: Id, tick: number) {
    if (e.button !== 0) return;
    e.stopPropagation();
    e.preventDefault();
    if (p.readOnly) return p.onSeekTick(tick);
    track({ kind: "marker", id, x0: e.clientX, orig: tick, tick, moved: false });
  }

  function commitName(id: Id, name: string) {
    if (editingRef.current !== id) return;
    setEditing(null);
    const trimmed = name.trim();
    if (!trimmed) removeMarker(p.doc, id);
    else if (trimmed !== p.project.markers?.[id]?.name) updateMarker(p.doc, id, { name: trimmed });
  }

  return (
    <div
      ref={barRef}
      className="marker-bar"
      style={{ width: p.width, height: MARKER_BAR_HEIGHT }}
      onPointerDown={onBarDown}
      onDoubleClick={(e) => {
        if (p.readOnly || e.target !== e.currentTarget) return;
        const t = tickAt(e.clientX, true);
        const s = sectionAround(p.project, t, p.tempo.ticksPerBar());
        setLoopRange(p.doc, s.startTick, s.endTick);
      }}
      title={p.readOnly ? undefined : "Drag to set the loop range · double-click to loop this section"}
    >
      {loop && (
        <div
          className={`loop-band${p.looping ? " on" : ""}`}
          style={{
            left: tickToPx(p.view, loop.startTick),
            width: Math.max(2, tickToPx(p.view, loop.endTick - loop.startTick)),
          }}
          onPointerDown={(e) => onLoopDown(e, loop)}
          onDoubleClick={(e) => {
            e.stopPropagation();
            if (!p.readOnly) setLoopRange(p.doc, null);
          }}
          title={`Loop ${p.tempo.formatBarsBeats(loop.startTick)} – ${p.tempo.formatBarsBeats(loop.endTick)} · drag to move, drag an edge to resize, double-click to remove`}
        >
          <div className="loop-edge left" />
          <div className="loop-edge right" />
        </div>
      )}
      {p.children}
      {sortedMarkers(p.project).map(([id, m]) => {
        const tick = drag?.kind === "marker" && drag.id === id ? drag.tick : m.tick;
        const x = tickToPx(p.view, tick);
        if (editing === id) {
          return (
            <form
              key={id}
              className="marker-edit"
              style={{ left: x }}
              onPointerDown={(e) => e.stopPropagation()}
              onSubmit={(e) => {
                e.preventDefault();
                commitName(id, (e.currentTarget.elements.namedItem("name") as HTMLInputElement).value);
              }}
            >
              <input
                name="name"
                defaultValue={m.name}
                autoFocus
                onFocus={(e) => e.currentTarget.select()}
                onBlur={(e) => commitName(id, e.currentTarget.value)}
                onKeyDown={(e) => e.key === "Escape" && setEditing(null)}
                aria-label="Marker name"
              />
              <button
                type="button"
                onPointerDown={(e) => e.preventDefault()}
                onClick={() => {
                  setEditing(null);
                  removeMarker(p.doc, id);
                }}
                title="Delete marker"
                aria-label="Delete marker"
              >
                ✕
              </button>
            </form>
          );
        }
        return (
          <div
            key={id}
            className={`marker${drag?.kind === "marker" && drag.id === id ? " dragging" : ""}`}
            style={{ left: x }}
            onPointerDown={(e) => onMarkerDown(e, id, m.tick)}
            onDoubleClick={(e) => {
              e.stopPropagation();
              if (!p.readOnly) setEditing(id);
            }}
            title={`${m.name} · ${p.tempo.formatBarsBeats(m.tick)} · click to jump, drag to move, double-click to rename`}
          >
            {m.name || "Marker"}
          </div>
        );
      })}
    </div>
  );
}
