import { describe, expect, it } from "vitest";
import * as Y from "yjs";
import {
  automatedValue,
  insertLane,
  laneDefs,
  lanePoints,
  nextWrite,
  sendLane,
  usedLanes,
  valueAt,
  WRITE_MIN_TICKS,
} from "./automation";
import {
  addAutomationPoint,
  addInsert,
  addSend,
  addTrack,
  clearLane,
  createProjectDoc,
  createUndoManager,
  docFromJSON,
  docToJSON,
  moveAutomationPoint,
  removeInsert,
  removeSend,
  restoreVersion,
  saveVersion,
  writeAutomation,
} from "./doc";
import { freezeHash } from "./plugins";
import type { AutomationPoint } from "./types";

const pts = (list: [string, number, number][]): Record<string, AutomationPoint> =>
  Object.fromEntries(list.map(([id, tick, value]) => [id, { lane: "volume", tick, value }]));

describe("automation", () => {
  it("undoes master automation edits", () => {
    const doc = createProjectDoc();
    const undo = createUndoManager(doc);
    addAutomationPoint(doc, null, { lane: "volume", tick: 0, value: -6 });
    expect(Object.keys(docToJSON(doc).master.automation ?? {})).toHaveLength(1);
    undo.undo();
    expect(Object.keys(docToJSON(doc).master.automation ?? {})).toHaveLength(0);
  });

  it("interpolates between points and holds at both ends", () => {
    const sorted = lanePoints(pts([["b", 960, -6], ["a", 0, 0]]), "volume");
    expect(sorted.map(([id]) => id)).toEqual(["a", "b"]);
    expect(valueAt(sorted, -5)).toBe(0);
    expect(valueAt(sorted, 480)).toBe(-3);
    expect(valueAt(sorted, 2000)).toBe(-6);
    expect(valueAt([], 0)).toBeNull();
    // A vertical step at one tick: the later id wins from that tick on.
    const step = lanePoints(pts([["a", 0, 0], ["b", 100, 0], ["c", 100, 1]]), "volume");
    expect(valueAt(step, 100)).toBe(1);
    expect(valueAt(step, 99)).toBe(0);
  });

  it("stores points per track and the master, and syncs them", () => {
    const doc = createProjectDoc();
    const t = addTrack(doc);
    const a = addAutomationPoint(doc, t, { lane: "volume", tick: 0, value: 0 });
    addAutomationPoint(doc, t, { lane: "pan", tick: 0, value: 1 });
    addAutomationPoint(doc, null, { lane: "volume", tick: 960, value: -12 });
    moveAutomationPoint(doc, t, a, 480, -3);
    // Another machine gets the same.
    const other = new Y.Doc();
    Y.applyUpdate(other, Y.encodeStateAsUpdate(doc));
    const json = docToJSON(other);
    expect(json.tracks[t].automation?.[a]).toEqual({ lane: "volume", tick: 480, value: -3 });
    expect(usedLanes(json.tracks[t].automation!)).toEqual(["pan", "volume"]);
    expect(automatedValue(json, null, "volume", 0, 0)).toBe(-12);
    expect(automatedValue(json, t, "send/x", 0, -4)).toBe(-4);
    clearLane(doc, t, "pan");
    expect(usedLanes(docToJSON(doc).tracks[t].automation!)).toEqual(["volume"]);
    // Saved files keep master automation.
    const again = docToJSON(docFromJSON(JSON.parse(JSON.stringify(docToJSON(doc)))).doc);
    expect(again.master.automation).toEqual(docToJSON(doc).master.automation);
  });

  it("removing a send or an effect removes its lanes", () => {
    const doc = createProjectDoc();
    const t = addTrack(doc);
    const bus = addTrack(doc, { kind: "bus" });
    const s = addSend(doc, t, bus);
    const eq = addInsert(doc, t, "eq");
    addAutomationPoint(doc, t, { lane: sendLane(s), tick: 0, value: -6 });
    addAutomationPoint(doc, t, { lane: insertLane(eq, "lowGain"), tick: 0, value: 3 });
    addAutomationPoint(doc, t, { lane: "volume", tick: 0, value: 0 });
    removeSend(doc, t, s);
    removeInsert(doc, t, eq);
    expect(usedLanes(docToJSON(doc).tracks[t].automation!)).toEqual(["volume"]);
  });

  it("offers a lane for every control", () => {
    const doc = createProjectDoc();
    const t = addTrack(doc, { kind: "instrument" });
    const bus = addTrack(doc, { kind: "bus", name: "Verb" });
    addSend(doc, t, bus);
    const eq = addInsert(doc, t, "eq");
    const json = docToJSON(doc);
    const defs = laneDefs(json, t, () => undefined);
    const keys = defs.map((d) => d.key);
    expect(keys.slice(0, 3)).toEqual(["volume", "pan", expect.stringMatching(/^send\//)]);
    expect(defs[2].label).toBe("Send → Verb");
    expect(keys).toContain(insertLane(eq, "lowGain"));
    expect(keys).toContain("instrument/cutoff");
    // The master: volume and its inserts, no pan.
    expect(laneDefs(json, null, () => undefined).map((d) => d.key)).toEqual(["volume"]);
    // A lane whose control isn't known here still shows, on its points' range.
    addAutomationPoint(doc, t, { lane: "insert/gone/7", tick: 0, value: 4 });
    const unknown = laneDefs(docToJSON(doc), t, () => undefined).find((d) => d.key === "insert/gone/7");
    expect(unknown?.spec.max).toBe(4);
  });

  it("writing replaces what was there and thins the points out", () => {
    const doc = createProjectDoc();
    const t = addTrack(doc);
    for (const tick of [0, 480, 960, 1440]) addAutomationPoint(doc, t, { lane: "volume", tick, value: 0 });
    // A pass from 400: the first write erases nothing.
    let step = nextWrite(null, 400);
    expect(step).toEqual({ eraseFrom: null, replace: null, pass: { tick: 400, anchor: 400 } });
    let id = writeAutomation(doc, t, "volume", step.eraseFrom, 400, -6);
    let pass = { ...step.pass, id };
    // Close behind: provisional points replace each other.
    step = nextWrite(pass, 410);
    expect(step.replace).toBeNull(); // the anchor stays
    id = writeAutomation(doc, t, "volume", step.eraseFrom, 410, -7);
    pass = { ...step.pass, id };
    step = nextWrite(pass, 420);
    expect(step.replace).toBe(id);
    // Far enough on: a new anchor; everything since the last write is erased.
    step = nextWrite({ ...pass, tick: 420 }, 420 + WRITE_MIN_TICKS + 600);
    expect(step.replace).toBeNull();
    expect(step.pass.anchor).toBe(420 + WRITE_MIN_TICKS + 600);
    writeAutomation(doc, t, "volume", 410, 1100, -9);
    const ticks = lanePoints(docToJSON(doc).tracks[t].automation!, "volume").map(([, p]) => p.tick);
    expect(ticks).toEqual([0, 400, 410, 1100, 1440]);
    // Going backwards (a seek) starts a new pass.
    expect(nextWrite({ tick: 1000, id: "x", anchor: 1000 }, 10).eraseFrom).toBeNull();
  });

  it("versions keep and restore master automation", () => {
    const doc = createProjectDoc();
    addAutomationPoint(doc, null, { lane: "volume", tick: 0, value: -3 });
    const v = saveVersion(doc, "before", "me");
    clearLane(doc, null, "volume");
    restoreVersion(doc, v, "me");
    expect(Object.values(docToJSON(doc).master.automation!)).toEqual([{ lane: "volume", tick: 0, value: -3 }]);
  });

  it("a freeze goes stale when automation it covers changes, not the fader's", () => {
    const doc = createProjectDoc();
    const t = addTrack(doc, { kind: "instrument" });
    // Freezable: the instrument is a plugin.
    const p = docToJSON(doc);
    p.tracks[t].instrument = { kind: "plugin", params: {}, plugin: { format: "clap", id: "x", name: "X", vendor: "" } };
    const before = freezeHash(p, t);
    expect(before).not.toBeNull();
    p.tracks[t].automation = { a: { lane: "volume", tick: 0, value: -6 } };
    expect(freezeHash(p, t)).toBe(before);
    p.tracks[t].automation = { a: { lane: "instrument/3", tick: 0, value: 0.5 } };
    expect(freezeHash(p, t)).not.toBe(before);
  });
});
