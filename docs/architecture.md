# Architecture notes

The full design is in the Collab DAW architecture doc (shared separately).
This file records how milestones 1 and 2 implement it and what is
deliberately deferred.

## Native, not browser

Browsers cannot load VST3 or CLAP plugins, so the app is a Tauri 2 desktop
app for Mac and Windows: a React + TypeScript UI in the system webview, and a
Rust core in the same process that owns the audio device.

## The project is a Yjs document

`apps/desktop/src/project/doc.ts` holds the whole song in one `Y.Doc`:

```
meta: Y.Map            name, ticksPerQuarter (960), schemaVersion
tempoMap: Y.Array      { tick, bpm, timeSig }
tracks: Y.Map<id, Y.Map>   name, kind, color, order, volumeDb, pan, mute, solo,
                           clips: Y.Map<id, Y.Map>
                             startTick, lengthTicks, offsetTicks, gainDb,
                             source: { kind: "audio", assetId }
assets: Y.Map<sha256, Asset>   name, sha256, durationSamples, sampleRate,
                               channels, storageKey ("assets/<sha256>")
```

- Maps keyed by stable client-generated ids, so concurrent edits to different
  things never conflict. A test (`doc.test.ts`, "merges concurrent edits")
  syncs two replicas in memory to prove the shape merges.
- Musical positions are ticks, so edits survive tempo changes.
- Audio is referenced by content hash; the document never holds samples.
- Every local edit goes through a function in `doc.ts` inside a transaction
  tagged `LOCAL_ORIGIN`. `Y.UndoManager` tracks only that origin, which is
  what gives per-user undo once other people's edits arrive.
- Per-person state (selection, playhead, pointer) is not document state. It
  is shared through Yjs awareness while in a shared project (below).
- `schemaVersion` 2 made `storageKey` a storage key instead of a local path.
  `migrateJSON` upgrades schema 1 files on open and remembers the old paths
  once, to copy those files into the asset cache.

## Collaboration (milestone 2)

```
 desktop app A                    server/                      desktop app B
 Y.Doc ── HocuspocusProvider ──▶  Hocuspocus  ◀── provider ──  Y.Doc
   │        (updates, awareness)   │ docs/<id>.ydoc               │
   ▼                               │                              ▼
 daw-assets cache ── PUT ──▶  /assets/<sha256>  ── GET ──▶  daw-assets cache
                              (disk, or presigned R2/S3)
```

- **Sync.** `src/collab/session.ts` attaches a `HocuspocusProvider` to the
  same `Y.Doc` the UI edits. Nothing in the edit functions or the engine path
  changed: the UI re-renders from snapshots and sends each one to the engine
  whoever made the edit. A `y-indexeddb` copy per project keeps offline
  edits, which merge on reconnect.
- **Sharing and joining.** Share connects the open document to a new random
  project id. Join starts from an *empty* document and only fills in
  defaults if the server had nothing, so two copies of the initial tempo map
  never merge into one document.
- **Presence.** Awareness carries `{ user: {name, color}, cursor: {tick,
  trackId}, selection: {trackId, clipId}, playhead: {tick, playing} }`
  (`src/collab/presence.ts`). Positions are musical, so they line up at any
  zoom. The pointer is sent at most once per frame; a playing transport
  every 250 ms, and receivers extrapolate in between (capped at one second).
  Leaving clears your state at once.
- **Undo** still tracks only `LOCAL_ORIGIN`, so remote edits are never in
  your undo stack.
- **Audio.** Importing copies the file into a content-addressed cache
  (`crates/daw-assets`, in the app's local data folder) and the document gets
  `storageKey: "assets/<sha256>"`, so no machine's paths leak into the
  shared project. `src/collab/useAssetSync.ts` makes sure every asset in the
  document is decoded: from the cache, else from a schema 1 path, else
  downloaded. "Not uploaded yet" shows the clip as waiting and retries every
  few seconds. While connected, each local asset is offered to the server
  once per session; the server answers "already have it" for duplicates.
  Transfers run in Rust (`ureq`), stream to disk and are hash-checked before
  a file appears in the cache.
- **Server.** `server/` is Hocuspocus plus the asset endpoints on one port.
  See `server/README.md` for configuration and what is still missing
  (accounts and roles, Postgres update log, per-project asset access).

## Engine

`crates/daw-model` mirrors the document's JSON shape in Rust.
`crates/daw-engine` is split at the real-time boundary:

- **Control side (`Engine`)**: decodes files with symphonia, resamples to the
  device rate, computes waveform peaks, and compiles the project into an
  immutable `Arrangement` (sample frames, linear gains, `Arc`s to decoded
  audio).
- **Audio thread (`Renderer`)**: drains a lock-free command queue (`rtrb`),
  swaps in new arrangements whole, and mixes. It never allocates, locks or
  does I/O. Replaced arrangements are sent back on a second queue and freed
  on the control side, so deallocation never happens on the audio thread.
- **Output**: cpal (CoreAudio, WASAPI, ALSA), on a dedicated thread because
  cpal streams are not `Send` everywhere. Falls back to a silent clock when
  there is no device.

The UI sends a JSON snapshot of the document to the engine on every change
(`update_project`), local or remote. A `yrs` replica in the Rust core that
follows the document directly is still planned; it was not needed for
milestone 2 because remote edits reach the engine through the same path as
local ones. `daw-model` types stay the same either way.

Each track renders into its own scratch buffer before fader and pan. That
is where the insert chain goes: `processor::Processor` is the trait built-in
effects and hosted VST3/CLAP plugins will implement.

## Deliberately simple so far

| Area | Now | Later |
| --- | --- | --- |
| Resampling | Linear interpolation on import | `rubato` (windowed sinc) |
| File loading | Whole file decoded into memory | Disk thread streaming ahead of the playhead |
| Engine updates | JSON snapshot per edit, local or remote | `yrs` replica following the document |
| Tempo | One tempo for the song (the engine already handles tempo maps) | Tempo changes in the UI |
| Asset cache | Grows without limit | LRU with a size cap, open projects pinned |
| Waveforms for collaborators | Computed after the audio downloads | Peaks uploaded first, so clips draw before the audio arrives |
| Auth | One shared server token | Supabase accounts, project roles |
| Server storage | One state file per project | Postgres update log with snapshots |
| Shared transport | Everyone plays independently; others' playheads are shown | Optional follow mode |
| Project files | JSON snapshot (no edit history) | Yjs updates, with history |
