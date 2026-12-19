import { useEffect, useState } from "react";
import type { TransportState } from "../engine/bridge";
import { type TempoMap, formatSeconds } from "../project/tempo";
import { MAX_PX_PER_QUARTER, MIN_PX_PER_QUARTER } from "./geometry";

interface Props {
  transport: TransportState;
  tempo: TempoMap;
  projectName: string;
  dirty: boolean;
  onNew(): void;
  onOpen(): void;
  onSave(): void;
  onImport(): void;
  canImport: boolean;
  onPlayPause(): void;
  onReturnToStart(): void;
  onTempo(bpm: number): void;
  canUndo: boolean;
  canRedo: boolean;
  onUndo(): void;
  onRedo(): void;
  snap: boolean;
  onSnap(on: boolean): void;
  pxPerQuarter: number;
  onZoom(px: number): void;
  following: boolean;
  onFollow(on: boolean): void;
  /** Whether playback loops over the loop range (this person's choice). */
  looping: boolean;
  onLooping(on: boolean): void;
  hasLoopRange: boolean;
  /** Sharing controls and who else is here. */
  collab?: React.ReactNode;
  /** Record button, metronome and input setup. */
  record?: React.ReactNode;
  /** Export and bounce. */
  exporter?: React.ReactNode;
}

/** Peak level as a 0..1 meter fill on a -60..0 dB scale. */
const meterFill = (peak: number) => {
  if (peak <= 0) return 0;
  const db = 20 * Math.log10(peak);
  return Math.min(1, Math.max(0, (db + 60) / 60));
};

export function Toolbar(p: Props) {
  const tick = p.tempo.secondsToTick(p.transport.seconds);
  // The tempo where the playhead is; editing it changes that stretch.
  const bpm = p.tempo.bpmAt(tick);
  const [bpmText, setBpmText] = useState(String(bpm));
  useEffect(() => setBpmText(String(Math.round(bpm * 100) / 100)), [bpm]);

  // Meter with a short hold so peaks are readable.
  const [meter, setMeter] = useState({ l: 0, r: 0 });
  useEffect(() => {
    setMeter((m) => ({
      l: Math.max(meterFill(p.transport.peakL), m.l * 0.85),
      r: Math.max(meterFill(p.transport.peakR), m.r * 0.85),
    }));
  }, [p.transport]);

  // Zoom slider is logarithmic.
  const zoomMin = Math.log(MIN_PX_PER_QUARTER);
  const zoomMax = Math.log(MAX_PX_PER_QUARTER);

  return (
    <header className="toolbar">
      <div className="group">
        <button onClick={p.onNew} title="New project">New</button>
        <button onClick={p.onOpen} title="Open project (Ctrl/Cmd+O)">Open</button>
        <button onClick={p.onSave} title="Save project (Ctrl/Cmd+S)">
          Save{p.dirty ? " •" : ""}
        </button>
        {p.exporter}
      </div>
      <div className="group">
        <button
          className="primary"
          onClick={p.onImport}
          disabled={!p.canImport}
          title={p.canImport ? "Import audio files" : "Audio import needs the desktop app"}
        >
          Import audio
        </button>
      </div>

      <div className="group transport">
        <button onClick={p.onReturnToStart} title="Return to start (Home)" aria-label="Return to start">
          ⏮
        </button>
        <button
          className={`play${p.transport.playing ? " playing" : ""}`}
          onClick={p.onPlayPause}
          title="Play / pause (Space)"
          aria-label={p.transport.playing || p.transport.countingIn ? "Pause" : "Play"}
        >
          {p.transport.playing || p.transport.countingIn ? "⏸" : "▶"}
        </button>
        <button
          className={`toggle loop${p.looping ? " on" : ""}`}
          onClick={() => p.onLooping(!p.looping)}
          title={
            p.hasLoopRange
              ? "Loop playback over the loop range (L)"
              : "Loop (L): drag in the strip above the ruler to set a range, or double-click there to loop a section"
          }
          aria-pressed={p.looping}
          aria-label="Loop"
        >
          ⟳
        </button>
        <div className="clock">
          <div className="bars">{p.tempo.formatBarsBeats(tick)}</div>
          <div className="secs">{formatSeconds(p.transport.seconds)}</div>
        </div>
        <label className="bpm" title={p.tempo.segments.length > 1 ? "Tempo at the playhead (tempo changes are in the strip above the ruler)" : "Tempo"}>
          <input
            value={bpmText}
            onChange={(e) => setBpmText(e.target.value)}
            onBlur={() => {
              const n = Number(bpmText);
              if (n >= 20 && n <= 400) p.onTempo(n);
              else setBpmText(String(bpm));
            }}
            onKeyDown={(e) => e.key === "Enter" && (e.target as HTMLInputElement).blur()}
            aria-label="Tempo in BPM"
          />
          <span>BPM</span>
        </label>
        <div className="meter" title="Master output">
          <div style={{ width: `${meter.l * 100}%` }} />
          <div style={{ width: `${meter.r * 100}%` }} />
        </div>
      </div>

      {p.record}

      <div className="group">
        <button onClick={p.onUndo} disabled={!p.canUndo} title="Undo (Ctrl/Cmd+Z)">Undo</button>
        <button onClick={p.onRedo} disabled={!p.canRedo} title="Redo (Ctrl/Cmd+Shift+Z)">Redo</button>
      </div>

      <div className="group right">
        <label className="check" title="Snap to grid (hold Alt while dragging to bypass)">
          <input type="checkbox" checked={p.snap} onChange={(e) => p.onSnap(e.target.checked)} />
          Snap
        </label>
        <label className="check" title="Scroll to follow the playhead">
          <input type="checkbox" checked={p.following} onChange={(e) => p.onFollow(e.target.checked)} />
          Follow
        </label>
        <label className="zoom" title="Zoom (+ / -)">
          <span>Zoom</span>
          <input
            type="range"
            min={zoomMin}
            max={zoomMax}
            step={0.01}
            value={Math.log(p.pxPerQuarter)}
            onChange={(e) => p.onZoom(Math.exp(Number(e.target.value)))}
          />
        </label>
        <div className="project-name" title={p.projectName}>{p.projectName}</div>
        {p.collab}
      </div>
    </header>
  );
}
