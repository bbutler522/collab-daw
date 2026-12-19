// Plugin slots, frozen renders and who renders them. Pure functions over
// the project JSON, so they're easy to test.

import type { Id, Insert, PluginRef, ProjectJSON, Track } from "./types";
import { PLUGIN_KIND } from "./types";

/** The engine's slot id for a track's plugin instrument. */
export const instrumentSlot = (trackId: Id) => `instrument:${trackId}`;

/** `format:id`, the key plugins are matched by across machines. */
export const pluginKey = (p: Pick<PluginRef, "format" | "id">) => `${p.format}:${p.id}`;

/** Where a plugin slot lives in the document. */
export type SlotAddress =
  | { kind: "insert"; owner: Id | null; insertId: Id }
  | { kind: "instrument"; trackId: Id };

export interface PluginSlotInfo {
  /** The engine's slot id: the insert id, or `instrument:<track>`. */
  slot: string;
  address: SlotAddress;
  plugin: PluginRef;
  params: Record<string, number>;
  stateKey?: string;
  /** The track it's on; null for the master. */
  trackId: Id | null;
}

const isPluginInsert = (i: Insert): i is Insert & { plugin: PluginRef } =>
  i.kind === PLUGIN_KIND && !!i.plugin;

export const sortedInserts = (inserts: Record<Id, Insert> | undefined) =>
  Object.entries(inserts ?? {}).sort(([a, x], [b, y]) => x.order - y.order || a.localeCompare(b));

/** Every plugin in the project, the way the engine numbers them. */
export function pluginSlots(project: ProjectJSON): PluginSlotInfo[] {
  const out: PluginSlotInfo[] = [];
  const inserts = (owner: Id | null, map: Record<Id, Insert> | undefined) => {
    for (const [insertId, ins] of sortedInserts(map)) {
      if (!isPluginInsert(ins)) continue;
      out.push({
        slot: insertId,
        address: { kind: "insert", owner, insertId },
        plugin: ins.plugin,
        params: ins.params ?? {},
        stateKey: ins.stateKey,
        trackId: owner,
      });
    }
  };
  for (const [trackId, t] of Object.entries(project.tracks)) {
    const instr = t.instrument;
    if (t.kind === "instrument" && instr?.kind === PLUGIN_KIND && instr.plugin) {
      out.push({
        slot: instrumentSlot(trackId),
        address: { kind: "instrument", trackId },
        plugin: instr.plugin,
        params: instr.params ?? {},
        stateKey: instr.stateKey,
        trackId,
      });
    }
    inserts(trackId, t.inserts);
  }
  inserts(null, project.master.inserts);
  return out;
}

export function findSlot(project: ProjectJSON, slot: string): PluginSlotInfo | undefined {
  return pluginSlots(project).find((s) => s.slot === slot);
}

/** The last plugin insert on a track, in processing order (a freeze covers up to it). */
export function lastPluginInsert(track: Track): Id | null {
  const plugins = sortedInserts(track.inserts).filter(([, i]) => isPluginInsert(i));
  return plugins.length ? plugins[plugins.length - 1][0] : null;
}

/** Whether a track uses any plugin a freeze would cover. Buses can't be frozen. */
export function isFreezable(track: Track): boolean {
  if (track.kind === "bus") return false;
  const instrument = track.kind === "instrument" && track.instrument?.kind === PLUGIN_KIND && !!track.instrument.plugin;
  return instrument || lastPluginInsert(track) !== null;
}

/** The plugins a freeze of this track covers. */
export function freezePlugins(track: Track): PluginRef[] {
  const out: PluginRef[] = [];
  if (track.kind === "instrument" && track.instrument?.kind === PLUGIN_KIND && track.instrument.plugin) {
    out.push(track.instrument.plugin);
  }
  const through = lastPluginInsert(track);
  if (through) {
    for (const [id, ins] of sortedInserts(track.inserts)) {
      if (isPluginInsert(ins)) out.push(ins.plugin);
      if (id === through) break;
    }
  }
  return out;
}

/** JSON with sorted keys, so equal values always give equal text. */
function canonical(v: unknown): string {
  if (Array.isArray(v)) return `[${v.map(canonical).join(",")}]`;
  if (v && typeof v === "object") {
    const entries = Object.entries(v as Record<string, unknown>)
      .filter(([, x]) => x !== undefined)
      .sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0));
    return `{${entries.map(([k, x]) => `${JSON.stringify(k)}:${canonical(x)}`).join(",")}}`;
  }
  return JSON.stringify(v ?? null);
}

/** 64-bit FNV-1a as hex (two 32-bit halves; collisions only matter as a missed refresh). */
function fnv1a64(text: string): string {
  let h1 = 0x811c9dc5;
  let h2 = 0xcbf29ce4;
  for (let i = 0; i < text.length; i++) {
    const c = text.charCodeAt(i);
    h1 = Math.imul(h1 ^ c, 0x01000193) >>> 0;
    h2 = Math.imul(h2 ^ c ^ (h1 >>> 7), 0x01000193) >>> 0;
  }
  return h1.toString(16).padStart(8, "0") + h2.toString(16).padStart(8, "0");
}

/**
 * A fingerprint of everything a track's freeze sounds like: its clips and
 * the audio they use, its instrument, the inserts the freeze covers (with
 * their order, bypass, parameters and state) and the tempo. Mixer settings
 * after the freeze point don't count: they stay live.
 */
export function freezeHash(project: ProjectJSON, trackId: Id): string | null {
  const t = project.tracks[trackId];
  if (!t || !isFreezable(t)) return null;
  const through = lastPluginInsert(t);
  const covered: [Id, Insert][] = [];
  if (through) {
    for (const [id, ins] of sortedInserts(t.inserts)) {
      covered.push([id, ins]);
      if (id === through) break;
    }
  }
  // Automation of what the render covers (left out when there is none, so
  // renders from before automation existed stay current).
  const automation = Object.values(t.automation ?? {})
    .filter(
      (p) =>
        (t.kind === "instrument" && p.lane.startsWith("instrument/")) ||
        covered.some(([id]) => p.lane.startsWith(`insert/${id}/`)),
    )
    .map((p) => [p.lane, p.tick, p.value] as const)
    .sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : a[1] - b[1] || a[2] - b[2]));
  return fnv1a64(
    canonical({
      ...(automation.length ? { automation } : {}),
      tempo: project.tempoMap,
      kind: t.kind,
      clips: t.clips,
      instrument: t.kind === "instrument" ? t.instrument ?? null : null,
      // Order as a sequence, not the fractional keys themselves.
      inserts: covered.map(([id, i]) => ({ id, kind: i.kind, bypass: i.bypass, params: i.params, plugin: i.plugin, stateKey: i.stateKey })),
    }),
  );
}

/** Tracks whose freeze is missing or out of date. */
export function staleFreezes(project: ProjectJSON): Id[] {
  return Object.keys(project.tracks).filter((id) => {
    const hash = freezeHash(project, id);
    return hash !== null && project.tracks[id].freeze?.hash !== hash;
  });
}

/** What each person says about their plugins, in presence. */
export interface PluginPresence {
  /** Whether their app can render freezes (it has the plugin host). */
  canFreeze: boolean;
  /** `format:id` of plugins in the project they don't have. */
  missing: string[];
}

/**
 * Who should render a track's freeze: of the people here who can freeze
 * and have every plugin it covers, the one with the lowest client id. So
 * exactly one machine does the work, and the choice moves on by itself
 * when that person leaves. Returns null if nobody can.
 */
export function electRenderer(
  plugins: PluginRef[],
  people: { clientId: number; plugins?: PluginPresence | null }[],
): number | null {
  const keys = plugins.map(pluginKey);
  const able = people
    .filter((p) => p.plugins?.canFreeze && !keys.some((k) => p.plugins!.missing.includes(k)))
    .map((p) => p.clientId)
    .sort((a, b) => a - b);
  return able[0] ?? null;
}
