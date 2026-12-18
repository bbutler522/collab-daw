// The piano roll: edits the notes of one MIDI clip. Every change goes
// straight into the shared document (one undo step per gesture), so a
// collaborator watching the same clip sees notes appear and move.
//
// Click empty space to add a note (drag to set its length), drag a note to
// move it, drag its right edge to resize, double-click or Delete to remove,
// and drag in the velocity lane to set how hard it plays. Clicking the keys
// on the left plays them.

import { useEffect, useRef, useState } from "react";
import type * as Y from "yjs";
import { addNote, removeNotes, updateClip, updateNote } from "../project/doc";
import type { TempoMap } from "../project/tempo";
import type { Id, Note, ProjectJSON } from "../project/types";
import { type View, gridTicks, snap, tickToPx, pxToTick } from "./geometry";
import type { Selection } from "./Timeline";

export const LOWEST = 21; // A0
export const HIGHEST = 108; // C8
const ROW = 12;
const KEYS_WIDTH = 56;
const VELOCITY_HEIGHT = 64;
const EDGE_PX = 6;
const NAMES = ["C", "C♯", "D", "D♯", "E", "F", "F♯", "G", "G♯", "A", "A♯", "B"];
const isBlack = (pitch: number) => [1, 3, 6, 8, 10].includes(pitch % 12);
export const noteName = (pitch: number) => `${NAMES[pitch % 12]}${Math.floor(pitch / 12) - 1}`;

interface Props {
  doc: Y.Doc;
  project: ProjectJSON;
  tempo: TempoMap;
  clip: Selection;
  snapEnabled: boolean;
  /** Plays a note on the clip's track (velocity 0 releases it). */
  onPreview(pitch: number, velocity: number): void;
  playheadSeconds(): number;
}

type Gesture =
  | { kind: "create"; pitch: number; startTick: number; endTick: number }
  | { kind: "move"; id: Id; orig: Note; x0: number; y0: number; preview: Note }
  | { kind: "resize"; id: Id; orig: Note; x0: number; preview: Note }
  | { kind: "velocity"; id: Id; preview: number };

export function PianoRoll({ doc, project, tempo, clip: sel, snapEnabled, onPreview, playheadSeconds }: Props) {
  const [pxPerQuarter, setPxPerQuarter] = useState(96);
  const [selected, setSelected] = useState<Set<Id>>(new Set());
  const [gesture, setGestureState] = useState<Gesture | null>(null);
  const gestureRef = useRef<Gesture | null>(null);
  const setGesture = (g: Gesture | null) => {
    gestureRef.current = g;
    setGestureState(g);
  };
  const scrollRef = useRef<HTMLDivElement>(null);
  const gridRef = useRef<HTMLDivElement>(null);
  const playheadRef = useRef<HTMLDivElement>(null);
  const velocityRef = useRef<HTMLDivElement>(null);

  const track = project.tracks[sel.trackId];
  const clip = track?.clips[sel.clipId];
  const notes = clip?.source.kind === "midi" ? clip.source.notes : {};
  const view: View = { pxPerQuarter, ticksPerQuarter: project.meta.ticksPerQuarter };
  const grid = gridTicks(view, tempo, 18);
  const bar = tempo.ticksPerBar();

  // Scroll to the notes (or middle C) when a clip opens.
  useEffect(() => {
    const el = scrollRef.current;
    if (!el) return;
    const pitches = Object.values(notes).map((n) => n.pitch);
    const centre = pitches.length ? (Math.min(...pitches) + Math.max(...pitches)) / 2 : 60;
    el.scrollTop = (HIGHEST - centre) * ROW - el.clientHeight / 2;
    setSelected(new Set());
  }, [sel.clipId]); // only when another clip opens, not on every edit

  // Delete removes selected notes.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if ((e.target as HTMLElement).tagName === "INPUT") return;
      if ((e.key === "Delete" || e.key === "Backspace") && selected.size > 0) {
        e.preventDefault();
        e.stopImmediatePropagation();
        removeNotes(doc, sel.trackId, sel.clipId, [...selected]);
        setSelected(new Set());
      }
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [doc, sel, selected]);

  // Playhead.
  useEffect(() => {
    let raf = 0;
    const loop = () => {
      if (playheadRef.current && clip) {
        const tick = tempo.secondsToTick(playheadSeconds()) - clip.startTick;
        playheadRef.current.style.transform = `translateX(${tickToPx(view, tick)}px)`;
      }
      raf = requestAnimationFrame(loop);
    };
    raf = requestAnimationFrame(loop);
    return () => cancelAnimationFrame(raf);
  });

  if (!track || !clip || clip.source.kind !== "midi") {
    return <div className="piano-roll empty-hint">Double-click a MIDI clip to edit its notes.</div>;
  }
  const midiClip = clip;

  // Notes are stored from the source start; the view starts at the clip's left edge.
  const visibleTicks = Math.max(midiClip.lengthTicks + bar, bar * 4);
  const width = tickToPx(view, visibleTicks);
  const height = (HIGHEST - LOWEST + 1) * ROW;
  const offset = midiClip.offsetTicks;

  const pointToNote = (e: { clientX: number; clientY: number }, useSnap: boolean) => {
    const rect = gridRef.current!.getBoundingClientRect();
    const tick = pxToTick(view, e.clientX - rect.left) + offset;
    const pitch = HIGHEST - Math.floor((e.clientY - rect.top) / ROW);
    return {
      tick: useSnap ? Math.floor(tick / grid) * grid : Math.round(tick),
      pitch: Math.min(HIGHEST, Math.max(LOWEST, pitch)),
    };
  };

  function trackPointer(move: (e: PointerEvent) => void, up: (e: PointerEvent) => void) {
    const onUp = (e: PointerEvent) => {
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", onUp);
      window.removeEventListener("pointercancel", onUp);
      up(e);
    };
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", onUp);
    window.addEventListener("pointercancel", onUp);
  }

  function onGridDown(e: React.PointerEvent) {
    if (e.button !== 0) return;
    e.preventDefault();
    const useSnap = snapEnabled && !e.altKey;
    const { tick, pitch } = pointToNote(e, useSnap);
    if (tick < offset || tick >= offset + midiClip.lengthTicks) return;
    setSelected(new Set());
    onPreview(pitch, 100);
    setGesture({ kind: "create", pitch, startTick: tick, endTick: tick + grid });
    trackPointer(
      (ev) => {
        const g = gestureRef.current;
        if (g?.kind !== "create") return;
        const t = pxToTick(view, ev.clientX - gridRef.current!.getBoundingClientRect().left) + offset;
        const end = Math.max(g.startTick + (useSnap ? grid : 30), snap(t, grid, snapEnabled && !ev.altKey));
        setGesture({ ...g, endTick: end });
      },
      () => {
        const g = gestureRef.current;
        onPreview(pitch, 0);
        setGesture(null);
        if (g?.kind !== "create") return;
        const id = addNote(doc, sel.trackId, sel.clipId, {
          pitch: g.pitch,
          startTick: g.startTick,
          lengthTicks: Math.round(g.endTick - g.startTick),
          velocity: 100,
        });
        setSelected(new Set([id]));
      },
    );
  }

  function onNoteDown(e: React.PointerEvent, id: Id, note: Note) {
    if (e.button !== 0) return;
    e.stopPropagation();
    e.preventDefault();
    setSelected(new Set([id]));
    const rect = (e.currentTarget as HTMLElement).getBoundingClientRect();
    const resize = rect.right - e.clientX < EDGE_PX;
    if (!resize) onPreview(note.pitch, note.velocity);
    setGesture(
      resize
        ? { kind: "resize", id, orig: note, x0: e.clientX, preview: note }
        : { kind: "move", id, orig: note, x0: e.clientX, y0: e.clientY, preview: note },
    );
    let lastPitch = note.pitch;
    trackPointer(
      (ev) => {
        const g = gestureRef.current;
        if (!g || (g.kind !== "move" && g.kind !== "resize")) return;
        const useSnap = snapEnabled && !ev.altKey;
        const dt = pxToTick(view, ev.clientX - g.x0);
        if (g.kind === "resize") {
          const end = snap(g.orig.startTick + g.orig.lengthTicks + dt, grid, useSnap);
          setGesture({ ...g, preview: { ...g.orig, lengthTicks: Math.max(useSnap ? grid : 30, end - g.orig.startTick) } });
        } else {
          const start = Math.max(offset, snap(g.orig.startTick + dt, grid, useSnap));
          const pitch = Math.min(HIGHEST, Math.max(LOWEST, g.orig.pitch - Math.round((ev.clientY - g.y0) / ROW)));
          if (pitch !== lastPitch) {
            onPreview(lastPitch, 0);
            onPreview(pitch, g.orig.velocity);
            lastPitch = pitch;
          }
          setGesture({ ...g, preview: { ...g.orig, startTick: start, pitch } });
        }
      },
      () => {
        const g = gestureRef.current;
        onPreview(lastPitch, 0);
        setGesture(null);
        if (!g || (g.kind !== "move" && g.kind !== "resize")) return;
        const { preview, orig } = g;
        if (
          preview.startTick !== orig.startTick ||
          preview.pitch !== orig.pitch ||
          preview.lengthTicks !== orig.lengthTicks
        ) {
          updateNote(doc, sel.trackId, sel.clipId, id, {
            startTick: preview.startTick,
            pitch: preview.pitch,
            lengthTicks: preview.lengthTicks,
          });
        }
      },
    );
  }

  function onVelocityDown(e: React.PointerEvent, id: Id) {
    e.preventDefault();
    e.stopPropagation();
    setSelected(new Set([id]));
    const lane = e.currentTarget.parentElement!.getBoundingClientRect();
    const valueAt = (y: number) =>
      Math.round(Math.min(127, Math.max(1, ((lane.bottom - y) / VELOCITY_HEIGHT) * 127)));
    setGesture({ kind: "velocity", id, preview: valueAt(e.clientY) });
    trackPointer(
      (ev) => {
        const g = gestureRef.current;
        if (g?.kind === "velocity") setGesture({ ...g, preview: valueAt(ev.clientY) });
      },
      () => {
        const g = gestureRef.current;
        setGesture(null);
        if (g?.kind === "velocity") updateNote(doc, sel.trackId, sel.clipId, id, { velocity: g.preview });
      },
    );
  }

  const shown = (id: Id, n: Note): Note => {
    if (!gesture || !("id" in gesture) || gesture.id !== id) return n;
    if (gesture.kind === "velocity") return { ...n, velocity: gesture.preview };
    return gesture.preview;
  };

  const rows: React.ReactNode[] = [];
  const keys: React.ReactNode[] = [];
  for (let p = HIGHEST; p >= LOWEST; p--) {
    rows.push(<div key={p} className={`pr-row${isBlack(p) ? " black" : ""}${p % 12 === 0 ? " c" : ""}`} />);
    keys.push(
      <div
        key={p}
        className={`pr-key${isBlack(p) ? " black" : ""}`}
        onPointerDown={(e) => {
          e.preventDefault();
          onPreview(p, 100);
          const up = () => {
            onPreview(p, 0);
            window.removeEventListener("pointerup", up);
          };
          window.addEventListener("pointerup", up);
        }}
        title={noteName(p)}
      >
        {p % 12 === 0 ? noteName(p) : ""}
      </div>,
    );
  }

  const noteEntries = Object.entries(notes);
  const gridBg = `${tickToPx(view, grid)}px 100%, ${tickToPx(view, bar)}px 100%`;

  return (
    <div className="piano-roll">
      <div className="pr-toolbar">
        <strong>{track.name}</strong>
        <span className="muted">
          {noteEntries.length} note{noteEntries.length === 1 ? "" : "s"} · click to add, drag to move, drag the
          right edge to resize, double-click or Delete to remove
        </span>
        <label className="pr-length" title="Clip length in bars">
          Length
          <input
            type="number"
            min={1}
            max={256}
            value={Math.max(1, Math.round(midiClip.lengthTicks / bar))}
            onChange={(e) => {
              const bars = Math.max(1, Math.min(256, Number(e.target.value) || 1));
              updateClip(doc, sel.trackId, sel.clipId, { lengthTicks: bars * bar });
            }}
            aria-label="Clip length in bars"
          />
          bars
        </label>
        <label className="pr-zoom">
          Zoom
          <input
            type="range"
            min={24}
            max={400}
            value={pxPerQuarter}
            onChange={(e) => setPxPerQuarter(Number(e.target.value))}
            aria-label="Piano roll zoom"
          />
        </label>
      </div>
      <div
        className="pr-scroll"
        ref={scrollRef}
        onScroll={(e) => {
          // The velocity lane scrolls sideways with the grid.
          if (velocityRef.current) velocityRef.current.style.transform = `translateX(${-e.currentTarget.scrollLeft}px)`;
        }}
      >
        <div className="pr-body" style={{ width: width + KEYS_WIDTH, height }}>
          <div className="pr-keys" style={{ width: KEYS_WIDTH }}>
            {keys}
          </div>
          <div
            className="pr-grid"
            ref={gridRef}
            style={{ width, height, backgroundSize: gridBg }}
            onPointerDown={onGridDown}
            data-testid="piano-roll-grid"
          >
            {rows}
            <div className="pr-outside" style={{ left: tickToPx(view, midiClip.lengthTicks), width: width - tickToPx(view, midiClip.lengthTicks) }} />
            {noteEntries.map(([id, stored]) => {
              const n = shown(id, stored);
              const outside = n.startTick < offset || n.startTick >= offset + midiClip.lengthTicks;
              return (
                <div
                  key={id}
                  className={`pr-note${selected.has(id) ? " selected" : ""}${outside ? " outside" : ""}`}
                  style={{
                    left: tickToPx(view, n.startTick - offset),
                    top: (HIGHEST - n.pitch) * ROW,
                    width: Math.max(4, tickToPx(view, n.lengthTicks)),
                    height: ROW - 1,
                    ["--track-color" as string]: track.color,
                    opacity: 0.45 + (n.velocity / 127) * 0.55,
                  }}
                  onPointerDown={(e) => onNoteDown(e, id, stored)}
                  onDoubleClick={(e) => {
                    e.stopPropagation();
                    removeNotes(doc, sel.trackId, sel.clipId, [id]);
                  }}
                  title={`${noteName(n.pitch)} · velocity ${Math.round(n.velocity)}`}
                  data-note={noteName(n.pitch)}
                />
              );
            })}
            {gesture?.kind === "create" && (
              <div
                className="pr-note creating"
                style={{
                  left: tickToPx(view, gesture.startTick - offset),
                  top: (HIGHEST - gesture.pitch) * ROW,
                  width: tickToPx(view, gesture.endTick - gesture.startTick),
                  height: ROW - 1,
                  ["--track-color" as string]: track.color,
                }}
              />
            )}
            <div className="pr-playhead" ref={playheadRef} />
          </div>
        </div>
      </div>
      <div className="pr-velocity" style={{ height: VELOCITY_HEIGHT }}>
        <div className="pr-velocity-label" style={{ width: KEYS_WIDTH }}>
          Velocity
        </div>
        <div className="pr-velocity-lane" style={{ width }} ref={velocityRef}>
          {noteEntries.map(([id, stored]) => {
            const n = shown(id, stored);
            return (
              <div
                key={id}
                className={`pr-vel${selected.has(id) ? " selected" : ""}`}
                style={{
                  left: tickToPx(view, n.startTick - offset),
                  height: (n.velocity / 127) * VELOCITY_HEIGHT,
                  ["--track-color" as string]: track.color,
                }}
                onPointerDown={(e) => onVelocityDown(e, id)}
                title={`Velocity ${Math.round(n.velocity)}`}
              />
            );
          })}
        </div>
      </div>
    </div>
  );
}
