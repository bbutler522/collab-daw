import { describe, expect, it } from "vitest";
import {
  addMarker,
  createProjectDoc,
  createUndoManager,
  docFromJSON,
  docToJSON,
  removeMarker,
  restoreVersion,
  saveVersion,
  setLoopRange,
  updateMarker,
} from "./doc";
import { TempoMap } from "./tempo";
import { nextMarker, nextMarkerName, previousMarker, sectionAround, sortedMarkers, validLoop } from "./markers";

describe("markers and loop", () => {
  it("adds, renames, moves and removes markers, undoably", () => {
    const doc = createProjectDoc();
    const undo = createUndoManager(doc);
    const a = addMarker(doc, 3840, "Verse");
    undo.stopCapturing();
    updateMarker(doc, a, { name: "Chorus", tick: -5 });
    expect(docToJSON(doc).markers).toEqual({ [a]: { tick: 0, name: "Chorus" } });
    undo.stopCapturing();
    undo.undo();
    expect(docToJSON(doc).markers?.[a]).toEqual({ tick: 3840, name: "Verse" });
    removeMarker(doc, a);
    expect(docToJSON(doc).markers).toEqual({});
  });

  it("orders the loop range and drops empty ones", () => {
    const doc = createProjectDoc();
    expect(docToJSON(doc).loop).toBeUndefined();
    setLoopRange(doc, 7680, 3840);
    expect(docToJSON(doc).loop).toEqual({ startTick: 3840, endTick: 7680 });
    setLoopRange(doc, 100, 100);
    expect(docToJSON(doc).loop).toBeUndefined();
    setLoopRange(doc, 0, 960);
    setLoopRange(doc, null);
    expect(docToJSON(doc).loop).toBeUndefined();
  });

  it("saves, loads and restores markers and the loop with the song", () => {
    const doc = createProjectDoc();
    addMarker(doc, 960, "Intro");
    setLoopRange(doc, 0, 3840);
    const json = docToJSON(doc);
    const loaded = docToJSON(docFromJSON(json).doc);
    expect(loaded.markers).toEqual(json.markers);
    expect(loaded.loop).toEqual({ startTick: 0, endTick: 3840 });

    const v = saveVersion(doc, "v1", "me");
    addMarker(doc, 1920, "Extra");
    setLoopRange(doc, null);
    restoreVersion(doc, v, "me");
    expect(Object.values(docToJSON(doc).markers ?? {}).map((m) => m.name)).toEqual(["Intro"]);
    expect(docToJSON(doc).loop).toEqual({ startTick: 0, endTick: 3840 });
  });

  it("finds neighbours, sections and names", () => {
    const doc = createProjectDoc();
    addMarker(doc, 3840, "B");
    addMarker(doc, 0, "A");
    addMarker(doc, 7680, "Marker 1");
    const p = docToJSON(doc);
    expect(sortedMarkers(p).map(([, m]) => m.name)).toEqual(["A", "B", "Marker 1"]);
    expect(nextMarker(p, 0)?.[1].name).toBe("B");
    expect(nextMarker(p, 7680)).toBeUndefined();
    expect(previousMarker(p, 3840)?.[1].name).toBe("A");
    expect(previousMarker(p, 3900, 120)?.[1].name).toBe("A");
    const tempo = new TempoMap(960, [{ tick: 0, bpm: 120, timeSig: [4, 4] }]);
    expect(sectionAround(p, 5000, tempo)).toEqual({ startTick: 3840, endTick: 7680 });
    expect(sectionAround(p, 9000, tempo)).toEqual({ startTick: 7680, endTick: 11520 });
    expect(nextMarkerName(p)).toBe("Marker 2");
    expect(validLoop({ ...p, loop: { startTick: 10, endTick: 5 } })).toBeUndefined();
  });
});
