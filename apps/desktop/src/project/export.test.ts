import { describe, expect, it } from "vitest";
import { describeLevels, rangeFor, safeFileName, songEndTick, stemTracks } from "./export";
import { TempoMap } from "./tempo";
import type { ProjectJSON, Track } from "./types";

const track = (order: number, fields: Partial<Track> = {}): Track => ({
  name: `T${order}`,
  kind: "audio",
  color: "#fff",
  order,
  volumeDb: 0,
  pan: 0,
  mute: false,
  solo: false,
  clips: { c: { startTick: order * 100, lengthTicks: 960, offsetTicks: 0, gainDb: 0, source: { kind: "audio", assetId: "a" } } },
  ...fields,
});

const project = (tracks: Record<string, Track>): ProjectJSON => ({
  meta: { name: "Song", ticksPerQuarter: 960, schemaVersion: 4 },
  tempoMap: [{ tick: 0, bpm: 120, timeSig: [4, 4] }],
  tracks,
  assets: {},
  master: { volumeDb: 0, inserts: {} },
});

describe("export choices", () => {
  it("picks stems like the engine: unmuted sources with clips, in order", () => {
    const p = project({
      b: track(2),
      a: track(1),
      muted: track(3, { mute: true }),
      empty: track(4, { clips: {} }),
      bus: track(5, { kind: "bus", clips: {} }),
    });
    expect(stemTracks(p)).toEqual(["a", "b"]);
    p.tracks.b.solo = true;
    expect(stemTracks(p)).toEqual(["b"]);
  });

  it("finds the song's end", () => {
    expect(songEndTick(project({ a: track(1), b: track(3) }))).toBe(300 + 960);
    expect(songEndTick(project({}))).toBe(0);
  });

  it("turns bars into ticks", () => {
    const tempo = new TempoMap(960, [{ tick: 0, bpm: 120, timeSig: [4, 4] }]);
    expect(rangeFor({ range: "song", fromBar: 3, toBar: 5 }, tempo)).toEqual({ startTick: 0, endTick: null, tail: true });
    expect(rangeFor({ range: "bars", fromBar: 3, toBar: 5 }, tempo)).toEqual({
      startTick: 2 * 3840,
      endTick: 4 * 3840,
      tail: false,
    });
    expect(rangeFor({ range: "loop", fromBar: 1, toBar: 2 }, tempo, { startTick: 960, endTick: 4800 })).toEqual({
      startTick: 960,
      endTick: 4800,
      tail: false,
    });
    expect(rangeFor({ range: "loop", fromBar: 1, toBar: 2 }, tempo).endTick).toBeNull();
    // An empty range becomes one bar.
    expect(rangeFor({ range: "bars", fromBar: 5, toBar: 2 }, tempo).endTick).toBe(5 * 3840);
  });

  it("makes safe file names", () => {
    expect(safeFileName("Drums/Bus: 1?")).toBe("Drums-Bus- 1-");
    expect(safeFileName(" .. ")).toBe("Untitled");
  });

  it("describes levels and warns about clipping", () => {
    const f = { path: "x", trackId: null, peakDb: 1.24, lufs: -9.04, seconds: 3 };
    expect(describeLevels(f, "int24")).toBe("-9.0 LUFS · peak +1.2 dBFS · clipped: turn on Normalize or lower the master");
    expect(describeLevels(f, "float32")).toBe("-9.0 LUFS · peak +1.2 dBFS");
    expect(describeLevels({ ...f, peakDb: null, lufs: null }, "int16")).toBe("silent");
  });
});
