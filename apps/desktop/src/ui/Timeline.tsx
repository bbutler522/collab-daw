import { useEffect, useRef, useState } from "react";
import type * as Y from "yjs";
import type { AssetStatus } from "../collab/useAssetSync";
import { type Peer, peerPlayheadTick } from "../collab/presence";
import { addMidiClip, moveClip, setClipSourceBpm, setClipStretch, updateClip } from "../project/doc";
import type { TempoMap } from "../project/tempo";
import type { Clip, Id, Peaks, ProjectJSON, Track, TrackKind } from "../project/types";
import { assetSeconds } from "../project/types";
import {
  HEADER_WIDTH,
  RULER_HEIGHT,
  TRACK_HEIGHT,
  type View,
  gridTicks,
  pxToTick,
  snap,
  tickToPx,
} from "./geometry";
import type { ParamInfo } from "../engine/bridge";
import {
  type AutomationOwner,
  type LaneDef,
  automationOf,
  laneDefs,
  ownerKey,
  usedLanes,
} from "../project/automation";
import { AutomationLane, LANE_HEIGHT } from "./AutomationLane";
import { MarkerBar } from "./MarkerBar";
import { TempoBar } from "./TempoBar";
import { sortedMarkers, validLoop } from "../project/markers";
import type { Comment } from "../project/notes";
import { CommentPin } from "./CommentPin";
import { type ArmControl, TrackHeader } from "./TrackHeader";
import { Waveform } from "./Waveform";

/** A take being recorded on a track, by this person or someone else. */
export interface LiveTake {
  trackId: Id;
  startTick: number;
  endTick: number;
  label: string;
}

export interface Selection {
  trackId: Id;
  clipId: Id;
}

interface Props {
  doc: Y.Doc;
  project: ProjectJSON;
  tempo: TempoMap;
  view: View;
  snapEnabled: boolean;
  peaks: Map<Id, Peaks>;
  assetStatus: Map<Id, AssetStatus>;
  /** Other people in a shared project. */
  peers: Peer[];
  /** This person's pointer over the timeline, for presence. */
  onCursor(cursor: { tick: number; trackId: Id | null } | null): void;
  selection: Selection | null;
  onSelect(sel: Selection | null): void;
  onSeek(seconds: number): void;
  onAddTrack(kind: TrackKind): void;
  /** Opens a MIDI clip in the piano roll. */
  onOpenClip(sel: Selection): void;
  /** The track live MIDI and the mixer focus on. */
  focusedTrack: Id | null;
  onFocusTrack(trackId: Id): void;
  /** This person's arm control for a track (absent outside the desktop app). */
  armFor?(trackId: Id): ArmControl | undefined;
  /** Other people who armed each track. */
  armedBy?: Map<Id, { name: string; color: string; active: boolean }[]>;
  liveTakes?: LiveTake[];
  /** Returns playhead seconds, interpolated; read every animation frame. */
  playheadSeconds(): number;
  following: boolean;
  /** Automation lanes this person shows, by `ownerKey`. */
  lanesShown: Map<string, string[]>;
  onLanesShown(owner: AutomationOwner, lanes: string[] | null): void;
  /** A loaded plugin slot's parameters (for plugin automation lanes). */
  pluginParams(slot: string): ParamInfo[] | undefined;
  /** Lanes in Write, as `${ownerKey}|${lane}`. */
  writeLanes: Set<string>;
  onWriteLane(owner: AutomationOwner, lane: string, on: boolean): void;
  readOnly: boolean;
  /** Whether this person's playback loops over the loop range. */
  looping: boolean;
  /** Adds a marker at the playhead. */
  onAddMarker(): void;
  comments: Record<Id, Comment>;
  onOpenComment(id: Id): void;
  /** Starts a comment at the playhead (absent when this person can't comment). */
  onAddComment?(): void;
  /** The comment open in the panel, highlighted here. */
  focusedComment: Id | null;
}

type DragMode = "move" | "trim-start" | "trim-end";

interface Drag {
  mode: DragMode;
  trackId: Id;
  clipId: Id;
  pointerX: number;
  orig: Clip;
  /** Live preview values while dragging; committed on release. */
  preview: Clip;
  targetTrack: Id;
}

const EDGE_PX = 7;
const MIN_CLIP_TICKS = 30;

/** On a selected audio clip: follow the tempo, and the tempo it was played at. */
function ClipStretchTools(p: {
  stretch: Clip["stretch"];
  onFollow(on: boolean): void;
  onBpm(bpm: number): void;
}) {
  const [text, setText] = useState(p.stretch ? String(p.stretch.bpm) : "");
  useEffect(() => setText(p.stretch ? String(p.stretch.bpm) : ""), [p.stretch]);
  const commit = () => {
    const n = Number(text);
    if (p.stretch && n >= 20 && n <= 400 && n !== p.stretch.bpm) p.onBpm(n);
    else setText(p.stretch ? String(p.stretch.bpm) : "");
  };
  return (
    <div className="clip-tools" onPointerDown={(e) => e.stopPropagation()} onDoubleClick={(e) => e.stopPropagation()}>
      <button
        className={`toggle stretch${p.stretch ? " on" : ""}`}
        onClick={() => p.onFollow(!p.stretch)}
        aria-pressed={!!p.stretch}
        title={
          p.stretch
            ? "Follows the tempo, stretched without changing pitch. Click to play at its own speed."
            : "Follow the tempo: stretch this audio to stay in time when the tempo changes"
        }
      >
        ⇿ Follow tempo
      </button>
      {p.stretch && (
        <label title="The tempo this audio was played at">
          at
          <input
            type="number"
            min={20}
            max={400}
            step="0.01"
            value={text}
            onChange={(e) => setText(e.target.value)}
            onBlur={commit}
            onKeyDown={(e) => {
              e.stopPropagation();
              if (e.key === "Enter") (e.target as HTMLInputElement).blur();
            }}
            aria-label="Source tempo in BPM"
          />
          BPM
        </label>
      )}
    </div>
  );
}

export function Timeline(props: Props) {
  const { project, tempo, view, doc } = props;
  const scrollRef = useRef<HTMLDivElement>(null);
  const playheadRef = useRef<HTMLDivElement>(null);
  const [drag, setDragState] = useState<Drag | null>(null);
  const peerPlayheads = useRef(new Map<number, HTMLDivElement>());
  const peersRef = useRef(props.peers);
  peersRef.current = props.peers;
  // Pointer handlers live on window during a drag (the clip element can
  // move to another lane and remount), so they read the drag from a ref.
  const dragRef = useRef<Drag | null>(null);
  const setDrag = (d: Drag | null) => {
    dragRef.current = d;
    setDragState(d);
  };

  const tracks = Object.entries(project.tracks).sort(
    ([a, ta], [b, tb]) => ta.order - tb.order || a.localeCompare(b),
  );
  const tpq = project.meta.ticksPerQuarter;
  const grid = gridTicks(view, tempo);

  // Content is at least a few bars past the last clip, and fills the window.
  const endTick = Math.max(
    ...tracks.flatMap(([, t]) => Object.values(t.clips).map((c) => c.startTick + c.lengthTicks)),
    ...Object.values(project.markers ?? {}).map((m) => m.tick),
    project.loop?.endTick ?? 0,
    0,
  );
  const contentTicks = endTick + tempo.ticksPerBar() * 16;
  const contentWidth = tickToPx(view, contentTicks);

  // Playhead: positioned directly in an animation loop, not through React.
  useEffect(() => {
    let raf = 0;
    const tick = () => {
      const secs = props.playheadSeconds();
      const x = tickToPx(view, tempo.secondsToTick(secs));
      if (playheadRef.current) playheadRef.current.style.transform = `translateX(${x}px)`;
      for (const peer of peersRef.current) {
        const el = peerPlayheads.current.get(peer.clientId);
        const t = peerPlayheadTick(peer, tempo);
        if (el && t !== null) el.style.transform = `translateX(${tickToPx(view, t)}px)`;
      }
      const scroller = scrollRef.current;
      if (scroller && props.following) {
        const laneLeft = scroller.scrollLeft;
        const laneWidth = scroller.clientWidth - HEADER_WIDTH;
        if (x > laneLeft + laneWidth * 0.9 || x < laneLeft) {
          scroller.scrollLeft = Math.max(0, x - laneWidth * 0.1);
        }
      }
      raf = requestAnimationFrame(tick);
    };
    raf = requestAnimationFrame(tick);
    return () => cancelAnimationFrame(raf);
  }, [props.playheadSeconds, props.following, view, tempo]);

  // ------------------------------------------------------------ dragging

  /** Seconds of source per clip tick. */
  function sourceSecsPerTick(clip: Clip): number {
    return clip.stretch ? 60 / (clip.stretch.bpm * tpq) : tempo.secondsPerTickAt(clip.startTick);
  }

  function sourceTicks(clip: Clip): number {
    if (clip.source.kind !== "audio") return Infinity;
    const asset = project.assets[clip.source.assetId];
    if (!asset) return Infinity;
    return assetSeconds(asset) / sourceSecsPerTick(clip);
  }

  function beginDrag(e: React.PointerEvent, trackId: Id, clipId: Id, clip: Clip) {
    if (e.button !== 0) return;
    e.stopPropagation();
    props.onSelect({ trackId, clipId });
    const rect = (e.currentTarget as HTMLElement).getBoundingClientRect();
    const fromLeft = e.clientX - rect.left;
    const fromRight = rect.right - e.clientX;
    const mode: DragMode =
      fromLeft < EDGE_PX ? "trim-start" : fromRight < EDGE_PX ? "trim-end" : "move";
    e.preventDefault();
    const move = (ev: PointerEvent) => onDragMove(ev);
    const up = () => {
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", up);
      window.removeEventListener("pointercancel", up);
      endDrag();
    };
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", up);
    window.addEventListener("pointercancel", up);
    setDrag({
      mode,
      trackId,
      clipId,
      pointerX: e.clientX,
      orig: clip,
      preview: clip,
      targetTrack: trackId,
    });
  }

  function onDragMove(e: PointerEvent) {
    const drag = dragRef.current;
    if (!drag) return;
    const dTicks = pxToTick(view, e.clientX - drag.pointerX);
    const useSnap = props.snapEnabled && !e.altKey;
    const o = drag.orig;
    let preview = o;
    let targetTrack = drag.targetTrack;

    if (drag.mode === "move") {
      const start = Math.max(0, snap(o.startTick + dTicks, grid, useSnap));
      preview = { ...o, startTick: start };
      // Vertical: whichever lane is under the pointer.
      const lane = document
        .elementsFromPoint(e.clientX, e.clientY)
        .find((el) => el instanceof HTMLElement && el.dataset.laneTrack) as
        | HTMLElement
        | undefined;
      if (lane?.dataset.laneTrack) targetTrack = lane.dataset.laneTrack;
    } else if (drag.mode === "trim-start") {
      let start = snap(o.startTick + dTicks, grid, useSnap);
      // Can't reveal audio before the file starts, or invert the clip.
      start = Math.max(start, o.startTick - o.offsetTicks, 0);
      start = Math.min(start, o.startTick + o.lengthTicks - MIN_CLIP_TICKS);
      const d = start - o.startTick;
      preview = {
        ...o,
        startTick: start,
        offsetTicks: o.offsetTicks + d,
        lengthTicks: o.lengthTicks - d,
      };
    } else {
      let end = snap(o.startTick + o.lengthTicks + dTicks, grid, useSnap);
      end = Math.max(end, o.startTick + MIN_CLIP_TICKS);
      end = Math.min(end, o.startTick + sourceTicks(o) - o.offsetTicks);
      preview = { ...o, lengthTicks: Math.round(end - o.startTick) };
    }
    setDrag({ ...drag, preview, targetTrack });
  }

  function endDrag() {
    const drag = dragRef.current;
    if (!drag) return;
    const { trackId, clipId, preview, orig, targetTrack } = drag;
    setDrag(null);
    if (drag.mode === "move") {
      if (preview.startTick !== orig.startTick || targetTrack !== trackId) {
        moveClip(doc, trackId, clipId, targetTrack, preview.startTick);
        props.onSelect({ trackId: targetTrack, clipId });
      }
    } else if (
      preview.startTick !== orig.startTick ||
      preview.lengthTicks !== orig.lengthTicks
    ) {
      updateClip(doc, trackId, clipId, {
        startTick: preview.startTick,
        offsetTicks: preview.offsetTicks,
        lengthTicks: preview.lengthTicks,
      });
    }
  }

  /** "2 inputs" for a bus. */
  function busInputs(busId: Id): string {
    const n = Object.values(project.tracks).filter(
      (t) => t.output === busId || Object.values(t.sends ?? {}).some((s) => s.target === busId),
    ).length;
    return n === 0 ? "nothing routed here yet" : `${n} input${n === 1 ? "" : "s"}`;
  }

  // ------------------------------------------------------------- seeking

  function seekFromEvent(e: React.PointerEvent, el: HTMLElement) {
    const x = e.clientX - el.getBoundingClientRect().left;
    const tick = snap(pxToTick(view, x), grid, props.snapEnabled && !e.altKey);
    props.onSeek(tempo.tickToSeconds(Math.max(0, tick)));
  }

  // -------------------------------------------------------------- render

  function renderMidiClip(trackId: Id, track: Track, clipId: Id, stored: Clip) {
    const dragging = drag?.clipId === clipId;
    const clip = dragging ? drag.preview : stored;
    if (clip.source.kind !== "midi") return null;
    const x = tickToPx(view, clip.startTick);
    const w = Math.max(2, tickToPx(view, clip.lengthTicks));
    const selected = props.selection?.clipId === clipId;
    const selectedBy = props.peers.find((p) => p.selection?.clipId === clipId);
    const notes = Object.values(clip.source.notes).filter(
      (n) => n.startTick + n.lengthTicks > clip.offsetTicks && n.startTick < clip.offsetTicks + clip.lengthTicks,
    );
    const pitches = notes.map((n) => n.pitch);
    const lo = Math.min(...pitches, 60) - 2;
    const hi = Math.max(...pitches, 72) + 2;
    const h = TRACK_HEIGHT - 26;
    const rowH = h / (hi - lo + 1);
    return (
      <div
        key={clipId}
        className={`clip midi${selected ? " selected" : ""}${dragging ? " dragging" : ""}${selectedBy ? " peer-selected" : ""}`}
        style={{
          left: x,
          width: w,
          ["--track-color" as string]: track.color,
          ...(selectedBy ? { ["--peer-color" as string]: selectedBy.user.color } : {}),
        }}
        onPointerDown={(e) => beginDrag(e, trackId, clipId, stored)}
        onDoubleClick={(e) => {
          e.stopPropagation();
          props.onOpenClip({ trackId, clipId });
        }}
        title="Double-click to edit notes"
      >
        <div className="clip-label">
          {notes.length === 0 ? "Empty MIDI clip" : `${notes.length} note${notes.length === 1 ? "" : "s"}`}
        </div>
        {selectedBy && <div className="peer-select-tag">{selectedBy.user.name}</div>}
        <svg className="midi-notes" width={w} height={h} aria-hidden="true">
          {notes.map((n, i) => (
            <rect
              key={i}
              x={tickToPx(view, n.startTick - clip.offsetTicks)}
              y={(hi - n.pitch) * rowH}
              width={Math.max(1.5, tickToPx(view, n.lengthTicks))}
              height={Math.max(1.5, rowH - 0.5)}
              rx={1}
              fill={track.color}
            />
          ))}
        </svg>
        <div className="trim-handle left" />
        <div className="trim-handle right" />
      </div>
    );
  }

  function renderClip(trackId: Id, track: Track, clipId: Id, stored: Clip) {
    if (stored.source.kind === "midi") return renderMidiClip(trackId, track, clipId, stored);
    const dragging = drag?.clipId === clipId;
    const clip = dragging ? drag.preview : stored;
    if (clip.source.kind !== "audio") return null;
    const asset = project.assets[clip.source.assetId];
    const x = tickToPx(view, clip.startTick);
    const w = Math.max(2, tickToPx(view, clip.lengthTicks));
    const spt = sourceSecsPerTick(clip);
    const selected = props.selection?.clipId === clipId;
    const status = props.assetStatus.get(clip.source.assetId);
    const missing = status === "missing" || !asset;
    const waiting = status === "downloading" || status === "waiting";
    const selectedBy = props.peers.find((p) => p.selection?.clipId === clipId);
    return (
      <div
        key={clipId}
        className={`clip${selected ? " selected" : ""}${dragging ? " dragging" : ""}${missing ? " missing" : ""}${waiting ? " waiting" : ""}${selectedBy ? " peer-selected" : ""}`}
        style={{
          left: x,
          width: w,
          ["--track-color" as string]: track.color,
          ...(selectedBy ? { ["--peer-color" as string]: selectedBy.user.color } : {}),
        }}
        onPointerDown={(e) => beginDrag(e, trackId, clipId, stored)}
        title={asset?.name}
      >
        <div className={`clip-label${waiting ? " waiting" : ""}`}>
          {clip.stretch && !selected && (
            <span className="stretch-badge" title={`Follows the tempo (played at ${clip.stretch.bpm} BPM)`}>
              ⇿{" "}
            </span>
          )}
          {missing ? "⚠ missing: " : ""}
          {waiting ? (status === "downloading" ? "downloading… " : "waiting for audio… ") : ""}
          {asset?.name ?? "unknown audio"}
        </div>
        {selected && !props.readOnly && (
          <ClipStretchTools
            stretch={clip.stretch}
            onFollow={(on) => setClipStretch(doc, trackId, clipId, on)}
            onBpm={(bpm) => setClipSourceBpm(doc, trackId, clipId, bpm)}
          />
        )}
        {selectedBy && <div className="peer-select-tag">{selectedBy.user.name}</div>}
        <Waveform
          peaks={props.peaks.get(clip.source.assetId)}
          offsetSecs={clip.offsetTicks * spt}
          durationSecs={clip.lengthTicks * spt}
          width={w}
          height={TRACK_HEIGHT - 22}
          color={track.color}
        />
        <div className="trim-handle left" />
        <div className="trim-handle right" />
      </div>
    );
  }

  // Ruler marks: bars always, beats when there is room.
  const perBar = tempo.ticksPerBar();
  const barPx = tickToPx(view, perBar);
  const barStep = barPx >= 48 ? 1 : barPx >= 12 ? 4 : 16;
  const showBeats = tickToPx(view, tpq) >= 16;
  const marks: React.ReactNode[] = [];
  // Bars follow time signature changes.
  for (let bar = 0; tempo.barStart(bar) <= contentTicks; bar++) {
    const start = tempo.barStart(bar);
    const x = tickToPx(view, start);
    if (bar % barStep === 0) {
      marks.push(
        <div key={`b${bar}`} className="ruler-bar" style={{ left: x }}>
          {bar + 1}
        </div>,
      );
    }
    if (showBeats) {
      const { ticksPerBar, timeSig } = tempo.barAt(start);
      const beat = (tpq * 4) / Math.max(1, timeSig[1]);
      for (let b = beat; b < ticksPerBar - 1; b += beat) {
        marks.push(
          <div key={`b${bar}-${b}`} className="ruler-beat" style={{ left: x + tickToPx(view, b) }} />,
        );
      }
    }
  }

  const gridPx = tickToPx(view, showBeats ? tpq : perBar * barStep);
  const barGridPx = tickToPx(view, perBar * barStep);

  // ---------------------------------------------------------- automation

  function toggleLanes(owner: AutomationOwner) {
    const key = ownerKey(owner);
    if (props.lanesShown.has(key)) return props.onLanesShown(owner, null);
    const used = usedLanes(automationOf(project, owner));
    props.onLanesShown(owner, used.length ? used : ["volume"]);
  }

  function renderLanes(owner: AutomationOwner, color: string, prefix = "") {
    const shown = props.lanesShown.get(ownerKey(owner));
    if (!shown) return null;
    const defs: LaneDef[] = laneDefs(project, owner, props.pluginParams).map((d) =>
      prefix ? { ...d, label: prefix + d.label } : d,
    );
    const points = automationOf(project, owner);
    const lanes = shown.filter((k) => defs.some((d) => d.key === k));
    const next = defs.find((d) => !lanes.includes(d.key));
    return (
      <>
        {lanes.map((key, i) => (
          <AutomationLane
            key={`${ownerKey(owner)}|${key}`}
            doc={doc}
            owner={owner}
            def={defs.find((d) => d.key === key)!}
            defs={defs.filter((d) => d.key === key || !lanes.includes(d.key))}
            points={points}
            color={color}
            view={view}
            tempo={tempo}
            snapEnabled={props.snapEnabled}
            contentWidth={contentWidth}
            gridPx={gridPx}
            barGridPx={barGridPx}
            writing={props.writeLanes.has(`${ownerKey(owner)}|${key}`)}
            onWriting={(on) => props.onWriteLane(owner, key, on)}
            onChangeLane={(lane) => props.onLanesShown(owner, lanes.map((k, j) => (j === i ? lane : k)))}
            onHide={() => {
              const rest = lanes.filter((k) => k !== key);
              props.onLanesShown(owner, rest.length ? rest : null);
            }}
            onAddLane={next ? () => props.onLanesShown(owner, [...lanes, next.key]) : undefined}
            readOnly={props.readOnly}
          />
        ))}
      </>
    );
  }

  const loop = validLoop(project);

  /** Open comments on a track (or the whole song, null) as pins. */
  function pinsFor(trackId: Id | null) {
    return Object.entries(props.comments)
      .filter(([id, c]) => (c.trackId ?? null) === trackId && (!c.resolved || id === props.focusedComment))
      .map(([id, c]) => (
        <CommentPin
          key={id}
          comment={c}
          x={tickToPx(view, c.tick)}
          focused={id === props.focusedComment}
          onOpen={() => props.onOpenComment(id)}
        />
      ));
  }

  // Where each track's row starts, for collaborators' pointers.
  const rowTops = new Map<Id, number>();
  {
    let y = 0;
    for (const [id] of tracks) {
      rowTops.set(id, y);
      y += TRACK_HEIGHT + (props.lanesShown.get(id)?.length ?? 0) * LANE_HEIGHT;
    }
  }

  return (
    <div className="timeline" ref={scrollRef}>
      <div className="timeline-inner" style={{ width: contentWidth + HEADER_WIDTH }}>
        <div className="ruler-row">
          <div className="corner">
            <span>Tracks</span>
            <span className="corner-buttons">
              {!props.readOnly && (
                <button className="add-marker" onClick={props.onAddMarker} title="Add a marker at the playhead (M)">
                  + Marker
                </button>
              )}
              {props.onAddComment && (
                <button
                  className="add-marker"
                  onClick={props.onAddComment}
                  title="Comment at the playhead, on the selected track (C)"
                >
                  + Comment
                </button>
              )}
            </span>
          </div>
          <div className="ruler-stack" style={{ width: contentWidth }}>
            <MarkerBar
              doc={doc}
              project={project}
              view={view}
              tempo={tempo}
              grid={grid}
              snapEnabled={props.snapEnabled}
              width={contentWidth}
              looping={props.looping}
              onSeekTick={(tick) => props.onSeek(tempo.tickToSeconds(tick))}
              readOnly={props.readOnly}
            >
              {pinsFor(null)}
            </MarkerBar>
            <TempoBar doc={doc} tempo={tempo} view={view} width={contentWidth} readOnly={props.readOnly} />
            <div
              className="ruler"
              style={{ width: contentWidth, height: RULER_HEIGHT }}
              onPointerDown={(e) => seekFromEvent(e, e.currentTarget)}
            >
              {marks}
            </div>
          </div>
        </div>

        <div
          className="rows"
          onPointerMove={(e) => {
            const target = e.target as HTMLElement;
            if (target.closest(".track-header")) return props.onCursor(null);
            const rect = e.currentTarget.getBoundingClientRect();
            const tick = Math.max(0, Math.round(pxToTick(view, e.clientX - rect.left - HEADER_WIDTH)));
            const lane = target.closest("[data-lane-track]") as HTMLElement | null;
            props.onCursor({ tick, trackId: lane?.dataset.laneTrack ?? null });
          }}
          onPointerLeave={() => props.onCursor(null)}
        >
          {tracks.map(([trackId, track]) => (
            <div className="track-group" key={trackId}>
              <div className="track-row" style={{ height: TRACK_HEIGHT }}>
                <TrackHeader
                  doc={doc}
                  trackId={trackId}
                  track={track}
                  arm={track.kind === "bus" ? undefined : props.armFor?.(trackId)}
                  armedBy={props.armedBy?.get(trackId)}
                  focused={props.focusedTrack === trackId}
                  onFocus={() => props.onFocusTrack(trackId)}
                  automation={{
                    lanes: usedLanes(track.automation ?? {}).length,
                    open: props.lanesShown.has(trackId),
                    onToggle: () => toggleLanes(trackId),
                  }}
                />
                <div
                  className={`lane${track.kind === "bus" ? " bus" : ""}${drag && drag.targetTrack === trackId && drag.mode === "move" ? " drop-target" : ""}`}
                  data-lane-track={track.kind === "bus" ? undefined : trackId}
                  style={{
                    width: contentWidth,
                    backgroundSize: `${gridPx}px 100%, ${barGridPx}px 100%`,
                  }}
                  onPointerDown={(e) => {
                    props.onSelect(null);
                    props.onFocusTrack(trackId);
                    seekFromEvent(e, e.currentTarget);
                  }}
                  onDoubleClick={(e) => {
                    if (track.kind !== "instrument") return;
                    // A one-bar MIDI clip where the bar starts.
                    const x = e.clientX - e.currentTarget.getBoundingClientRect().left;
                    const at = tempo.barAt(Math.max(0, pxToTick(view, x)));
                    const clipId = addMidiClip(doc, trackId, at.start, at.ticksPerBar);
                    props.onSelect({ trackId, clipId });
                    props.onOpenClip({ trackId, clipId });
                  }}
                >
                  {track.kind === "bus" && (
                    <div className="bus-hint">
                      Bus · {busInputs(trackId)} · open the mixer to add effects
                    </div>
                  )}
                  {track.kind === "instrument" && Object.keys(track.clips).length === 0 && (
                    <div className="bus-hint">Double-click to add a MIDI clip, or arm and record</div>
                  )}
                  {Object.entries(track.clips)
                    .filter(([id]) => !(drag?.clipId === id && drag.targetTrack !== trackId))
                    .map(([clipId, clip]) => renderClip(trackId, track, clipId, clip))}
                  {drag && drag.targetTrack === trackId && drag.trackId !== trackId
                    ? renderClip(trackId, track, drag.clipId, drag.orig)
                    : null}
                  {pinsFor(trackId)}
                  {props.liveTakes
                    ?.filter((t) => t.trackId === trackId)
                    .map((t, i) => (
                      <div
                        key={`live${i}`}
                        className="live-take"
                        style={{
                          left: tickToPx(view, t.startTick),
                          width: Math.max(2, tickToPx(view, t.endTick - t.startTick)),
                        }}
                      >
                        <span>● {t.label}</span>
                      </div>
                    ))}
                </div>
              </div>
              {renderLanes(trackId, track.color)}
            </div>
          ))}
          {renderLanes(null, "#94a3b8", "Master · ")}

          <div className="track-row add-row">
            <div className="track-header add-track">
              <span>Add</span>
              <button onClick={() => props.onAddTrack("audio")} title="Add an audio track">
                + Audio
              </button>
              <button onClick={() => props.onAddTrack("instrument")} title="Add an instrument track with the built-in synth">
                + Instrument
              </button>
              <button onClick={() => props.onAddTrack("bus")} title="Add a bus for groups and shared effects">
                + Bus
              </button>
              <button
                className={`toggle auto wide${props.lanesShown.has("master") ? " on" : ""}${usedLanes(project.master.automation ?? {}).length ? " has" : ""}`}
                onClick={() => toggleLanes(null)}
                title="Automation lanes for the master"
                aria-pressed={props.lanesShown.has("master")}
              >
                A master
              </button>
            </div>
            <div className="lane empty" style={{ width: contentWidth }}>
              {tracks.length === 0 && (
                <div className="empty-hint">
                  Import audio or drop files anywhere to start arranging.
                </div>
              )}
            </div>
          </div>

          <div className="playhead-layer" style={{ width: contentWidth }}>
            {loop && props.looping && (
              <div
                className="loop-shade"
                style={{
                  left: tickToPx(view, loop.startTick),
                  width: tickToPx(view, loop.endTick - loop.startTick),
                }}
              />
            )}
            {sortedMarkers(project).map(([id, m]) => (
              <div key={id} className="marker-line" style={{ left: tickToPx(view, m.tick) }} />
            ))}
            {props.peers
              .filter((p) => p.playhead)
              .map((p) => (
                <div
                  key={p.clientId}
                  className="peer-playhead"
                  style={{ ["--peer-color" as string]: p.user.color }}
                  ref={(el) => {
                    if (el) peerPlayheads.current.set(p.clientId, el);
                    else peerPlayheads.current.delete(p.clientId);
                  }}
                >
                  <span>{p.user.name}</span>
                </div>
              ))}
            <div className="playhead" ref={playheadRef} />
          </div>

          {props.peers.map((p) => {
            if (!p.cursor?.trackId) return null;
            const top = rowTops.get(p.cursor.trackId);
            if (top === undefined) return null;
            const x = HEADER_WIDTH + tickToPx(view, p.cursor.tick);
            const y = top + TRACK_HEIGHT / 2;
            return (
              <div
                key={p.clientId}
                className="peer-cursor"
                style={{ transform: `translate(${x}px, ${y}px)`, ["--peer-color" as string]: p.user.color }}
              >
                <svg width="14" height="18" viewBox="0 0 14 18" aria-hidden="true">
                  <path d="M1 1 L1 15 L5 11 L8 17 L10 16 L7 10 L13 10 Z" fill={p.user.color} stroke="#0b0f17" />
                </svg>
                <span>{p.user.name}</span>
              </div>
            );
          })}
        </div>
      </div>
    </div>
  );
}
