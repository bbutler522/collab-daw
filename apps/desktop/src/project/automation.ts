// Automation lanes: what can be automated on a track or the master, the
// points of a lane, and the value at a tick. Mirrors
// crates/daw-model/src/automation.rs.

import type { ParamInfo } from "../engine/bridge";
import { type ParamSpec, deviceSpec, paramValue } from "./devices";
import { instrumentSlot, sortedInserts } from "./plugins";
import { type AutomationPoint, type Id, PLUGIN_KIND, type ProjectJSON } from "./types";

/** Volume lanes reach down to this, heard as silence. */
export const AUTOMATION_FLOOR_DB = -60;

export const VOLUME_SPEC: ParamSpec = { id: "volume", label: "Volume", min: -60, max: 6, default: 0, unit: "dB" };
export const PAN_SPEC: ParamSpec = { id: "pan", label: "Pan", min: -1, max: 1, default: 0, unit: "pan" };

/** A lane someone can show: its key, what to call it, and its range. */
export interface LaneDef {
  key: string;
  label: string;
  spec: ParamSpec;
  /** The control's own (static) value, used where the lane has no points. */
  current: number;
}

/** Where automation lives: a track, or the master (`null`). */
export type AutomationOwner = Id | null;

/** A stable string for an owner, for maps and sets. */
export const ownerKey = (owner: AutomationOwner) => owner ?? "master";

export const sendLane = (sendId: Id) => `send/${sendId}`;
export const insertLane = (insertId: Id, param: string) => `insert/${insertId}/${param}`;
export const instrumentLane = (param: string) => `instrument/${param}`;

/** A plugin parameter as a spec, for drawing and formatting. */
function pluginSpec(p: ParamInfo): ParamSpec {
  return {
    id: String(p.id),
    label: p.name,
    min: p.min,
    max: p.max,
    default: p.default,
    unit: "",
    ...(p.stepped ? { step: 1 } : {}),
  };
}

const automatablePluginParams = (params: ParamInfo[] | undefined) =>
  (params ?? []).filter((p) => p.automatable && !p.hidden && p.max > p.min);

/**
 * Every lane a track (or the master) offers. `pluginParams` gives a loaded
 * plugin slot's parameters; plugins not loaded here offer only lanes that
 * already have points.
 */
export function laneDefs(
  project: ProjectJSON,
  owner: AutomationOwner,
  pluginParams: (slot: string) => ParamInfo[] | undefined,
): LaneDef[] {
  const out: LaneDef[] = [];
  const track = owner === null ? null : project.tracks[owner];
  if (owner !== null && !track) return out;
  out.push({
    key: "volume",
    label: "Volume",
    spec: VOLUME_SPEC,
    current: track ? track.volumeDb : project.master.volumeDb,
  });
  if (track) {
    out.push({ key: "pan", label: "Pan", spec: PAN_SPEC, current: track.pan });
    for (const [sid, s] of Object.entries(track.sends ?? {})) {
      const bus = project.tracks[s.target]?.name ?? "bus";
      out.push({
        key: sendLane(sid),
        label: `Send → ${bus}`,
        spec: { ...VOLUME_SPEC, id: sid, label: `Send → ${bus}` },
        current: s.levelDb,
      });
    }
  }
  const inserts = track ? track.inserts : project.master.inserts;
  for (const [iid, ins] of sortedInserts(inserts)) {
    if (ins.kind === PLUGIN_KIND) {
      const name = ins.plugin?.name ?? "Plugin";
      for (const p of automatablePluginParams(pluginParams(iid))) {
        out.push({
          key: insertLane(iid, String(p.id)),
          label: `${name}: ${p.name}`,
          spec: pluginSpec(p),
          current: ins.params[String(p.id)] ?? p.value,
        });
      }
      continue;
    }
    const spec = deviceSpec(ins.kind);
    for (const p of spec?.params ?? []) {
      out.push({ key: insertLane(iid, p.id), label: `${spec!.label}: ${p.label}`, spec: p, current: paramValue(p, ins.params) });
    }
  }
  if (track?.kind === "instrument" && track.instrument && owner !== null) {
    const instr = track.instrument;
    if (instr.kind === PLUGIN_KIND) {
      const name = instr.plugin?.name ?? "Instrument";
      for (const p of automatablePluginParams(pluginParams(instrumentSlot(owner)))) {
        out.push({
          key: instrumentLane(String(p.id)),
          label: `${name}: ${p.name}`,
          spec: pluginSpec(p),
          current: instr.params[String(p.id)] ?? p.value,
        });
      }
    } else {
      const spec = deviceSpec(instr.kind);
      for (const p of spec?.params ?? []) {
        out.push({ key: instrumentLane(p.id), label: `${spec!.label}: ${p.label}`, spec: p, current: paramValue(p, instr.params) });
      }
    }
  }
  // Lanes with points whose control isn't known here (a plugin this machine
  // doesn't have): drawn on the range their points span.
  const points = automationOf(project, owner);
  for (const lane of usedLanes(points)) {
    if (out.some((d) => d.key === lane)) continue;
    const values = Object.values(points)
      .filter((p) => p.lane === lane)
      .map((p) => p.value);
    const lo = Math.min(0, ...values);
    const hi = Math.max(1, ...values);
    out.push({ key: lane, label: lane, spec: { id: lane, label: lane, min: lo, max: hi, default: lo, unit: "" }, current: lo });
  }
  return out;
}

export const automationOf = (project: ProjectJSON, owner: AutomationOwner): Record<Id, AutomationPoint> =>
  (owner === null ? project.master.automation : project.tracks[owner]?.automation) ?? {};

/** Lanes that have points, in a stable order. */
export function usedLanes(points: Record<Id, AutomationPoint>): string[] {
  return [...new Set(Object.values(points).map((p) => p.lane))].sort();
}

/** A lane's points sorted by tick (ties by id, as the engine orders them). */
export function lanePoints(points: Record<Id, AutomationPoint>, lane: string): [Id, AutomationPoint][] {
  return Object.entries(points)
    .filter(([, p]) => p.lane === lane && Number.isFinite(p.value))
    .sort(([a, pa], [b, pb]) => pa.tick - pb.tick || (a < b ? -1 : a > b ? 1 : 0));
}

/** The value of sorted points at `tick`: straight lines, holding at both ends. */
export function valueAt(points: [Id, AutomationPoint][], tick: number): number | null {
  if (points.length === 0) return null;
  const first = points[0][1];
  if (tick <= first.tick) return first.value;
  let i = 0;
  while (i < points.length && points[i][1].tick <= tick) i++;
  const a = points[i - 1][1];
  const b = points[i]?.[1];
  if (!b) return a.value;
  if (b.tick <= a.tick) return b.value;
  return a.value + ((b.value - a.value) * (tick - a.tick)) / (b.tick - a.tick);
}

/** The value a control shows at `tick`: its automation if the lane has points, else `fallback`. */
export function automatedValue(
  project: ProjectJSON,
  owner: AutomationOwner,
  lane: string,
  tick: number,
  fallback: number,
): number {
  return valueAt(lanePoints(automationOf(project, owner), lane), tick) ?? fallback;
}

export const hasLane = (project: ProjectJSON, owner: AutomationOwner, lane: string) =>
  Object.values(automationOf(project, owner)).some((p) => p.lane === lane);

/** Writing automation: the smallest gap between written points, in ticks. */
export const WRITE_MIN_TICKS = 960 / 16;

/** One lane's writing pass while playing: the last point written, and the last one kept. */
export interface WritePass {
  tick: number;
  id: Id;
  /** Points closer than WRITE_MIN_TICKS after this one are provisional. */
  anchor: number;
}

/**
 * What writing a value at `tick` does to the lane: erase from `eraseFrom`
 * (exclusive) to `tick` (null erases nothing, at the start of a pass),
 * remove `replace` (the previous provisional point, to thin the lane out),
 * then add a point; `pass` is the state to keep (its `id` is the new point's).
 */
export function nextWrite(
  last: WritePass | null,
  tick: number,
): { eraseFrom: number | null; replace: Id | null; pass: Omit<WritePass, "id"> } {
  if (!last || tick < last.tick) return { eraseFrom: null, replace: null, pass: { tick, anchor: tick } };
  const close = tick - last.anchor < WRITE_MIN_TICKS;
  const provisional = last.tick !== last.anchor;
  return {
    eraseFrom: last.tick,
    replace: close && provisional ? last.id : null,
    pass: { tick, anchor: close ? last.anchor : tick },
  };
}
