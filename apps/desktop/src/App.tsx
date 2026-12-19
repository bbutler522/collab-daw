import { isTauri } from "@tauri-apps/api/core";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { open as openDialog, save as saveDialog } from "@tauri-apps/plugin-dialog";
import { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import * as Y from "yjs";
import { PRESENCE_COLORS, peerPlayheadTick, randomPresenceColor, usePeers } from "./collab/presence";
import { accountFor } from "./account/api";
import { loadServices, saveServices } from "./account/config";
import { JamClient, type JamOptions, type JamState, type JamStats } from "./collab/jam";
import { CollabSession } from "./collab/session";
import { useAssetSync } from "./collab/useAssetSync";
import { usePluginSync } from "./collab/usePluginSync";
import {
  type AudioInfo,
  type BouncedMix,
  type InputStatus,
  type LoadedAudio,
  type MidiInput,
  type TakeTarget,
  engine,
} from "./engine/bridge";
import { usePlugins } from "./engine/usePlugins";
import { useSmoothPlayhead, useTransport } from "./engine/useTransport";
import {
  LOCAL_ORIGIN,
  ReadOnlyError,
  addAsset,
  addClip,
  addMarker,
  addMidiTakes,
  addTakes,
  addTrack,
  createProjectDoc,
  docFromJSON,
  docToJSON,
  duplicateClip,
  initProjectDoc,
  isDocReadOnly,
  removeAutomationPoints,
  removeClip,
  setAssetPeaksKey,
  setProjectName,
  setTempoAt,
  splitClip,
  versionProject,
  versionsJSON,
  writeAutomation,
} from "./project/doc";
import {
  type AutomationOwner,
  type WritePass,
  automatedValue,
  hasLane,
  nextWrite,
  ownerKey,
} from "./project/automation";
import type { RangeRequest } from "./project/export";
import { nextMarker, nextMarkerName, previousMarker, validLoop } from "./project/markers";
import { type NoteTarget, type NotesJSON, loadNotes, notesJSON, unreadChat } from "./project/notes";
import { cleanAuthor } from "./project/noteOps";
import { useNotes } from "./project/useNotes";
import { ChatPanel, type CommentDraft, CommentsPanel } from "./ui/NotesPanels";
import { useProjectDoc } from "./project/useProject";
import type { Id, Peaks, ProjectJSON, TrackKind, Version } from "./project/types";
import { assetSeconds } from "./project/types";
import { JamPanel } from "./ui/JamPanel";
import { type PresenceSettings, SharePanel } from "./ui/SharePanel";
import { DEFAULT_RECORD_SETTINGS, type RecordSettings, RecordPanel } from "./ui/RecordPanel";
import { Mixer } from "./ui/Mixer";
import { PianoRoll } from "./ui/PianoRoll";
import { type LiveTake, type Selection, Timeline } from "./ui/Timeline";
import { VersionsPanel } from "./ui/VersionsPanel";
import type { ArmControl } from "./ui/TrackHeader";
import { ExportPanel } from "./ui/ExportPanel";
import { AutomationContext, type AutomationApi } from "./ui/automationContext";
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
  /** Saved versions (milestone 4 and later). */
  versions?: Record<Id, Version>;
  /** Comments and chat (milestone 11 and later). */
  notes?: NotesJSON;
}

type BottomTab = "mixer" | "editor" | "versions" | "comments" | "chat";

const AUTHOR_ID_KEY = "collab-daw:author-id";

/** This machine's id for comments in local projects (signed in, the account's id is used). */
function localAuthorId(): string {
  let id = localStorage.getItem(AUTHOR_ID_KEY);
  if (!id) {
    id = `local-${crypto.randomUUID()}`;
    localStorage.setItem(AUTHOR_ID_KEY, id);
  }
  return id;
}

/** Computer keys that play notes in Keys mode: a row of white keys with black keys above. */
const KEY_NOTES: Record<string, number> = {
  a: 0, w: 1, s: 2, e: 3, d: 4, f: 5, t: 6, g: 7, y: 8, h: 9, u: 10, j: 11, k: 12, o: 13, l: 14, p: 15, ";": 16,
};

const SETTINGS_KEY = "collab-daw:collab-settings";

function loadSettings(): PresenceSettings {
  const defaults: PresenceSettings = {
    userName: "Me",
    color: randomPresenceColor(),
  };
  try {
    const saved = JSON.parse(localStorage.getItem(SETTINGS_KEY) ?? "{}") as Partial<PresenceSettings>;
    return { userName: saved.userName ?? defaults.userName, color: saved.color ?? defaults.color };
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

const JAM_SETTINGS_KEY = "collab-daw:jam-settings";
const DEFAULT_JAM_OPTIONS: JamOptions = { mode: "tight", sendInput: false, gain: 1 };

function loadJamOptions(): JamOptions {
  try {
    return { ...DEFAULT_JAM_OPTIONS, ...JSON.parse(localStorage.getItem(JAM_SETTINGS_KEY) ?? "{}") };
  } catch {
    return DEFAULT_JAM_OPTIONS;
  }
}

/** How often a playing transport's position is shared with collaborators. */
const PLAYHEAD_SHARE_MS = 250;

const baseName = (path: string) => path.split(/[\\/]/).pop() ?? path;
const stripExt = (name: string) => name.replace(/\.[^.]+$/, "");

const JAM_OFF: JamState = { status: "off", self: null, peers: [], error: null };

export default function App() {
  const { doc, project, tempo, undo, canUndo, canRedo, replaceDoc } = useProjectDoc();
  const transport = useTransport();
  const playheadSeconds = useSmoothPlayhead(transport);

  const [audioInfo, setAudioInfo] = useState<AudioInfo | null>(null);
  const [pxPerQuarter, setPxPerQuarter] = useState(48);
  const [snapEnabled, setSnapEnabled] = useState(true);
  const [following, setFollowing] = useState(true);
  const [looping, setLooping] = useState(false);
  const [selection, setSelection] = useState<Selection | null>(null);
  const [peaks, setPeaks] = useState<Map<Id, Peaks>>(new Map());
  const [legacyPaths, setLegacyPaths] = useState<Map<Id, string>>(new Map());
  const [busy, setBusy] = useState<string | null>(null);
  const [message, setMessage] = useState<string | null>(null);
  const [filePath, setFilePath] = useState<string | null>(null);
  const [dirty, setDirty] = useState(false);
  const [bottomTab, setBottomTab] = useState<BottomTab | null>("mixer");
  const [openClip, setOpenClip] = useState<Selection | null>(null);
  const [focusedTrack, setFocusedTrack] = useState<Id | null>(null);
  const [keysMode, setKeysMode] = useState(false);
  const [keysOctave, setKeysOctave] = useState(4);

  // ------------------------------------------------------- collaboration

  const [collabSettings, setCollabSettings] = useState(loadSettings);
  useEffect(() => localStorage.setItem(SETTINGS_KEY, JSON.stringify(collabSettings)), [collabSettings]);
  const [services, setServices] = useState(loadServices);
  const account = useMemo(() => accountFor(services), [services]);
  const user = useSyncExternalStore(
    useCallback((cb: () => void) => account.subscribe(cb), [account]),
    () => account.user,
  );
  const [session, setSession] = useState<CollabSession | null>(null);
  /** The shared project that's open (its name as listed in Supabase). */
  const [sharedProject, setSharedProject] = useState<{ id: string; name: string } | null>(null);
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

  // ------------------------------------------------------ comments, chat

  const notes = useNotes(doc);
  const [localId] = useState(localAuthorId);
  const authorId = user?.id ?? localId;
  const readOnly = isDocReadOnly(doc);
  const noteTarget: NoteTarget = useMemo(
    () => ({
      doc,
      readOnly,
      author: cleanAuthor(authorId, me.name, me.color),
      // Viewers can't write the document; the server applies their notes.
      send: session
        ? (op, author) =>
            session.provider.sendStateless(JSON.stringify({ notes: op, name: author.name, color: author.color }))
        : undefined,
    }),
    [doc, readOnly, authorId, me, session],
  );
  const canNote = !readOnly || (session !== null && sessionStatus === "readonly");
  const [commentDraft, setCommentDraft] = useState<CommentDraft | null>(null);
  const [focusedComment, setFocusedComment] = useState<Id | null>(null);
  const [chatSeenAt, setChatSeenAt] = useState(() => Date.now());
  const unread = unreadChat(notes, chatSeenAt, authorId);
  const openComments = Object.values(notes.comments).filter((c) => !c.resolved).length;
  // ------------------------------------------------------------ live jam

  const [jamOptions, setJamOptions] = useState(loadJamOptions);
  useEffect(() => localStorage.setItem(JAM_SETTINGS_KEY, JSON.stringify(jamOptions)), [jamOptions]);
  const jamOptionsRef = useRef(jamOptions);
  jamOptionsRef.current = jamOptions;
  const meRef = useRef(me);
  meRef.current = me;
  const jam = useMemo(
    () =>
      session && engine.native
        ? new JamClient(session.provider, engine, () => meRef.current.name, () => jamOptionsRef.current)
        : null,
    [session],
  );
  useEffect(() => () => jam?.destroy(), [jam]);
  const jamState = useSyncExternalStore(
    useCallback((cb: () => void) => jam?.subscribe(cb) ?? (() => {}), [jam]),
    () => jam?.snapshot ?? JAM_OFF,
  );
  const jamming = jamState.status !== "off";
  useEffect(() => session?.setPresence({ jamming }), [session, jamming]);
  const [jamStats, setJamStats] = useState<JamStats | null>(null);
  useEffect(() => {
    if (!jamming) {
      setJamStats(null);
      return;
    }
    const id = setInterval(() => void engine.jamStats().then(setJamStats).catch(() => {}), 250);
    return () => clearInterval(id);
  }, [jamming]);
  const updateJamOptions = useCallback(
    (o: Partial<JamOptions>) => {
      setJamOptions((prev) => ({ ...prev, ...o }));
      if (jamming) void engine.jamSettings(o).catch(() => {});
    },
    [jamming],
  );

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
    if (openClip && !project.tracks[openClip.trackId]?.clips[openClip.clipId]) {
      setOpenClip(null);
    }
    if (focusedTrack && !project.tracks[focusedTrack]) setFocusedTrack(null);
  }, [project, selection, openClip, focusedTrack]);

  const openInEditor = useCallback((sel: Selection) => {
    setOpenClip(sel);
    setFocusedTrack(sel.trackId);
    setBottomTab("editor");
  }, []);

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

  // ------------------------------------------------------------- plugins

  const plugins = usePlugins(doc, project, flash);

  // ------------------------------------------------------------ automation

  const [lanesShown, setLanesShown] = useState<Map<string, string[]>>(new Map());
  const [writeLanes, setWriteLanes] = useState<Set<string>>(new Set());
  const showLanes = useCallback((owner: AutomationOwner, lanes: string[] | null) => {
    setLanesShown((prev) => {
      const next = new Map(prev);
      if (lanes) next.set(ownerKey(owner), lanes);
      else next.delete(ownerKey(owner));
      return next;
    });
  }, []);
  const setWriteLane = useCallback((owner: AutomationOwner, lane: string, on: boolean) => {
    setWriteLanes((prev) => {
      const next = new Set(prev);
      const key = `${ownerKey(owner)}|${lane}`;
      if (on) next.add(key);
      else next.delete(key);
      return next;
    });
  }, []);
  // Plugin lanes need the plugin's parameter list.
  useEffect(() => {
    if (lanesShown.size === 0) return;
    for (const slot of plugins.status.keys()) {
      if (!plugins.params.has(slot) && plugins.status.get(slot)?.state === "ready") void plugins.loadParams(slot);
    }
  }, [lanesShown, plugins.status, plugins.params, plugins.loadParams]);

  // Writing: each lane remembers the last point it wrote this pass, so a
  // move replaces what was there since, and points are thinned out.
  const lastWrites = useRef(new Map<string, WritePass>());
  useEffect(() => {
    if (!transport.playing) lastWrites.current.clear();
  }, [transport.playing]);
  const playheadTick = tempo.secondsToTick(transport.seconds);
  const automationApi = useMemo<AutomationApi>(
    () => ({
      value: (owner, lane, fallback) => automatedValue(project, owner, lane, playheadTick, fallback),
      automated: (owner, lane) => hasLane(project, owner, lane),
      write: (owner, lane, value) => {
        const key = `${ownerKey(owner)}|${lane}`;
        if (!writeLanes.has(key) || !transport.playing || isDocReadOnly(doc)) return false;
        const tick = Math.max(0, Math.round(tempo.secondsToTick(playheadSeconds())));
        const pass = lastWrites.current.get(key) ?? null;
        const step = nextWrite(pass, tick);
        if (step.replace) removeAutomationPoints(doc, owner, [step.replace]);
        const id = writeAutomation(doc, owner, lane, step.eraseFrom, tick, value);
        lastWrites.current.set(key, { ...step.pass, id });
        return true;
      },
    }),
    [project, playheadTick, writeLanes, transport.playing, doc, tempo, playheadSeconds],
  );
  const pluginSync = usePluginSync({
    doc,
    project,
    session,
    server: assetServer,
    peers,
    installed: plugins.list.plugins,
    hostFound: plugins.list.hostFound,
    playing: transport.playing,
    onError: flash,
  });
  const scanningName = plugins.scanningPath ? baseName(plugins.scanningPath) : null;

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

  // The range is in the project (the engine gets it with every update);
  // whether to loop is this person's.
  useEffect(() => {
    void engine.setLooping(looping);
  }, [looping]);

  // Arms for deleted tracks go away.
  useEffect(() => {
    if ([...armed.keys()].some((id) => !project.tracks[id])) {
      setArmed((prev) => new Map([...prev].filter(([id]) => project.tracks[id])));
    }
  }, [project.tracks, armed]);

  // MIDI input.
  const [midiInput, setMidiInput] = useState<MidiInput | null>(null);
  const [midiError, setMidiError] = useState<string | null>(null);
  useEffect(() => {
    if (!engine.native) return;
    let cancelled = false;
    engine.setMidiInput(recordSettings.midiInputId).then(
      (status) => {
        if (cancelled) return;
        setMidiInput(status);
        setMidiError(null);
      },
      (e) => {
        if (cancelled) return;
        setMidiInput(null);
        setMidiError(String(e));
      },
    );
    return () => {
      cancelled = true;
    };
  }, [recordSettings.midiInputId]);

  // Live notes play an armed instrument track, else the focused one.
  const midiTarget = useMemo(() => {
    const isInstrument = (id: Id | null | undefined) => !!id && project.tracks[id]?.kind === "instrument";
    return (
      [...armed.keys()].find(isInstrument) ??
      (isInstrument(focusedTrack) ? focusedTrack : null) ??
      (isInstrument(openClip?.trackId) ? openClip!.trackId : null)
    );
  }, [armed, focusedTrack, openClip, project.tracks]);
  useEffect(() => {
    void engine.setMidiTarget(midiTarget).catch(() => {});
  }, [midiTarget]);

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
    let targets = [...armed].filter(([id]) => project.tracks[id] && project.tracks[id].kind !== "bus");
    if (targets.length === 0) {
      // Nothing armed: the focused instrument track records MIDI, otherwise
      // a new audio track records the input.
      if (focusedTrack && project.tracks[focusedTrack]?.kind === "instrument") {
        targets = [[focusedTrack, [0]]];
      } else {
        if (!input) {
          flash(inputError ?? "Choose an audio input first (Input, next to the record button).");
          return;
        }
        const count = Object.keys(project.tracks).length;
        targets = [[addTrack(doc, { name: `Audio ${count + 1}` }), [0]]];
      }
      setArmed(new Map(targets));
    }
    const midiTargets = targets.filter(([id]) => project.tracks[id]?.kind === "instrument").map(([id]) => id);
    targets = targets.filter(([id]) => project.tracks[id]?.kind !== "instrument");
    if (targets.length > 0 && !input) {
      flash(inputError ?? "Choose an audio input first (Input, next to the record button).");
      return;
    }
    const channelCount = input?.channels ?? 1;
    const takeTargets: TakeTarget[] = targets.map(([trackId, channels]) => {
      const track = project.tracks[trackId];
      const n = (track ? Object.keys(track.clips).length : 0) + 1;
      const name = `${track?.name ?? "Audio"} take ${n}.flac`;
      return { trackId, channels: channels.filter((c) => c < channelCount), name };
    });
    for (const t of takeTargets) if (t.channels.length === 0) t.channels = [0];
    try {
      await engine.startRecording(takeTargets, midiTargets, recordSettings.countInBars, recordSettings.offsetMs);
      setTakeTracks([...takeTargets.map((t) => t.trackId), ...midiTargets]);
    } catch (e) {
      flash(`Couldn't record: ${e}`);
    }
  }, [input, inputError, armed, focusedTrack, project.tracks, doc, recordSettings, flash]);

  const stopRecording = useCallback(
    async (pause: boolean) => {
      setBusy("Saving take…");
      try {
        const takes = await engine.stopRecording(pause);
        for (const t of takes.audio) {
          rememberAudio({ asset: t.asset, peaks: t.peaks });
          assetSync.markReady(t.asset.sha256);
        }
        const ids = [
          ...(takes.audio.length > 0 ? addTakes(doc, takes.audio) : []),
          ...(takes.midi.length > 0 ? addMidiTakes(doc, takes.midi) : []),
        ];
        const last = ids[ids.length - 1];
        if (last) setSelection(last);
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
    // In a jam, play and stop are everyone's.
    const go =
      jam && jamState.status === "on"
        ? transport.playing
          ? jam.pause()
          : jam.play(transport.seconds)
        : transport.playing
          ? engine.pause()
          : engine.play();
    go.catch((e) => flash(String(e)));
  }, [transport.playing, transport.seconds, recordingNow, stopRecording, flash, jam, jamState.status]);

  const seek = useCallback((secs: number) => {
    engine.seek(Math.max(0, secs)).catch(() => {});
  }, []);

  // While the chat is open, everything in it counts as read.
  useEffect(() => {
    if (bottomTab === "chat") setChatSeenAt(Date.now());
  }, [bottomTab, notes.chat]);

  // The server says when it refused a viewer's comment or message.
  useEffect(() => {
    if (!session) return;
    const onStateless = ({ payload }: { payload: string }) => {
      try {
        if (JSON.parse(payload).notes === "refused") flash("The server didn't accept that comment or message.");
      } catch {
        // Not ours.
      }
    };
    session.provider.on("stateless", onStateless);
    return () => {
      session.provider.off("stateless", onStateless);
    };
  }, [session, flash]);

  const startComment = useCallback(() => {
    const tick = Math.round(tempo.secondsToTick(transport.seconds));
    const trackId = focusedTrack && project.tracks[focusedTrack] ? focusedTrack : null;
    setCommentDraft({ tick, trackId });
    setFocusedComment(null);
    setBottomTab("comments");
  }, [tempo, transport.seconds, focusedTrack, project.tracks]);

  const openComment = useCallback((id: Id) => {
    setFocusedComment(id);
    setBottomTab("comments");
  }, []);

  // -------------------------------------------------------------- markers

  const addMarkerAtPlayhead = useCallback(() => {
    const tick = Math.round(tempo.secondsToTick(transport.seconds));
    if (Object.values(project.markers ?? {}).some((m) => Math.abs(m.tick - tick) < 10)) {
      flash("There's already a marker here.");
      return;
    }
    addMarker(doc, tick, nextMarkerName(project));
  }, [doc, project, tempo, transport.seconds, flash]);

  /** Jumps to the next (1) or previous (-1) marker, or the start. */
  const jumpToMarker = useCallback(
    (dir: 1 | -1) => {
      const tick = tempo.secondsToTick(transport.seconds);
      // While playing, "previous" just after a marker goes to the one before.
      const slack = transport.playing ? project.meta.ticksPerQuarter / 2 : 1;
      const m = dir > 0 ? nextMarker(project, tick) : previousMarker(project, tick, slack);
      if (m) seek(tempo.tickToSeconds(m[1].tick));
      else if (dir < 0) seek(0);
    },
    [project, tempo, transport.seconds, transport.playing, seek],
  );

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

  // Dev builds let scripted end-to-end checks import without the file dialog.
  useEffect(() => {
    if (import.meta.env.DEV) (window as unknown as { __collabDawImport?: typeof importFiles }).__collabDawImport = importFiles;
  }, [importFiles]);

  /** A bounced mix goes on a new muted track, so it doesn't double the mix. */
  const placeBounce = useCallback(
    (b: BouncedMix, range: RangeRequest) => {
      rememberAudio(b);
      assetSync.markReady(b.asset.sha256);
      doc.transact(() => {
        addAsset(doc, b.asset);
        const trackId = addTrack(doc, { name: stripExt(b.asset.name), mute: true });
        const startTick = range.startTick;
        const lengthTicks = Math.round(
          tempo.secondsToTick(tempo.tickToSeconds(startTick) + assetSeconds(b.asset)) - startTick,
        );
        const clipId = addClip(doc, trackId, {
          startTick,
          lengthTicks,
          offsetTicks: 0,
          gainDb: 0,
          source: { kind: "audio", assetId: b.asset.sha256 },
        });
        setSelection({ trackId, clipId });
      }, LOCAL_ORIGIN);
    },
    [doc, tempo, rememberAudio, assetSync],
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

  /** Connects `target` to a shared project as the signed-in user. */
  const connectSession = useCallback(
    (target: Y.Doc, id: string) =>
      new CollabSession(target, {
        serverUrl: services.syncUrl,
        project: id,
        freshToken: () => account.freshToken(),
        accessToken: () => account.accessToken,
        user: me,
      }),
    [services.syncUrl, account, me],
  );

  /** Creates a project in your account from the open one and starts sharing it. */
  const shareProject = useCallback(async () => {
    if (session) return;
    const name = project.meta.name || "Untitled";
    const id = await account.createProject(name);
    setSession(connectSession(doc, id));
    setSharedProject({ id, name });
  }, [session, project.meta.name, account, connectSession, doc]);

  /**
   * Opens one of your shared projects. Starts from an empty document so
   * the server's copy arrives without our defaults merging into it.
   */
  const openSharedProject = useCallback(
    async (id: string) => {
      if (session?.project === id) return;
      if (!confirmLeave()) return;
      const name = (await account.listProjects()).find((p) => p.id === id)?.name ?? "Shared project";
      const next = new Y.Doc();
      switchDoc(next);
      setFilePath(null);
      const s = connectSession(next, id);
      void s.whenLoaded().then(() => {
        // An empty project (nobody has opened it yet) gets the usual
        // starting content, unless we may only view it.
        if (!isDocReadOnly(next)) initProjectDoc(next, name);
      });
      setSession(s);
      setSharedProject({ id, name });
    },
    [session, confirmLeave, account, switchDoc, connectSession],
  );

  const joinWithInvite = useCallback(
    async (code: string) => {
      const id = await account.acceptInvite(code);
      await openSharedProject(id);
    },
    [account, openSharedProject],
  );

  const leaveProject = useCallback(() => {
    // The document stays open as a local copy that can be saved.
    setSession(null);
    flash("Disconnected. This is now a local copy.");
  }, [flash]);

  useEffect(() => {
    if (!session) setSharedProject(null);
  }, [session]);

  // Signing out (or switching servers) ends the shared session.
  useEffect(() => {
    if (!user) setSession(null);
  }, [user]);

  // Signing in takes your name from your profile, unless you change it
  // while that loads.
  const userName = useRef(collabSettings.userName);
  userName.current = collabSettings.userName;
  useEffect(() => {
    if (!user) return;
    const before = userName.current;
    account
      .displayName()
      .then((name) => {
        if (name && userName.current === before) setCollabSettings((s) => ({ ...s, userName: name }));
      })
      .catch(() => {});
  }, [account, user]);

  // Edits refused because we're only viewing explain themselves.
  useEffect(() => {
    const onError = (e: ErrorEvent | PromiseRejectionEvent) => {
      const err = "reason" in e ? e.reason : e.error;
      if (err instanceof ReadOnlyError) {
        e.preventDefault();
        flash(err.message);
      }
    };
    window.addEventListener("error", onError);
    window.addEventListener("unhandledrejection", onError);
    return () => {
      window.removeEventListener("error", onError);
      window.removeEventListener("unhandledrejection", onError);
    };
  }, [flash]);

  const openProject = useCallback(async () => {
    if (!confirmLeave()) return;
    const path = await openDialog({ filters: [{ name: "Collab DAW project", extensions: ["cdaw"] }] });
    if (typeof path !== "string") return;
    try {
      const file = JSON.parse(await engine.readProjectFile(path)) as SavedFile;
      if (file.format !== PROJECT_FILE_FORMAT) throw new Error("not a Collab DAW project");
      const loaded = docFromJSON(file.project, file.versions);
      loadNotes(loaded.doc, file.notes);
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
      const file: SavedFile = {
        format: PROJECT_FILE_FORMAT,
        project: docToJSON(doc),
        versions: versionsJSON(doc),
        notes: notesJSON(doc),
      };
      await engine.writeProjectFile(path, JSON.stringify(file, null, 2));
      setFilePath(path);
      setDirty(false);
      flash(`Saved ${baseName(path)}`);
    } catch (e) {
      flash(`Couldn't save: ${e}`);
    }
  }, [doc, filePath, project.meta.name, flash]);

  const openVersionCopy = useCallback(
    (id: Id) => {
      const json = versionProject(doc, id);
      if (!json || !confirmLeave()) return;
      const loaded = docFromJSON(json);
      switchDoc(loaded.doc, loaded.legacyPaths);
      setFilePath(null);
      setDirty(true);
      flash("Opened the version as a new local project.");
    },
    [doc, confirmLeave, switchDoc, flash],
  );

  // ------------------------------------------------------------- keyboard

  // Keys mode: the computer keyboard plays the MIDI target.
  const heldKeys = useRef(new Map<string, number>());
  useEffect(() => {
    if (!keysMode) return;
    const typing = (e: KeyboardEvent) => {
      const t = e.target as HTMLElement;
      return (t.tagName === "INPUT" && (t as HTMLInputElement).type !== "range") || t.tagName === "TEXTAREA";
    };
    const down = (e: KeyboardEvent) => {
      if (typing(e) || e.metaKey || e.ctrlKey || e.altKey) return;
      const key = e.key.toLowerCase();
      if (key === "z" || key === "x") {
        e.preventDefault();
        e.stopImmediatePropagation();
        setKeysOctave((o) => Math.min(8, Math.max(0, o + (key === "x" ? 1 : -1))));
        return;
      }
      const offset = KEY_NOTES[key];
      if (offset === undefined) return;
      e.preventDefault();
      e.stopImmediatePropagation();
      if (e.repeat || heldKeys.current.has(key)) return;
      const pitch = Math.min(127, (keysOctave + 1) * 12 + offset);
      heldKeys.current.set(key, pitch);
      void engine.midiNote(pitch, 100);
    };
    const up = (e: KeyboardEvent) => {
      const key = e.key.toLowerCase();
      const pitch = heldKeys.current.get(key);
      if (pitch === undefined) return;
      heldKeys.current.delete(key);
      void engine.midiNote(pitch, 0);
    };
    // Capture phase, so these keys don't also trigger shortcuts (S splits).
    window.addEventListener("keydown", down, true);
    window.addEventListener("keyup", up, true);
    return () => {
      window.removeEventListener("keydown", down, true);
      window.removeEventListener("keyup", up, true);
      for (const pitch of heldKeys.current.values()) void engine.midiNote(pitch, 0);
      heldKeys.current.clear();
    };
  }, [keysMode, keysOctave]);

  const zoomBy = useCallback(
    (factor: number) =>
      setPxPerQuarter((z) => Math.min(MAX_PX_PER_QUARTER, Math.max(MIN_PX_PER_QUARTER, z * factor))),
    [],
  );

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      const target = e.target as HTMLElement;
      if ((target.tagName === "INPUT" && (target as HTMLInputElement).type !== "range") || target.tagName === "TEXTAREA") return;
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
      } else if (key === "m" && !mod && !isDocReadOnly(doc)) {
        e.preventDefault();
        addMarkerAtPlayhead();
      } else if (key === "c" && !mod && canNote) {
        e.preventDefault();
        startComment();
      } else if (key === "l" && !mod) {
        e.preventDefault();
        setLooping((on) => !on);
      } else if ((key === "," || key === ".") && !mod) {
        e.preventDefault();
        jumpToMarker(key === "." ? 1 : -1);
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
    addMarkerAtPlayhead,
    jumpToMarker,
    canNote,
    startComment,
  ]);

  // ---------------------------------------------------------------- render

  const status = audioInfo
    ? audioInfo.device
      ? `${audioInfo.device} · ${audioInfo.sampleRate / 1000} kHz`
      : `No audio output, playing silently (${audioInfo.error ?? "no device"})`
    : "Starting audio…";

  return (
    <AutomationContext.Provider value={automationApi}>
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
        onTempo={(bpm) => setTempoAt(doc, tempo.secondsToTick(transport.seconds), bpm)}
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
        looping={looping}
        onLooping={setLooping}
        hasLoopRange={validLoop(project) !== undefined}
        exporter={
          <ExportPanel
            project={project}
            tempo={tempo}
            deviceRate={audioInfo?.sampleRate ?? 48000}
            canExport={engine.native}
            onBounced={placeBounce}
            onMessage={flash}
          />
        }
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
            midiInput={midiInput}
            midiError={midiError}
            listMidiInputs={engine.listMidiInputs}
          />
        }
        collab={
          <>
            <JamPanel
              state={jamState}
              stats={jamStats}
              options={jamOptions}
              onOptions={updateJamOptions}
              othersJamming={peers.filter((p) => p.jamming).length}
              inputOpen={!!input}
              canJam={!!jam && (sessionStatus === "connected" || sessionStatus === "readonly")}
              onJoin={() => jam?.join()}
              onLeave={() => void jam?.leave()}
            />
            <SharePanel
              account={account}
              user={user}
              services={services}
              onServices={(next) => {
                saveServices(next);
                setSession(null);
                setServices(next);
              }}
              settings={collabSettings}
              onSettings={setCollabSettings}
              project={sharedProject}
              status={sessionStatus}
              peers={peers}
              me={me}
              onShare={shareProject}
              onOpen={(id) => void openSharedProject(id).catch((e) => flash(String(e)))}
              onJoinInvite={joinWithInvite}
              onDisconnect={leaveProject}
              onError={flash}
            />
          </>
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
        onAddTrack={(kind: TrackKind) => setFocusedTrack(addTrack(doc, { kind }))}
        onOpenClip={openInEditor}
        focusedTrack={focusedTrack}
        onFocusTrack={setFocusedTrack}
        armFor={armFor}
        armedBy={armedBy}
        liveTakes={liveTakes}
        playheadSeconds={playheadSeconds}
        following={following && transport.playing}
        lanesShown={lanesShown}
        onLanesShown={showLanes}
        pluginParams={(slot) => plugins.params.get(slot)}
        writeLanes={writeLanes}
        onWriteLane={setWriteLane}
        readOnly={isDocReadOnly(doc)}
        looping={looping}
        onAddMarker={addMarkerAtPlayhead}
        comments={notes.comments}
        onOpenComment={openComment}
        onAddComment={canNote ? startComment : undefined}
        focusedComment={bottomTab === "comments" ? focusedComment : null}
      />
      <section className={`bottom-panel${bottomTab ? " open" : ""}`}>
        <div className="bottom-tabs" role="tablist">
          {(
            [
              ["mixer", "Mixer"],
              ["editor", "Piano roll"],
              ["versions", "Versions"],
              ["comments", "Comments"],
              ["chat", "Chat"],
            ] as const
          ).map(([tab, label]) => (
            <button
              key={tab}
              role="tab"
              aria-selected={bottomTab === tab}
              className={`tab${bottomTab === tab ? " on" : ""}`}
              onClick={() => setBottomTab(bottomTab === tab ? null : tab)}
            >
              {label}
              {tab === "comments" && openComments > 0 && <span className="tab-count">{openComments}</span>}
              {tab === "chat" && unread > 0 && bottomTab !== "chat" && <span className="tab-count unread">{unread}</span>}
            </button>
          ))}
          <span className="bottom-spacer" />
          <span className="midi-target muted">
            {midiTarget ? `MIDI → ${project.tracks[midiTarget]?.name}` : "MIDI → select an instrument track"}
            {midiInput ? ` · ${midiInput.name}` : ""}
          </span>
          <button
            className={`toggle keys${keysMode ? " on" : ""}`}
            onClick={() => setKeysMode((k) => !k)}
            title="Play notes with the computer keyboard: A–K are white keys, W E T Y U black keys, Z/X change octave"
            aria-pressed={keysMode}
          >
            ⌨ Keys{keysMode ? ` · C${keysOctave}` : ""}
          </button>
        </div>
        {bottomTab === "mixer" && (
          <Mixer
            doc={doc}
            project={project}
            plugins={plugins}
            freezes={pluginSync}
            meters={transport.meters}
            focusedTrack={focusedTrack}
            onFocusTrack={setFocusedTrack}
          />
        )}
        {bottomTab === "editor" &&
          (openClip ? (
            <PianoRoll
              doc={doc}
              project={project}
              tempo={tempo}
              clip={openClip}
              snapEnabled={snapEnabled}
              onPreview={(pitch, velocity) => void engine.midiNote(pitch, velocity)}
              playheadSeconds={playheadSeconds}
            />
          ) : (
            <div className="piano-roll empty-hint">
              Double-click a MIDI clip to edit its notes. Add an instrument track, then double-click its lane to make
              a clip.
            </div>
          ))}
        {bottomTab === "versions" && (
          <VersionsPanel doc={doc} author={me.name} onOpenCopy={openVersionCopy} onMessage={flash} />
        )}
        {bottomTab === "comments" && (
          <CommentsPanel
            notes={notes}
            project={project}
            tempo={tempo}
            target={noteTarget}
            canComment={canNote}
            draft={commentDraft}
            onDraft={setCommentDraft}
            focused={focusedComment}
            onFocus={setFocusedComment}
            onSeekTick={(tick) => seek(tempo.tickToSeconds(tick))}
            onMessage={flash}
          />
        )}
        {bottomTab === "chat" && <ChatPanel notes={notes} target={noteTarget} canChat={canNote} onMessage={flash} />}
      </section>
      <footer className="statusbar">
        <span className={audioInfo?.device ? "ok" : "warn"}>{status}</span>
        <span className="hint">
          Space play · R record · S split · M marker · C comment · , . jump · L loop · ⌘/Ctrl+D duplicate · Del delete · Alt-drag to bypass snap
        </span>
        {busy && <span className="busy">{busy}</span>}
        {waitingCount > 0 && <span className="busy">Fetching {waitingCount} audio file(s)…</span>}
        {missingCount > 0 && <span className="warn">{missingCount} audio file(s) missing</span>}
        {plugins.list.scanning && (
          <span className="busy">Scanning plugins{scanningName ? `: ${scanningName}` : "…"}</span>
        )}
        {pluginSync.rendering.size > 0 && <span className="busy">Freezing {pluginSync.rendering.size} track(s)…</span>}
        {pluginSync.missing.length > 0 && (
          <span className="warn" title={pluginSync.missing.join("\n")}>
            {pluginSync.missing.length} plugin(s) not installed here
          </span>
        )}
        {engine.native && !plugins.list.hostFound && <span className="warn">Plugin host missing: plugins are off</span>}
        {message && <span className="message">{message}</span>}
      </footer>
    </div>
    </AutomationContext.Provider>
  );
}
