// The mixer: one strip per track plus the master. Everything here edits the
// shared document, so collaborators see every fader, send and knob move.

import { useEffect, useRef, useState } from "react";
import type * as Y from "yjs";
import type { PluginInfo } from "../engine/bridge";
import type { PluginsApi } from "../engine/usePlugins";
import {
  type ChainOwner,
  addInsert,
  addPluginInsert,
  addSend,
  moveInsert,
  removeInsert,
  removeSend,
  routableBuses,
  setInsertBypass,
  setInsertParam,
  setInstrumentParam,
  setInstrumentPlugin,
  setMasterVolume,
  setPluginParams,
  setTrackOutput,
  updateSend,
  updateTrack,
} from "../project/doc";
import { DEVICES, EFFECT_KINDS, deviceSpec } from "../project/devices";
import { findSlot, freezeHash, instrumentSlot, isFreezable, pluginKey, sortedInserts } from "../project/plugins";
import type { Id, Insert, PluginRef, ProjectJSON, Track } from "../project/types";
import { PLUGIN_KIND } from "../project/types";
import { insertLane, instrumentLane, sendLane } from "../project/automation";
import { useAutomation } from "./automationContext";
import { DeviceEditor } from "./DeviceEditor";
import { PluginPanel, statusBadge } from "./PluginPanel";
import { KIND_BADGES, formatDb, formatPan } from "./TrackHeader";

/** What the device editor shows. */
type Editing = { owner: ChainOwner; insertId: Id } | { instrument: Id };

/** Freezing, from usePluginSync. */
export interface FreezeApi {
  rendering: Set<Id>;
  freeze(trackId: Id): Promise<void>;
}

interface Props {
  doc: Y.Doc;
  project: ProjectJSON;
  plugins: PluginsApi;
  freezes: FreezeApi;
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

function Fader({
  value,
  onChange,
  label,
  automated = false,
}: {
  value: number;
  onChange(db: number): void;
  label: string;
  automated?: boolean;
}) {
  return (
    <div className={`fader${automated ? " automated" : ""}`}>
      <input
        type="range"
        min={-60}
        max={6}
        step={0.5}
        value={value}
        onChange={(e) => onChange(Number(e.target.value))}
        onDoubleClick={() => onChange(0)}
        aria-label={label}
        title={automated ? `${label} follows its automation lane` : `${label} (double-click for 0 dB)`}
      />
      <output>{formatDb(value)}</output>
    </div>
  );
}

const toRef = (p: PluginInfo): PluginRef => ({ format: p.format, id: p.id, name: p.name, vendor: p.vendor });

const byName = (a: PluginInfo, b: PluginInfo) => a.name.localeCompare(b.name) || a.vendor.localeCompare(b.vendor);

const insertLabel = (ins: Insert) =>
  ins.kind === PLUGIN_KIND ? (ins.plugin?.name ?? "Plugin") : (deviceSpec(ins.kind)?.label ?? `${ins.kind} (unavailable)`);

function InsertList({
  doc,
  owner,
  inserts,
  editing,
  onEdit,
  plugins,
  frozen,
}: {
  doc: Y.Doc;
  owner: ChainOwner;
  inserts: Record<Id, Insert> | undefined;
  editing: Editing | null;
  onEdit(e: Editing | null): void;
  plugins: PluginsApi;
  /** The track plays its frozen render here. */
  frozen: boolean;
}) {
  const list = sortedInserts(inserts);
  const effects = plugins.list.plugins.filter((p) => !p.instrument).sort(byName);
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
              aria-label={`${ins.bypass ? "Enable" : "Bypass"} ${insertLabel(ins)}`}
            >
              ⏻
            </button>
            <button
              className="insert-name"
              onClick={() => onEdit(open ? null : { owner, insertId: id })}
              title={ins.plugin ? `${ins.plugin.name} by ${ins.plugin.vendor}` : "Edit"}
            >
              <span className="insert-label">{insertLabel(ins)}</span>
              {ins.kind === PLUGIN_KIND && (() => {
                const badge = statusBadge(plugins.status.get(id), frozen);
                return badge ? (
                  <span className={`slot-badge ${badge.kind}`} title={badge.title}>
                    {badge.text}
                  </span>
                ) : null;
              })()}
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
          const v = e.target.value;
          if (!v) return;
          if (v === "rescan") {
            void plugins.rescan(false);
            return;
          }
          if (v.startsWith("plugin:")) {
            const p = effects.find((x) => pluginKey(x) === v.slice("plugin:".length));
            if (!p) return;
            const id = addPluginInsert(doc, owner, toRef(p));
            plugins.captureWhenReady(id);
            onEdit({ owner, insertId: id });
            return;
          }
          const id = addInsert(doc, owner, v.slice("builtin:".length));
          onEdit({ owner, insertId: id });
        }}
        aria-label="Add effect"
      >
        <option value="">+ Effect</option>
        <optgroup label="Built-in">
          {EFFECT_KINDS.map((k) => (
            <option key={k} value={`builtin:${k}`}>
              {DEVICES.effects[k].label}
            </option>
          ))}
        </optgroup>
        {effects.length > 0 && (
          <optgroup label="Plugins">
            {effects.map((p) => (
              <option key={pluginKey(p)} value={`plugin:${pluginKey(p)}`}>
                {p.name} ({p.vendor}, {p.format.toUpperCase()})
              </option>
            ))}
          </optgroup>
        )}
        {plugins.list.hostFound && (
          <option value="rescan" disabled={plugins.list.scanning}>
            {plugins.list.scanning ? "Scanning for plugins…" : "Rescan plugins"}
          </option>
        )}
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
  plugins,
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
  plugins: PluginsApi;
}) {
  const auto = useAutomation();
  const pan = auto.value(id, "pan", track.pan);
  const volume = auto.value(id, "volume", track.volumeDb);
  const setPan = (v: number) => auto.write(id, "pan", v) || updateTrack(doc, id, { pan: v });
  const setVolume = (v: number) => auto.write(id, "volume", v) || updateTrack(doc, id, { volumeDb: v });
  const frozen = plugins.frozen.has(id);
  const instrumentPlugins = plugins.list.plugins.filter((p) => p.instrument).sort(byName);
  const instrumentRef = track.instrument?.kind === PLUGIN_KIND ? track.instrument.plugin : undefined;
  const instrumentBadge = instrumentRef ? statusBadge(plugins.status.get(instrumentSlot(id)), frozen) : null;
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
        {frozen && (
          <span className="slot-badge frozen" title="A plugin on this track isn't available here; playing its frozen render">
            ❄
          </span>
        )}
      </div>
      {track.kind === "instrument" && (
        <>
          <button
            className={`instrument-button${instrumentOpen ? " open" : ""}`}
            onClick={() => onEdit(instrumentOpen ? null : { instrument: id })}
            title={instrumentRef ? `${instrumentRef.name} by ${instrumentRef.vendor}` : "Edit the instrument"}
          >
            {instrumentRef?.name ?? deviceSpec(track.instrument?.kind ?? "synth")?.label ?? "Instrument"}
            {instrumentBadge && (
              <span className={`slot-badge ${instrumentBadge.kind}`} title={instrumentBadge.title}>
                {instrumentBadge.text}
              </span>
            )}
          </button>
          <select
            className="instrument-choice"
            value={instrumentRef ? `plugin:${pluginKey(instrumentRef)}` : "builtin:synth"}
            onChange={(e) => {
              const v = e.target.value;
              if (v === "builtin:synth") {
                setInstrumentPlugin(doc, id, null);
                return;
              }
              const p = instrumentPlugins.find((x) => `plugin:${pluginKey(x)}` === v);
              if (!p) return;
              setInstrumentPlugin(doc, id, toRef(p));
              plugins.captureWhenReady(instrumentSlot(id));
              onEdit({ instrument: id });
            }}
            aria-label={`${track.name} instrument`}
            title="Choose the instrument"
          >
            <option value="builtin:synth">{DEVICES.instruments.synth?.label ?? "Synth"} (built-in)</option>
            {instrumentRef && !instrumentPlugins.some((p) => pluginKey(p) === pluginKey(instrumentRef)) && (
              <option value={`plugin:${pluginKey(instrumentRef)}`}>{instrumentRef.name} (not installed)</option>
            )}
            {instrumentPlugins.map((p) => (
              <option key={pluginKey(p)} value={`plugin:${pluginKey(p)}`}>
                {p.name} ({p.vendor}, {p.format.toUpperCase()})
              </option>
            ))}
          </select>
        </>
      )}
      <InsertList
        doc={doc}
        owner={id}
        inserts={track.inserts}
        editing={editing}
        onEdit={onEdit}
        plugins={plugins}
        frozen={frozen}
      />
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
              className={auto.automated(id, sendLane(sid)) ? "automated" : undefined}
              value={auto.value(id, sendLane(sid), s.levelDb)}
              onChange={(e) => {
                const v = Number(e.target.value);
                if (!auto.write(id, sendLane(sid), v)) updateSend(doc, id, sid, { levelDb: v });
              }}
              aria-label={`Send level to ${busName(s.target)}`}
              title={`${formatDb(auto.value(id, sendLane(sid), s.levelDb))} dB`}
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
        <label
          className={`pan${auto.automated(id, "pan") ? " automated" : ""}`}
          title={auto.automated(id, "pan") ? "Pan follows its automation lane" : "Pan (double-click to centre)"}
        >
          <input
            type="range"
            min={-1}
            max={1}
            step={0.01}
            value={pan}
            onChange={(e) => setPan(Number(e.target.value))}
            onDoubleClick={() => setPan(0)}
            aria-label={`${track.name} pan`}
          />
          <output>{formatPan(pan)}</output>
        </label>
        <div className="fader-row">
          <Fader
            value={volume}
            onChange={setVolume}
            label={`${track.name} volume`}
            automated={auto.automated(id, "volume")}
          />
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

export function Mixer({ doc, project, plugins, freezes, meters, focusedTrack, onFocusTrack }: Props) {
  const auto = useAutomation();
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

  // A plugin slot gets the plugin panel instead of the built-in editor.
  const editingSlot = !editing
    ? null
    : "instrument" in editing
      ? project.tracks[editing.instrument]?.instrument?.kind === PLUGIN_KIND
        ? instrumentSlot(editing.instrument)
        : null
      : editing.insertId;
  const pluginSlot = editingSlot ? findSlot(project, editingSlot) : undefined;

  let editor: React.ReactNode = null;
  if (pluginSlot) {
    const trackId = pluginSlot.trackId;
    const track = trackId ? project.tracks[trackId] : undefined;
    const where = track?.name ?? "Master";
    const hash = trackId && track && isFreezable(track) ? freezeHash(project, trackId) : null;
    editor = (
      <PluginPanel
        key={pluginSlot.slot}
        title={`${pluginSlot.plugin.name} · ${where}`}
        slot={pluginSlot}
        status={plugins.status.get(pluginSlot.slot)}
        frozen={!!trackId && plugins.frozen.has(trackId)}
        editorOpen={plugins.openEditors.has(pluginSlot.slot)}
        params={plugins.params.get(pluginSlot.slot)}
        freeze={
          trackId && track && hash
            ? {
                has: !!track.freeze,
                stale: track.freeze?.hash !== hash,
                rendering: freezes.rendering.has(trackId),
                onFreeze: () => void freezes.freeze(trackId),
              }
            : null
        }
        onLoadParams={() => void plugins.loadParams(pluginSlot.slot)}
        onParam={(pid, v) => {
          const lane =
            pluginSlot.address.kind === "instrument" ? instrumentLane(String(pid)) : insertLane(pluginSlot.slot, String(pid));
          if (!auto.write(pluginSlot.trackId, lane, v)) setPluginParams(doc, pluginSlot.address, { [String(pid)]: v });
        }}
        onOpenEditor={() => void plugins.openEditor(pluginSlot.slot, `${pluginSlot.plugin.name} · ${where}`)}
        onCloseEditor={() => void plugins.closeEditor(pluginSlot.slot)}
        onReload={() => void plugins.reload(pluginSlot.slot)}
        onClose={() => setEditing(null)}
      />
    );
  } else if (editing && "instrument" in editing) {
    const t = project.tracks[editing.instrument];
    const spec = t && deviceSpec(t.instrument?.kind ?? "synth");
    if (t && spec) {
      editor = (
        <DeviceEditor
          title={`${spec.label} · ${t.name}`}
          spec={spec}
          params={t.instrument?.params}
          owner={editing.instrument}
          lane={instrumentLane}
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
          owner={editing.owner}
          lane={(p) => insertLane(editing.insertId, p)}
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
            plugins={plugins}
          />
        ))}
        {tracks.length === 0 && <div className="empty-hint">Add a track to see its channel strip.</div>}
        <div className="strip master" data-strip="Master">
          <div className="strip-name">Master</div>
          <InsertList
            doc={doc}
            owner={null}
            inserts={project.master.inserts}
            editing={editing}
            onEdit={setEditing}
            plugins={plugins}
            frozen={false}
          />
          <div className="strip-bottom">
            <div className="fader-row">
              <Fader
                value={auto.value(null, "volume", project.master.volumeDb)}
                onChange={(v) => auto.write(null, "volume", v) || setMasterVolume(doc, v)}
                label="Master volume"
                automated={auto.automated(null, "volume")}
              />
              <MeterBar peak={meters.master ?? 0} />
            </div>
          </div>
        </div>
      </div>
      {editor}
    </div>
  );
}
