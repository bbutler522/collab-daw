// The project as a Yjs document.
//
// The UI is the only writer. Every edit goes through one of the functions
// below, inside a transaction, so that:
//   * the same calls work whether the doc is local or synced to other
//     people through the sync server (see ../collab);
//   * Y.UndoManager can undo per user, because every local edit is tagged
//     with LOCAL_ORIGIN;
//   * the engine sees one consistent snapshot per edit.
//
// Layout (see the architecture doc, "Project data model"):
//   meta: Y.Map            name, ticksPerQuarter, schemaVersion
//   tempoMap: Y.Array      { tick, bpm, timeSig }
//   tracks: Y.Map<id, Y.Map>   track fields + clips, sends, inserts and
//                              instrument as nested Y.Maps (a MIDI clip's
//                              notes too), so concurrent edits to different
//                              notes, knobs or sends all merge
//   assets: Y.Map<id, Asset>   keyed by sha256
//   master: Y.Map              volumeDb
//   masterInserts: Y.Map       the master's effects (top level, so two
//                              people adding the first one can't clash)
//   masterAutomation: Y.Map    the master's automation points
//   markers: Y.Map<id, Y.Map>  { tick, name }
//   loop: Y.Map                startTick, endTick (absent: no range)
//   versions: Y.Map<id, Version>  saved snapshots; not part of undo

import * as Y from "yjs";
import {
  type Asset,
  type AutomationPoint,
  type Clip,
  type Freeze,
  type LoopRange,
  type Marker,
  type Id,
  type Insert,
  type Note,
  type PluginRef,
  type ProjectJSON,
  type Send,
  type TempoPoint,
  type Track,
  type TrackKind,
  type Version,
  PLUGIN_KIND,
  SCHEMA_VERSION,
  TICKS_PER_QUARTER,
} from "./types";
import { defaultParams } from "./devices";
import { TempoMap } from "./tempo";
import type { SlotAddress } from "./plugins";

/** Transaction origin for this user's edits; the undo manager tracks it. */
export const LOCAL_ORIGIN = "local-user";
/**
 * Origin for bookkeeping this machine does on its own (filling in a missing
 * waveform key). Not undoable and doesn't mark the project unsaved.
 */
export const BACKGROUND_ORIGIN = "background";

export const TRACK_COLORS = [
  "#38bdf8",
  "#f59e0b",
  "#34d399",
  "#f472b6",
  "#a78bfa",
  "#fb7185",
  "#facc15",
  "#2dd4bf",
];

export const newId = (): Id => crypto.randomUUID();

const meta = (doc: Y.Doc) => doc.getMap<unknown>("meta");
const tempoMap = (doc: Y.Doc) => doc.getArray<TempoPoint>("tempoMap");
const tracks = (doc: Y.Doc) => doc.getMap<Y.Map<unknown>>("tracks");
const assets = (doc: Y.Doc) => doc.getMap<Asset>("assets");
const master = (doc: Y.Doc) => doc.getMap<unknown>("master");
const masterInserts = (doc: Y.Doc) => doc.getMap<Y.Map<unknown>>("masterInserts");
const masterAutomation = (doc: Y.Doc) => doc.getMap<Y.Map<unknown>>("masterAutomation");
const versions = (doc: Y.Doc) => doc.getMap<Version>("versions");
const markers = (doc: Y.Doc) => doc.getMap<Y.Map<unknown>>("markers");
const loopRange = (doc: Y.Doc) => doc.getMap<number>("loop");

function loopJSON(doc: Y.Doc): LoopRange | undefined {
  const start = loopRange(doc).get("startTick");
  const end = loopRange(doc).get("endTick");
  return typeof start === "number" && typeof end === "number" ? { startTick: start, endTick: end } : undefined;
}

function writeLoop(doc: Y.Doc, range: LoopRange | undefined) {
  const m = loopRange(doc);
  if (!range) {
    m.delete("startTick");
    m.delete("endTick");
    return;
  }
  if (m.get("startTick") !== range.startTick) m.set("startTick", range.startTick);
  if (m.get("endTick") !== range.endTick) m.set("endTick", range.endTick);
}

function trackMap(doc: Y.Doc, trackId: Id): Y.Map<unknown> {
  const t = tracks(doc).get(trackId);
  if (!t) throw new Error(`no track ${trackId}`);
  return t;
}

function clipsOf(track: Y.Map<unknown>): Y.Map<Y.Map<unknown>> {
  return track.get("clips") as Y.Map<Y.Map<unknown>>;
}

const isPlainObject = (v: unknown): v is Record<string, unknown> =>
  typeof v === "object" && v !== null && !Array.isArray(v) && !(v instanceof Y.AbstractType);

/** Converts nested plain objects into nested Y.Maps (arrays stay values). */
function toYMap(obj: object): Y.Map<unknown> {
  const m = new Y.Map<unknown>();
  for (const [k, v] of Object.entries(obj)) {
    if (v !== undefined) m.set(k, isPlainObject(v) ? toYMap(v) : v);
  }
  return m;
}

/**
 * A nested map of a track, created if missing. Tracks made before schema 3
 * lack them; new tracks get them up front so two people never race to
 * create the same one.
 */
function childMap<T = Y.Map<unknown>>(parent: Y.Map<unknown>, key: string): Y.Map<T> {
  let m = parent.get(key);
  if (!(m instanceof Y.Map)) {
    m = new Y.Map();
    parent.set(key, m);
  }
  return m as Y.Map<T>;
}

// ------------------------------------------------------------ read-only
//
// Someone with the viewer role in a shared project gets a read-only
// connection: the server drops their edits. So that their screen never
// shows changes nobody else sees, writes to a read-only document are
// refused here. A person's own edit throws ReadOnlyError, which the app
// turns into a message; background writes (waveform keys, plugin state
// that follows an open editor) are silently skipped.

const readOnlyDocs = new WeakSet<Y.Doc>();

export class ReadOnlyError extends Error {
  constructor() {
    super("You can view this project but not edit it.");
    this.name = "ReadOnlyError";
  }
}

export function setDocReadOnly(doc: Y.Doc, readOnly: boolean) {
  if (readOnly) readOnlyDocs.add(doc);
  else readOnlyDocs.delete(doc);
}

export const isDocReadOnly = (doc: Y.Doc) => readOnlyDocs.has(doc);

/** `doc.transact`, unless the document is read-only. */
function write(doc: Y.Doc, fn: () => void, origin: unknown = LOCAL_ORIGIN, byUser = origin === LOCAL_ORIGIN) {
  if (readOnlyDocs.has(doc)) {
    if (byUser) throw new ReadOnlyError();
    return;
  }
  doc.transact(fn, origin);
}

function edit<T>(doc: Y.Doc, fn: () => T): T {
  let result!: T;
  write(doc, () => {
    result = fn();
  });
  return result;
}

export function createProjectDoc(name = "Untitled"): Y.Doc {
  const doc = new Y.Doc();
  initProjectDoc(doc, name);
  return doc;
}

/** True once the document has its initial content (locally or from the server). */
export const isInitialized = (doc: Y.Doc) => meta(doc).has("schemaVersion");

/**
 * Fills an empty document with a new project's initial content. Joining a
 * shared project starts from an empty doc and only calls this if the
 * server had nothing either, so two copies of the defaults never merge.
 */
export function initProjectDoc(doc: Y.Doc, name = "Untitled") {
  if (isInitialized(doc)) return;
  // Initial content is not an undoable user edit, so no LOCAL_ORIGIN.
  doc.transact(() => {
    meta(doc).set("name", name);
    meta(doc).set("ticksPerQuarter", TICKS_PER_QUARTER);
    meta(doc).set("schemaVersion", SCHEMA_VERSION);
    tempoMap(doc).push([{ tick: 0, bpm: 120, timeSig: [4, 4] }]);
    master(doc).set("volumeDb", 0);
  });
}

const DEFAULT_META = { name: "Untitled", ticksPerQuarter: TICKS_PER_QUARTER, schemaVersion: SCHEMA_VERSION };
const DEFAULT_TEMPO: TempoPoint[] = [{ tick: 0, bpm: 120, timeSig: [4, 4] }];

export const storageKeyFor = (sha256: string) => `assets/${sha256}`;

/** Plain JSON snapshot; the shape crates/daw-model deserializes. */
export function docToJSON(doc: Y.Doc): ProjectJSON {
  // A joined document is empty until the server's copy arrives; show
  // defaults rather than undefined fields meanwhile.
  const tempo = tempoMap(doc).toJSON() as TempoPoint[];
  return {
    meta: { ...DEFAULT_META, ...(meta(doc).toJSON() as Partial<ProjectJSON["meta"]>) },
    tempoMap: tempo.length > 0 ? tempo : DEFAULT_TEMPO,
    tracks: tracks(doc).toJSON() as Record<Id, Track>,
    assets: assets(doc).toJSON() as Record<Id, Asset>,
    master: {
      volumeDb: (master(doc).get("volumeDb") as number | undefined) ?? 0,
      inserts: masterInserts(doc).toJSON() as Record<Id, Insert>,
      automation: masterAutomation(doc).toJSON() as Record<Id, AutomationPoint>,
    },
    markers: markers(doc).toJSON() as Record<Id, Marker>,
    ...(loopJSON(doc) ? { loop: loopJSON(doc) } : {}),
  };
}

export interface LoadedProject {
  doc: Y.Doc;
  /**
   * Where a schema 1 project kept its audio on the machine that saved it,
   * by asset id. Used once to copy those files into the asset cache.
   */
  legacyPaths: Map<Id, string>;
}

/** Upgrades a saved snapshot to the current schema. */
export function migrateJSON(json: ProjectJSON): LoadedProject["legacyPaths"] {
  const version = json.meta?.schemaVersion;
  if (typeof version !== "number" || version < 1 || version > SCHEMA_VERSION) {
    throw new Error(`unsupported project version ${version}`);
  }
  const legacyPaths = new Map<Id, string>();
  if (version < 2) {
    for (const [id, a] of Object.entries(json.assets)) {
      legacyPaths.set(id, a.storageKey);
      json.assets[id] = { ...a, storageKey: storageKeyFor(a.sha256) };
    }
  }
  // 3 and 4 only added optional fields.
  json.master ??= { volumeDb: 0, inserts: {} };
  json.meta = { ...json.meta, schemaVersion: SCHEMA_VERSION };
  return legacyPaths;
}

/** A track as a Y.Map, with every nested map present. */
function trackToY(t: Track): Y.Map<unknown> {
  return toYMap({
    ...t,
    clips: t.clips ?? {},
    sends: t.sends ?? {},
    inserts: t.inserts ?? {},
    automation: t.automation ?? {},
  });
}

/** Builds a fresh document from a saved snapshot, migrating old schemas. */
export function docFromJSON(saved: ProjectJSON, savedVersions: Record<Id, Version> = {}): LoadedProject {
  const json: ProjectJSON = structuredClone(saved);
  const legacyPaths = migrateJSON(json);
  const doc = new Y.Doc();
  doc.transact(() => {
    for (const [k, v] of Object.entries(json.meta)) meta(doc).set(k, v);
    tempoMap(doc).push(json.tempoMap);
    for (const [id, a] of Object.entries(json.assets)) assets(doc).set(id, a);
    for (const [id, t] of Object.entries(json.tracks)) tracks(doc).set(id, trackToY(t));
    master(doc).set("volumeDb", json.master.volumeDb);
    for (const [id, ins] of Object.entries(json.master.inserts)) masterInserts(doc).set(id, toYMap(ins));
    for (const [id, pt] of Object.entries(json.master.automation ?? {})) masterAutomation(doc).set(id, toYMap(pt));
    for (const [id, m] of Object.entries(json.markers ?? {})) markers(doc).set(id, toYMap(m));
    writeLoop(doc, json.loop);
    for (const [id, v] of Object.entries(savedVersions)) versions(doc).set(id, v);
  });
  return { doc, legacyPaths };
}

export function createUndoManager(doc: Y.Doc): Y.UndoManager {
  return new Y.UndoManager([meta(doc), tempoMap(doc), tracks(doc), assets(doc), master(doc), masterInserts(doc), masterAutomation(doc), markers(doc), loopRange(doc)], {
    trackedOrigins: new Set([LOCAL_ORIGIN]),
    captureTimeout: 300,
  });
}

// ---------------------------------------------------------------- project

export function setProjectName(doc: Y.Doc, name: string) {
  edit(doc, () => meta(doc).set("name", name));
}

/** Sets a single tempo for the whole song (milestone 1 has no tempo changes). */
/** The song's tempo at the start (the toolbar edits the tempo at the playhead with `setTempoAt`). */
export function setTempo(doc: Y.Doc, bpm: number) {
  setTempoAt(doc, 0, bpm);
}

export const MIN_BPM = 20;
export const MAX_BPM = 400;

const validBpm = (bpm: number) => bpm >= MIN_BPM && bpm <= MAX_BPM;
const validSig = ([n, d]: [number, number]) =>
  Number.isInteger(n) && n >= 1 && n <= 32 && [1, 2, 4, 8, 16, 32].includes(d);

function currentTempo(doc: Y.Doc): TempoMap {
  const pts = tempoMap(doc).toJSON() as TempoPoint[];
  return new TempoMap(TICKS_PER_QUARTER, pts.length ? pts : DEFAULT_TEMPO);
}

/**
 * Replaces the tempo map with `change(points)` (sorted, one per tick, the
 * first at 0). Audio that doesn't follow the tempo keeps its speed: its
 * clips stay where they start but get longer or shorter in ticks.
 */
function editTempo(doc: Y.Doc, change: (points: TempoPoint[]) => TempoPoint[]) {
  edit(doc, () => {
    const before = currentTempo(doc);
    const next = change(before.points.map((p) => ({ ...p })))
      .filter((p) => validBpm(p.bpm) && validSig(p.timeSig))
      .map((p) => ({ ...p, tick: Math.max(0, Math.round(p.tick)) }))
      .sort((a, b) => a.tick - b.tick)
      .filter((p, i, arr) => i === 0 || p.tick !== arr[i - 1].tick);
    if (next.length === 0) return;
    next[0] = { ...next[0], tick: 0 };
    const after = new TempoMap(TICKS_PER_QUARTER, next);
    for (const track of tracks(doc).values()) {
      for (const c of clipsOf(track).values()) {
        const clip = c.toJSON() as Clip;
        if (clip.source.kind !== "audio" || clip.stretch) continue;
        const startSecs = before.tickToSeconds(clip.startTick);
        const durSecs = before.tickToSeconds(clip.startTick + clip.lengthTicks) - startSecs;
        const offsetSecs = clip.offsetTicks * before.secondsPerTickAt(clip.startTick);
        const length = Math.max(1, Math.round(after.secondsToTick(after.tickToSeconds(clip.startTick) + durSecs) - clip.startTick));
        const offset = Math.round(offsetSecs / after.secondsPerTickAt(clip.startTick));
        if (length !== clip.lengthTicks) c.set("lengthTicks", length);
        if (offset !== clip.offsetTicks) c.set("offsetTicks", offset);
      }
    }
    const arr = tempoMap(doc);
    arr.delete(0, arr.length);
    arr.push(next);
  });
}

/** Sets the tempo of the stretch the tick is in. */
export function setTempoAt(doc: Y.Doc, tick: number, bpm: number) {
  if (!validBpm(bpm)) return;
  editTempo(doc, (pts) => {
    let i = 0;
    pts.forEach((p, j) => {
      if (p.tick <= tick) i = j;
    });
    pts[i] = { ...pts[i], bpm };
    return pts;
  });
}

/** Adds a tempo or time signature change at `tick`, or edits the one there. */
export function setTempoChange(doc: Y.Doc, tick: number, change: { bpm?: number; timeSig?: [number, number] }) {
  if (change.bpm !== undefined && !validBpm(change.bpm)) return;
  if (change.timeSig !== undefined && !validSig(change.timeSig)) return;
  editTempo(doc, (pts) => {
    const at = pts.find((p) => p.tick === tick);
    if (at) {
      Object.assign(at, change);
      return pts;
    }
    const before = [...pts].reverse().find((p) => p.tick < tick) ?? pts[0];
    return [...pts, { tick, bpm: change.bpm ?? before.bpm, timeSig: change.timeSig ?? before.timeSig }];
  });
}

export function moveTempoChange(doc: Y.Doc, fromTick: number, toTick: number) {
  if (fromTick === 0 || toTick <= 0) return;
  editTempo(doc, (pts) => {
    if (pts.some((p) => p.tick === toTick)) return pts;
    return pts.map((p) => (p.tick === fromTick ? { ...p, tick: toTick } : p));
  });
}

export function removeTempoChange(doc: Y.Doc, tick: number) {
  if (tick === 0) return;
  editTempo(doc, (pts) => pts.filter((p) => p.tick !== tick));
}

const sourceSecsPerTick = (bpm: number) => 60 / (bpm * TICKS_PER_QUARTER);

/**
 * Makes an audio clip follow the tempo (or play at its own speed again),
 * covering the same audio. Turning it on assumes the audio was played at
 * the tempo where the clip starts.
 */
export function setClipStretch(doc: Y.Doc, trackId: Id, clipId: Id, on: boolean) {
  edit(doc, () => {
    const c = clipsOf(trackMap(doc, trackId)).get(clipId);
    if (!c) return;
    const clip = c.toJSON() as Clip;
    if (clip.source.kind !== "audio" || on === !!clip.stretch) return;
    const tempo = currentTempo(doc);
    if (on) {
      c.set("stretch", { bpm: Math.round(tempo.bpmAt(clip.startTick) * 1000) / 1000 });
      return;
    }
    const spt = sourceSecsPerTick(clip.stretch!.bpm);
    const startSecs = tempo.tickToSeconds(clip.startTick);
    const end = tempo.secondsToTick(startSecs + clip.lengthTicks * spt);
    c.set("lengthTicks", Math.max(1, Math.round(end - clip.startTick)));
    c.set("offsetTicks", Math.round((clip.offsetTicks * spt) / tempo.secondsPerTickAt(clip.startTick)));
    c.delete("stretch");
  });
}

/**
 * Says what tempo a following clip's audio was played at. The clip keeps
 * the same audio, so its length in ticks scales.
 */
export function setClipSourceBpm(doc: Y.Doc, trackId: Id, clipId: Id, bpm: number) {
  if (!validBpm(bpm)) return;
  edit(doc, () => {
    const c = clipsOf(trackMap(doc, trackId)).get(clipId);
    const clip = c?.toJSON() as Clip | undefined;
    if (!c || !clip?.stretch || clip.stretch.bpm === bpm) return;
    const k = bpm / clip.stretch.bpm;
    c.set("lengthTicks", Math.max(1, Math.round(clip.lengthTicks * k)));
    c.set("offsetTicks", Math.round(clip.offsetTicks * k));
    c.set("stretch", { bpm });
  });
}

// ----------------------------------------------------------------- tracks

const KIND_NAMES: Record<TrackKind, string> = { audio: "Track", instrument: "Instrument", bus: "Bus" };

export function addTrack(doc: Y.Doc, fields: Partial<Omit<Track, "clips">> = {}): Id {
  return edit(doc, () => {
    const existing = Object.values(tracks(doc).toJSON() as Record<Id, Track>);
    const order = existing.reduce((m, t) => Math.max(m, t.order), 0) + 1;
    const id = newId();
    const kind = fields.kind ?? "audio";
    const sameKind = existing.filter((t) => t.kind === kind).length;
    const track: Track = {
      name: `${KIND_NAMES[kind]} ${sameKind + 1}`,
      kind,
      color: TRACK_COLORS[existing.length % TRACK_COLORS.length],
      order,
      volumeDb: 0,
      pan: 0,
      mute: false,
      solo: false,
      clips: {},
      output: null,
      sends: {},
      inserts: {},
      automation: {},
      ...(kind === "instrument" ? { instrument: { kind: "synth", params: defaultParams("synth") } } : {}),
      ...fields,
    };
    tracks(doc).set(id, trackToY(track));
    return id;
  });
}

type TrackFields = Omit<Track, "clips" | "kind" | "sends" | "inserts" | "instrument">;

export function updateTrack(doc: Y.Doc, trackId: Id, patch: Partial<TrackFields>) {
  edit(doc, () => {
    const t = trackMap(doc, trackId);
    for (const [k, v] of Object.entries(patch)) t.set(k, v);
  });
}

export function removeTrack(doc: Y.Doc, trackId: Id) {
  edit(doc, () => {
    tracks(doc).delete(trackId);
    // Nothing keeps feeding a deleted bus.
    for (const t of tracks(doc).values()) {
      if (t.get("output") === trackId) t.set("output", null);
      const sends = t.get("sends");
      if (sends instanceof Y.Map) {
        for (const [sid, s] of [...sends.entries()]) {
          if ((s as Y.Map<unknown>).get("target") === trackId) sends.delete(sid);
        }
      }
    }
  });
}

// ------------------------------------------------------------------ mixer

/** Bus ids `trackId` can feed without making a loop. */
export function routableBuses(project: ProjectJSON, trackId: Id): Id[] {
  // Every bus that (transitively) feeds trackId would loop.
  const feeds = (id: Id): Id[] => {
    const t = project.tracks[id];
    if (!t) return [];
    return [t.output ?? null, ...Object.values(t.sends ?? {}).map((s) => s.target)].filter(
      (x): x is Id => !!x && project.tracks[x]?.kind === "bus",
    );
  };
  const reaches = (from: Id, to: Id, seen = new Set<Id>()): boolean => {
    if (from === to) return true;
    if (seen.has(from)) return false;
    seen.add(from);
    return feeds(from).some((n) => reaches(n, to, seen));
  };
  return Object.entries(project.tracks)
    .filter(([id, t]) => t.kind === "bus" && id !== trackId && !reaches(id, trackId))
    .sort(([a, ta], [b, tb]) => ta.order - tb.order || a.localeCompare(b))
    .map(([id]) => id);
}

export function setTrackOutput(doc: Y.Doc, trackId: Id, busId: Id | null) {
  edit(doc, () => trackMap(doc, trackId).set("output", busId));
}

export function addSend(doc: Y.Doc, trackId: Id, target: Id, levelDb = -6): Id {
  return edit(doc, () => {
    const id = newId();
    const send: Send = { target, levelDb, preFader: false };
    childMap(trackMap(doc, trackId), "sends").set(id, toYMap(send));
    return id;
  });
}

export function updateSend(doc: Y.Doc, trackId: Id, sendId: Id, patch: Partial<Send>) {
  edit(doc, () => {
    const s = childMap(trackMap(doc, trackId), "sends").get(sendId);
    if (!s) return;
    for (const [k, v] of Object.entries(patch)) s.set(k, v);
  });
}

export function removeSend(doc: Y.Doc, trackId: Id, sendId: Id) {
  edit(doc, () => {
    childMap(trackMap(doc, trackId), "sends").delete(sendId);
    deleteLanes(automationOf(doc, trackId), (lane) => lane === `send/${sendId}`);
  });
}

/** Where an insert lives: a track's chain, or the master's (`null`). */
export type ChainOwner = Id | null;

function insertsOf(doc: Y.Doc, owner: ChainOwner): Y.Map<Y.Map<unknown>> {
  return owner === null ? masterInserts(doc) : childMap(trackMap(doc, owner), "inserts");
}

/** Adds a built-in effect at the end of a chain. */
export function addInsert(doc: Y.Doc, owner: ChainOwner, kind: string): Id {
  return edit(doc, () => {
    const chain = insertsOf(doc, owner);
    const last = [...chain.values()].reduce((m, i) => Math.max(m, i.get("order") as number), 0);
    const id = newId();
    const ins: Insert = { order: last + 1, kind, bypass: false, params: defaultParams(kind) };
    chain.set(id, toYMap(ins));
    return id;
  });
}

export function setInsertParam(doc: Y.Doc, owner: ChainOwner, insertId: Id, param: string, value: number) {
  edit(doc, () => {
    const ins = insertsOf(doc, owner).get(insertId);
    if (ins) childMap<number>(ins, "params").set(param, value);
  });
}

export function setInsertBypass(doc: Y.Doc, owner: ChainOwner, insertId: Id, bypass: boolean) {
  edit(doc, () => insertsOf(doc, owner).get(insertId)?.set("bypass", bypass));
}

export function removeInsert(doc: Y.Doc, owner: ChainOwner, insertId: Id) {
  edit(doc, () => {
    insertsOf(doc, owner).delete(insertId);
    deleteLanes(automationOf(doc, owner), (lane) => lane.startsWith(`insert/${insertId}/`));
  });
}

// ------------------------------------------------------------- automation

function automationOf(doc: Y.Doc, owner: ChainOwner): Y.Map<Y.Map<unknown>> {
  return owner === null ? masterAutomation(doc) : childMap(trackMap(doc, owner), "automation");
}

function deleteLanes(points: Y.Map<Y.Map<unknown>>, match: (lane: string) => boolean) {
  for (const [id, p] of [...points.entries()]) {
    if (match(p.get("lane") as string)) points.delete(id);
  }
}

/** Adds a point to a lane of a track (or the master, `null`). */
export function addAutomationPoint(doc: Y.Doc, owner: ChainOwner, point: AutomationPoint): Id {
  return edit(doc, () => {
    const id = newId();
    automationOf(doc, owner).set(id, toYMap(point));
    return id;
  });
}

export function moveAutomationPoint(doc: Y.Doc, owner: ChainOwner, pointId: Id, tick: number, value: number) {
  edit(doc, () => {
    const p = automationOf(doc, owner).get(pointId);
    if (!p) return;
    if (p.get("tick") !== tick) p.set("tick", tick);
    if (p.get("value") !== value) p.set("value", value);
  });
}

export function removeAutomationPoints(doc: Y.Doc, owner: ChainOwner, pointIds: Id[]) {
  edit(doc, () => {
    const points = automationOf(doc, owner);
    for (const id of pointIds) points.delete(id);
  });
}

/** Deletes every point of a lane. */
export function clearLane(doc: Y.Doc, owner: ChainOwner, lane: string) {
  edit(doc, () => deleteLanes(automationOf(doc, owner), (l) => l === lane));
}

/**
 * Writing automation while playing: replaces the lane's points in
 * (`fromTick`, `tick`] with one at `tick`. `fromTick` null just adds.
 * Returns the new point's id.
 */
export function writeAutomation(
  doc: Y.Doc,
  owner: ChainOwner,
  lane: string,
  fromTick: number | null,
  tick: number,
  value: number,
): Id {
  return edit(doc, () => {
    const points = automationOf(doc, owner);
    if (fromTick !== null) {
      for (const [id, p] of [...points.entries()]) {
        const t = p.get("tick") as number;
        if (p.get("lane") === lane && t > fromTick && t <= tick) points.delete(id);
      }
    }
    const id = newId();
    points.set(id, toYMap({ lane, tick, value } satisfies AutomationPoint));
    return id;
  });
}

/** Moves an insert one place earlier (-1) or later (+1) in its chain. */
export function moveInsert(doc: Y.Doc, owner: ChainOwner, insertId: Id, dir: -1 | 1) {
  edit(doc, () => {
    const chain = insertsOf(doc, owner);
    const sorted = [...chain.entries()]
      .map(([id, m]) => ({ id, order: m.get("order") as number }))
      .sort((a, b) => a.order - b.order || a.id.localeCompare(b.id));
    const i = sorted.findIndex((x) => x.id === insertId);
    const j = i + dir;
    if (i < 0 || j < 0 || j >= sorted.length) return;
    // A fractional key between the neighbours on the far side, so a
    // concurrent move elsewhere in the chain doesn't collide.
    const beyond = sorted[j + dir];
    const target = sorted[j].order;
    const order = beyond ? (target + beyond.order) / 2 : target + dir;
    chain.get(insertId)?.set("order", order);
  });
}

export function setMasterVolume(doc: Y.Doc, volumeDb: number) {
  edit(doc, () => master(doc).set("volumeDb", volumeDb));
}

export function setInstrumentParam(doc: Y.Doc, trackId: Id, param: string, value: number) {
  edit(doc, () => {
    const t = trackMap(doc, trackId);
    let inst = t.get("instrument");
    if (!(inst instanceof Y.Map)) {
      inst = toYMap({ kind: "synth", params: defaultParams("synth") });
      t.set("instrument", inst);
    }
    childMap<number>(inst as Y.Map<unknown>, "params").set(param, value);
  });
}

// ---------------------------------------------------------------- plugins

/**
 * Adds a third-party plugin at the end of a chain. Its parameters start
 * empty (the plugin's own defaults) until someone changes one or its state
 * is captured.
 */
export function addPluginInsert(doc: Y.Doc, owner: ChainOwner, plugin: PluginRef): Id {
  return edit(doc, () => {
    const chain = insertsOf(doc, owner);
    const last = [...chain.values()].reduce((m, i) => Math.max(m, i.get("order") as number), 0);
    const id = newId();
    const ins: Insert = { order: last + 1, kind: PLUGIN_KIND, bypass: false, params: {}, plugin: { ...plugin } };
    chain.set(id, toYMap(ins));
    return id;
  });
}

/** Swaps an instrument track's instrument: a plugin, or `null` for the built-in synth. */
export function setInstrumentPlugin(doc: Y.Doc, trackId: Id, plugin: PluginRef | null) {
  edit(doc, () => {
    const t = trackMap(doc, trackId);
    t.set(
      "instrument",
      toYMap(
        plugin
          ? { kind: PLUGIN_KIND, params: {}, plugin: { ...plugin } }
          : { kind: "synth", params: defaultParams("synth") },
      ),
    );
  });
}

/** The Y.Map holding a plugin slot (an insert or an instrument), if it's still there. */
function slotMap(doc: Y.Doc, at: SlotAddress): Y.Map<unknown> | undefined {
  if (at.kind === "instrument") {
    const t = tracks(doc).get(at.trackId);
    const inst = t?.get("instrument");
    return inst instanceof Y.Map ? inst : undefined;
  }
  if (at.owner !== null && !tracks(doc).has(at.owner)) return undefined;
  return insertsOf(doc, at.owner).get(at.insertId);
}

/**
 * Writes plugin parameter values. `origin` is LOCAL_ORIGIN for knob turns
 * (undoable), BACKGROUND_ORIGIN for values read back from the plugin.
 */
export function setPluginParams(
  doc: Y.Doc,
  at: SlotAddress,
  values: Record<string, number>,
  origin: string = LOCAL_ORIGIN,
) {
  write(doc, () => {
    const m = slotMap(doc, at);
    if (!m) return;
    const params = childMap<number>(m, "params");
    for (const [id, v] of Object.entries(values)) {
      if (Number.isFinite(v) && params.get(id) !== v) params.set(id, v);
    }
  }, origin);
}

/**
 * Records a captured plugin state and the parameter values read with it.
 * Collaborators' copies of the plugin load it.
 */
export function setPluginState(
  doc: Y.Doc,
  at: SlotAddress,
  stateKey: string,
  params: Record<string, number>,
  origin: string = LOCAL_ORIGIN,
) {
  write(doc, () => {
    const m = slotMap(doc, at);
    if (!m) return;
    if (m.get("stateKey") !== stateKey) m.set("stateKey", stateKey);
    const p = childMap<number>(m, "params");
    for (const [id, v] of Object.entries(params)) {
      if (Number.isFinite(v) && p.get(id) !== v) p.set(id, v);
    }
  }, origin);
}

/** True if any clip or other track's freeze still uses an asset. */
function assetInUse(doc: Y.Doc, assetId: Id, exceptTrack: Id): boolean {
  for (const [tid, t] of tracks(doc).entries()) {
    const f = t.get("freeze");
    const fid = f instanceof Y.Map ? f.get("assetId") : (f as Freeze | null | undefined)?.assetId;
    if (tid !== exceptTrack && fid === assetId) return true;
    for (const c of clipsOf(t).values()) {
      const src = c.get("source");
      const id = src instanceof Y.Map ? src.get("assetId") : (src as { assetId?: Id } | undefined)?.assetId;
      if (id === assetId) return true;
    }
  }
  return false;
}

/**
 * Stores a track's frozen render (adding its audio), or clears it with
 * `null`. The previous render's audio leaves the project when nothing else
 * uses it. Automatic refreshes pass BACKGROUND_ORIGIN, so they're not part
 * of anyone's undo.
 */
export function setFreeze(
  doc: Y.Doc,
  trackId: Id,
  freeze: { asset: Asset; throughInsert: Id | null; hash: string } | null,
  origin: string = LOCAL_ORIGIN,
) {
  write(doc, () => {
    const t = tracks(doc).get(trackId);
    if (!t) return;
    const old = t.get("freeze");
    const oldAsset = old instanceof Y.Map ? (old.get("assetId") as Id) : (old as Freeze | null | undefined)?.assetId;
    if (freeze) {
      if (!assets(doc).has(freeze.asset.sha256)) assets(doc).set(freeze.asset.sha256, freeze.asset);
      const value: Freeze = { assetId: freeze.asset.sha256, throughInsert: freeze.throughInsert, hash: freeze.hash };
      t.set("freeze", toYMap(value));
    } else if (old !== undefined) {
      t.delete("freeze");
    }
    if (oldAsset && oldAsset !== freeze?.asset.sha256 && !assetInUse(doc, oldAsset, trackId)) {
      assets(doc).delete(oldAsset);
    }
  }, origin);
}

// ------------------------------------------------------------------- MIDI

/** Adds an empty (or pre-filled) MIDI clip. Returns its id. */
export function addMidiClip(
  doc: Y.Doc,
  trackId: Id,
  startTick: number,
  lengthTicks: number,
  notes: Note[] = [],
): Id {
  const noteMap = Object.fromEntries(notes.map((n) => [newId(), n]));
  return addClip(doc, trackId, {
    startTick,
    lengthTicks,
    offsetTicks: 0,
    gainDb: 0,
    source: { kind: "midi", notes: noteMap },
  });
}

function notesOf(doc: Y.Doc, trackId: Id, clipId: Id): Y.Map<Y.Map<unknown>> | null {
  const c = clipsOf(trackMap(doc, trackId)).get(clipId);
  const src = c?.get("source");
  return src instanceof Y.Map && src.get("kind") === "midi" ? childMap(src, "notes") : null;
}

export function addNote(doc: Y.Doc, trackId: Id, clipId: Id, note: Note): Id {
  return edit(doc, () => {
    const id = newId();
    notesOf(doc, trackId, clipId)?.set(id, toYMap(note));
    return id;
  });
}

export function updateNote(doc: Y.Doc, trackId: Id, clipId: Id, noteId: Id, patch: Partial<Note>) {
  edit(doc, () => {
    const n = notesOf(doc, trackId, clipId)?.get(noteId);
    if (!n) return;
    for (const [k, v] of Object.entries(patch)) n.set(k, v);
  });
}

export function removeNotes(doc: Y.Doc, trackId: Id, clipId: Id, noteIds: Id[]) {
  edit(doc, () => {
    const notes = notesOf(doc, trackId, clipId);
    for (const id of noteIds) notes?.delete(id);
  });
}

/** A recorded MIDI take: where its clip goes and what was played. */
export interface MidiTakeClip {
  trackId: Id;
  startTick: number;
  lengthTicks: number;
  notes: Note[];
}

/** Adds recorded MIDI takes as clips, in one undo step. */
export function addMidiTakes(doc: Y.Doc, takes: MidiTakeClip[]): { trackId: Id; clipId: Id }[] {
  return edit(doc, () =>
    takes
      .filter((t) => tracks(doc).has(t.trackId))
      .map((t) => ({
        trackId: t.trackId,
        clipId: addMidiClip(doc, t.trackId, t.startTick, t.lengthTicks, t.notes),
      })),
  );
}

// --------------------------------------------------------------- versions

export function listVersions(doc: Y.Doc): [Id, Version][] {
  return [...versions(doc).entries()].sort(([, a], [, b]) => b.createdAt - a.createdAt);
}

/**
 * Saves the project as it is now under `name`. Versions live in the
 * document, so everyone in a shared project sees and can restore them, and
 * they're saved in the project file. Saving isn't undoable.
 */
export function saveVersion(doc: Y.Doc, name: string, author: string): Id {
  const id = newId();
  const version: Version = {
    name: name.trim() || "Untitled version",
    createdAt: Date.now(),
    author,
    project: JSON.stringify(docToJSON(doc)),
  };
  write(doc, () => versions(doc).set(id, version), null, true);
  return id;
}

export function deleteVersion(doc: Y.Doc, id: Id) {
  write(doc, () => versions(doc).delete(id), null, true);
}

/** The project a version holds, migrated to the current schema. */
export function versionProject(doc: Y.Doc, id: Id): ProjectJSON | null {
  const v = versions(doc).get(id);
  if (!v) return null;
  const json = JSON.parse(v.project) as ProjectJSON;
  migrateJSON(json);
  return json;
}

/**
 * Puts the project back the way a version had it: tempo, tracks, clips,
 * notes and mixer. The current state is saved as a version first, and the
 * restore is one undo step for whoever did it. Assets are only ever added,
 * so audio used since stays available. Track and clip ids are kept, so
 * collaborators' selections survive.
 */
export function restoreVersion(doc: Y.Doc, id: Id, author: string): boolean {
  const v = versions(doc).get(id);
  const json = versionProject(doc, id);
  if (!v || !json) return false;
  saveVersion(doc, `Before restoring “${v.name}”`, author);
  edit(doc, () => {
    const tm = tempoMap(doc);
    tm.delete(0, tm.length);
    tm.push(json.tempoMap);
    for (const [aid, a] of Object.entries(json.assets)) {
      if (!assets(doc).has(aid)) assets(doc).set(aid, a);
    }
    for (const tid of [...tracks(doc).keys()]) {
      if (!(tid in json.tracks)) tracks(doc).delete(tid);
    }
    for (const [tid, t] of Object.entries(json.tracks)) tracks(doc).set(tid, trackToY(t));
    master(doc).set("volumeDb", json.master.volumeDb);
    const mi = masterInserts(doc);
    for (const iid of [...mi.keys()]) mi.delete(iid);
    for (const [iid, ins] of Object.entries(json.master.inserts)) mi.set(iid, toYMap(ins));
    const ma = masterAutomation(doc);
    for (const pid of [...ma.keys()]) ma.delete(pid);
    for (const [pid, pt] of Object.entries(json.master.automation ?? {})) ma.set(pid, toYMap(pt));
    const mk = markers(doc);
    for (const mid of [...mk.keys()]) mk.delete(mid);
    for (const [mid, m] of Object.entries(json.markers ?? {})) mk.set(mid, toYMap(m));
    writeLoop(doc, json.loop);
  });
  return true;
}

/** All saved versions, for writing the project file. */
export const versionsJSON = (doc: Y.Doc) => versions(doc).toJSON() as Record<Id, Version>;

// ---------------------------------------------------- markers and loop

export function addMarker(doc: Y.Doc, tick: number, name: string): Id {
  return edit(doc, () => {
    const id = newId();
    markers(doc).set(id, toYMap({ tick: Math.max(0, Math.round(tick)), name }));
    return id;
  });
}

export function updateMarker(doc: Y.Doc, id: Id, patch: Partial<Marker>) {
  edit(doc, () => {
    const m = markers(doc).get(id);
    if (!m) return;
    if (patch.tick !== undefined) {
      const tick = Math.max(0, Math.round(patch.tick));
      if (m.get("tick") !== tick) m.set("tick", tick);
    }
    if (patch.name !== undefined && m.get("name") !== patch.name) m.set("name", patch.name);
  });
}

export function removeMarker(doc: Y.Doc, id: Id) {
  edit(doc, () => {
    markers(doc).delete(id);
  });
}

/** Sets the shared loop range (ordered and clamped), or removes it with `null`. */
export function setLoopRange(doc: Y.Doc, startTick: number | null, endTick?: number) {
  edit(doc, () => {
    if (startTick === null || endTick === undefined) {
      writeLoop(doc, undefined);
      return;
    }
    const a = Math.max(0, Math.round(Math.min(startTick, endTick)));
    const b = Math.max(0, Math.round(Math.max(startTick, endTick)));
    writeLoop(doc, b > a ? { startTick: a, endTick: b } : undefined);
  });
}

// ------------------------------------------------------------------ clips

export function addAsset(doc: Y.Doc, asset: Asset) {
  edit(doc, () => {
    // Content-addressed: re-importing the same file is a no-op.
    if (!assets(doc).has(asset.sha256)) assets(doc).set(asset.sha256, asset);
  });
}

/** Records where an asset's waveform is stored, if nobody has yet. */
export function setAssetPeaksKey(doc: Y.Doc, sha256: Id, peaksKey: string) {
  write(doc, () => {
    const a = assets(doc).get(sha256);
    if (a && !a.peaksKey) assets(doc).set(sha256, { ...a, peaksKey });
  }, BACKGROUND_ORIGIN);
}

/** A finished take: its audio and where its clip goes. */
export interface TakeClip {
  trackId: Id;
  asset: Asset;
  startTick: number;
  lengthTicks: number;
}

/**
 * Adds recorded takes as clips, all in one undo step. Takes for tracks that
 * were deleted while recording get a new track. Returns the clip ids.
 */
export function addTakes(doc: Y.Doc, takes: TakeClip[]): { trackId: Id; clipId: Id }[] {
  return edit(doc, () =>
    takes.map((t) => {
      addAsset(doc, t.asset);
      const trackId = tracks(doc).has(t.trackId)
        ? t.trackId
        : addTrack(doc, { name: t.asset.name.replace(/\.[^.]+$/, "") });
      const clipId = addClip(doc, trackId, {
        startTick: t.startTick,
        lengthTicks: t.lengthTicks,
        offsetTicks: 0,
        gainDb: 0,
        source: { kind: "audio", assetId: t.asset.sha256 },
      });
      return { trackId, clipId };
    }),
  );
}

export function addClip(doc: Y.Doc, trackId: Id, clip: Clip, id: Id = newId()): Id {
  edit(doc, () => clipsOf(trackMap(doc, trackId)).set(id, toYMap(clip)));
  return id;
}

export function updateClip(doc: Y.Doc, trackId: Id, clipId: Id, patch: Partial<Clip>) {
  edit(doc, () => {
    const c = clipsOf(trackMap(doc, trackId)).get(clipId);
    if (!c) return;
    for (const [k, v] of Object.entries(patch)) c.set(k, v);
  });
}

/**
 * Moves a clip, possibly to another track. A cross-track move re-creates the
 * clip under the same id in one transaction, so it is one undo step and
 * selection by id survives.
 */
export function moveClip(
  doc: Y.Doc,
  fromTrack: Id,
  clipId: Id,
  toTrack: Id,
  startTick: number,
) {
  edit(doc, () => {
    const src = clipsOf(trackMap(doc, fromTrack));
    const c = src.get(clipId);
    if (!c) return;
    if (fromTrack === toTrack) {
      c.set("startTick", startTick);
      return;
    }
    const data = { ...(c.toJSON() as Clip), startTick };
    src.delete(clipId);
    clipsOf(trackMap(doc, toTrack)).set(clipId, toYMap(data));
  });
}

export function removeClip(doc: Y.Doc, trackId: Id, clipId: Id) {
  edit(doc, () => clipsOf(trackMap(doc, trackId)).delete(clipId));
}

/**
 * Splits a clip at `tick` (timeline position). Returns the new right-hand
 * clip's id, or null if `tick` is not strictly inside the clip.
 */
export function splitClip(doc: Y.Doc, trackId: Id, clipId: Id, tick: number): Id | null {
  return edit(doc, () => {
    const clips = clipsOf(trackMap(doc, trackId));
    const c = clips.get(clipId);
    if (!c) return null;
    const clip = c.toJSON() as Clip;
    const at = Math.round(tick - clip.startTick);
    if (at <= 0 || at >= clip.lengthTicks) return null;
    c.set("lengthTicks", at);
    const rightId = newId();
    clips.set(
      rightId,
      toYMap({
        ...clip,
        startTick: clip.startTick + at,
        offsetTicks: clip.offsetTicks + at,
        lengthTicks: clip.lengthTicks - at,
      }),
    );
    return rightId;
  });
}

/** Copies a clip to start right after itself. Returns the copy's id. */
export function duplicateClip(doc: Y.Doc, trackId: Id, clipId: Id): Id | null {
  return edit(doc, () => {
    const clips = clipsOf(trackMap(doc, trackId));
    const c = clips.get(clipId);
    if (!c) return null;
    const clip = c.toJSON() as Clip;
    const id = newId();
    clips.set(id, toYMap({ ...clip, startTick: clip.startTick + clip.lengthTicks }));
    return id;
  });
}

/** Finds which track holds a clip. */
export function trackOfClip(project: ProjectJSON, clipId: Id): Id | undefined {
  return Object.entries(project.tracks).find(([, t]) => clipId in t.clips)?.[0];
}
