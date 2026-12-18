import { isTauri } from "@tauri-apps/api/core";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { open as openDialog, save as saveDialog } from "@tauri-apps/plugin-dialog";
import { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import * as Y from "yjs";
import { PRESENCE_COLORS, peerPlayheadTick, randomPresenceColor, usePeers } from "./collab/presence";
import { CollabSession, newProjectId, parseJoinCode } from "./collab/session";
import { useAssetSync } from "./collab/useAssetSync";
import {
  type AudioInfo,
  type InputStatus,
  type LoadedAudio,
  type TakeTarget,
  engine,
} from "./engine/bridge";
import { useSmoothPlayhead, useTransport } from "./engine/useTransport";
import {
  LOCAL_ORIGIN,
  addAsset,
  addClip,
  addTakes,
  addTrack,
  createProjectDoc,
  docFromJSON,
  docToJSON,
  duplicateClip,
  initProjectDoc,
  removeClip,
  setAssetPeaksKey,
  setProjectName,
  setTempo,
  splitClip,
} from "./project/doc";
import { useProjectDoc } from "./project/useProject";
import type { Id, Peaks, ProjectJSON } from "./project/types";
import { assetSeconds } from "./project/types";
import { type CollabSettings, CollabPanel } from "./ui/CollabPanel";
import { DEFAULT_RECORD_SETTINGS, type RecordSettings, RecordPanel } from "./ui/RecordPanel";
import { type LiveTake, type Selection, Timeline } from "./ui/Timeline";
import type { ArmControl } from "./ui/TrackHeader";
import { Toolbar } from "./ui/Toolbar";
import {
  MAX_PX_PER_QUARTER,
  MIN_PX_PER_QUARTER,
  type View,
  gridTicks,
  pxToTick,
  snap,
} from "./ui/geometry";

const AUDIO_EXTENSIONS = ["wav", "aif", "aiff", "flac", "mp3", "m4a", "aac", "ogg", "caf"];
const PROJECT_FILE_FORMAT = "collab-daw";

interface SavedFile {
  format: string;
  project: ProjectJSON;
}

const SETTINGS_KEY = "collab-daw:collab-settings";

function loadSettings(): CollabSettings {
  const defaults: CollabSettings = {
    serverUrl: "ws://localhost:1234",
    token: "",
    userName: "Me",
    color: randomPresenceColor(),
  };
  try {
    return { ...defaults, ...JSON.parse(localStorage.getItem(SETTINGS_KEY) ?? "{}") };
  } catch {
    return defaults;
  }
}

const RECORD_SETTINGS_KEY = "collab-daw:record-settings";

function loadRecordSettings(): RecordSettings {
  try {
    return { ...DEFAULT_RECORD_SETTINGS, ...JSON.parse(localStorage.getItem(RECORD_SETTINGS_KEY) ?? "{}") };
  } catch {
    return DEFAULT_RECORD_SETTINGS;
  }
}

/** How often a playing transport's position is shared with collaborators. */
const PLAYHEAD_SHARE_MS = 250;

const baseName = (path: string) => path.split(/[\\/]/).pop() ?? path;
const stripExt = (name: string) => name.replace(/\.[^.]+$/, "");

export default function App() {
  const { doc, project, tempo, undo, canUndo, canRedo, replaceDoc } = useProjectDoc();
  const transport = useTransport();
  const playheadSeconds = useSmoothPlayhead(transport);

  const [audioInfo, setAudioInfo] = useState<AudioInfo | null>(null);
  const [pxPerQuarter, setPxPerQuarter] = useState(48);
  const [snapEnabled, setSnapEnabled] = useState(true);
  const [following, setFollowing] = useState(true);
  const [selection, setSelection] = useState<Selection | null>(null);
  const [peaks, setPeaks] = useState<Map<Id, Peaks>>(new Map());
  const [legacyPaths, setLegacyPaths] = useState<Map<Id, string>>(new Map());
  const [busy, setBusy] = useState<string | null>(null);
  const [message, setMessage] = useState<string | null>(null);
  const [filePath, setFilePath] = useState<string | null>(null);
  const [dirty, setDirty] = useState(false);

  // ------------------------------------------------------- collaboration

  const [collabSettings, setCollabSettings] = useState(loadSettings);
  useEffect(() => localStorage.setItem(SETTINGS_KEY, JSON.stringify(collabSettings)), [collabSettings]);
  const [session, setSession] = useState<CollabSession | null>(null);
  const sessionStatus = useSyncExternalStore(
    useCallback((cb: () => void) => session?.subscribe(cb) ?? (() => {}), [session]),
    () => session?.status ?? null,
  );
  const peers = usePeers(session?.awareness ?? null);
  const me = useMemo(
    () => ({ name: collabSettings.userName.trim() || "Me", color: collabSettings.color }),
    [collabSettings.userName, collabSettings.color],
  );
  useEffect(() => () => session?.destroy(), [session]);
  useEffect(() => session?.setPresence({ user: me }), [session, me]);

  // Two people with the same color are hard to tell apart. If someone who
  // joined before us has ours, take a color nobody here is using.
  useEffect(() => {
    if (!session) return;
    const clash = peers.some((p) => p.user.color === me.color && p.clientId < session.awareness.clientID);
    if (!clash) return;
    const taken = new Set(peers.map((p) => p.user.color));
    const free = PRESENCE_COLORS.find((c) => !taken.has(c));
    if (free) setCollabSettings((s) => ({ ...s, color: free }));
  }, [session, peers, me.color]);

  const view: View = { pxPerQuarter, ticksPerQuarter: project.meta.ticksPerQuarter };

  useEffect(() => {
    engine.audioInfo().then(setAudioInfo).catch(() => {});
  }, []);

  // Local edits mark the project unsaved.
  useEffect(() => {
    const onTx = (tr: Y.Transaction) => tr.origin === LOCAL_ORIGIN && setDirty(true);
    doc.on("afterTransaction", onTx);
    return () => doc.off("afterTransaction", onTx);
  }, [doc]);

  // Clear a selection whose clip was deleted (by undo, for instance).
  useEffect(() => {
    if (selection && !project.tracks[selection.trackId]?.clips[selection.clipId]) {
      setSelection(null);
    }
  }, [project, selection]);

  const flash = useCallback((text: string) => {
    setMessage(text);
    window.setTimeout(() => setMessage((m) => (m === text ? null : m)), 5000);
  }, []);

  const rememberAudio = useCallback((loaded: LoadedAudio) => {
    setPeaks((prev) => new Map(prev).set(loaded.asset.sha256, loaded.peaks));
  }, []);

  const assetServer = useMemo(
    () => (session ? session.assetServer : null),
    [session],
  );
  const rememberPeaks = useCallback((sha256: Id, p: Peaks) => {
    setPeaks((prev) => (prev.has(sha256) ? prev : new Map(prev).set(sha256, p)));
  }, []);
  const fillPeaksKey = useCallback((sha256: Id, key: string) => setAssetPeaksKey(doc, sha256, key), [doc]);
  const assetSync = useAssetSync({
    assets: project.assets,
    server: assetServer,
    legacyPaths,
    onLoaded: rememberAudio,
    onPeaks: rememberPeaks,
    onPeaksKey: fillPeaksKey,
    onError: flash,
  });
  const missingCount = [...assetSync.status.values()].filter((s) => s === "missing").length;
  const waitingCount = [...assetSync.status.values()].filter(
    (s) => s === "waiting" || s === "downloading",
  ).length;

  // ------------------------------------------------------------ presence

  useEffect(() => session?.setPresence({ selection }), [session, selection]);

  // Pointer position, at most once per frame.
  const pendingCursor = useRef<{ tick: number; trackId: Id | null } | null | undefined>(undefined);
  const shareCursor = useCallback(
    (cursor: { tick: number; trackId: Id | null } | null) => {
      if (!session) return;
      const scheduled = pendingCursor.current !== undefined;
      pendingCursor.current = cursor;
      if (scheduled) return;
      requestAnimationFrame(() => {
        session.setPresence({ cursor: pendingCursor.current ?? null });
        pendingCursor.current = undefined;
      });
    },
    [session],
  );

  // Playhead: immediately on play, pause or seek; a few times a second while
  // playing (the others extrapolate in between).
  const lastShared = useRef({ at: 0, playing: false, tick: -1 });
  useEffect(() => {
    if (!session) return;
    const tick = Math.round(tempo.secondsToTick(transport.seconds));
    const last = lastShared.current;
    const now = performance.now();
    const changed = transport.playing !== last.playing;
    const due = transport.playing ? now - last.at >= PLAYHEAD_SHARE_MS : tick !== last.tick;
    if (!changed && !due) return;
    lastShared.current = { at: now, playing: transport.playing, tick };
    session.setPresence({ playhead: { tick, playing: transport.playing } });
  }, [session, transport, tempo]);

  // ------------------------------------------------------------ recording

  const [recordSettings, setRecordSettings] = useState(loadRecordSettings);
  useEffect(
    () => localStorage.setItem(RECORD_SETTINGS_KEY, JSON.stringify(recordSettings)),
    [recordSettings],
  );
  const [input, setInput] = useState<InputStatus | null>(null);
  const [inputError, setInputError] = useState<string | null>(null);
  /** Tracks this person has armed, with the input channels each records. */
  const [armed, setArmed] = useState<Map<Id, number[]>>(new Map());
  const [takeTracks, setTakeTracks] = useState<Id[] | null>(null);
  const recordingNow = transport.recording || transport.countingIn || takeTracks !== null;

  // Open the chosen input (and reopen it after a restart).
  useEffect(() => {
    if (!engine.native) return;
    let cancelled = false;
    engine.setInputDevice(recordSettings.inputId).then(
      (status) => {
        if (cancelled) return;
        setInput(status);
        setInputError(null);
      },
      (e) => {
        if (cancelled) return;
        setInput(null);
        setInputError(String(e));
      },
    );
    return () => {
      cancelled = true;
    };
  }, [recordSettings.inputId]);

  useEffect(() => {
    void engine.setMetronome(recordSettings.metronome, recordSettings.metronomeVolume);
  }, [recordSettings.metronome, recordSettings.metronomeVolume]);

  // Arms for deleted tracks go away.
  useEffect(() => {
    if ([...armed.keys()].some((id) => !project.tracks[id])) {
      setArmed((prev) => new Map([...prev].filter(([id]) => project.tracks[id])));
    }
  }, [project.tracks, armed]);

  const toggleArm = useCallback((trackId: Id) => {
    setArmed((prev) => {
      const next = new Map(prev);
      if (next.has(trackId)) next.delete(trackId);
      else next.set(trackId, [0]);
      return next;
    });
  }, []);

  const armFor = useCallback(
    (trackId: Id): ArmControl | undefined =>
      engine.native
        ? {
            channels: armed.get(trackId) ?? null,
            inputChannels: input?.channels ?? 0,
            locked: recordingNow,
            onToggle: () => toggleArm(trackId),
            onChannels: (channels) => setArmed((prev) => new Map(prev).set(trackId, channels)),
          }
        : undefined,
    [armed, input, recordingNow, toggleArm],
  );

  const startRecording = useCallback(async () => {
    if (!input) {
      flash(inputError ?? "Choose an audio input first (Input, next to the record button).");
      return;
    }
    let targets = [...armed].filter(([id]) => project.tracks[id]);
    if (targets.length === 0) {
      // Nothing armed: record onto a new track.
      const count = Object.keys(project.tracks).length;
      const trackId = addTrack(doc, { name: `Audio ${count + 1}` });
      targets = [[trackId, [0]]];
      setArmed(new Map(targets));
    }
    const takeTargets: TakeTarget[] = targets.map(([trackId, channels]) => {
      const track = project.tracks[trackId];
      const n = (track ? Object.keys(track.clips).length : 0) + 1;
      const name = `${track?.name ?? "Audio"} take ${n}.flac`;
      return { trackId, channels: channels.filter((c) => c < input.channels), name };
    });
    for (const t of takeTargets) if (t.channels.length === 0) t.channels = [0];
    try {
      await engine.startRecording(takeTargets, recordSettings.countInBars, recordSettings.offsetMs);
      setTakeTracks(takeTargets.map((t) => t.trackId));
    } catch (e) {
      flash(`Couldn't record: ${e}`);
    }
  }, [input, inputError, armed, project.tracks, doc, recordSettings, flash]);

  const stopRecording = useCallback(
    async (pause: boolean) => {
      setBusy("Saving take…");
      try {
        const takes = await engine.stopRecording(pause);
        for (const t of takes) {
          rememberAudio({ asset: t.asset, peaks: t.peaks });
          assetSync.markReady(t.asset.sha256);
        }
        if (takes.length > 0) {
          const ids = addTakes(doc, takes);
          const last = ids[ids.length - 1];
          if (last) setSelection(last);
        }
      } catch (e) {
        flash(`Couldn't save the take: ${e}`);
      } finally {
        setTakeTracks(null);
        setBusy(null);
      }
    },
    [doc, rememberAudio, assetSync, flash],
  );

  /** The record button: start, or stop the take and keep playing. */
  const toggleRecord = useCallback(() => {
    if (recordingNow) void stopRecording(!transport.recording);
    else void startRecording();
  }, [recordingNow, transport.recording, startRecording, stopRecording]);

  // What others see: which tracks I've armed and whether I'm recording.
  const recordStartTick = transport.recording
    ? Math.round(tempo.secondsToTick(transport.recordStartSeconds))
    : null;
  const armedKey = [...armed.keys()].sort().join(",");
  useEffect(() => {
    session?.setPresence({
      recording: {
        armed: armedKey ? armedKey.split(",") : [],
        active: transport.recording,
        startTick: recordStartTick,
      },
    });
  }, [session, armedKey, transport.recording, recordStartTick]);

  const armedBy = useMemo(() => {
    const map = new Map<Id, { name: string; color: string; active: boolean }[]>();
    for (const p of peers) {
      for (const id of p.recording?.armed ?? []) {
        const list = map.get(id) ?? [];
        list.push({ name: p.user.name, color: p.user.color, active: !!p.recording?.active });
        map.set(id, list);
      }
    }
    return map;
  }, [peers]);

  const liveTakes: LiveTake[] = [];
  if (transport.recording && takeTracks) {
    const end = tempo.secondsToTick(transport.seconds);
    for (const trackId of takeTracks) {
      liveTakes.push({ trackId, startTick: recordStartTick ?? end, endTick: end, label: "Recording" });
    }
  }
  for (const p of peers) {
    const rec = p.recording;
    if (!rec?.active || rec.startTick === null) continue;
    const end = peerPlayheadTick(p, tempo) ?? rec.startTick;
    for (const trackId of rec.armed) {
      liveTakes.push({ trackId, startTick: rec.startTick, endTick: end, label: `${p.user.name} recording` });
    }
  }

  // ------------------------------------------------------------ transport

  const playPause = useCallback(() => {
    if (recordingNow) {
      void stopRecording(true);
      return;
    }
    (transport.playing ? engine.pause() : engine.play()).catch((e) => flash(String(e)));
  }, [transport.playing, recordingNow, stopRecording, flash]);

  const seek = useCallback((secs: number) => {
    engine.seek(Math.max(0, secs)).catch(() => {});
  }, []);

  // --------------------------------------------------------------- import

  /** Imports files as clips. With `target`, all go on that track at `atTick`. */
  const importFiles = useCallback(
    async (paths: string[], target?: { trackId: Id | null; atTick: number }) => {
      const files = paths.filter((p) =>
        AUDIO_EXTENSIONS.includes(p.split(".").pop()?.toLowerCase() ?? ""),
      );
      if (files.length === 0) {
        flash("No supported audio files (WAV, AIFF, FLAC, MP3, AAC, Ogg).");
        return;
      }
      const grid = gridTicks(view, tempo);
      const startTick =
        target?.atTick ?? snap(tempo.secondsToTick(transport.seconds), grid, snapEnabled);
      let failed = 0;
      for (const [i, path] of files.entries()) {
        setBusy(`Importing ${baseName(path)} (${i + 1}/${files.length})`);
        try {
          const loaded = await engine.importAudio(path);
          rememberAudio(loaded);
          assetSync.markReady(loaded.asset.sha256);
          addAsset(doc, loaded.asset);
          const trackId =
            target?.trackId ?? addTrack(doc, { name: stripExt(loaded.asset.name) });
          const secs = assetSeconds(loaded.asset);
          const lengthTicks = Math.round(
            tempo.secondsToTick(tempo.tickToSeconds(startTick) + secs) - startTick,
          );
          const id = addClip(doc, trackId, {
            startTick,
            lengthTicks,
            offsetTicks: 0,
            gainDb: 0,
            source: { kind: "audio", assetId: loaded.asset.sha256 },
          });
          setSelection({ trackId, clipId: id });
        } catch (e) {
          failed++;
          flash(`Couldn't import ${baseName(path)}: ${e}`);
        }
      }
      setBusy(null);
      if (failed === 0 && files.length < paths.length) {
        flash(`Skipped ${paths.length - files.length} unsupported file(s).`);
      }
    },
    [doc, tempo, transport.seconds, snapEnabled, view, flash, rememberAudio, assetSync],
  );

  const importViaDialog = useCallback(async () => {
    const picked = await openDialog({
      multiple: true,
      filters: [{ name: "Audio", extensions: AUDIO_EXTENSIONS }],
    });
    if (picked) await importFiles(Array.isArray(picked) ? picked : [picked]);
  }, [importFiles]);

  // Files dropped onto the window: onto a lane goes to that track at the drop
  // point; anywhere else creates a track per file at the playhead.
  const importRef = useRef(importFiles);
  importRef.current = importFiles;
  const viewRef = useRef(view);
  viewRef.current = view;
  useEffect(() => {
    if (!isTauri()) return;
    const unlisten = getCurrentWebview().onDragDropEvent((event) => {
      if (event.payload.type !== "drop") return;
      const dpr = window.devicePixelRatio || 1;
      const x = event.payload.position.x / dpr;
      const y = event.payload.position.y / dpr;
      const lane = document
        .elementsFromPoint(x, y)
        .find((el) => el instanceof HTMLElement && el.dataset.laneTrack) as HTMLElement | undefined;
      if (lane?.dataset.laneTrack) {
        const tick = pxToTick(viewRef.current, x - lane.getBoundingClientRect().left);
        void importRef.current(event.payload.paths, {
          trackId: lane.dataset.laneTrack,
          atTick: Math.max(0, Math.round(tick)),
        });
      } else {
        void importRef.current(event.payload.paths);
      }
    });
    return () => void unlisten.then((f) => f());
  }, []);

  // ----------------------------------------------------------- open / save

  /** Asks before throwing away work; leaves a shared project if in one. */
  const confirmLeave = useCallback(() => {
    if (session) {
      if (!window.confirm("Leave the shared project? It stays on the server.")) return false;
      setSession(null);
      return true;
    }
    return !dirty || window.confirm("Discard unsaved changes?");
  }, [session, dirty]);

  const switchDoc = useCallback(
    (next: Y.Doc, paths: Map<Id, string> = new Map()) => {
      // A take in progress belongs to the old project; drop it.
      void engine.stopRecording(true).catch(() => {});
      setTakeTracks(null);
      setArmed(new Map());
      void engine.pause();
      seek(0);
      replaceDoc(next);
      setLegacyPaths(paths);
      setSelection(null);
      setDirty(false);
    },
    [replaceDoc, seek],
  );

  const newProject = useCallback(() => {
    if (!confirmLeave()) return;
    switchDoc(createProjectDoc());
    setFilePath(null);
  }, [confirmLeave, switchDoc]);

  /** Puts the open project on the server under a new id and starts sharing it. */
  const shareProject = useCallback(() => {
    if (session) return;
    setSession(
      new CollabSession(doc, {
        serverUrl: collabSettings.serverUrl,
        project: newProjectId(),
        token: collabSettings.token,
        user: me,
      }),
    );
  }, [session, doc, collabSettings, me]);

  /**
   * Joins a shared project. Starts from an empty document so the server's
   * copy arrives without our defaults merging into it.
   */
  const joinProject = useCallback(
    (code: string) => {
      const parsed = parseJoinCode(code);
      if (!parsed || !confirmLeave()) return;
      const next = new Y.Doc();
      switchDoc(next);
      setFilePath(null);
      const s = new CollabSession(next, {
        serverUrl: parsed.serverUrl,
        project: parsed.project,
        token: collabSettings.token,
        user: me,
      });
      void s.whenLoaded().then(() => initProjectDoc(next));
      setSession(s);
    },
    [confirmLeave, switchDoc, collabSettings.token, me],
  );

  const leaveProject = useCallback(() => {
    // The document stays open as a local copy that can be saved.
    setSession(null);
    flash("Left the shared project. This is now a local copy.");
  }, [flash]);

  const openProject = useCallback(async () => {
    if (!confirmLeave()) return;
    const path = await openDialog({ filters: [{ name: "Collab DAW project", extensions: ["cdaw"] }] });
    if (typeof path !== "string") return;
    try {
      const file = JSON.parse(await engine.readProjectFile(path)) as SavedFile;
      if (file.format !== PROJECT_FILE_FORMAT) throw new Error("not a Collab DAW project");
      const loaded = docFromJSON(file.project);
      switchDoc(loaded.doc, loaded.legacyPaths);
      setFilePath(path);
    } catch (e) {
      flash(`Couldn't open project: ${e instanceof Error ? e.message : e}`);
    }
  }, [confirmLeave, switchDoc, flash]);

  const saveProject = useCallback(async () => {
    let path = filePath;
    if (!path) {
      const picked = await saveDialog({
        defaultPath: `${project.meta.name}.cdaw`,
        filters: [{ name: "Collab DAW project", extensions: ["cdaw"] }],
      });
      if (!picked) return;
      path = picked.endsWith(".cdaw") ? picked : `${picked}.cdaw`;
      setProjectName(doc, stripExt(baseName(path)));
    }
    try {
      const file: SavedFile = { format: PROJECT_FILE_FORMAT, project: docToJSON(doc) };
      await engine.writeProjectFile(path, JSON.stringify(file, null, 2));
      setFilePath(path);
      setDirty(false);
      flash(`Saved ${baseName(path)}`);
    } catch (e) {
      flash(`Couldn't save: ${e}`);
    }
  }, [doc, filePath, project.meta.name, flash]);

  // ------------------------------------------------------------- keyboard

  const zoomBy = useCallback(
    (factor: number) =>
      setPxPerQuarter((z) => Math.min(MAX_PX_PER_QUARTER, Math.max(MIN_PX_PER_QUARTER, z * factor))),
    [],
  );

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      const target = e.target as HTMLElement;
      if (target.tagName === "INPUT" && (target as HTMLInputElement).type !== "range") return;
      const mod = e.metaKey || e.ctrlKey;
      const key = e.key.toLowerCase();

      if (mod && key === "z") {
        e.preventDefault();
        if (e.shiftKey) undo?.redo();
        else undo?.undo();
      } else if (mod && key === "y") {
        e.preventDefault();
        undo?.redo();
      } else if (mod && key === "s") {
        e.preventDefault();
        void saveProject();
      } else if (mod && key === "o") {
        e.preventDefault();
        void openProject();
      } else if (mod && key === "d" && selection) {
        e.preventDefault();
        const id = duplicateClip(doc, selection.trackId, selection.clipId);
        if (id) setSelection({ trackId: selection.trackId, clipId: id });
      } else if (e.code === "Space") {
        e.preventDefault();
        playPause();
      } else if (key === "r" && !mod && engine.native) {
        e.preventDefault();
        toggleRecord();
      } else if (key === "home" || key === "enter") {
        e.preventDefault();
        seek(0);
      } else if ((key === "delete" || key === "backspace") && selection) {
        e.preventDefault();
        removeClip(doc, selection.trackId, selection.clipId);
        setSelection(null);
      } else if (key === "s" && !mod && selection) {
        e.preventDefault();
        const at = tempo.secondsToTick(transport.seconds);
        if (!splitClip(doc, selection.trackId, selection.clipId, at)) {
          flash("Move the playhead inside the selected clip to split it.");
        }
      } else if (key === "=" || key === "+") {
        zoomBy(1.25);
      } else if (key === "-") {
        zoomBy(0.8);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [
    doc,
    undo,
    selection,
    playPause,
    toggleRecord,
    seek,
    saveProject,
    openProject,
    tempo,
    transport.seconds,
    zoomBy,
    flash,
  ]);

  // ---------------------------------------------------------------- render

  const status = audioInfo
    ? audioInfo.device
      ? `${audioInfo.device} · ${audioInfo.sampleRate / 1000} kHz`
      : `No audio output, playing silently (${audioInfo.error ?? "no device"})`
    : "Starting audio…";

  return (
    <div className="app">
      <Toolbar
        transport={transport}
        tempo={tempo}
        projectName={filePath ? baseName(filePath) : project.meta.name}
        dirty={dirty}
        onNew={newProject}
        onOpen={() => void openProject()}
        onSave={() => void saveProject()}
        onImport={() => void importViaDialog()}
        canImport={engine.native}
        onPlayPause={playPause}
        onReturnToStart={() => seek(0)}
        onTempo={(bpm) => setTempo(doc, bpm)}
        canUndo={canUndo}
        canRedo={canRedo}
        onUndo={() => undo?.undo()}
        onRedo={() => undo?.redo()}
        snap={snapEnabled}
        onSnap={setSnapEnabled}
        pxPerQuarter={pxPerQuarter}
        onZoom={setPxPerQuarter}
        following={following}
        onFollow={setFollowing}
        record={
          <RecordPanel
            settings={recordSettings}
            onSettings={setRecordSettings}
            input={input}
            inputError={inputError}
            transport={transport}
            canRecord={engine.native}
            onRecord={toggleRecord}
            listDevices={engine.listInputDevices}
          />
        }
        collab={
          <CollabPanel
            settings={collabSettings}
            onSettings={setCollabSettings}
            code={session?.code ?? null}
            status={sessionStatus}
            peers={peers}
            me={me}
            onShare={shareProject}
            onJoin={joinProject}
            onLeave={leaveProject}
          />
        }
      />
      <Timeline
        doc={doc}
        project={project}
        tempo={tempo}
        view={view}
        snapEnabled={snapEnabled}
        peaks={peaks}
        assetStatus={assetSync.status}
        peers={peers}
        onCursor={shareCursor}
        selection={selection}
        onSelect={setSelection}
        onSeek={seek}
        onAddTrack={() => addTrack(doc)}
        armFor={armFor}
        armedBy={armedBy}
        liveTakes={liveTakes}
        playheadSeconds={playheadSeconds}
        following={following && transport.playing}
      />
      <footer className="statusbar">
        <span className={audioInfo?.device ? "ok" : "warn"}>{status}</span>
        <span className="hint">
          Space play · R record · S split · ⌘/Ctrl+D duplicate · Del delete · Alt-drag to bypass snap
        </span>
        {busy && <span className="busy">{busy}</span>}
        {waitingCount > 0 && <span className="busy">Fetching {waitingCount} audio file(s)…</span>}
        {missingCount > 0 && <span className="warn">{missingCount} audio file(s) missing</span>}
        {message && <span className="message">{message}</span>}
      </footer>
    </div>
  );
}
