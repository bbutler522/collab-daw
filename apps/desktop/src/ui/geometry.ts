// Timeline coordinate helpers. The timeline's x axis is musical time: a
// fixed number of pixels per quarter note (the zoom level).

import type { TempoMap } from "../project/tempo";

export const TRACK_HEIGHT = 100;
export const HEADER_WIDTH = 248;
export const RULER_HEIGHT = 32;
export const MIN_PX_PER_QUARTER = 6;
export const MAX_PX_PER_QUARTER = 480;

export interface View {
  pxPerQuarter: number;
  ticksPerQuarter: number;
}

export const tickToPx = (v: View, tick: number) => (tick / v.ticksPerQuarter) * v.pxPerQuarter;
export const pxToTick = (v: View, px: number) => (px / v.pxPerQuarter) * v.ticksPerQuarter;

/** Grid step in ticks: the finest musical division at least `minPx` wide. */
export function gridTicks(v: View, tempo: TempoMap, minPx = 14): number {
  const tpq = v.ticksPerQuarter;
  const bar = tempo.ticksPerBar();
  const candidates = [tpq / 8, tpq / 4, tpq / 2, tpq, bar, bar * 2, bar * 4, bar * 8, bar * 16];
  return candidates.find((t) => tickToPx(v, t) >= minPx) ?? candidates[candidates.length - 1];
}

export function snap(tick: number, grid: number, enabled: boolean): number {
  return enabled ? Math.round(tick / grid) * grid : Math.round(tick);
}
