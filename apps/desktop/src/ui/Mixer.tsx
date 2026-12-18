// The mixer: one strip per track plus the master. Everything here edits the
// shared document, so collaborators see every fader, send and knob move.

import { useEffect, useRef, useState } from "react";
import type * as Y from "yjs";
import {
  type ChainOwner,
  addInsert,
  addSend,
  moveInsert,
  removeInsert,
  removeSend,
  routableBuses,
  setInsertBypass,
  setInsertParam,
  setInstrumentParam,
  setMasterVolume,
  setTrackOutput,
  updateSend,
  updateTrack,
} from "../project/doc";
import { DEVICES, EFFECT_KINDS, deviceSpec } from "../project/devices";
import type { Id, Insert, ProjectJSON, Track } from "../project/types";
import { DeviceEditor } from "./DeviceEditor";
import { KIND_BADGES, formatDb, formatPan } from "./TrackHeader";

/** What the device editor shows. */
type Editing = { owner: ChainOwner; insertId: Id } | { instrument: Id };

interface Props {
  doc: Y.Doc;
  project: ProjectJSON;
  /** Peak per track id and "master", from the engine. */
  meters: Record<string, number>;
  focusedTrack: Id | null;
  onFocusTrack(id: Id): void;
}

/** Peak level as a 0..1 meter fill on a -60..+6 dB scale. */
const meterFill = (peak: number) => {
  if (peak <= 0) return 0;
  const db = 20 * Math.log10(peak);
  return Math.min(1, Math.max(0, (db + 60) / 66));
};

/** A vertical level meter with a short hold so peaks are readable. */
function MeterBar({ peak }: { peak: number }) {
  const held = useRef(0);
  held.current = Math.max(meterFill(peak), held.current * 0.85);
  return (
    <div className="strip-meter" aria-hidden="true">
      <div style={{ height: `${held.current * 100}%` }} />
    </div>
  );
}

function Fader({ value, onChange, label }: { value: number; onChange(db: number): void; label: string }) {
  return (
    <div className="fader">
      <input
        type="range"
        min={-60}
        max={6}
        step={0.5}
        value={value}
        onChange={(e) => onChange(Number(e.target.value))}
        onDoubleClick={() => onChange(0)}
        aria-label={label}
        title={`${label} (double-click for 0 dB)`}
      />
      <output>{formatDb(value)}</output>
    </div>
  );
}

const sortedInserts = (inserts: Record<Id, Insert> | undefined) =>
  Object.entries(inserts ?? {}).sort(([a, x], [b, y]) => x.order - y.order || a.localeCompare(b));

function InsertList({
  doc,
  owner,
  inserts,
  editing,
  onEdit,
}: {
  doc: Y.Doc;
  owner: ChainOwner;
  inserts: Record<Id, Insert> | undefined;
  editing: Editing | null;
  onEdit(e: Editing | null): void;
}) {
  const list = sortedInserts(inserts);
  return (
    <div className="strip-section">
      <div className="strip-section-title">Effects</div>
      {list.map(([id, ins], i) => {
        const open = editing && "insertId" in editing && editing.insertId === id;
        return (
          <div key={id} className={`insert${ins.bypass ? " bypassed" : ""}${open ? " open" : ""}`}>
            <button
              className={`toggle power${ins.bypass ? "" : " on"}`}
              onClick={() => setInsertBypass(doc, owner, id, !ins.bypass)}
              title={ins.bypass ? "Turn on" : "Bypass"}
              aria-label={`${ins.bypass ? "Enable" : "Bypass"} ${deviceSpec(ins.kind)?.label ?? ins.kind}`}
            >
              ⏻
            </button>
            <button
              className="insert-name"
              onClick={() => onEdit(open ? null : { owner, insertId: id })}
              title="Edit"
            >
              {deviceSpec(ins.kind)?.label ?? `${ins.kind} (unavailable)`}
            </button>
            <span className="insert-actions">
              <button
                className="icon-button"
                disabled={i === 0}
                onClick={() => moveInsert(doc, owner, id, -1)}
                aria-label="Move up"
                title="Move earlier"
              >
                ↑
              </button>
              <button
                className="icon-button"
                disabled={i === list.length - 1}
                onClick={() => moveInsert(doc, owner, id, 1)}
                aria-label="Move down"
                title="Move later"
              >
                ↓
              </button>
              <button
                className="icon-button"
                onClick={() => {
                  if (open) onEdit(null);
                  removeInsert(doc, owner, id);
                }}
                aria-label="Remove effect"
                title="Remove"
              >
                ✕
              </button>
            </span>
          </div>
        );
      })}
      <select
        className="add-insert"
        value=""
        onChange={(e) => {
          if (!e.target.value) return;
          const id = addInsert(doc, owner, e.target.value);
          onEdit({ owner, insertId: id });
        }}
        aria-label="Add effect"
      >
        <option value="">+ Effect</option>
        {EFFECT_KINDS.map((k) => (
          <option key={k} value={k}>
            {DEVICES.effects[k].label}
          </option>
        ))}
      </select>
    </div>
  );
}

function Strip({
  doc,
  project,
  id,
  track,
  peak,
  focused,
  onFocus,
  editing,
  onEdit,
}: {
  doc: Y.Doc;
  project: ProjectJSON;
  id: Id;
  track: Track;
  peak: number;
  focused: boolean;
  onFocus(): void;
  editing: Editing | null;
  onEdit(e: Editing | null): void;
}) {
  const buses = routableBuses(project, id);
  const sends = Object.entries(track.sends ?? {});
  const busName = (busId: Id) => project.tracks[busId]?.name ?? "deleted bus";
  const instrumentOpen = editing && "instrument" in editing && editing.instrument === id;
  return (
    <div
      className={`strip ${track.kind}${focused ? " focused" : ""}`}
      style={{ ["--track-color" as string]: track.color }}
      onPointerDown={onFocus}
      data-strip={track.name}
    >
      <div className="strip-name" title={track.name}>
        <span className="kind-badge">{KIND_BADGES[track.kind]}</span>
        {track.name}
      </div>
      {track.kind === "instrument" && (
        <button
          className={`instrument-button${instrumentOpen ? " open" : ""}`}
          onClick={() => onEdit(instrumentOpen ? null : { instrument: id })}
        >
          {deviceSpec(track.instrument?.kind ?? "synth")?.label ?? "Instrument"}
        </button>
      )}
      <InsertList doc={doc} owner={id} inserts={track.inserts} editing={editing} onEdit={onEdit} />
      <div className="strip-section">
        <div className="strip-section-title">Sends</div>
        {sends.map(([sid, s]) => (
          <div key={sid} className="send">
            <div className="send-head">
              <span title={`Send to ${busName(s.target)}`}>→ {busName(s.target)}</span>
              <button
                className={`toggle pre${s.preFader ? " on" : ""}`}
                onClick={() => updateSend(doc, id, sid, { preFader: !s.preFader })}
                title={s.preFader ? "Pre-fader (ignores the fader)" : "Post-fader"}
              >
                Pre
              </button>
              <button className="icon-button" onClick={() => removeSend(doc, id, sid)} aria-label="Remove send">
                ✕
              </button>
            </div>
            <input
              type="range"
              min={-60}
              max={6}
              step={0.5}
              value={s.levelDb}
              onChange={(e) => updateSend(doc, id, sid, { levelDb: Number(e.target.value) })}
              aria-label={`Send level to ${busName(s.target)}`}
              title={`${formatDb(s.levelDb)} dB`}
            />
          </div>
        ))}
        <select
          value=""
          onChange={(e) => e.target.value && addSend(doc, id, e.target.value)}
          disabled={buses.length === 0}
          aria-label="Add send"
          title={buses.length === 0 ? "Add a bus first" : "Send to a bus"}
        >
          <option value="">+ Send</option>
          {buses.map((b) => (
            <option key={b} value={b}>
              {busName(b)}
            </option>
          ))}
        </select>
      </div>
      <div className="strip-bottom">
        <label className="pan" title="Pan (double-click to centre)">
          <input
            type="range"
            min={-1}
            max={1}
            step={0.01}
            value={track.pan}
            onChange={(e) => updateTrack(doc, id, { pan: Number(e.target.value) })}
            onDoubleClick={() => updateTrack(doc, id, { pan: 0 })}
            aria-label={`${track.name} pan`}
          />
          <output>{formatPan(track.pan)}</output>
        </label>
        <div className="fader-row">
          <Fader value={track.volumeDb} onChange={(v) => updateTrack(doc, id, { volumeDb: v })} label={`${track.name} volume`} />
          <MeterBar peak={peak} />
        </div>
        <div className="strip-buttons">
          <button
            className={`toggle mute${track.mute ? " on" : ""}`}
            onClick={() => updateTrack(doc, id, { mute: !track.mute })}
            title="Mute"
          >
            M
          </button>
          {track.kind !== "bus" && (
            <button
              className={`toggle solo${track.solo ? " on" : ""}`}
              onClick={() => updateTrack(doc, id, { solo: !track.solo })}
              title="Solo"
            >
              S
            </button>
          )}
        </div>
        <select
          className="output"
          value={track.output && project.tracks[track.output] ? track.output : ""}
          onChange={(e) => setTrackOutput(doc, id, e.target.value || null)}
          aria-label={`${track.name} output`}
          title="Output"
        >
          <option value="">Master</option>
          {buses.map((b) => (
            <option key={b} value={b}>
              {busName(b)}
            </option>
          ))}
        </select>
      </div>
    </div>
  );
}

export function Mixer({ doc, project, meters, focusedTrack, onFocusTrack }: Props) {
  const [editing, setEditing] = useState<Editing | null>(null);
  const tracks = Object.entries(project.tracks).sort(
    ([a, ta], [b, tb]) => ta.order - tb.order || a.localeCompare(b),
  );

  // Close the editor if what it edits is deleted (here or by someone else).
  useEffect(() => {
    if (!editing) return;
    const gone =
      "instrument" in editing
        ? !project.tracks[editing.instrument]
        : editing.owner === null
          ? !project.master.inserts[editing.insertId]
          : !project.tracks[editing.owner]?.inserts?.[editing.insertId];
    if (gone) setEditing(null);
  }, [editing, project]);

  let editor: React.ReactNode = null;
  if (editing && "instrument" in editing) {
    const t = project.tracks[editing.instrument];
    const spec = t && deviceSpec(t.instrument?.kind ?? "synth");
    if (t && spec) {
      editor = (
        <DeviceEditor
          title={`${spec.label} · ${t.name}`}
          spec={spec}
          params={t.instrument?.params}
          onParam={(p, v) => setInstrumentParam(doc, editing.instrument, p, v)}
          onClose={() => setEditing(null)}
        />
      );
    }
  } else if (editing) {
    const ins =
      editing.owner === null
        ? project.master.inserts[editing.insertId]
        : project.tracks[editing.owner]?.inserts?.[editing.insertId];
    const spec = ins && deviceSpec(ins.kind);
    const where = editing.owner === null ? "Master" : project.tracks[editing.owner]?.name;
    if (ins && spec) {
      editor = (
        <DeviceEditor
          title={`${spec.label} · ${where}`}
          spec={spec}
          params={ins.params}
          onParam={(p, v) => setInsertParam(doc, editing.owner, editing.insertId, p, v)}
          onClose={() => setEditing(null)}
        />
      );
    }
  }

  return (
    <div className="mixer">
      <div className="strips">
        {tracks.map(([id, t]) => (
          <Strip
            key={id}
            doc={doc}
            project={project}
            id={id}
            track={t}
            peak={meters[id] ?? 0}
            focused={focusedTrack === id}
            onFocus={() => onFocusTrack(id)}
            editing={editing}
            onEdit={setEditing}
          />
        ))}
        {tracks.length === 0 && <div className="empty-hint">Add a track to see its channel strip.</div>}
        <div className="strip master" data-strip="Master">
          <div className="strip-name">Master</div>
          <InsertList doc={doc} owner={null} inserts={project.master.inserts} editing={editing} onEdit={setEditing} />
          <div className="strip-bottom">
            <div className="fader-row">
              <Fader value={project.master.volumeDb} onChange={(v) => setMasterVolume(doc, v)} label="Master volume" />
              <MeterBar peak={meters.master ?? 0} />
            </div>
          </div>
        </div>
      </div>
      {editor}
    </div>
  );
}
