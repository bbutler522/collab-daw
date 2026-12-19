import { describe, expect, it } from "vitest";
import {
  addAsset,
  addClip,
  addTrack,
  createProjectDoc,
  docToJSON,
  moveTempoChange,
  removeTempoChange,
  setClipSourceBpm,
  setClipStretch,
  setTempoAt,
  setTempoChange,
} from "./doc";

function setup() {
  const doc = createProjectDoc();
  addAsset(doc, {
    name: "loop.wav",
    sha256: "abc",
    durationSamples: 48000 * 4,
    sampleRate: 48000,
    channels: 2,
    storageKey: "assets/abc",
  });
  const t = addTrack(doc, { name: "Loop" });
  // 2 bars at 120 BPM = 4 s.
  const c = addClip(doc, t, { startTick: 3840, lengthTicks: 7680, offsetTicks: 960, gainDb: 0, source: { kind: "audio", assetId: "abc" } });
  return { doc, t, c };
}

describe("tempo changes", () => {
  it("adds, edits, moves and removes changes, keeping the first at 0", () => {
    const { doc } = setup();
    setTempoChange(doc, 7680, { bpm: 90 });
    setTempoChange(doc, 15360, { timeSig: [3, 4] });
    expect(docToJSON(doc).tempoMap).toEqual([
      { tick: 0, bpm: 120, timeSig: [4, 4] },
      { tick: 7680, bpm: 90, timeSig: [4, 4] },
      { tick: 15360, bpm: 90, timeSig: [3, 4] },
    ]);
    setTempoChange(doc, 7680, { bpm: 1000 });
    expect(docToJSON(doc).tempoMap[1].bpm).toBe(90);
    moveTempoChange(doc, 7680, 11520);
    removeTempoChange(doc, 15360);
    removeTempoChange(doc, 0);
    setTempoAt(doc, 12000, 100);
    expect(docToJSON(doc).tempoMap).toEqual([
      { tick: 0, bpm: 120, timeSig: [4, 4] },
      { tick: 11520, bpm: 100, timeSig: [4, 4] },
    ]);
  });

  it("keeps audio at its own speed unless it follows the tempo", () => {
    const { doc, t, c } = setup();
    setTempoAt(doc, 0, 60);
    // Same 4 s of audio at half the tempo: half the ticks. The offset (0.25 s) too.
    let clip = docToJSON(doc).tracks[t].clips[c];
    expect([clip.startTick, clip.lengthTicks, clip.offsetTicks]).toEqual([3840, 3840, 480]);

    setTempoAt(doc, 0, 120);
    setClipStretch(doc, t, c, true);
    clip = docToJSON(doc).tracks[t].clips[c];
    expect(clip.stretch).toEqual({ bpm: 120 });
    expect(clip.lengthTicks).toBe(7680);
    // Following clips keep their ticks when the tempo changes.
    setTempoAt(doc, 0, 90);
    clip = docToJSON(doc).tracks[t].clips[c];
    expect([clip.lengthTicks, clip.offsetTicks]).toEqual([7680, 960]);

    // The loop was really played at 60: twice the ticks for the same audio.
    setClipSourceBpm(doc, t, c, 60);
    clip = docToJSON(doc).tracks[t].clips[c];
    expect([clip.lengthTicks, clip.offsetTicks, clip.stretch?.bpm]).toEqual([3840, 480, 60]);

    // Off again at 90 BPM: 4 s of source = 6 beats.
    setClipStretch(doc, t, c, false);
    clip = docToJSON(doc).tracks[t].clips[c];
    expect(clip.stretch).toBeUndefined();
    expect([clip.lengthTicks, clip.offsetTicks]).toEqual([5760, 720]);
  });
});
