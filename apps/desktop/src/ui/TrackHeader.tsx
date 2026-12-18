import { useEffect, useState } from "react";
import type * as Y from "yjs";
import { removeTrack, updateTrack } from "../project/doc";
import type { Id, Track } from "../project/types";

interface Props {
  doc: Y.Doc;
  trackId: Id;
  track: Track;
}

const formatDb = (db: number) => (db <= -60 ? "-∞" : `${db > 0 ? "+" : ""}${db.toFixed(1)}`);
const formatPan = (pan: number) =>
  Math.abs(pan) < 0.005 ? "C" : `${Math.round(Math.abs(pan) * 100)}${pan < 0 ? "L" : "R"}`;

export function TrackHeader({ doc, trackId, track }: Props) {
  const [name, setName] = useState(track.name);
  useEffect(() => setName(track.name), [track.name]);
  const commitName = () => {
    const next = name.trim();
    if (next && next !== track.name) updateTrack(doc, trackId, { name: next });
    else setName(track.name);
  };

  return (
    <div className="track-header" style={{ ["--track-color" as string]: track.color }}>
      <div className="track-color" />
      <div className="track-controls">
        <div className="track-top">
          <input
            className="track-name"
            value={name}
            onChange={(e) => setName(e.target.value)}
            onBlur={commitName}
            onKeyDown={(e) => {
              if (e.key === "Enter") (e.target as HTMLInputElement).blur();
              if (e.key === "Escape") {
                setName(track.name);
                (e.target as HTMLInputElement).blur();
              }
            }}
            aria-label="Track name"
          />
          <button
            className={`toggle mute${track.mute ? " on" : ""}`}
            onClick={() => updateTrack(doc, trackId, { mute: !track.mute })}
            title="Mute"
          >
            M
          </button>
          <button
            className={`toggle solo${track.solo ? " on" : ""}`}
            onClick={() => updateTrack(doc, trackId, { solo: !track.solo })}
            title="Solo"
          >
            S
          </button>
          <button
            className="icon-button"
            onClick={() => removeTrack(doc, trackId)}
            title="Delete track"
            aria-label="Delete track"
          >
            ✕
          </button>
        </div>
        <label className="slider-row" title="Volume (double-click to reset)">
          <span>Vol</span>
          <input
            type="range"
            min={-60}
            max={6}
            step={0.5}
            value={track.volumeDb}
            onChange={(e) => updateTrack(doc, trackId, { volumeDb: Number(e.target.value) })}
            onDoubleClick={() => updateTrack(doc, trackId, { volumeDb: 0 })}
          />
          <output>{formatDb(track.volumeDb)}</output>
        </label>
        <label className="slider-row" title="Pan (double-click to centre)">
          <span>Pan</span>
          <input
            type="range"
            min={-1}
            max={1}
            step={0.01}
            value={track.pan}
            onChange={(e) => updateTrack(doc, trackId, { pan: Number(e.target.value) })}
            onDoubleClick={() => updateTrack(doc, trackId, { pan: 0 })}
          />
          <output>{formatPan(track.pan)}</output>
        </label>
      </div>
    </div>
  );
}
