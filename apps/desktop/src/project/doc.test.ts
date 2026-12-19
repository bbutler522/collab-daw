import { describe, expect, it } from "vitest";
import * as Y from "yjs";
import {
  addAsset,
  addClip,
  addTakes,
  addTrack,
  createProjectDoc,
  createUndoManager,
  docFromJSON,
  docToJSON,
  initProjectDoc,
  isInitialized,
  duplicateClip,
  moveClip,
  removeTrack,
  setAssetPeaksKey,
  setTempo,
  splitClip,
  updateTrack,
} from "./doc";
import type { Asset, Clip } from "./types";

const asset: Asset = {
  name: "kick.wav",
  sha256: "abc",
  durationSamples: 96000,
  sampleRate: 48000,
  channels: 2,
  storageKey: "assets/abc",
};

const clip = (over: Partial<Clip> = {}): Clip => ({
  startTick: 0,
  lengthTicks: 1920,
  offsetTicks: 0,
  gainDb: 0,
  source: { kind: "audio", assetId: "abc" },
  ...over,
});

function setup() {
  const doc = createProjectDoc("Song");
  addAsset(doc, asset);
  const t1 = addTrack(doc);
  const t2 = addTrack(doc);
  const c = addClip(doc, t1, clip({ startTick: 960 }));
  return { doc, t1, t2, c };
}

describe("project doc", () => {
  it("produces the JSON shape the engine expects", () => {
    const { doc, t1, c } = setup();
    const json = docToJSON(doc);
    expect(json.meta).toEqual({ name: "Song", ticksPerQuarter: 960, schemaVersion: 7 });
    expect(json.tempoMap).toEqual([{ tick: 0, bpm: 120, timeSig: [4, 4] }]);
    expect(json.assets.abc).toEqual(asset);
    expect(json.tracks[t1]).toMatchObject({ name: "Track 1", kind: "audio", order: 1 });
    expect(json.tracks[t1].clips[c]).toEqual(clip({ startTick: 960 }));
  });

  it("orders new tracks after existing ones", () => {
    const { doc, t1, t2 } = setup();
    const json = docToJSON(doc);
    expect(json.tracks[t2].order).toBeGreaterThan(json.tracks[t1].order);
  });

  it("moves clips across tracks keeping the id", () => {
    const { doc, t1, t2, c } = setup();
    moveClip(doc, t1, c, t2, 3840);
    const json = docToJSON(doc);
    expect(json.tracks[t1].clips[c]).toBeUndefined();
    expect(json.tracks[t2].clips[c].startTick).toBe(3840);
  });

  it("splits a clip into two that play the same audio", () => {
    const { doc, t1, c } = setup();
    expect(splitClip(doc, t1, c, 960)).toBeNull(); // at the edge: no-op
    const right = splitClip(doc, t1, c, 960 + 480)!;
    const clips = docToJSON(doc).tracks[t1].clips;
    expect(clips[c]).toMatchObject({ startTick: 960, lengthTicks: 480, offsetTicks: 0 });
    expect(clips[right]).toMatchObject({ startTick: 1440, lengthTicks: 1440, offsetTicks: 480 });
  });

  it("duplicates a clip right after itself", () => {
    const { doc, t1, c } = setup();
    const copy = duplicateClip(doc, t1, c)!;
    expect(docToJSON(doc).tracks[t1].clips[copy].startTick).toBe(960 + 1920);
  });

  it("dedupes assets by hash", () => {
    const { doc } = setup();
    addAsset(doc, { ...asset, name: "renamed.wav" });
    expect(docToJSON(doc).assets.abc.name).toBe("kick.wav");
  });

  it("undoes only local edits, one step per action", () => {
    const { doc, t1 } = setup();
    const undo = createUndoManager(doc);
    updateTrack(doc, t1, { volumeDb: -6 });
    undo.stopCapturing();
    setTempo(doc, 90);
    undo.undo();
    expect(docToJSON(doc).tempoMap[0].bpm).toBe(120);
    expect(docToJSON(doc).tracks[t1].volumeDb).toBe(-6);
    undo.undo();
    expect(docToJSON(doc).tracks[t1].volumeDb).toBe(0);
  });

  it("round-trips through JSON", () => {
    const { doc } = setup();
    const json = docToJSON(doc);
    expect(docToJSON(docFromJSON(JSON.parse(JSON.stringify(json))).doc)).toEqual(json);
  });

  it("merges concurrent edits from two replicas", () => {
    // What milestone 2 sync does over the network, done in memory.
    const { doc: a, t1, t2, c } = setup();
    const b = new Y.Doc();
    Y.applyUpdate(b, Y.encodeStateAsUpdate(a));

    updateTrack(a, t1, { name: "Drums" });
    moveClip(b, t1, c, t1, 4800);
    removeTrack(b, t2);

    Y.applyUpdate(a, Y.encodeStateAsUpdate(b));
    Y.applyUpdate(b, Y.encodeStateAsUpdate(a));
    expect(docToJSON(a)).toEqual(docToJSON(b));
    const merged = docToJSON(a);
    expect(merged.tracks[t1].name).toBe("Drums");
    expect(merged.tracks[t1].clips[c].startTick).toBe(4800);
    expect(merged.tracks[t2]).toBeUndefined();
  });

  it("migrates schema 1 files, remembering where their audio was", () => {
    const { doc } = setup();
    const v1 = docToJSON(doc);
    v1.meta.schemaVersion = 1;
    v1.assets.abc = { ...asset, storageKey: "/Users/ana/Music/kick.wav" };
    const { doc: loaded, legacyPaths } = docFromJSON(v1);
    const json = docToJSON(loaded);
    expect(json.meta.schemaVersion).toBe(7);
    expect(json.assets.abc.storageKey).toBe("assets/abc");
    expect(legacyPaths.get("abc")).toBe("/Users/ana/Music/kick.wav");
    // The caller's snapshot is not modified.
    expect(v1.assets.abc.storageKey).toBe("/Users/ana/Music/kick.wav");
    expect(() => docFromJSON({ ...v1, meta: { ...v1.meta, schemaVersion: 99 } })).toThrow(/version/);
  });

  it("joining starts empty and only initializes if the server had nothing", () => {
    const shared = createProjectDoc("Theirs");
    setTempo(shared, 90);
    const joined = new Y.Doc();
    expect(isInitialized(joined)).toBe(false);
    // Readable defaults while waiting for the server.
    expect(docToJSON(joined).meta.ticksPerQuarter).toBe(960);
    Y.applyUpdate(joined, Y.encodeStateAsUpdate(shared));
    initProjectDoc(joined, "Mine");
    const json = docToJSON(joined);
    expect(json.meta.name).toBe("Theirs");
    expect(json.tempoMap).toEqual([{ tick: 0, bpm: 90, timeSig: [4, 4] }]);
  });
});

describe("recording", () => {
  it("adds every take of a recording in one undo step", () => {
    const doc = createProjectDoc();
    const vocals = addTrack(doc, { name: "Vocals" });
    const gone = addTrack(doc, { name: "Guitar" });
    removeTrack(doc, gone);
    const undo = createUndoManager(doc);
    const takeAsset = (sha256: string): Asset => ({ ...asset, sha256, name: `${sha256}.flac` });

    const ids = addTakes(doc, [
      { trackId: vocals, asset: takeAsset("v1"), startTick: 1921, lengthTicks: 3000 },
      // Deleted mid-take by a collaborator: the take gets a new track.
      { trackId: gone, asset: takeAsset("g1"), startTick: 1921, lengthTicks: 3000 },
    ]);
    const json = docToJSON(doc);
    expect(ids[0]!.trackId).toBe(vocals);
    expect(ids[1]!.trackId).not.toBe(gone);
    expect(json.tracks[ids[1]!.trackId]!.name).toBe("g1");
    expect(json.tracks[vocals]!.clips[ids[0]!.clipId]).toMatchObject({
      startTick: 1921,
      lengthTicks: 3000,
      offsetTicks: 0,
      source: { kind: "audio", assetId: "v1" },
    });
    expect(Object.keys(json.assets).sort()).toEqual(["g1", "v1"]);

    undo.undo();
    const after = docToJSON(doc);
    expect(Object.keys(after.tracks)).toEqual([vocals]);
    expect(after.tracks[vocals]!.clips).toEqual({});
    expect(after.assets).toEqual({});
  });

  it("fills in a missing waveform key without an undo step, and never overwrites one", () => {
    const doc = createProjectDoc();
    addAsset(doc, asset);
    const undo = createUndoManager(doc);
    setAssetPeaksKey(doc, "abc", "peaks/111");
    setAssetPeaksKey(doc, "abc", "peaks/222");
    setAssetPeaksKey(doc, "missing", "peaks/333");
    expect(docToJSON(doc).assets.abc!.peaksKey).toBe("peaks/111");
    expect(docToJSON(doc).assets.missing).toBeUndefined();
    expect(undo.canUndo()).toBe(false);
  });
});
