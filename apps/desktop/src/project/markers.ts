// Markers and the loop range, as the UI reads them.

import type { TempoMap } from "./tempo";
import type { Id, LoopRange, Marker, ProjectJSON } from "./types";

export type MarkerEntry = [Id, Marker];

/** Markers in timeline order (ties by id, so everyone sees the same order). */
export function sortedMarkers(project: ProjectJSON): MarkerEntry[] {
  return Object.entries(project.markers ?? {}).sort(([a, ma], [b, mb]) => ma.tick - mb.tick || a.localeCompare(b));
}

/** The first marker after `tick` (more than `slack` ticks after it). */
export function nextMarker(project: ProjectJSON, tick: number, slack = 1): MarkerEntry | undefined {
  return sortedMarkers(project).find(([, m]) => m.tick > tick + slack);
}

/**
 * The last marker before `tick`. Within `slack` ticks after a marker counts
 * as on it, so pressing "previous" while playing just past one goes to the
 * one before.
 */
export function previousMarker(project: ProjectJSON, tick: number, slack = 1): MarkerEntry | undefined {
  return sortedMarkers(project)
    .reverse()
    .find(([, m]) => m.tick < tick - slack);
}

/** A name for a new marker: "Marker 3" after "Marker 1" and "Marker 2". */
export function nextMarkerName(project: ProjectJSON): string {
  const used = new Set(Object.values(project.markers ?? {}).map((m) => m.name));
  for (let n = 1; ; n++) {
    if (!used.has(`Marker ${n}`)) return `Marker ${n}`;
  }
}

/** The loop range if it's usable (two people can race it into an empty one). */
export function validLoop(project: ProjectJSON): LoopRange | undefined {
  const l = project.loop;
  return l && l.endTick > l.startTick && l.startTick >= 0 ? l : undefined;
}

/**
 * The section around `tick`: from the marker at or before it to the next
 * one. Without a marker on one side, the bar edge on that side.
 */
export function sectionAround(project: ProjectJSON, tick: number, tempo: TempoMap): LoopRange {
  const sorted = sortedMarkers(project);
  const before = [...sorted].reverse().find(([, m]) => m.tick <= tick);
  const after = sorted.find(([, m]) => m.tick > tick);
  const bar = tempo.barAt(Math.max(0, tick));
  const startTick = before ? before[1].tick : bar.start;
  const endTick = after ? after[1].tick : bar.start + bar.ticksPerBar;
  return { startTick: Math.max(0, startTick), endTick: Math.max(startTick + 1, endTick) };
}
