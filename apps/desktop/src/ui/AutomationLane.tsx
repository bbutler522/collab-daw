import { useRef, useState } from "react";
import type * as Y from "yjs";
import {
  type AutomationOwner,
  type LaneDef,
  lanePoints,
  valueAt,
} from "../project/automation";
import { formatParam, fromPosition, toPosition } from "../project/devices";
import {
  addAutomationPoint,
  clearLane,
  moveAutomationPoint,
  removeAutomationPoints,
} from "../project/doc";
import type { TempoMap } from "../project/tempo";
import type { AutomationPoint, Id } from "../project/types";
import { type View, gridTicks, pxToTick, snap, tickToPx } from "./geometry";
import { formatPan } from "./TrackHeader";

export const LANE_HEIGHT = 64;
/** Room above and below the line so points at the extremes can be grabbed. */
const PAD = 6;

export function formatLaneValue(def: LaneDef, value: number): string {
  if (def.spec.unit === "pan") return formatPan(value);
  if (def.spec.unit === "dB" && value <= def.spec.min) return "-∞ dB";
  return formatParam(def.spec, value);
}

interface Props {
  doc: Y.Doc;
  owner: AutomationOwner;
  def: LaneDef;
  /** Every lane this track offers, for the lane picker. */
  defs: LaneDef[];
  points: Record<Id, AutomationPoint>;
  color: string;
  view: View;
  tempo: TempoMap;
  snapEnabled: boolean;
  contentWidth: number;
  gridPx: number;
  barGridPx: number;
  writing: boolean;
  onWriting(on: boolean): void;
  onChangeLane(lane: string): void;
  onHide(): void;
  /** Shows another lane of this track (absent when every lane is shown). */
  onAddLane?: () => void;
  readOnly: boolean;
}

interface Drag {
  id: Id;
  /** Committed on release. */
  tick: number;
  value: number;
}

/** One automation lane under a track: a header, and a line you draw on. */
export function AutomationLane(p: Props) {
  const { def, view } = p;
  const sorted = lanePoints(p.points, def.key);
  const [drag, setDragState] = useState<Drag | null>(null);
  const dragRef = useRef<Drag | null>(null);
  const setDrag = (d: Drag | null) => {
    dragRef.current = d;
    setDragState(d);
  };
  const shown: [Id, AutomationPoint][] = drag
    ? lanePoints(
        { ...p.points, [drag.id]: { lane: def.key, tick: drag.tick, value: drag.value } },
        def.key,
      )
    : sorted;

  const h = LANE_HEIGHT - 1;
  const yOf = (v: number) => PAD + (1 - toPosition(def.spec, v)) * (h - 2 * PAD);
  const valueOfY = (y: number) => fromPosition(def.spec, 1 - (y - PAD) / (h - 2 * PAD));
  const grid = gridTicks(view, p.tempo);

  function eventPos(e: { clientX: number; clientY: number; altKey: boolean }, el: Element) {
    const r = el.getBoundingClientRect();
    const tick = Math.max(0, snap(pxToTick(view, e.clientX - r.left), grid, p.snapEnabled && !e.altKey));
    return { tick, value: valueOfY(e.clientY - r.top) };
  }

  function startDrag(e: React.PointerEvent, svg: Element) {
    e.preventDefault();
    e.stopPropagation();
    const move = (ev: PointerEvent) => {
      const d = dragRef.current;
      if (!d) return;
      setDrag({ ...d, ...eventPos(ev, svg) });
    };
    const up = () => {
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", up);
      window.removeEventListener("pointercancel", up);
      const d = dragRef.current;
      setDrag(null);
      if (d) moveAutomationPoint(p.doc, p.owner, d.id, Math.round(d.tick), d.value);
    };
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", up);
    window.addEventListener("pointercancel", up);
  }

  // The line: held flat before the first point and after the last.
  let path = "";
  if (shown.length > 0) {
    const pts = shown.map(([, pt]) => [tickToPx(view, pt.tick), yOf(pt.value)] as const);
    path = `M0,${pts[0][1]} ` + pts.map(([x, y]) => `L${x},${y}`).join(" ") + ` L${p.contentWidth},${pts[pts.length - 1][1]}`;
  }
  const flatY = yOf(def.current);
  const dragValue = drag ? formatLaneValue(def, drag.value) : null;

  return (
    <div className="track-row automation-row" style={{ height: LANE_HEIGHT, ["--track-color" as string]: p.color }}>
      <div className="track-header automation-header">
        <div className="track-color" />
        <div className="track-controls">
          <select
            value={def.key}
            onChange={(e) => p.onChangeLane(e.target.value)}
            aria-label="Automated parameter"
            title={def.label}
          >
            {p.defs.map((d) => (
              <option key={d.key} value={d.key}>
                {d.label}
              </option>
            ))}
          </select>
          <div className="automation-buttons">
            <button
              className={`toggle write${p.writing ? " on" : ""}`}
              onClick={() => p.onWriting(!p.writing)}
              disabled={p.readOnly}
              aria-pressed={p.writing}
              title="Write: while playing, moving this control records it into the lane"
            >
              W
            </button>
            <button
              onClick={() => clearLane(p.doc, p.owner, def.key)}
              disabled={p.readOnly || sorted.length === 0}
              title="Delete every point in this lane"
            >
              Clear
            </button>
            <span className="lane-value">
              {sorted.length === 0 ? formatLaneValue(def, def.current) : `${sorted.length} pt`}
            </span>
            {p.onAddLane && (
              <button className="icon-button add" onClick={p.onAddLane} title="Show another lane" aria-label="Add lane">
                +
              </button>
            )}
            <button className="icon-button" onClick={p.onHide} title="Hide this lane" aria-label="Hide lane">
              ✕
            </button>
          </div>
        </div>
      </div>
      <div
        className="lane automation"
        style={{ width: p.contentWidth, backgroundSize: `${p.gridPx}px 100%, ${p.barGridPx}px 100%` }}
      >
        <svg
          width={p.contentWidth}
          height={h}
          className="automation-svg"
          onPointerDown={(e) => {
            if (e.button !== 0 || p.readOnly) return;
            const svg = e.currentTarget;
            const at = eventPos(e, svg);
            // A new point on the line where you click, then drag it.
            const id = addAutomationPoint(p.doc, p.owner, { lane: def.key, tick: Math.round(at.tick), value: at.value });
            setDrag({ id, ...at });
            startDrag(e, svg);
          }}
        >
          {shown.length === 0 ? (
            <line x1={0} x2={p.contentWidth} y1={flatY} y2={flatY} className="automation-idle" />
          ) : (
            <path d={path} className="automation-line" />
          )}
          {shown.map(([id, pt]) => (
            <circle
              key={id}
              cx={tickToPx(view, pt.tick)}
              cy={yOf(pt.value)}
              r={drag?.id === id ? 5 : 4}
              className={`automation-point${drag?.id === id ? " dragging" : ""}`}
              onPointerDown={(e) => {
                if (e.button !== 0 || p.readOnly) return;
                setDrag({ id, tick: pt.tick, value: pt.value });
                startDrag(e, e.currentTarget.ownerSVGElement!);
              }}
              onDoubleClick={(e) => {
                e.stopPropagation();
                if (!p.readOnly) removeAutomationPoints(p.doc, p.owner, [id]);
              }}
            >
              <title>
                {formatLaneValue(def, pt.value)} · {p.tempo.formatBarsBeats(pt.tick)} (drag to move, double-click to
                delete)
              </title>
            </circle>
          ))}
        </svg>
        {drag && dragValue && (
          <div className="automation-readout" style={{ left: tickToPx(view, drag.tick) + 8, top: yOf(drag.value) - 8 }}>
            {dragValue}
          </div>
        )}
        {sorted.length === 0 && (
          <div className="automation-hint">Click to add points. Drag to move, double-click to delete.</div>
        )}
      </div>
    </div>
  );
}

/** The lane's value at `tick`, for tests and readouts. */
export const laneValueAt = (points: Record<Id, AutomationPoint>, lane: string, tick: number) =>
  valueAt(lanePoints(points, lane), tick);
