import { useRef, useState } from "react";
import type * as Y from "yjs";
import { MAX_BPM, MIN_BPM, moveTempoChange, removeTempoChange, setTempoChange } from "../project/doc";
import type { TempoMap } from "../project/tempo";
import { type View, pxToTick, tickToPx } from "./geometry";

export const TEMPO_BAR_HEIGHT = 18;
const DRAG_PX = 3;
const DENOMINATORS = [2, 4, 8, 16];

interface Props {
  doc: Y.Doc;
  tempo: TempoMap;
  view: View;
  width: number;
  readOnly: boolean;
}

/**
 * Tempo and time signature changes, on bar lines: double-click to add one,
 * click one to edit it, drag it to another bar.
 */
export function TempoBar(p: Props) {
  const barRef = useRef<HTMLDivElement>(null);
  const [editing, setEditing] = useState<number | null>(null);
  const [drag, setDrag] = useState<{ from: number; to: number } | null>(null);
  const points = p.tempo.points;

  const barTickAt = (clientX: number) => {
    const left = barRef.current?.getBoundingClientRect().left ?? 0;
    return p.tempo.nearestBar(Math.max(0, pxToTick(p.view, clientX - left)));
  };

  function onPointDown(e: React.PointerEvent, tick: number) {
    if (e.button !== 0) return;
    e.stopPropagation();
    e.preventDefault();
    if (p.readOnly || tick === 0) {
      setEditing(tick);
      return;
    }
    const x0 = e.clientX;
    let moved = false;
    let to = tick;
    const move = (ev: PointerEvent) => {
      moved = moved || Math.abs(ev.clientX - x0) > DRAG_PX;
      if (!moved) return;
      to = Math.max(1, barTickAt(ev.clientX));
      setDrag({ from: tick, to });
    };
    const up = () => {
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", up);
      window.removeEventListener("pointercancel", up);
      setDrag(null);
      if (!moved) setEditing(tick);
      else if (to !== tick) moveTempoChange(p.doc, tick, to);
    };
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", up);
    window.addEventListener("pointercancel", up);
  }

  return (
    <div
      ref={barRef}
      className="tempo-bar"
      style={{ width: p.width, height: TEMPO_BAR_HEIGHT }}
      onDoubleClick={(e) => {
        if (p.readOnly || e.target !== e.currentTarget) return;
        const tick = barTickAt(e.clientX);
        if (tick <= 0) return setEditing(0);
        setTempoChange(p.doc, tick, {});
        setEditing(tick);
      }}
      title={p.readOnly ? undefined : "Double-click to change the tempo or time signature from a bar"}
    >
      {points.map((pt, i) => {
        const tick = drag?.from === pt.tick ? drag.to : pt.tick;
        const prev = points[i - 1];
        const sigChanged = !prev || prev.timeSig[0] !== pt.timeSig[0] || prev.timeSig[1] !== pt.timeSig[1];
        const bpm = Math.round(pt.bpm * 100) / 100;
        return (
          <div
            key={pt.tick}
            className={`tempo-point${editing === pt.tick ? " open" : ""}`}
            style={{ left: tickToPx(p.view, tick) }}
            onPointerDown={(e) => onPointDown(e, pt.tick)}
            title={`${bpm} BPM, ${pt.timeSig[0]}/${pt.timeSig[1]} from bar ${p.tempo.barAt(pt.tick).bar + 1}${pt.tick > 0 && !p.readOnly ? " · drag to move" : ""}`}
          >
            ♩{bpm}
            {sigChanged ? ` · ${pt.timeSig[0]}/${pt.timeSig[1]}` : ""}
          </div>
        );
      })}
      {editing !== null && points.some((pt) => pt.tick === editing) && (
        <TempoEditor
          key={editing}
          doc={p.doc}
          tick={editing}
          point={points.find((pt) => pt.tick === editing)!}
          left={tickToPx(p.view, editing)}
          readOnly={p.readOnly}
          onClose={() => setEditing(null)}
        />
      )}
    </div>
  );
}

function TempoEditor(p: {
  doc: Y.Doc;
  tick: number;
  point: { bpm: number; timeSig: [number, number] };
  left: number;
  readOnly: boolean;
  onClose(): void;
}) {
  const [bpm, setBpm] = useState(String(Math.round(p.point.bpm * 100) / 100));
  const commitBpm = () => {
    const n = Number(bpm);
    if (n >= MIN_BPM && n <= MAX_BPM) setTempoChange(p.doc, p.tick, { bpm: n });
    else setBpm(String(Math.round(p.point.bpm * 100) / 100));
  };
  const [num, den] = p.point.timeSig;
  return (
    <div
      className="tempo-editor"
      style={{ left: p.left }}
      onPointerDown={(e) => e.stopPropagation()}
      onDoubleClick={(e) => e.stopPropagation()}
      onKeyDown={(e) => {
        e.stopPropagation();
        if (e.key === "Escape") p.onClose();
      }}
    >
      <label>
        BPM
        <input
          type="number"
          min={MIN_BPM}
          max={MAX_BPM}
          step="0.01"
          value={bpm}
          disabled={p.readOnly}
          autoFocus
          onChange={(e) => setBpm(e.target.value)}
          onBlur={commitBpm}
          onKeyDown={(e) => {
            if (e.key === "Enter") {
              commitBpm();
              p.onClose();
            }
          }}
          aria-label="Tempo in BPM"
        />
      </label>
      <label>
        Time
        <input
          type="number"
          min={1}
          max={32}
          value={num}
          disabled={p.readOnly}
          onChange={(e) => {
            const n = Math.round(Number(e.target.value));
            if (n >= 1 && n <= 32) setTempoChange(p.doc, p.tick, { timeSig: [n, den] });
          }}
          aria-label="Beats per bar"
        />
        /
        <select
          value={den}
          disabled={p.readOnly}
          onChange={(e) => setTempoChange(p.doc, p.tick, { timeSig: [num, Number(e.target.value)] })}
          aria-label="Beat unit"
        >
          {DENOMINATORS.map((d) => (
            <option key={d} value={d}>
              {d}
            </option>
          ))}
        </select>
      </label>
      {p.tick > 0 && !p.readOnly && (
        <button
          onClick={() => {
            removeTempoChange(p.doc, p.tick);
            p.onClose();
          }}
          title="Remove this change"
        >
          Remove
        </button>
      )}
      <button onClick={p.onClose} aria-label="Close">
        ✓
      </button>
    </div>
  );
}
