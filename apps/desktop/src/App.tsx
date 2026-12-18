import { isTauri } from "@tauri-apps/api/core";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { open as openDialog, save as saveDialog } from "@tauri-apps/plugin-dialog";
import { useCallback, useEffect, useRef, useState } from "react";
import type * as Y from "yjs";
import { type AudioInfo, type LoadedAudio, engine } from "./engine/bridge";
import { useSmoothPlayhead, useTransport } from "./engine/useTransport";
import {
  LOCAL_ORIGIN,
  addAsset,
  addClip,
  addTrack,
  createProjectDoc,
  docFromJSON,
  docToJSON,
  duplicateClip,
  removeClip,
  setProjectName,
  setTempo,
  splitClip,
} from "./project/doc";
import { useProjectDoc } from "./project/useProject";
import type { Id, Peaks, ProjectJSON } from "./project/types";
import { assetSeconds } from "./project/types";
import { type Selection, Timeline } from "./ui/Timeline";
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
  const [missing, setMissing] = useState<Set<Id>>(new Set());
  const [busy, setBusy] = useState<string | null>(null);
  const [message, setMessage] = useState<string | null>(null);
  const [filePath, setFilePath] = useState<string | null>(null);
  const [dirty, setDirty] = useState(false);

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
    setMissing((prev) => {
      if (!prev.has(loaded.asset.sha256)) return prev;
      const next = new Set(prev);
      next.delete(loaded.asset.sha256);
      return next;
    });
  }, []);

  // ------------------------------------------------------------ transport

  const playPause = useCallback(() => {
    (transport.playing ? engine.pause() : engine.play()).catch((e) => flash(String(e)));
  }, [transport.playing, flash]);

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
          const loaded = await engine.loadAudio(path);
          rememberAudio(loaded);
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
    [doc, tempo, transport.seconds, snapEnabled, view, flash, rememberAudio],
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

  const loadProjectAudio = useCallback(
    async (json: ProjectJSON) => {
      const assets = Object.values(json.assets);
      const lost = new Set<Id>();
      for (const [i, asset] of assets.entries()) {
        setBusy(`Loading audio ${i + 1}/${assets.length}`);
        try {
          const loaded = await engine.loadAudio(asset.storageKey);
          if (loaded.asset.sha256 !== asset.sha256) {
            lost.add(asset.sha256);
            flash(`${asset.name} has changed on disk since it was imported.`);
          } else {
            rememberAudio(loaded);
          }
        } catch {
          lost.add(asset.sha256);
        }
      }
      setBusy(null);
      setMissing(lost);
      if (lost.size > 0) flash(`${lost.size} audio file(s) could not be found.`);
    },
    [flash, rememberAudio],
  );

  const newProject = useCallback(() => {
    if (dirty && !window.confirm("Discard unsaved changes?")) return;
    void engine.pause();
    seek(0);
    replaceDoc(createProjectDoc());
    setPeaks(new Map());
    setMissing(new Set());
    setSelection(null);
    setFilePath(null);
    setDirty(false);
  }, [dirty, replaceDoc, seek]);

  const openProject = useCallback(async () => {
    if (dirty && !window.confirm("Discard unsaved changes?")) return;
    const path = await openDialog({ filters: [{ name: "Collab DAW project", extensions: ["cdaw"] }] });
    if (typeof path !== "string") return;
    try {
      const file = JSON.parse(await engine.readProjectFile(path)) as SavedFile;
      if (file.format !== PROJECT_FILE_FORMAT) throw new Error("not a Collab DAW project");
      void engine.pause();
      seek(0);
      replaceDoc(docFromJSON(file.project));
      setPeaks(new Map());
      setSelection(null);
      setFilePath(path);
      setDirty(false);
      await loadProjectAudio(file.project);
    } catch (e) {
      flash(`Couldn't open project: ${e instanceof Error ? e.message : e}`);
    }
  }, [dirty, replaceDoc, seek, loadProjectAudio, flash]);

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
  }, [doc, undo, selection, playPause, seek, saveProject, openProject, tempo, transport.seconds, zoomBy, flash]);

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
      />
      <Timeline
        doc={doc}
        project={project}
        tempo={tempo}
        view={view}
        snapEnabled={snapEnabled}
        peaks={peaks}
        missingAssets={missing}
        selection={selection}
        onSelect={setSelection}
        onSeek={seek}
        onAddTrack={() => addTrack(doc)}
        playheadSeconds={playheadSeconds}
        following={following && transport.playing}
      />
      <footer className="statusbar">
        <span className={audioInfo?.device ? "ok" : "warn"}>{status}</span>
        <span className="hint">
          Space play · S split · ⌘/Ctrl+D duplicate · Del delete · Alt-drag to bypass snap
        </span>
        {busy && <span className="busy">{busy}</span>}
        {message && <span className="message">{message}</span>}
      </footer>
    </div>
  );
}
