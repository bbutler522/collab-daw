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
});
