# Collab DAW

A desktop digital audio workstation built for real-time collaboration: several
people arranging, recording and mixing the same song at once, with every
machine rendering the audio itself.

**Status: milestone 12.** A timeline that imports, records, arranges and plays
audio and MIDI, a mixer with buses, sends, built-in effects and hosted
CLAP/VST3 plugins, and named versions, all of which several people can edit
live. People sign in, own their projects and invite others to edit or just
listen, and can jam together in real time, export the song as a mix or stems, automate
volume, pan, sends and any effect, synth or plugin parameter, mark
sections and loop them, talk it over in comments on the timeline and a
project chat, and change tempo and time signature mid-song with audio that
stretches to follow. See [docs/architecture.md](docs/architecture.md),
[docs/plugins.md](docs/plugins.md) and [docs/deployment.md](docs/deployment.md).
Installers for macOS and Windows are built by the Release workflow; see
[docs/releasing.md](docs/releasing.md).

## What works

- Import WAV, AIFF, FLAC, MP3, AAC/M4A, Ogg Vorbis and CAF, from the Import
  button or by dropping files on the window (onto a track to place them there).
- Arrange: drag clips along the timeline and between tracks, trim either edge,
  split at the playhead (`S`), duplicate (`Ctrl/Cmd+D`), delete (`Del`).
  Snap to the musical grid (hold `Alt` to bypass).
- Per-track volume, pan, mute and solo; master peak meter.
- Transport: play/pause (`Space`), click the ruler or a lane to seek,
  return to start (`Home`), follow playhead, tempo, zoom (`+`/`-`).
- Undo/redo (`Ctrl/Cmd+Z`, `Ctrl/Cmd+Shift+Z`), per user.
- Save and open projects (`.cdaw`, JSON). Audio is referenced by SHA-256 and
  file path, not copied; missing or changed files are flagged on open.
- With no audio device the engine runs silently on a clock, so the app still
  works in CI and headless environments.

### Recording

- **Input** (next to the record button) picks the audio input and shows its
  level. *Test tone (built in)* records a beeping tone without any hardware.
- **R** on a track arms it; pick which input channel it records (or a stereo
  pair). Several armed tracks record at once. Recording with nothing armed
  makes a new track.
- Record with the ● button or `R`: from a stopped transport it counts in (0,
  1 or 2 bars of clicks), then records from the playhead. While playing it
  punches in at once; ● again punches out and keeps playing, `Space` stops.
- Takes are lined up with what you heard: the latency the devices report is
  compensated automatically, plus an extra offset you can set for converter
  delay that drivers don't report. Takes start on the grid exactly.
- Metronome (♩) during playback and recording, with its own volume.
- Takes are saved as 24-bit FLAC in the asset cache and become clips, one
  undo step per take. In a shared project they upload like imported audio.
- Waveforms are small `peaks` files stored next to the audio. Collaborators
  fetch them first, so a new take draws everywhere before its audio arrives.
- Collaborators see which tracks you armed, and a live red region while you
  record.

### Mixer

- The **Mixer** tab (bottom panel) has a strip per track and the master:
  effects, sends, pan, fader with a level meter, mute/solo and output.
- **+ Bus** adds a bus. Route a track's output to it (group drums), or add a
  **send** to it (shared reverb). Sends are post-fader unless **Pre** is on.
  The output and send menus only offer buses that wouldn't make a loop.
- Built-in effects in any track's, bus's or the master's chain: **EQ**
  (low shelf, mid peak, high shelf), **Compressor**, **Reverb**, **Delay**.
  Click an effect to edit it; ⏻ bypasses it; ↑ ↓ reorder.
- Effects keep ringing through edits: changing a knob or a fader mid-playback
  never cuts a reverb tail.

### MIDI

- **+ Instrument** adds a track playing the built-in synth (saw, square,
  triangle or sine; ADSR; resonant filter with envelope). Click
  **Basic synth** on its mixer strip to shape the sound.
- Double-click an instrument lane to add a one-bar MIDI clip, double-click a
  clip to open the **Piano roll**: click to add a note (drag for length), drag
  to move, drag the right edge to resize, double-click or `Del` to remove,
  drag bars in the velocity lane. Click the keys to hear them.
- MIDI clips move, trim, split and duplicate like audio clips.
- Live playing: pick a **MIDI input** in the Input popover, or turn on
  **⌨ Keys** to play with the computer keyboard (`A`–`K` white keys,
  `W E T Y U` black keys, `Z`/`X` octave). Notes play the armed instrument
  track, else the focused one.
- Arm an instrument track (or just focus one) and record: what you play
  becomes a MIDI clip, latency-compensated like audio takes. Audio and MIDI
  tracks can record in the same take.

### Plugins

- CLAP and VST3 effects go in any effect slot (**+ Effect → Plugins**), and
  instrument plugins replace the synth on an instrument track (the menu
  under the instrument button). Plugins in the standard folders are found
  at start-up; **Rescan plugins** is at the bottom of every effect menu.
- Click a plugin to see its parameters, and **Open plugin window** for its
  own editor. What you change there (knobs, presets, anything it saves)
  goes into the project for everyone.
- Each plugin runs in its own process: if one crashes, its slot says so,
  the rest keeps playing, and **Reload** brings it back as it was.
- Collaborators without a plugin hear a **frozen render** of the track
  instead (❄ on the strip). In a shared project, someone who has the
  plugins keeps those renders up to date by themselves; **Freeze now** does
  it on demand.

### Versions

- The **Versions** tab saves the project under a name ("before vocals").
  Everyone in a shared project sees the list.
- **Restore** puts tracks, clips, notes, tempo and mixer back the way the
  version had them. The current state is saved as a version first, and the
  restore is one undo step. **Open copy** opens a version as a separate local
  project.
- Versions are stored in the project itself, so they're also in `.cdaw` files.

### Collaboration

- **Share** asks you to sign in (an emailed 6-digit code, no password; the
  first sign-in creates your account), then puts the open project in your
  account and on the sync server. Your shared projects are listed under
  **Share** to open again on any machine.
- **Invites.** The owner creates an invite code that lets people join as
  **Can edit** or **Can view**. Codes expire after 7 days and can be
  revoked. The owner can change anyone's role or remove them, and it takes
  effect within seconds, even for people who are connected. Others can
  leave a project.
- **View only**: viewers hear and see everything live, with presence, but
  the app and the server refuse their edits. They can still comment and
  chat.
- Every edit (tracks, clips, notes, mixer, effect knobs, versions, tempo,
  names) shows up for everyone live. Edits to different things never conflict; the same fader moved by
  two people ends wherever the last move left it.
- Presence: avatars in the toolbar, and each person's pointer, selected clip
  and playhead drawn in their color on everyone's timeline.
- Audio follows the project. Imported files are copied into a local cache
  under their SHA-256 and uploaded in the background; collaborators download
  them on demand and the clip says "waiting for audio" until they arrive.
  Every transfer is hash-checked.
- Undo is per person: it reverts your own edits, not other people's.
- Offline edits are kept locally and merge when the connection returns.

### Live jamming

- **Jam** in the toolbar (in a shared project) starts or joins the
  project's jam. Everyone hears themselves straight away and the others a
  little later: **Tight** (as little as the network allows, for players on
  one network or in one city) or **One bar behind** (exactly a bar late, in
  time with the song, from anywhere).
- Others hear the instrument track you're playing live (MIDI keyboard or
  Keys), and your audio input if you turn on *Send my audio input*.
- While jamming, play and stop start and stop everyone together, lined up
  to the millisecond.
- The panel shows each player's connection, round trip and how far behind
  you hear them, with a light that flickers as their audio arrives.
- Viewers can join to listen but not play. Audio goes peer to peer
  (WebRTC, Opus); a TURN relay can be configured for strict networks.
- Recording works as usual during a jam: your take is your own
  full-quality input, and it reaches everyone through the project.

### Export

- **Export** (next to Save) writes the song to audio files: the **mix**,
  **stems** (one file per track, each exactly as long as the mix so they line
  up anywhere), or both. Stems include the track's sends and group buses, and
  the master's effects unless you untick them.
- The whole song with its reverb and delay tails (rendering stops once the
  audio dies away), or a range of bars.
- WAV (16-bit dithered, 24-bit or 32-bit float) or FLAC (16 or 24-bit), at the
  device's rate or resampled to 44.1, 48, 88.2 or 96 kHz.
- Optional peak normalizing of the mix to -1 dBFS (stems get the same gain).
  Each file's loudness (LUFS, ITU-R BS.1770) and peak are shown afterwards,
  with a warning if it clipped.
- Rendering is offline and faster than real time, with fresh copies of every
  plugin, so playback carries on. Clips still downloading and plugins not
  installed on this machine are listed as warnings (frozen renders stand in
  where there are any).
- **Bounce to track** renders the mix (or the bars) onto a new muted track. In a
  shared project it uploads like any audio, so everyone gets the same
  reference mix, including collaborators without your plugins.

### Tempo changes and time-stretching

- The strip under the markers shows the tempo and time signature. Double-click
  it to add a change at a bar; click a change to set its BPM and time
  signature or remove it; drag it to another bar. The BPM box in the toolbar
  edits the tempo where the playhead is. Bars, the metronome and count-in
  follow the changes.
- Audio plays at its own speed by default: when the tempo changes, the clip
  stays where it starts and gets longer or shorter on the timeline.
- Select an audio clip and turn on **⇿ Follow tempo** to have it stretch with
  the tempo instead, keeping its pitch (Signalsmith Stretch). The clip
  assumes it was played at the tempo where it starts; change **at … BPM**
  if it was played at another (say, a 90 BPM loop in a 120 BPM song).
  Stretching happens live while playing and in exports, frozen tracks and
  bounces.

### Comments and chat

- **C** (or **+ Comment**) starts a comment at the playhead, on the selected
  track or the whole song. Comments show as pins in the author's color on
  the track (or above the ruler for the whole song); click one to open it
  in the **Comments** tab, where anyone can reply and resolve, and authors
  can edit or delete their own. Resolved comments are hidden unless you ask.
- **Chat** is one conversation per project, with an unread count on its
  tab. Unsend removes your own message for everyone.
- Both are saved with the project (in the shared document, or in the
  `.cdaw` file), but they aren't part of undo or versions.
- Viewers can comment and chat too: their connection can't write the
  document, so the app sends these edits to the sync server, which checks
  them and applies them under the viewer's account.

### Markers and looping

- **M** (or **+ Marker**) adds a marker at the playhead. Markers sit in the
  strip above the ruler: click one to jump there, drag it to move it,
  double-click to rename or delete it. **,** and **.** jump to the previous
  and next marker.
- Drag in that strip to set the loop range; drag the range to move it, or an
  edge to resize it, and double-click it to remove it. Double-clicking an
  empty spot loops the section between the markers around it (or that bar).
- **L** or the ⟳ button turns looping on. The markers and the range are part
  of the project, so everyone sees them, but whether playback loops is
  each person's own choice. Looping pauses while recording (takes play
  straight through) and in a jam.
- Export can render just the loop range.

### Automation

- **A** on a track header (or **A master** under the tracks) opens automation
  lanes under it. Pick what a lane controls: volume, pan, a send level, or any
  parameter of an insert effect, the built-in synth, or a CLAP/VST3 plugin.
  **+** adds another lane.
- Click a lane to add a point and drag to place it, drag points to move them,
  double-click to delete. Values between points are interpolated linearly and
  held before the first and after the last point. **Clear** empties a lane.
- **W** (write) records while playing: move the matching fader, knob or slider
  in the track header, mixer or device editor and its movements replace
  what was in the lane. Without W, an automated control shows the lane's value
  (purple) and moving it does nothing while there are points.
- Volume, pan, send and master levels follow the lanes sample by sample;
  effect and synth parameters update every audio block, plugins
  get timestamped parameter changes. Automation is part of the project, so
  everyone hears and edits the same moves, and exports and frozen tracks
  include it.

## Layout

```
crates/daw-model     Project document types (mirror of the Yjs doc), tempo map
crates/daw-engine    Real-time audio engine: decode, compile, render, cpal output,
                     input, recorder thread, take alignment and FLAC encoding
crates/daw-assets    Local content-addressed asset cache, upload/download client
crates/daw-plugin-ipc   Talking to plugin host processes; plugin scanning
crates/daw-plugin-host  The plugin host binary (CLAP, and VST3 through a C++ shim)
crates/daw-test-plugin  A tiny CLAP plugin the tests host
crates/daw-jam       Live jamming: WebRTC peers, Opus, clock sync, playout timing
crates/daw-stretch   Pitch-preserving time-stretching (vendored Signalsmith Stretch, MIT)
apps/desktop         Tauri 2 app: React + TypeScript UI, Yjs document
  src/project        Yjs document, edit operations, undo, tempo map (TS)
  src/collab         Sync session, presence, asset sync
  src/engine         Bridge to the Rust side (Tauri commands and events)
  src/ui             Timeline, track headers, toolbar
  src-tauri          Tauri shell and commands wiring the UI to the engine
  src/account        Sign-in, projects, members and invites (Supabase)
server               Sync server: Hocuspocus (Yjs) relay, access checks, Postgres
                     document storage, asset storage (disk or S3/R2) (Node)
supabase             Database schema and row-level security, local Supabase config
```

## Develop

Prerequisites: Rust (stable), Node 20+, and the
[Tauri prerequisites](https://v2.tauri.app/start/prerequisites/) for your OS
(Xcode command line tools on macOS, WebView2 + MSVC build tools on Windows;
`libwebkit2gtk-4.1-dev` and `libasound2-dev` on Linux), plus CMake, which
builds the bundled Opus codec for jamming.

```sh
cd apps/desktop
npm install
npm run tauri dev        # run the app with hot reload
npm run tauri build      # build an installer for this OS
```

To collaborate locally, run Supabase (needs Docker and the
[Supabase CLI](https://supabase.com/docs/guides/local-development)) and the
sync server (see [server/README.md](server/README.md)):

```sh
supabase start           # accounts and database; sign-in emails at http://127.0.0.1:54324
cd server
npm install
cp .env.example .env
npm run dev              # ws://localhost:1234
```

The app uses these local services by default. For a real deployment, see
[docs/deployment.md](docs/deployment.md).

Two copies of the app on one machine need separate data folders, or the
second will find the first one's audio cache. On Linux:
`XDG_DATA_HOME=/tmp/second npm run tauri dev`.

VST3 support needs Steinberg's SDK (MIT): run `scripts/fetch-vst3-sdk.sh`
once. Without it the plugin host builds with CLAP only. See
[docs/plugins.md](docs/plugins.md) for packaging the host with the app.

Tests and checks:

```sh
cargo test --workspace                 # model, engine, plugin host (no audio device needed)
cargo clippy --workspace --all-targets -- -D warnings
cd apps/desktop && npm test && npm run typecheck
cd server && npm test && npm run typecheck   # needs `supabase start` (or `supabase db start`)
```

Play a file straight through the engine, without the UI:

```sh
cargo run -p daw-engine --example play -- path/to/file.wav
```

`npm run dev` alone serves the UI in a browser for layout work; audio import
and playback need the desktop app.
