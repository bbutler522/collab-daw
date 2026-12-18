# Architecture notes

The full design is in the Collab DAW architecture doc (shared separately).
This file records how milestone 1 implements it and what is deliberately
deferred.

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
                               channels, storageKey
```

- Maps keyed by stable client-generated ids, so concurrent edits to different
  things never conflict. A test (`doc.test.ts`, "merges concurrent edits")
  syncs two replicas in memory to prove the shape merges.
- Musical positions are ticks, so edits survive tempo changes.
- Audio is referenced by content hash; the document never holds samples.
- Every local edit goes through a function in `doc.ts` inside a transaction
  tagged `LOCAL_ORIGIN`. `Y.UndoManager` tracks only that origin, which is
  what gives per-user undo once other people's edits arrive.
- Per-person state (selection, zoom, playhead) is React state, not document
  state. In milestone 2 it moves to Yjs awareness.

**Milestone 2 hooks in here:** attach a `y-websocket`/Hocuspocus provider to
the same `Y.Doc`. Nothing in the UI changes: it already re-renders from
document snapshots and sends every snapshot to the engine, whoever made the
edit.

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
(`update_project`). Milestone 2 replaces this with a `yrs` replica in the
Rust core that follows the same document; `daw-model` types stay the same.

Each track renders into its own scratch buffer before fader and pan. That
is where the insert chain goes: `processor::Processor` is the trait built-in
effects and hosted VST3/CLAP plugins will implement.

## Deliberately simple in milestone 1

| Area | Now | Later |
| --- | --- | --- |
| Resampling | Linear interpolation on import | `rubato` (windowed sinc) |
| File loading | Whole file decoded into memory | Disk thread streaming ahead of the playhead |
| Engine updates | JSON snapshot per edit | `yrs` replica following the document |
| Tempo | One tempo for the song (the engine already handles tempo maps) | Tempo changes in the UI |
| Asset location | Local file path in `storageKey` | Object storage key + local cache |
| Project files | JSON snapshot (no edit history) | Yjs updates, with history |
