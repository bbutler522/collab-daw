# Collab DAW

A desktop digital audio workstation built for real-time collaboration: several
people arranging, recording and mixing the same song at once, with every
machine rendering the audio itself.

**Status: milestone 1**, a single-user timeline that imports, arranges and
plays audio clips. Collaboration (milestone 2) and plugin hosting (VST3/CLAP)
come later; the code is structured for both already. See
[docs/architecture.md](docs/architecture.md).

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

## Layout

```
crates/daw-model     Project document types (mirror of the Yjs doc), tempo map
crates/daw-engine    Real-time audio engine: decode, compile, render, cpal output
apps/desktop         Tauri 2 app: React + TypeScript UI, Yjs document
  src/project        Yjs document, edit operations, undo, tempo map (TS)
  src/engine         Bridge to the Rust side (Tauri commands and events)
  src/ui             Timeline, track headers, toolbar
  src-tauri          Tauri shell and commands wiring the UI to the engine
```

## Develop

Prerequisites: Rust (stable), Node 20+, and the
[Tauri prerequisites](https://v2.tauri.app/start/prerequisites/) for your OS
(Xcode command line tools on macOS, WebView2 + MSVC build tools on Windows;
`libwebkit2gtk-4.1-dev` and `libasound2-dev` on Linux).

```sh
cd apps/desktop
npm install
npm run tauri dev        # run the app with hot reload
npm run tauri build      # build an installer for this OS
```

Tests and checks:

```sh
cargo test --workspace                 # model + engine (no audio device needed)
cargo clippy --workspace --all-targets -- -D warnings
cd apps/desktop && npm test && npm run typecheck
```

Play a file straight through the engine, without the UI:

```sh
cargo run -p daw-engine --example play -- path/to/file.wav
```

`npm run dev` alone serves the UI in a browser for layout work; audio import
and playback need the desktop app.
