# Architecture notes

The full design is in the Collab DAW architecture doc (shared separately).
This file records how milestones 1 to 7 implement it and what is
deliberately deferred. Plugin hosting (milestone 5) has its own page:
[plugins.md](plugins.md), and deploying the backend has
[deployment.md](deployment.md).

## Native, not browser

Browsers cannot load VST3 or CLAP plugins, so the app is a Tauri 2 desktop
app for Mac and Windows: a React + TypeScript UI in the system webview, and a
Rust core in the same process that owns the audio device.

## The project is a Yjs document

`apps/desktop/src/project/doc.ts` holds the whole song in one `Y.Doc`:

```
meta: Y.Map            name, ticksPerQuarter (960), schemaVersion
tempoMap: Y.Array      { tick, bpm, timeSig }
tracks: Y.Map<id, Y.Map>   name, kind (audio | instrument | bus), color, order,
                           volumeDb, pan, mute, solo, output (bus id | null),
                           clips: Y.Map<id, Y.Map>
                             startTick, lengthTicks, offsetTicks, gainDb,
                             source: Y.Map { kind: "audio", assetId }
                                   | Y.Map { kind: "midi", notes: Y.Map<id, Y.Map
                                       { pitch, startTick, lengthTicks, velocity }> }
                           sends: Y.Map<id, Y.Map { target, levelDb, preFader }>
                           inserts: Y.Map<id, Y.Map { order, kind, bypass,
                                                      params: Y.Map<paramId, number> }>
                           instrument?: Y.Map { kind: "synth" | "plugin", params: Y.Map,
                                                plugin?, stateKey? }
                           freeze?: Y.Map { assetId, throughInsert, hash }
assets: Y.Map<sha256, Asset>   name, sha256, durationSamples, sampleRate,
                               channels, storageKey ("assets/<sha256>"),
                               peaksKey? ("peaks/<sha256 of the peaks file>")
master: Y.Map              volumeDb
masterInserts: Y.Map<id, Y.Map>  same shape as a track's inserts
versions: Y.Map<id, Version>     name, createdAt, author, project (JSON string)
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
- Inserts of kind `"plugin"` carry `plugin: { format, id, name, vendor }`
  and `stateKey: "state/<sha256>"`; schema 4 (milestone 5) added these and
  `freeze`, all optional. See [plugins.md](plugins.md).
- `schemaVersion` 2 made `storageKey` a storage key instead of a local path.
  `migrateJSON` upgrades schema 1 files on open and remembers the old paths
  once, to copy those files into the asset cache.

## Mixer, MIDI and versions (milestone 4)

- **Nested maps all the way down.** Notes, sends, inserts and each effect's
  parameters are their own `Y.Map` entries, so two people adding notes to
  one clip, or turning different knobs of one reverb, both win. New tracks
  get their `sends` and `inserts` maps up front; tracks from schema 2 get
  them on first use (two people doing that to the same old track at the
  same instant could lose one of the two first edits; rare and recoverable).
  The master's inserts are a top-level map for the same reason.
- **Inserts are ordered by a fractional `order` key** like tracks, not by an
  array, so concurrent reorders don't duplicate or drop slots. The doc's
  sketch had a separate top-level `plugins` map; keeping slots inside their
  track means deleting a track takes its effects with it.
- **Device definitions are shared.** `crates/daw-model/devices.json` lists
  every built-in effect and instrument with parameter ids, ranges and
  defaults. The UI imports it for its controls; the engine resolves stored
  parameters against it (missing means default, out of range is clamped,
  unknown kinds pass audio through), so a project from a newer version still
  plays.
- **Render graph.** `Arrangement::compile` orders tracks so sources run
  first, then buses in dependency order. An edge that would loop (two people
  routing buses into each other at once) is dropped and that bus goes to the
  master; the UI only offers routes that don't loop. Per block: each track
  renders clips or its synth, runs its inserts in place, feeds pre-fader
  sends, applies fader and pan, feeds post-fader sends and its output.
  Then the master chain and fader.
- **State survives recompiles.** Every edit compiles a fresh arrangement
  with fresh effect and synth instances. When it reaches the audio thread,
  `adopt_state` swaps the running instances (by insert id and track id) into
  it, pointer swaps only, and applies the new parameters. Reverb tails and
  held notes carry through fader moves and note edits.
- **Synth notes end themselves.** Each clip note carries its end frame, so a
  new arrangement can never leave a note hanging. Live notes wait for their
  note-off. Stop and seek release clip notes; live notes keep sounding.
- **Live MIDI** (midir, or the on-screen and computer keyboard) goes over the
  command queue to the target track's synth, and plays while stopped. While
  recording, the audio thread stamps each event with the transport frame and
  hands it back on a queue; `midi::midi_take` moves events earlier by the
  output latency and pairs note-ons with note-offs into a clip.
- **Meters.** Each arrangement has one atomic peak per track and the master;
  the transport event carries them about 30 times a second.
- **Versions are JSON snapshots in the document**, not Yjs snapshots. Yjs
  snapshots need garbage collection off on every client and the server,
  which grows every document forever; a JSON copy costs about the size of
  the project per version (audio is never in it), syncs and saves like
  everything else, and is easy to restore from. Restore rewrites tempo,
  tracks and master in one undoable transaction, keeps ids so selections
  survive, only ever adds assets, and saves the current state as a version
  first. Versions are not in the undo scope.

## Collaboration (milestone 2)

```
 desktop app A                    server/                      desktop app B
 Y.Doc ── HocuspocusProvider ──▶  Hocuspocus  ◀── provider ──  Y.Doc
   │        (updates, awareness)   │ Postgres (milestone 6)       │
   ▼                               │                              ▼
 daw-assets cache ── PUT ──▶  /projects/<id>/assets/<sha256> ──▶  daw-assets cache
                              (disk, or presigned R2/S3)
```

- **Sync.** `src/collab/session.ts` attaches a `HocuspocusProvider` to the
  same `Y.Doc` the UI edits. Nothing in the edit functions or the engine path
  changed: the UI re-renders from snapshots and sends each one to the engine
  whoever made the edit. A `y-indexeddb` copy per project keeps offline
  edits, which merge on reconnect.
- **Sharing and joining.** Share connects the open document to a new
  project (milestone 6: a row in Supabase; before, a random id). Opening a
  shared project starts from an *empty* document and only fills in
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
  See `server/README.md` for configuration.

## Accounts and access (milestone 6)

```
 desktop app ── supabase-js ──▶ Supabase Auth + PostgREST (RLS, functions)
     │                                   │ projects, members, invites
     │ access token                      ▼
     └──── wss + HTTPS ──▶ sync server ──▶ Postgres (memberships, documents,
                               │              asset index) as collab_sync
                               └──▶ R2/S3 (presigned URLs)
```

- **Sign-in.** Supabase Auth with an emailed 6-digit code
  (`signInWithOtp` + `verifyOtp`), typed into the app, so no password ever
  passes through the webview and no deep link is needed yet. The first
  sign-in creates the account and a `profiles` row. The session is stored
  per Supabase URL and refreshes itself (`src/account/api.ts`).
- **Schema** (`supabase/migrations`): `projects` (owner), `project_members`
  (owner, editor, viewer), `project_invites` (only a SHA-256 of each code is
  stored; codes expire within 30 days, can be limited to N uses and
  revoked), `documents` + `document_updates`, and `project_assets`. Clients
  read through row-level security and change things only through
  security-definer functions (`create_project`, `create_invite`,
  `accept_invite`, `set_member_role`, `remove_member`, `transfer_project`,
  `list_members`, `list_my_projects`) that check the caller's role.
  Clients can't read documents at all. The architecture doc's
  commenter/listener roles collapse into one `viewer` for now; viewers
  can comment and chat (milestone 11).
- **The sync server** verifies each connection's access token against the
  project's JWKS (or legacy HS256 secret) and looks up the role. Viewers
  get a read-only Hocuspocus connection: their updates are dropped, their
  presence still relayed. Every 15 s it re-reads memberships for open
  documents; a removed member's socket is closed (the reconnect is
  refused) and someone whose role changed reconnects with the new scope.
  The server connects as `collab_sync`, which can read memberships and
  write documents and the asset index, nothing else.
- **View only in the app.** `session.ts` learns the scope from the server
  and marks the document read-only (`setDocReadOnly` in `project/doc.ts`):
  a person's edits throw `ReadOnlyError`, shown as a message, and
  background writes are skipped, so a viewer's screen never diverges.
- **Documents in Postgres.** `PgDocStore` appends a Yjs update (the diff
  against the state vector it stored last) on each debounced store and
  folds the log into `documents.snapshot` every 100 updates.
- **Assets per project.** Routes moved under `/projects/<id>/`. A project
  reads a blob only if it's in `project_assets`, which happens when one of
  its editors uploads the bytes: to disk through the server (hash-checked),
  or to a per-project staging key in R2/S3 with a signed SHA-256 checksum,
  which the server checks and moves to `assets/<sha256>` on `complete`.
  Blobs are still stored once; a hash alone never grants access.
  Downloads are 302s to 10-minute presigned URLs.

## Recording and media (milestone 3)

```
 input callback ──push──▶ ring (rtrb) ──drain──▶ recorder thread ──▶ take.raw
   (cpal / test tone)       counts captured_frames        (keeps 1 s history)
 output callback ─▶ Renderer: count-in, metronome, marks the take's start:
                    (timeline frame S, captured_frames c) on the same block
 stop ─▶ plan_take: latency + grid alignment ─▶ 24-bit FLAC ─▶ asset cache
      ─▶ UI adds asset + clip (one undo step) ─▶ uploaded like any asset
```

- **Arming is per person.** Which tracks *my* input records onto is not
  song data, so it lives in awareness (`recording: { armed, active,
  startTick }`) rather than the document. Collaborators see who armed a
  track and a live red region while they record. Two people recording at
  once each make their own clips, so there is nothing to merge.
- **Real-time safety.** The input callback only copies whole frames into a
  ring and bumps atomics; the recorder thread does all file I/O. The
  renderer reads the input frame counter once per callback.
- **Latency compensation.** The renderer notes the timeline frame `S` and
  the input frame count `c` on the block where recording starts. The input
  frame that belongs at `S` is `c + output latency + input latency +
  manual offset` (latencies from cpal's stream timestamps; the offset
  covers converter delay drivers don't report). The take is then trimmed
  to start exactly on its first whole tick. `crates/daw-engine/tests/
  record_take.rs` records the metronome through a simulated loopback cable
  with 1000 frames of latency and checks every click lands on its beat.
- **Count-in and metronome** are engine features: the renderer synthesises
  the clicks from the tempo map's beat grid, and during a count-in clicks
  while the playhead waits.
- **Input rate.** The input opens at the output's sample rate so recorded
  frames and played frames are the same clock rate. Inputs that can't run
  at that rate are refused with a clear message (resampling later).
- **Files.** Takes are 24-bit FLAC (`flacenc`, pure Rust), rounded up to
  whole FLAC blocks of silence because Symphonia rejects the short last
  block; the clip's length decides what plays. Then they enter the asset
  cache and travel exactly like imported audio.
- **Peaks.** Waveforms are computed from the native-rate audio, so every
  machine gets identical bytes, and stored as a compact file (two bytes per
  256 frames) in the same content-addressed storage as audio, named by
  their own hash. The asset's `peaksKey` points at it. Clients upload peaks
  before audio and fetch them before audio, so a new take draws for
  collaborators within a moment. Assets from milestone 2 get a `peaksKey`
  from the first machine that has their audio (a background edit, not on
  anyone's undo stack). No server change was needed.
- **Test tone.** A built-in input that beeps twice a second, for trying
  recording without hardware and for headless tests.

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

Each track renders into its own scratch buffer, runs its insert chain in
place, then fader and pan. `processor::Processor` is the trait the built-in
effects (`dsp/`) implement, and so does `plugins::PluginFx`, which hands the
block to a hosted plugin's process through shared memory. Instrument
plugins get the track's notes as events with sample offsets, and every
plugin gets the transport (tempo, bar, beat, playing).

## Live jamming (milestone 7)

```
 Ana's app                                                   Ben's app
 input ─▶ FrameRing ─┐                                 ┌─▶ PlayoutRing ─▶ output
 live track ─▶ FrameRing ─┤  daw-jam: Opus, 10 ms packets  │   (by device frame)
                     └──▶ WebRTC data channel (P2P) ──▶┘
          sync server: introductions, offers/answers, roles, TURN credentials
```

- **Monitor yourself, hear others delayed.** Nothing about your own sound
  changes. Everyone else is laid into a playout ring at the device frame
  where they should be heard: *tight* (the worst recent packet lateness
  plus output latency and an 8 ms margin; for LAN or same-city players) or
  *one bar behind* (a whole number of bars at the song's tempo, normally
  one, so a part played in bar 4 lands on bar 5; works at any distance).
- **What's sent.** The track you're playing live (the MIDI target, after
  its inserts and fader) and, if you choose, your audio input. Each is its
  own stream of 10 ms Opus packets (CELT low-delay, 128 kbit/s stereo),
  stamped with when it was heard: the live track when it reached your
  speakers, the input when you played it. Silence isn't sent.
- **Clocks.** Every machine has a jam clock (microseconds since start).
  Ping/pong on a reliable control channel gives each pair of players their
  offset (the fastest of the last 16 round trips wins). The audio and input
  callbacks publish `(frame, time)` pairs; the earliest per two-second
  window maps frames to times and follows clock drift. Senders subtract
  Opus's 2.5 ms look-ahead. A test with two real WebRTC peers in one
  process measures every burst arriving within 0.1 ms of its target.
- **Transport.** Play while jamming starts everyone together: the player
  who pressed it picks a moment 150 ms plus the slowest round trip ahead,
  and each engine starts at the exact device frame where that moment
  reaches its speakers (`Command::PlayAt`). Stop stops everyone. Seeks and
  tempo stay per person and through the document as before.
- **Transport underneath.** WebRTC data channels via the `webrtc` crate
  (0.21): audio on an unordered channel with no retransmits (a late packet
  is useless), control on a reliable one. No trickle ICE: one offer and one
  answer through the server. Whoever joins offers to everyone already
  there, so offers never cross. A full mesh, fine for a handful of players.
- **Roles.** Signaling rides on the project socket, so only members jam,
  and the server attaches `canPlay` (owner or editor) to every introduction
  and relayed signal. Viewers join as listeners: their app sends nothing and
  everyone else drops audio from them anyway.
- **Real-time safety.** The audio thread only touches atomics: the taps and
  the playout ring are fixed arrays of `AtomicU32`, and the playout ring is
  read-and-cleared as it plays. Encoding, decoding and networking run on
  the jam session's own threads.
- **Recording during a jam** is unchanged: each player records their own
  input at full quality and takes reach everyone through the project.

## Export (milestone 8)

- `daw_engine::export` renders offline the way frozen renders do: a fresh
  `Engine` and a fresh `PluginManager` in offline mode (plugins process every
  block, however long it takes), never the engine that's playing.
- A range is ticks; the render seeks to its start and stops at its end, or,
  for the whole song, keeps going after the last clip until the output has
  been below -90 dBFS for half a second (at most 15 s).
- A stem is the project with every other source track removed and every bus
  kept, so sends and group buses are in it. The mix is always rendered first,
  and stems are padded to its length.
- After rendering: resampling with `rubato` (FFT, windowed sinc), peak
  normalizing, loudness per BS.1770-4 (K-weighting designed per rate, 400 ms
  blocks, absolute and relative gates), TPDF dither at 16 bits, and WAV or
  FLAC writing.
- A bounce is a 24-bit FLAC at the device rate put into the asset cache, so it
  syncs like a take.

## Automation (milestone 9)

- Points are stored flat per owner: each track's `automation` Y.Map and the
  top-level `masterAutomation` map hold `pointId -> {lane, tick, value}`.
  Flat points merge cleanly when two people draw in the same lane at once.
  Lane keys: `volume` (dB), `pan` (-1..1), `send/<sendId>`,
  `insert/<insertId>/<param>`, `instrument/<param>` (plugins: the plugin's
  parameter id). Deleting a send or insert deletes its lanes. Schema 5.
- Values are interpolated linearly and held at both ends; a volume lane at
  -60 dB or below is silence. Points with the same tick form a step.
- The engine compiles lanes to frames with the tempo map. Gains (track
  volume and pan, sends, master) are ramped per sample; built-in effect and
  synth parameters are set once per block; plugin parameters go over shared
  memory as timestamped `ParamValue` events (layout version 2), which the
  host turns into CLAP param events or VST3 `IParameterChanges` points.
- Writing happens in the UI: while playing with W on, each control change
  erases the lane between the previous write and now and adds one point
  (at most one per 1/16 beat). It is ordinary document editing, so it syncs
  and undoes like anything else.
- Freezing keeps the track's insert and instrument lanes (the render must
  include them) and drops gain lanes, which still apply live. The freeze hash
  includes those lanes.

## Markers and loop range (milestone 10)

- Schema 6. Markers are a top-level `markers` Y.Map (`id -> {tick, name}`,
  each a nested Y.Map so a rename and a move by two people both land). The
  loop range is a top-level `loop` Y.Map with `startTick` and `endTick`;
  two people can race it into an empty range, which every reader treats as
  no range. Both are part of undo and of versions.
- Whether playback loops is per person, like arming: `Engine::set_looping`.
  The engine converts the project's range to frames with the tempo map on
  every project update and sends `Command::SetLoop` when it changes.
- The renderer splits the block at the loop end and jumps back, releasing
  sequenced notes, only when the playhead is before the end (so playing on
  from past it works). It ignores the loop while recording and in a jam.

## Comments and chat (milestone 11)

- Top-level `comments` (`id -> Y.Map {tick, trackId, author, text,
  createdAt, resolved, editedAt?, replies: Y.Map}`) and `chat`
  (`id -> {author, text, createdAt}`) maps in the project document. They
  aren't the song: not in `ProjectJSON`, undo or versions, and a
  transaction that only touches them doesn't rebuild the snapshot or the
  engine's copy (`onlyNotesChanged`). Project files carry them as `notes`.
- Every change is a small message (`NoteOp`), applied by one function
  (`noteOps.ts`, the same file in the app and the server). Owners and
  editors apply it to their own document. A viewer's connection is
  read-only, so their app sends it as a Hocuspocus stateless message and
  the server applies it with the author taken from the connection's
  account, never from the message.
- Authors are `{id, name, color}`: the account's user id when signed in,
  otherwise a per-machine id. Only an author can edit or delete their
  comment, reply or message; anyone can resolve a comment.

## Tempo changes and time-stretching (milestone 12)

- The tempo map was always a list of points (`tick`, `bpm`, `timeSig`); the
  UI now edits it: changes sit on bar lines (the metronome counts downbeats
  from each change), and bar numbers follow time signature changes
  (`TempoMap.meters` / `barAt` / `barStart`). Edits replace the whole array,
  so two people changing tempo at once can both land; the map keeps one
  point per tick.
- Audio clips that don't follow the tempo keep their speed: a tempo edit
  keeps each such clip's start tick and recomputes its length and offset in
  ticks from its duration in seconds, in the same transaction.
- `Clip.stretch = { bpm }` (schema 7) makes a clip follow the tempo: a clip
  tick is a source tick at `bpm`, so the source position is linear in ticks.
  The engine compiles a piecewise linear map from timeline frames to source
  frames (one piece per tempo segment) and plays the clip through a
  `daw_stretch::Stretcher` (Signalsmith Stretch, vendored with a small C
  shim, built with `cc`, no bindgen). It streams in the audio thread with
  buffers allocated up front; whenever the output isn't where it left off
  (a seek, a loop, the first block) it seeks and runs through its output
  latency so the next frame is exactly on the map. Running stretchers move
  into each new arrangement (`adopt_state`) by clip id.

## Deliberately simple so far

| Area | Now | Later |
| --- | --- | --- |
| Resampling | Linear interpolation on import (export uses `rubato`) | `rubato` on import too |
| File loading | Whole file decoded into memory | Disk thread streaming ahead of the playhead |
| Engine updates | JSON snapshot per edit, local or remote | `yrs` replica following the document |
| Tempo | Tempo and time signature changes on bar lines; steps, no ramps; the lanes' background grid assumes one time signature | Tempo ramps, changes mid-bar, tap tempo, tempo detection for imports |
| Time-stretching | Per clip, live in the audio thread (a stretcher per playing clip); the source tempo is set by hand | Pre-rendered stretches for heavy sessions, warp markers, beat detection |
| Asset cache | Grows without limit | LRU with a size cap, open projects pinned |
| Input monitoring | None (monitor through your interface) | Software monitoring through the track's inserts |
| Input sample rate | Must match the output's | Resample input, or choose one device rate for both |
| Loop and punch ranges | Loop playback; recording plays through the loop; punch in/out by hand | Loop recording with takes, punch range, crossfade at the loop point |
| Large takes | Raw take read back once to encode | Encode while recording |
| Sign-in | Emailed code | Google and Apple through the system browser and `collabdaw://auth` |
| Roles | Owner, editor, viewer (viewers can comment and chat) | Per-track permissions |
| Comments and chat | Plain text; no mentions or notifications outside the app; no limit on how much is kept; no rate limit on viewers' messages | @mentions with email, attachments, a cap on history |
| Sync server | One instance; tokens checked at connect, memberships every 15 s | Redis extension for several instances |
| Storage | No quotas; unreferenced blobs kept | Quotas per project, cleanup after 30 days |
| Shared transport | Everyone plays independently, except in a jam (play and stop are shared) | Optional follow mode outside jams |
| Jam network | Full mesh, no trickle ICE, fixed 128 kbit/s | SFU for bigger groups, trickle ICE, bitrate adaptation |
| Jam resampling | Linear, per 10 ms packet (monitoring only) | Windowed sinc |
| Jam sources | The live instrument track and the raw input | Input through the armed track's inserts (needs software monitoring) |
| Project files | JSON snapshot (no edit history) | Yjs updates, with history |
| Plugin delay compensation | None: plugins report latency, it isn't compensated yet | Computed per path |
| Plugin I/O | Stereo in, stereo out; no sidechain | Sidechain and multi-out instruments |
| Frozen renders | Whole track from the start, re-rendered after each change; buses can't freeze; machines with the plugins download them too | Partial re-renders, frozen buses, fetch only when needed |
| Linux plugin editors | CLAP only (VST3 needs `IRunLoop`) | VST3 run loop |
| MIDI | Notes only (no CC, pitch bend or sustain pedal); notes held across the playhead start aren't chased | CC lanes, chase |
| Automation | Linear segments; plugin params per block; plugin editor gestures don't write; no touch/latch modes | Curves, sample-accurate plugin params, touch and latch |
| Versions | Full JSON copy each; restore replaces | Diff preview, compaction |
| Export | Whole song, bars or the loop range; renders from the range start (notes held into it and earlier reverb tails aren't heard); stereo only; no MP3 | Mono/multichannel, MP3/AAC, loudness-target normalizing |
| Instruments | One built-in synth, or a CLAP/VST3 instrument | Multi-timbral instruments |
