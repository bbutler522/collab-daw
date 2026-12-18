// The panel for a third-party plugin: where it's at on this machine, a
// button for its own window, and plain sliders for its parameters (which
// work even where the plugin is missing, so a collaborator can still see
// the values).

import { useEffect, useState } from "react";
import type { ParamInfo, SlotStatus } from "../engine/bridge";
import type { PluginSlotInfo } from "../project/plugins";

const STEPS = 1000;

export function statusLabel(status: SlotStatus | undefined, frozen: boolean): string {
  switch (status?.state) {
    case undefined:
    case "loading":
      return "Loading…";
    case "ready":
      return "";
    case "missing":
      return frozen ? "Not installed · playing frozen render" : "Not installed here";
    case "failed":
      return `Couldn't load: ${status.error}`;
    case "crashed":
      return frozen ? "Crashed · playing frozen render" : "Crashed";
  }
}

/** A compact tag for the insert list: a class, a symbol, and its meaning. */
export function statusBadge(
  status: SlotStatus | undefined,
  frozen: boolean,
): { kind: string; text: string; title: string } | null {
  const state = status?.state ?? "loading";
  if (state === "ready") return null;
  if (state === "loading") return { kind: "loading", text: "…", title: "Loading" };
  if (frozen) return { kind: "frozen", text: "❄", title: `${statusLabel(status, frozen)}` };
  return { kind: state, text: state === "missing" ? "?" : "!", title: statusLabel(status, frozen) };
}

function PluginParam({
  info,
  value,
  onChange,
}: {
  info: ParamInfo;
  value: number;
  onChange(v: number): void;
}) {
  const span = info.max - info.min || 1;
  const pos = Math.round(((value - info.min) / span) * STEPS);
  return (
    <label className="param" title={`${info.name} (double-click to reset)`}>
      <span>{info.name}</span>
      <input
        type="range"
        min={0}
        max={STEPS}
        step={info.stepped ? STEPS / Math.max(1, Math.round(span)) : 1}
        value={Math.min(STEPS, Math.max(0, pos))}
        onChange={(e) => {
          let v = info.min + (Number(e.target.value) / STEPS) * span;
          if (info.stepped) v = Math.round(v);
          onChange(v);
        }}
        onDoubleClick={() => onChange(info.default)}
        aria-label={info.name}
        data-param={info.id}
      />
      <output>{info.stepped ? Math.round(value) : value.toFixed(2)}</output>
    </label>
  );
}

export function PluginPanel({
  title,
  slot,
  status,
  frozen,
  editorOpen,
  params,
  freeze,
  onLoadParams,
  onParam,
  onOpenEditor,
  onCloseEditor,
  onReload,
  onClose,
}: {
  title: string;
  slot: PluginSlotInfo;
  status: SlotStatus | undefined;
  /** This track plays its frozen render here. */
  frozen: boolean;
  editorOpen: boolean;
  params: ParamInfo[] | undefined;
  /** Freeze controls, for plugins on a track. */
  freeze: { stale: boolean; has: boolean; rendering: boolean; onFreeze(): void } | null;
  onLoadParams(): void;
  onParam(id: number, value: number): void;
  onOpenEditor(): void;
  onCloseEditor(): void;
  onReload(): void;
  onClose(): void;
}) {
  const ready = status?.state === "ready";
  const [filter, setFilter] = useState("");
  useEffect(() => {
    if (ready) onLoadParams();
    // Reload the list whenever the plugin (re)starts.
  }, [ready, slot.slot]);

  const visible = (params ?? []).filter(
    (p) => !p.hidden && (!filter || p.name.toLowerCase().includes(filter.toLowerCase())),
  );
  const label = statusLabel(status, frozen);
  return (
    <div className="device-editor plugin-panel" role="group" aria-label={title}>
      <div className="device-editor-head">
        <strong>{title}</strong>
        <span className="plugin-meta">
          {slot.plugin.vendor} · {slot.plugin.format.toUpperCase()}
        </span>
        {label && (
          <span className={`plugin-status ${status?.state ?? "loading"}`} role="status">
            {label}
          </span>
        )}
        {ready && status.hasEditor && (
          <button onClick={editorOpen ? onCloseEditor : onOpenEditor}>
            {editorOpen ? "Close plugin window" : "Open plugin window"}
          </button>
        )}
        {(status?.state === "crashed" || status?.state === "failed") && <button onClick={onReload}>Reload</button>}
        {freeze && (
          <button
            onClick={freeze.onFreeze}
            disabled={!ready || freeze.rendering}
            title="Render this track through its plugins, for collaborators who don't have them"
          >
            {freeze.rendering ? "Freezing…" : freeze.has && !freeze.stale ? "Frozen ✓" : "Freeze now"}
          </button>
        )}
        <button className="icon-button" onClick={onClose} aria-label="Close editor">
          ✕
        </button>
      </div>
      {ready && params && params.length > 12 && (
        <input
          className="param-filter"
          placeholder="Find a parameter"
          value={filter}
          onChange={(e) => setFilter(e.target.value)}
          aria-label="Find a parameter"
        />
      )}
      <div className="device-params">
        {ready &&
          visible.map((p) => (
            <PluginParam
              key={p.id}
              info={p}
              value={slot.params[String(p.id)] ?? p.value}
              onChange={(v) => onParam(p.id, v)}
            />
          ))}
        {!ready && Object.keys(slot.params).length > 0 && (
          <div className="empty-hint">
            {Object.keys(slot.params).length} parameter values are stored in the project.
          </div>
        )}
        {ready && params?.length === 0 && <div className="empty-hint">This plugin has no parameters.</div>}
      </div>
    </div>
  );
}
