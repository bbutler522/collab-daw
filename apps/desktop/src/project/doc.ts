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
//   tracks: Y.Map<id, Y.Map>   track fields + clips: Y.Map<id, Y.Map>
//   assets: Y.Map<id, Asset>   keyed by sha256

import * as Y from "yjs";
import {
  type Asset,
  type Clip,
  type Id,
  type ProjectJSON,
  type TempoPoint,
  type Track,
  SCHEMA_VERSION,
  TICKS_PER_QUARTER,
} from "./types";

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

function trackMap(doc: Y.Doc, trackId: Id): Y.Map<unknown> {
  const t = tracks(doc).get(trackId);
  if (!t) throw new Error(`no track ${trackId}`);
  return t;
}

function clipsOf(track: Y.Map<unknown>): Y.Map<Y.Map<unknown>> {
  return track.get("clips") as Y.Map<Y.Map<unknown>>;
}

function toYMap(obj: object): Y.Map<unknown> {
  const m = new Y.Map<unknown>();
  for (const [k, v] of Object.entries(obj)) m.set(k, v);
  return m;
}

function edit<T>(doc: Y.Doc, fn: () => T): T {
  let result!: T;
  doc.transact(() => {
    result = fn();
  }, LOCAL_ORIGIN);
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
  json.meta = { ...json.meta, schemaVersion: SCHEMA_VERSION };
  return legacyPaths;
}

/** Builds a fresh document from a saved snapshot, migrating old schemas. */
export function docFromJSON(saved: ProjectJSON): LoadedProject {
  const json: ProjectJSON = structuredClone(saved);
  const legacyPaths = migrateJSON(json);
  const doc = new Y.Doc();
  doc.transact(() => {
    for (const [k, v] of Object.entries(json.meta)) meta(doc).set(k, v);
    tempoMap(doc).push(json.tempoMap);
    for (const [id, a] of Object.entries(json.assets)) assets(doc).set(id, a);
    for (const [id, t] of Object.entries(json.tracks)) {
      const { clips, ...fields } = t;
      const tm = toYMap(fields);
      const cm = new Y.Map<Y.Map<unknown>>();
      for (const [cid, c] of Object.entries(clips)) cm.set(cid, toYMap(c));
      tm.set("clips", cm);
      tracks(doc).set(id, tm);
    }
  });
  return { doc, legacyPaths };
}

export function createUndoManager(doc: Y.Doc): Y.UndoManager {
  return new Y.UndoManager([meta(doc), tempoMap(doc), tracks(doc), assets(doc)], {
    trackedOrigins: new Set([LOCAL_ORIGIN]),
    captureTimeout: 300,
  });
}

// ---------------------------------------------------------------- project

export function setProjectName(doc: Y.Doc, name: string) {
  edit(doc, () => meta(doc).set("name", name));
}

/** Sets a single tempo for the whole song (milestone 1 has no tempo changes). */
export function setTempo(doc: Y.Doc, bpm: number) {
  if (!(bpm >= 20 && bpm <= 400)) return;
  edit(doc, () => {
    const arr = tempoMap(doc);
    const first = arr.get(0) ?? { tick: 0, bpm, timeSig: [4, 4] as [number, number] };
    arr.delete(0, arr.length);
    arr.push([{ ...first, tick: 0, bpm }]);
  });
}

// ----------------------------------------------------------------- tracks

export function addTrack(doc: Y.Doc, fields: Partial<Omit<Track, "clips">> = {}): Id {
  return edit(doc, () => {
    const existing = Object.values(tracks(doc).toJSON() as Record<Id, Track>);
    const order = existing.reduce((m, t) => Math.max(m, t.order), 0) + 1;
    const id = newId();
    const tm = toYMap({
      name: `Track ${existing.length + 1}`,
      kind: "audio",
      color: TRACK_COLORS[existing.length % TRACK_COLORS.length],
      order,
      volumeDb: 0,
      pan: 0,
      mute: false,
      solo: false,
      ...fields,
    });
    tm.set("clips", new Y.Map());
    tracks(doc).set(id, tm);
    return id;
  });
}

type TrackFields = Omit<Track, "clips" | "kind">;

export function updateTrack(doc: Y.Doc, trackId: Id, patch: Partial<TrackFields>) {
  edit(doc, () => {
    const t = trackMap(doc, trackId);
    for (const [k, v] of Object.entries(patch)) t.set(k, v);
  });
}

export function removeTrack(doc: Y.Doc, trackId: Id) {
  edit(doc, () => tracks(doc).delete(trackId));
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
  doc.transact(() => {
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
