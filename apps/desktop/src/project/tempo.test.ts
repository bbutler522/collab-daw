import { describe, expect, it } from "vitest";
import { TempoMap, formatSeconds } from "./tempo";

const pt = (tick: number, bpm: number) => ({ tick, bpm, timeSig: [4, 4] as [number, number] });

describe("TempoMap", () => {
  it("converts at constant tempo", () => {
    const m = new TempoMap(960, [pt(0, 120)]);
    expect(m.tickToSeconds(960)).toBe(0.5);
    expect(m.secondsToTick(1)).toBe(1920);
    expect(m.ticksPerBar()).toBe(3840);
  });

  it("handles tempo changes and unsorted points (same as the Rust side)", () => {
    const m = new TempoMap(960, [pt(3840, 60), pt(0, 120)]);
    expect(m.tickToSeconds(3840)).toBe(2);
    expect(m.tickToSeconds(4800)).toBe(3);
    expect(m.secondsToTick(3)).toBe(4800);
  });

  it("formats positions", () => {
    const m = new TempoMap(960, [pt(0, 120)]);
    expect(m.formatBarsBeats(0)).toBe("1.1.000");
    expect(m.formatBarsBeats(3840 + 960 + 240)).toBe("2.2.240");
    expect(formatSeconds(61.5)).toBe("1:01.500");
  });

  it("numbers bars across time signature changes", () => {
    const m = new TempoMap(960, [pt(0, 120), { tick: 7680, bpm: 120, timeSig: [3, 4] }, pt(7680 + 2880 * 2, 90)]);
    expect(m.barAt(7680 - 1).bar).toBe(1);
    expect(m.barAt(7680)).toEqual({ bar: 2, start: 7680, ticksPerBar: 2880, timeSig: [3, 4] });
    expect(m.formatBarsBeats(7680 + 2880 + 960)).toBe("4.2.000");
    // Back to 4/4 two bars of 3/4 later.
    expect(m.barStart(4)).toBe(7680 + 5760);
    expect(m.barStart(5)).toBe(7680 + 5760 + 3840);
    expect(m.ticksPerBar(8000)).toBe(2880);
    expect(m.nearestBar(7680 + 1500)).toBe(7680 + 2880);
    // A tempo-only change doesn't start a new meter.
    expect(m.meters.length).toBe(3);
    expect(new TempoMap(960, [pt(0, 120), pt(1920, 100)]).meters.length).toBe(1);
  });
});
