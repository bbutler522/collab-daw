import { describe, expect, it } from "vitest";
import * as Y from "yjs";
import {
  BACKGROUND_ORIGIN,
  addInsert,
  addMidiClip,
  addPluginInsert,
  addTrack,
  createProjectDoc,
  createUndoManager,
  docFromJSON,
  docToJSON,
  moveInsert,
  setFreeze,
  setInsertParam,
  setInstrumentPlugin,
  setPluginParams,
  setPluginState,
  updateTrack,
} from "./doc";
import {
  electRenderer,
  findSlot,
  freezeHash,
  freezePlugins,
  instrumentSlot,
  lastPluginInsert,
  pluginKey,
  pluginSlots,
  staleFreezes,
} from "./plugins";
import type { Asset, PluginRef, ProjectJSON } from "./types";
import { SCHEMA_VERSION } from "./types";

const VERB: PluginRef = { format: "clap", id: "com.example.verb", name: "Big Verb", vendor: "Example" };
const COMP: PluginRef = { format: "vst3", id: "0123456789ABCDEF0123456789ABCDEF", name: "Squash", vendor: "Acme" };
const KEYS: PluginRef = { format: "clap", id: "com.example.keys", name: "Keys", vendor: "Example" };

const frozenAsset = (sha: string): Asset => ({
  name: "Keys (frozen).flac",
  sha256: sha,
  durationSamples: 48000,
  sampleRate: 48000,
  channels: 2,
  storageKey: `assets/${sha}`,
});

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

describe("plugin slots", () => {
  it("adds plugin inserts and instruments and numbers them like the engine", () => {
    const doc = createProjectDoc();
    const t = addTrack(doc, { kind: "instrument" });
    addInsert(doc, t, "eq");
    const verb = addPluginInsert(doc, t, VERB);
    const master = addPluginInsert(doc, null, COMP);
    setInstrumentPlugin(doc, t, KEYS);
    const json = docToJSON(doc);
    expect(json.tracks[t].inserts![verb]).toMatchObject({ kind: "plugin", plugin: VERB, params: {}, bypass: false });
    expect(json.tracks[t].instrument).toEqual({ kind: "plugin", plugin: KEYS, params: {} });
    const slots = pluginSlots(json);
    expect(slots.map((s) => s.slot).sort()).toEqual([instrumentSlot(t), verb, master].sort());
    expect(findSlot(json, master)?.address).toEqual({ kind: "insert", owner: null, insertId: master });
    expect(findSlot(json, instrumentSlot(t))?.trackId).toBe(t);

    // Back to the built-in synth.
    setInstrumentPlugin(doc, t, null);
    expect(docToJSON(doc).tracks[t].instrument?.kind).toBe("synth");
    expect(pluginSlots(docToJSON(doc)).map((s) => s.slot).sort()).toEqual([verb, master].sort());
  });

  it("merges parameter moves and state captures from two people", () => {
    const { a, b, sync } = pair();
    const t = addTrack(a);
    const verb = addPluginInsert(a, t, VERB);
    sync();
    const at = findSlot(docToJSON(a), verb)!.address;
    setPluginParams(a, at, { "1": 0.25 });
    setPluginParams(b, at, { "7": 3 });
    sync();
    expect(docToJSON(a).tracks[t].inserts![verb].params).toEqual({ "1": 0.25, "7": 3 });
    setPluginState(b, at, "state/abc", { "1": 0.5, "2": 1 });
    sync();
    const ins = docToJSON(a).tracks[t].inserts![verb];
    expect(ins.stateKey).toBe("state/abc");
    expect(ins.params).toEqual({ "1": 0.5, "2": 1, "7": 3 });
  });

  it("undoes a state capture back to the previous state", () => {
    const doc = createProjectDoc();
    const t = addTrack(doc);
    const verb = addPluginInsert(doc, t, VERB);
    const undo = createUndoManager(doc);
    const at = findSlot(docToJSON(doc), verb)!.address;
    setPluginState(doc, at, "state/one", { "1": 1 });
    undo.stopCapturing();
    setPluginState(doc, at, "state/two", { "1": 2 });
    undo.undo();
    expect(docToJSON(doc).tracks[t].inserts![verb]).toMatchObject({ stateKey: "state/one", params: { "1": 1 } });
  });

  it("ignores writes to a slot someone else deleted", () => {
    const { a, b, sync } = pair();
    const t = addTrack(a);
    const verb = addPluginInsert(a, t, VERB);
    sync();
    const at = findSlot(docToJSON(b), verb)!.address;
    a.transact(() => a.getMap<Y.Map<unknown>>("tracks").delete(t));
    sync();
    expect(() => setPluginParams(b, at, { "1": 1 })).not.toThrow();
    expect(() => setPluginState(b, at, "state/x", {})).not.toThrow();
  });

  it("round-trips through a saved file at schema 4", () => {
    const doc = createProjectDoc();
    const t = addTrack(doc, { kind: "instrument" });
    setInstrumentPlugin(doc, t, KEYS);
    setFreeze(doc, t, { asset: frozenAsset("f1"), throughInsert: null, hash: "h" });
    const json = docToJSON(doc);
    expect(json.meta.schemaVersion).toBe(SCHEMA_VERSION);
    expect(SCHEMA_VERSION).toBe(5);
    const again = docToJSON(docFromJSON(JSON.parse(JSON.stringify(json))).doc);
    expect(again.tracks[t]).toEqual(json.tracks[t]);
    // A schema 3 file opens unchanged.
    const v3 = { ...json, meta: { ...json.meta, schemaVersion: 3 } } as ProjectJSON;
    expect(docToJSON(docFromJSON(v3).doc).meta.schemaVersion).toBe(5);
  });
});

describe("frozen renders", () => {
  function song() {
    const doc = createProjectDoc();
    const t = addTrack(doc, { kind: "instrument" });
    setInstrumentPlugin(doc, t, KEYS);
    addMidiClip(doc, t, 0, 3840, [{ pitch: 60, startTick: 0, lengthTicks: 960, velocity: 100 }]);
    return { doc, t };
  }

  it("covers the instrument and inserts up to the last plugin", () => {
    const { doc, t } = song();
    const eq = addInsert(doc, t, "eq");
    const verb = addPluginInsert(doc, t, VERB);
    addInsert(doc, t, "delay");
    const track = docToJSON(doc).tracks[t];
    expect(lastPluginInsert(track)).toBe(verb);
    expect(freezePlugins(track)).toEqual([KEYS, VERB]);
    void eq;
  });

  it("goes stale when what it covers changes, not when the mix after it does", () => {
    const { doc, t } = song();
    const verb = addPluginInsert(doc, t, VERB);
    const delay = addInsert(doc, t, "delay");
    const h0 = freezeHash(docToJSON(doc), t)!;
    expect(staleFreezes(docToJSON(doc))).toEqual([t]);
    setFreeze(doc, t, { asset: frozenAsset("f1"), throughInsert: verb, hash: h0 });
    expect(staleFreezes(docToJSON(doc))).toEqual([]);

    // Fader, pan and inserts after the last plugin stay live.
    updateTrack(doc, t, { volumeDb: -6, pan: 0.5 });
    setInsertParam(doc, t, delay, "mix", 0.9);
    expect(freezeHash(docToJSON(doc), t)).toBe(h0);

    // A plugin parameter, its state, its order or the notes change it.
    const at = findSlot(docToJSON(doc), verb)!.address;
    setPluginParams(doc, at, { "3": 0.1 });
    const h1 = freezeHash(docToJSON(doc), t)!;
    expect(h1).not.toBe(h0);
    setPluginState(doc, at, "state/s", {});
    const h2 = freezeHash(docToJSON(doc), t)!;
    expect(h2).not.toBe(h1);
    moveInsert(doc, t, delay, -1);
    expect(freezeHash(docToJSON(doc), t)).not.toBe(h2);
    expect(staleFreezes(docToJSON(doc))).toEqual([t]);
  });

  it("has nothing to freeze on tracks without plugins, or on buses", () => {
    const doc = createProjectDoc();
    const audio = addTrack(doc);
    addInsert(doc, audio, "eq");
    const bus = addTrack(doc, { kind: "bus" });
    addPluginInsert(doc, bus, VERB);
    const json = docToJSON(doc);
    expect(freezeHash(json, audio)).toBeNull();
    expect(freezeHash(json, bus)).toBeNull();
    expect(staleFreezes(json)).toEqual([]);
  });

  it("replaces the previous render and drops its audio", () => {
    const { doc, t } = song();
    setFreeze(doc, t, { asset: frozenAsset("f1"), throughInsert: null, hash: "a" }, BACKGROUND_ORIGIN);
    expect(docToJSON(doc).assets.f1).toBeDefined();
    setFreeze(doc, t, { asset: frozenAsset("f2"), throughInsert: null, hash: "b" }, BACKGROUND_ORIGIN);
    const json = docToJSON(doc);
    expect(json.tracks[t].freeze).toEqual({ assetId: "f2", throughInsert: null, hash: "b" });
    expect(json.assets.f1).toBeUndefined();
    expect(json.assets.f2).toBeDefined();
    setFreeze(doc, t, null);
    expect(docToJSON(doc).tracks[t].freeze).toBeUndefined();
    expect(docToJSON(doc).assets.f2).toBeUndefined();
  });

  it("picks one renderer among the people who have every plugin", () => {
    const has = { canFreeze: true, missing: [] };
    const lacksVerb = { canFreeze: true, missing: [pluginKey(VERB)] };
    const browser = { canFreeze: false, missing: [] };
    expect(
      electRenderer([KEYS, VERB], [
        { clientId: 5, plugins: has },
        { clientId: 2, plugins: lacksVerb },
        { clientId: 1, plugins: browser },
        { clientId: 9, plugins: has },
      ]),
    ).toBe(5);
    expect(electRenderer([KEYS], [{ clientId: 2, plugins: lacksVerb }, { clientId: 5, plugins: has }])).toBe(2);
    expect(electRenderer([VERB], [{ clientId: 2, plugins: lacksVerb }, { clientId: 3, plugins: null }])).toBeNull();
  });
});
