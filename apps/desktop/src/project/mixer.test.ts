import { describe, expect, it } from "vitest";
import * as Y from "yjs";
import {
  addInsert,
  addMidiClip,
  addMidiTakes,
  addNote,
  addSend,
  addTrack,
  createProjectDoc,
  createUndoManager,
  deleteVersion,
  docFromJSON,
  docToJSON,
  listVersions,
  moveClip,
  moveInsert,
  removeNotes,
  removeTrack,
  restoreVersion,
  routableBuses,
  saveVersion,
  setInsertBypass,
  setInsertParam,
  setInstrumentParam,
  setMasterVolume,
  setTrackOutput,
  splitClip,
  updateNote,
  updateSend,
  updateTrack,
  versionProject,
  versionsJSON,
} from "./doc";
import { DEVICES, defaultParams, formatParam, fromPosition, toPosition } from "./devices";

/** Two replicas that exchange updates as the sync server would. */
function pair() {
  const a = createProjectDoc("Song");
  const b = new Y.Doc();
  Y.applyUpdate(b, Y.encodeStateAsUpdate(a));
  const sync = () => {
    Y.applyUpdate(a, Y.encodeStateAsUpdate(b));
    Y.applyUpdate(b, Y.encodeStateAsUpdate(a));
  };
  return { a, b, sync };
}

const sortedInserts = (inserts: Record<string, { order: number; kind: string }>) =>
  Object.values(inserts)
    .sort((x, y) => x.order - y.order)
    .map((i) => i.kind);

describe("mixer", () => {
  it("creates tracks of each kind with their mixer maps", () => {
    const doc = createProjectDoc();
    const audio = addTrack(doc);
    const keys = addTrack(doc, { kind: "instrument" });
    const bus = addTrack(doc, { kind: "bus" });
    const json = docToJSON(doc);
    expect(json.tracks[audio]).toMatchObject({ kind: "audio", name: "Track 1", output: null, sends: {}, inserts: {} });
    expect(json.tracks[keys]).toMatchObject({ kind: "instrument", name: "Instrument 1" });
    expect(json.tracks[keys].instrument).toEqual({ kind: "synth", params: defaultParams("synth") });
    expect(json.tracks[bus]).toMatchObject({ kind: "bus", name: "Bus 1" });
    expect(json.master).toEqual({ volumeDb: 0, inserts: {}, automation: {} });
  });

  it("routes to buses, sends, and never offers a loop", () => {
    const doc = createProjectDoc();
    const t = addTrack(doc);
    const drums = addTrack(doc, { kind: "bus", name: "Drums" });
    const fx = addTrack(doc, { kind: "bus", name: "FX" });
    setTrackOutput(doc, t, drums);
    const send = addSend(doc, drums, fx);
    updateSend(doc, drums, send, { levelDb: -3, preFader: true });
    const json = docToJSON(doc);
    expect(json.tracks[t].output).toBe(drums);
    expect(json.tracks[drums].sends![send]).toEqual({ target: fx, levelDb: -3, preFader: true });
    // FX can't feed Drums (Drums already feeds FX), nor itself.
    expect(routableBuses(json, fx)).toEqual([]);
    expect(routableBuses(json, drums)).toEqual([fx]);
    expect(routableBuses(json, t)).toEqual([drums, fx]);

    // Deleting a bus cleans up what pointed at it.
    removeTrack(doc, fx);
    removeTrack(doc, drums);
    expect(docToJSON(doc).tracks[t].output).toBeNull();
  });

  it("adds, edits, reorders and bypasses inserts on tracks and the master", () => {
    const doc = createProjectDoc();
    const t = addTrack(doc);
    const eq = addInsert(doc, t, "eq");
    const comp = addInsert(doc, t, "compressor");
    const rv = addInsert(doc, t, "reverb");
    setInsertParam(doc, t, eq, "lowGain", 6);
    setInsertBypass(doc, t, comp, true);
    moveInsert(doc, t, rv, -1);
    let ins = docToJSON(doc).tracks[t].inserts!;
    expect(sortedInserts(ins)).toEqual(["eq", "reverb", "compressor"]);
    expect(ins[eq].params.lowGain).toBe(6);
    expect(ins[eq].params.highGain).toBe(0);
    expect(ins[comp].bypass).toBe(true);
    moveInsert(doc, t, rv, -1);
    moveInsert(doc, t, rv, -1); // already first: no-op
    ins = docToJSON(doc).tracks[t].inserts!;
    expect(sortedInserts(ins)).toEqual(["reverb", "eq", "compressor"]);

    addInsert(doc, null, "compressor");
    setMasterVolume(doc, -2);
    const master = docToJSON(doc).master;
    expect(master.volumeDb).toBe(-2);
    expect(Object.values(master.inserts)[0].kind).toBe("compressor");
  });

  it("merges two people turning different knobs of one effect", () => {
    const { a, b, sync } = pair();
    const t = addTrack(a);
    const rv = addInsert(a, t, "reverb");
    sync();
    setInsertParam(a, t, rv, "size", 0.9);
    setInsertParam(b, t, rv, "mix", 0.5);
    updateTrack(b, t, { volumeDb: -4 });
    sync();
    const params = docToJSON(a).tracks[t].inserts![rv].params;
    expect(params.size).toBe(0.9);
    expect(params.mix).toBe(0.5);
    expect(docToJSON(a)).toEqual(docToJSON(b));
  });

  it("undoes mixer edits, master included", () => {
    const doc = createProjectDoc();
    const t = addTrack(doc);
    const undo = createUndoManager(doc);
    addInsert(doc, t, "delay");
    undo.stopCapturing();
    setMasterVolume(doc, -6);
    undo.undo();
    expect(docToJSON(doc).master.volumeDb).toBe(0);
    undo.undo();
    expect(docToJSON(doc).tracks[t].inserts).toEqual({});
  });

  it("converts parameter control positions, on log scales too", () => {
    const freq = DEVICES.effects.eq.params.find((p) => p.id === "midFreq")!;
    expect(toPosition(freq, 1000)).toBeCloseTo(0.5);
    expect(fromPosition(freq, 0.5)).toBeCloseTo(1000);
    expect(formatParam(freq, 2500)).toBe("2.50 kHz");
    const wave = DEVICES.instruments.synth.params[0];
    expect(fromPosition(wave, 0.4)).toBe(1);
    expect(formatParam(wave, 1)).toBe("Square");
  });
});

describe("MIDI", () => {
  it("adds, edits and removes notes in a MIDI clip", () => {
    const doc = createProjectDoc();
    const t = addTrack(doc, { kind: "instrument" });
    const c = addMidiClip(doc, t, 3840, 3840);
    const n1 = addNote(doc, t, c, { pitch: 60, startTick: 0, lengthTicks: 480, velocity: 100 });
    const n2 = addNote(doc, t, c, { pitch: 64, startTick: 480, lengthTicks: 480, velocity: 90 });
    updateNote(doc, t, c, n1, { pitch: 62, lengthTicks: 960 });
    removeNotes(doc, t, c, [n2]);
    const clip = docToJSON(doc).tracks[t].clips[c];
    expect(clip.source).toEqual({
      kind: "midi",
      notes: { [n1]: { pitch: 62, startTick: 0, lengthTicks: 960, velocity: 100 } },
    });
    setInstrumentParam(doc, t, "cutoff", 800);
    expect(docToJSON(doc).tracks[t].instrument!.params.cutoff).toBe(800);
  });

  it("merges notes two people add to the same clip at once", () => {
    const { a, b, sync } = pair();
    const t = addTrack(a, { kind: "instrument" });
    const c = addMidiClip(a, t, 0, 3840);
    sync();
    addNote(a, t, c, { pitch: 60, startTick: 0, lengthTicks: 240, velocity: 100 });
    addNote(b, t, c, { pitch: 67, startTick: 960, lengthTicks: 240, velocity: 100 });
    sync();
    const clip = docToJSON(a).tracks[t].clips[c];
    expect(clip.source.kind === "midi" && Object.keys(clip.source.notes)).toHaveLength(2);
  });

  it("keeps notes when a MIDI clip moves, splits or is recorded", () => {
    const doc = createProjectDoc();
    const t1 = addTrack(doc, { kind: "instrument" });
    const t2 = addTrack(doc, { kind: "instrument" });
    const [take] = addMidiTakes(doc, [
      {
        trackId: t1,
        startTick: 0,
        lengthTicks: 1920,
        notes: [
          { pitch: 60, startTick: 0, lengthTicks: 240, velocity: 100 },
          { pitch: 62, startTick: 960, lengthTicks: 240, velocity: 100 },
        ],
      },
      { trackId: "deleted", startTick: 0, lengthTicks: 960, notes: [] },
    ]);
    moveClip(doc, t1, take.clipId, t2, 960);
    const right = splitClip(doc, t2, take.clipId, 960 + 480)!;
    const notesOf = (clipId: string) => {
      const src = docToJSON(doc).tracks[t2].clips[clipId].source;
      return src.kind === "midi" ? src.notes : {};
    };
    expect(Object.keys(notesOf(take.clipId))).toHaveLength(2);
    expect(docToJSON(doc).tracks[t2].clips[right]).toMatchObject({ startTick: 1440, offsetTicks: 480 });
    // Edits to one half's notes don't touch the other's.
    removeNotes(doc, t2, take.clipId, Object.keys(notesOf(take.clipId)));
    expect(Object.keys(notesOf(right))).toHaveLength(2);
  });
});

describe("versions", () => {
  it("saves, restores (undoably) and deletes versions", () => {
    const doc = createProjectDoc("Song");
    const t = addTrack(doc, { name: "Drums" });
    addInsert(doc, t, "reverb");
    const v1 = saveVersion(doc, "v1 before vocals", "Ana");

    const vocals = addTrack(doc, { name: "Vocals" });
    updateTrack(doc, t, { volumeDb: -10 });
    removeTrack(doc, t);
    setMasterVolume(doc, -3);

    const undo = createUndoManager(doc);
    expect(restoreVersion(doc, v1, "Ben")).toBe(true);
    let json = docToJSON(doc);
    expect(Object.keys(json.tracks)).toEqual([t]);
    expect(json.tracks[t]).toMatchObject({ name: "Drums", volumeDb: 0 });
    expect(Object.values(json.tracks[t].inserts!)[0].kind).toBe("reverb");
    expect(json.master.volumeDb).toBe(0);

    const list = listVersions(doc);
    expect(list.map(([, v]) => v.name)).toEqual(
      expect.arrayContaining(["v1 before vocals", "Before restoring “v1 before vocals”"]),
    );
    expect(list.find(([, v]) => v.name.startsWith("Before"))![1].author).toBe("Ben");

    // Undo puts back what the restore replaced; the versions stay.
    undo.undo();
    json = docToJSON(doc);
    expect(json.tracks[vocals].name).toBe("Vocals");
    expect(json.tracks[t]).toBeUndefined();
    expect(json.master.volumeDb).toBe(-3);
    expect(listVersions(doc)).toHaveLength(2);

    deleteVersion(doc, v1);
    expect(listVersions(doc)).toHaveLength(1);
    expect(versionProject(doc, v1)).toBeNull();
  });

  it("syncs versions to collaborators and saves them in the file", () => {
    const { a, b, sync } = pair();
    addTrack(a, { name: "Bass" });
    const v = saveVersion(a, "rough mix", "Ana");
    sync();
    expect(listVersions(b).map(([, x]) => x.name)).toEqual(["rough mix"]);
    expect(restoreVersion(b, v, "Ben")).toBe(true);
    sync();
    expect(docToJSON(a)).toEqual(docToJSON(b));

    const reopened = docFromJSON(docToJSON(a), versionsJSON(a)).doc;
    expect(listVersions(reopened)).toHaveLength(2);
    expect(Object.values(versionProject(reopened, v)!.tracks)[0].name).toBe("Bass");
  });
});
