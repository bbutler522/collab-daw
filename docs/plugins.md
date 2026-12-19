# Plugins (milestone 5)

Collab DAW hosts CLAP and VST3 effects and instruments. Each plugin runs in
its own `collab-daw-plugin-host` process, so a plugin that crashes or hangs
takes down only itself.

## Pieces

| Crate | What it does |
| --- | --- |
| `crates/daw-plugin-ipc` | The app side: spawning hosts, the control protocol, shared-memory audio, scanning and the scan cache |
| `crates/daw-plugin-host` | The host binary: loads one plugin (CLAP directly through `clap-sys`, VST3 through `vst3-shim/shim.cpp`), runs its audio thread and editor window |
| `crates/daw-test-plugin` | A tiny CLAP plugin (gain with crash/stall switches and an empty editor, and a sine synth) that the tests host. Not shipped |
| `crates/daw-engine/src/plugins.rs` | `PluginManager`: one host per plugin slot in the document, kept in step with it |
| `crates/daw-engine/src/freeze.rs` | Offline renders of a track through its plugins |
| `apps/desktop/src-tauri/src/plugins.rs` | Tauri commands: scanning, editors, state capture, freezing |
| `apps/desktop/src/engine/usePlugins.ts`, `collab/usePluginSync.ts` | The UI side: statuses, editor-to-document link, state and freeze sync |

## How audio gets to a plugin and back

- **Control**: newline-delimited JSON over the host's stdin and stdout
  (load, parameters, state, editor). The host moves its real stdout aside
  at start-up and points file descriptor 1 at stderr, so a plugin that
  prints can't corrupt the protocol.
- **Audio**: a shared-memory block (input, output, note events, transport)
  with request and response counters. The engine's audio thread fills the
  block, bumps `request` and posts a named semaphore (a named event on
  Windows), then spins until `response` matches. Hosted plugins share 70%
  of each audio callback; a plugin that isn't back by then is skipped for
  that block (its audio passes through untouched) and counted as late. The
  UI warns when a plugin keeps missing its deadline.
- The host's audio thread asks for real-time scheduling
  (`audio_thread_priority`: MMCSS on Windows, the time-constraint policy on
  macOS). In a Linux container that took the 99th percentile round trip
  from about 1 ms to about 0.15 ms; the median is about 40 µs. Measure on a
  real machine with
  `cargo test --release -p daw-plugin-host --test host round_trip -- --ignored --nocapture`.
- **Crashes**: when a host process exits, its slot turns "crashed", the
  track keeps playing without it, and Reload in the plugin panel starts a
  new host from the document's state.
- **Offline**: freezes use separate offline instances that wait for every
  block, so a render never skips anything and never disturbs playback.

## In the document (schema 4)

```
inserts / instrument: Y.Map {
  kind: "plugin",
  plugin: { format: "clap" | "vst3", id, name, vendor },
  params: Y.Map<paramId, number>,   // CLAP: plain values; VST3: normalized 0..1
  stateKey?: "state/<sha256>",      // the plugin's full saved state
  order, bypass                      // inserts only
}
track.freeze?: { assetId, throughInsert: insertId | null, hash }
```

- Plugins are matched by `format:id` (CLAP id, or the VST3 class id as 32
  hex digits), never by file path, so a project opens on any machine that
  has the same plugin installed anywhere.
- **Parameters** merge per parameter like the built-in effects. The engine
  sends document values to the plugin; when the plugin changes one itself
  (someone turned a knob in its window), the engine leaves that parameter
  to the plugin for half a second, and the UI writes the new value into
  the document.
- **State** covers what parameters don't (presets, loaded samples, modes).
  It is captured as a blob, stored by hash in the same storage as audio,
  and its key written to the slot: when a plugin's window closes, shortly
  after the plugin reports a change while its window is open, and once
  after a plugin is added. Collaborators' engines load a new state as soon
  as its blob lands in their cache, then apply the parameters on top.
- Only the person with the plugin's window open writes either of these,
  so two machines never trade a plugin's echo of what the other one set.
- Capturing state is an ordinary undoable edit: undo goes back to the
  previous state blob, and the engine loads it.

## Collaborators without a plugin: frozen renders

A machine that lacks a plugin (or where it failed or crashed) plays the
track's frozen render instead: the track rendered through its instrument
and its inserts up to the last plugin insert. Built-in inserts after that,
the fader, pan and sends still run live. Tracks that are completely
built-in never need one; buses can't be frozen (yet).

- `freezeHash` fingerprints everything the render depends on (clips, notes,
  instrument, the covered inserts with their parameters and state, tempo).
  A freeze whose hash no longer matches is stale.
- In a shared project, everyone announces in presence which of the
  project's plugins they lack. For each stale track, the person with the
  lowest client id among those who have all its plugins re-renders it,
  once the track has been unchanged for 5 seconds and their transport is
  stopped. The render is an ordinary asset, so it syncs like any audio,
  and the previous render's audio leaves the project.
- "Freeze now" in the plugin panel renders on demand (handy when working
  alone before sending the project to someone).

## Scanning

On start the app rescans the standard folders in the background (only new
or changed files are opened, each in its own short-lived host process, so a
plugin that crashes while scanning is just listed as a failure). "Rescan
plugins" is in every effect menu. Results are cached in the app's data
folder (`plugin-scan.json`).

| | CLAP | VST3 |
| --- | --- | --- |
| macOS | `~/Library/Audio/Plug-Ins/CLAP`, `/Library/Audio/Plug-Ins/CLAP` | `~/Library/Audio/Plug-Ins/VST3`, `/Library/Audio/Plug-Ins/VST3` |
| Windows | `%COMMONPROGRAMFILES%\CLAP`, `%LOCALAPPDATA%\Programs\Common\CLAP` | `%COMMONPROGRAMFILES%\VST3`, `%LOCALAPPDATA%\Programs\Common\VST3` |
| Linux | `~/.clap`, `/usr/lib/clap`, `/usr/local/lib/clap` | `~/.vst3`, `/usr/lib/vst3`, `/usr/local/lib/vst3` |

`CLAP_PATH` adds CLAP folders, and `COLLAB_DAW_PLUGIN_PATH` adds folders for
both formats.

## Building

- **CLAP** needs nothing extra.
- **VST3** needs Steinberg's SDK (MIT licensed since 3.8):
  `scripts/fetch-vst3-sdk.sh` clones it into `third_party/vst3sdk`
  (or set `VST3_SDK_DIR`). Without it the host builds with CLAP only and
  says so when asked to load a VST3. The C++ shim needs a C++17 compiler
  (Xcode on macOS, MSVC on Windows).
- **Packaging**: the app looks for `collab-daw-plugin-host` next to its own
  executable (`COLLAB_DAW_PLUGIN_HOST` overrides). `cargo build` puts both
  in `target/<profile>/`. For an installer, run
  `scripts/stage-plugin-host.sh` and bundle with
  `npx tauri build --config src-tauri/tauri.plugins.conf.json`, which adds
  the host as a Tauri sidecar.

## Tests

- `cargo test -p daw-plugin-host`: scanning, audio, parameters, state,
  notes, crashes and stalls against the test plugin; with a display (or
  `xvfb-run` on Linux), the editor window too.
- VST3: build the SDK's examples without VSTGUI (`cmake -G Ninja
  -DSMTG_ENABLE_VSTGUI_SUPPORT=OFF -DSMTG_ENABLE_VST3_HOSTING_EXAMPLES=OFF`, targets `adelay` and `mda-vst3`) and
  set `CDAW_TEST_VST3_DIR` to the `VST3/Release` folder. CI does this.
- `cargo test -p daw-engine --test plugins`: plugins in insert slots and
  instrument tracks, parameter round trips, crash and reload, frozen
  renders standing in for a missing plugin.
- `npm test` in `apps/desktop`: document functions, freeze hashes and
  renderer election.

## Not done yet

- Plugin delay compensation: latency is reported and shown, not yet
  compensated.
- Sidechain inputs, more than stereo, and plugins with no audio input
  feeding an effect slot.
- Linux VST3 editors (they need `IRunLoop`); CLAP plugins that ask the host
  to watch file descriptors (`posix-fd-support`).
- VST3 plugins that change their bus layout after loading
  (`kIoChanged`).
- Freezing buses, and freezing only part of a song.
- Machines that have every plugin still download each freeze.
- Parameter automation and MIDI CC to plugins.
