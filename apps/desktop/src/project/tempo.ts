// Tick <-> seconds conversion. Mirrors crates/daw-model/src/tempo.rs.
import type { TempoPoint } from "./types";

interface Segment {
  tick: number;
  secs: number;
  secsPerTick: number;
  timeSig: [number, number];
}

export class TempoMap {
  readonly segments: Segment[];

  constructor(
    readonly ticksPerQuarter: number,
    points: TempoPoint[],
  ) {
    const pts = points
      .filter((p) => Number.isFinite(p.bpm) && p.bpm > 0)
      .sort((a, b) => a.tick - b.tick)
      .filter((p, i, arr) => i === 0 || p.tick !== arr[i - 1].tick);
    if (pts.length === 0 || pts[0].tick > 0) {
      pts.unshift({ tick: 0, bpm: pts[0]?.bpm ?? 120, timeSig: [4, 4] });
    }
    this.segments = [];
    for (const p of pts) {
      const prev = this.segments[this.segments.length - 1];
      const secs = prev ? prev.secs + (p.tick - prev.tick) * prev.secsPerTick : 0;
      this.segments.push({
        tick: p.tick,
        secs,
        secsPerTick: 60 / p.bpm / ticksPerQuarter,
        timeSig: p.timeSig,
      });
    }
  }

  private segmentForTick(tick: number): Segment {
    let seg = this.segments[0];
    for (const s of this.segments) {
      if (s.tick <= tick) seg = s;
      else break;
    }
    return seg;
  }

  tickToSeconds(tick: number): number {
    const s = this.segmentForTick(tick);
    return s.secs + (tick - s.tick) * s.secsPerTick;
  }

  secondsToTick(secs: number): number {
    let seg = this.segments[0];
    for (const s of this.segments) {
      if (s.secs <= secs) seg = s;
      else break;
    }
    return seg.tick + (secs - seg.secs) / seg.secsPerTick;
  }

  secondsPerTickAt(tick: number): number {
    return this.segmentForTick(tick).secsPerTick;
  }

  bpmAt(tick: number): number {
    return 60 / (this.segmentForTick(tick).secsPerTick * this.ticksPerQuarter);
  }

  ticksPerBar(tick = 0): number {
    return this.meterAt(tick).ticksPerBar;
  }

  /**
   * Where the time signature changes, with each change's first bar number
   * (0-based). A change that isn't on a bar line starts a new bar anyway.
   */
  get meters(): Meter[] {
    if (this.meterCache) return this.meterCache;
    const out: Meter[] = [];
    for (const s of this.segments) {
      const [num, den] = s.timeSig;
      const ticksPerBar = (this.ticksPerQuarter * 4 * Math.max(1, num)) / Math.max(1, den);
      const prev = out[out.length - 1];
      if (prev && prev.ticksPerBar === ticksPerBar && prev.timeSig[0] === num && prev.timeSig[1] === den) continue;
      const bar = prev ? prev.bar + Math.ceil((s.tick - prev.tick) / prev.ticksPerBar - 1e-9) : 0;
      out.push({ tick: s.tick, bar, ticksPerBar, timeSig: [num, den] });
    }
    this.meterCache = out;
    return out;
  }

  private meterCache: Meter[] | null = null;

  private meterAt(tick: number): Meter {
    const ms = this.meters;
    let m = ms[0];
    for (const x of ms) {
      if (x.tick <= tick) m = x;
      else break;
    }
    return m;
  }

  /** The 0-based bar `tick` is in, and where that bar starts. */
  barAt(tick: number): { bar: number; start: number; ticksPerBar: number; timeSig: [number, number] } {
    const m = this.meterAt(tick);
    const n = Math.floor(Math.max(0, tick - m.tick) / m.ticksPerBar);
    return { bar: m.bar + n, start: m.tick + n * m.ticksPerBar, ticksPerBar: m.ticksPerBar, timeSig: m.timeSig };
  }

  /** The tick where 0-based bar `bar` starts. */
  barStart(bar: number): number {
    const ms = this.meters;
    let m = ms[0];
    for (const x of ms) {
      if (x.bar <= bar) m = x;
      else break;
    }
    return m.tick + (bar - m.bar) * m.ticksPerBar;
  }

  /** The nearest bar line to `tick`. */
  nearestBar(tick: number): number {
    const b = this.barAt(tick);
    const next = this.barStart(b.bar + 1);
    return tick - b.start <= next - tick ? b.start : next;
  }

  /** "bar.beat.tick", 1-based, following time signature changes. */
  formatBarsBeats(tick: number): string {
    const t = Math.max(0, Math.floor(tick));
    const b = this.barAt(t);
    const ticksPerBeat = (this.ticksPerQuarter * 4) / Math.max(1, b.timeSig[1]);
    const into = t - b.start;
    const beat = Math.floor(into / ticksPerBeat) + 1;
    const sub = Math.floor(into % ticksPerBeat);
    return `${b.bar + 1}.${beat}.${String(sub).padStart(3, "0")}`;
  }

  /** The tempo points as given, sorted (what the document holds). */
  get points(): TempoPoint[] {
    return this.segments.map((s) => ({
      tick: s.tick,
      bpm: 60 / (s.secsPerTick * this.ticksPerQuarter),
      timeSig: s.timeSig,
    }));
  }
}

export interface Meter {
  tick: number;
  /** 0-based bar number of the first bar in this meter. */
  bar: number;
  ticksPerBar: number;
  timeSig: [number, number];
}

export function formatSeconds(secs: number): string {
  const s = Math.max(0, secs);
  const m = Math.floor(s / 60);
  const rest = s - m * 60;
  return `${m}:${rest.toFixed(3).padStart(6, "0")}`;
}
