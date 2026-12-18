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
    const [num, den] = this.segmentForTick(tick).timeSig;
    return (this.ticksPerQuarter * 4 * num) / den;
  }

  /** "bar.beat.tick", 1-based, assuming one time signature (milestone 1). */
  formatBarsBeats(tick: number): string {
    const [, den] = this.segments[0].timeSig;
    const ticksPerBeat = (this.ticksPerQuarter * 4) / den;
    const perBar = this.ticksPerBar();
    const t = Math.max(0, Math.floor(tick));
    const bar = Math.floor(t / perBar) + 1;
    const beat = Math.floor((t % perBar) / ticksPerBeat) + 1;
    const sub = Math.floor(t % ticksPerBeat);
    return `${bar}.${beat}.${String(sub).padStart(3, "0")}`;
  }
}

export function formatSeconds(secs: number): string {
  const s = Math.max(0, secs);
  const m = Math.floor(s / 60);
  const rest = s - m * 60;
  return `${m}:${rest.toFixed(3).padStart(6, "0")}`;
}
