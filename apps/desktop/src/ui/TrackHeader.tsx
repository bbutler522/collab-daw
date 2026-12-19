import { useEffect, useState } from "react";
import type * as Y from "yjs";
import { removeTrack, updateTrack } from "../project/doc";
import type { Id, Track } from "../project/types";
import { useAutomation } from "./automationContext";
import { channelChoices } from "./RecordPanel";

/** This person's arm state for the track, and how to change it. */
export interface ArmControl {
  /** Input channels it records, or null when not armed. */
  channels: number[] | null;
  /** Channels the open input has (0 when none is open). */
  inputChannels: number;
  /** True while a take is running, when arming can't change. */
  locked: boolean;
  onToggle(): void;
  onChannels(channels: number[]): void;
}

interface Props {
  doc: Y.Doc;
  trackId: Id;
  track: Track;
  /** Live MIDI plays this track; the mixer highlights it. */
  focused: boolean;
  onFocus(): void;
  arm?: ArmControl;
  /** Other people who armed this track, and whether they're recording. */
  armedBy?: { name: string; color: string; active: boolean }[];
  /** Lanes with automation, and whether this person shows them. */
  automation?: { lanes: number; open: boolean; onToggle(): void };
}

export const KIND_BADGES = { audio: "♪", instrument: "🎹", bus: "⇶" } as const;
const KIND_TITLES = { audio: "Audio track", instrument: "Instrument track (built-in synth)", bus: "Bus" } as const;

export const formatDb = (db: number) => (db <= -60 ? "-∞" : `${db > 0 ? "+" : ""}${db.toFixed(1)}`);
export const formatPan = (pan: number) =>
  Math.abs(pan) < 0.005 ? "C" : `${Math.round(Math.abs(pan) * 100)}${pan < 0 ? "L" : "R"}`;

export function TrackHeader({ doc, trackId, track, arm, armedBy = [], focused, onFocus, automation }: Props) {
  const auto = useAutomation();
  const volume = auto.value(trackId, "volume", track.volumeDb);
  const pan = auto.value(trackId, "pan", track.pan);
  const setVolume = (v: number) => auto.write(trackId, "volume", v) || updateTrack(doc, trackId, { volumeDb: v });
  const setPan = (v: number) => auto.write(trackId, "pan", v) || updateTrack(doc, trackId, { pan: v });
  const [name, setName] = useState(track.name);
  useEffect(() => setName(track.name), [track.name]);
  const commitName = () => {
    const next = name.trim();
    if (next && next !== track.name) updateTrack(doc, trackId, { name: next });
    else setName(track.name);
  };

  return (
    <div
      className={`track-header${focused ? " focused" : ""}`}
      style={{ ["--track-color" as string]: track.color }}
      onPointerDown={onFocus}
    >
      <div className="track-color" />
      <div className="track-controls">
        <div className="track-top">
          <span className={`kind-badge ${track.kind}`} title={KIND_TITLES[track.kind] ?? track.kind}>
            {KIND_BADGES[track.kind] ?? "?"}
          </span>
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
          {arm && (
            <button
              className={`toggle arm${arm.channels ? " on" : ""}`}
              onClick={arm.onToggle}
              disabled={arm.locked}
              title={arm.channels ? "Disarm" : "Arm for recording"}
              aria-pressed={!!arm.channels}
            >
              R
            </button>
          )}
          {automation && (
            <button
              className={`toggle auto${automation.open ? " on" : ""}${automation.lanes > 0 ? " has" : ""}`}
              onClick={automation.onToggle}
              title={`Automation lanes${automation.lanes > 0 ? ` (${automation.lanes} in use)` : ""}`}
              aria-pressed={automation.open}
            >
              A
            </button>
          )}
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
        {(arm?.channels || armedBy.length > 0) && (
          <div className="arm-row">
            {arm?.channels && track.kind === "instrument" && (
              <span className="arm-midi" title="Records notes from your MIDI input or the on-screen keyboard">
                MIDI in
              </span>
            )}
            {arm?.channels && track.kind === "audio" && (
              <select
                className="arm-input"
                value={arm.channels.join(",")}
                disabled={arm.locked}
                onChange={(e) => arm.onChannels(e.target.value.split(",").map(Number))}
                aria-label="Input channels"
                title="Input channels this track records"
              >
                {channelChoices(Math.max(arm.inputChannels, ...arm.channels.map((c) => c + 1))).map((c) => (
                  <option key={c.label} value={c.channels.join(",")}>
                    {c.label}
                  </option>
                ))}
              </select>
            )}
            {armedBy.map((p) => (
              <span
                key={p.name + p.color}
                className={`armed-by${p.active ? " active" : ""}`}
                style={{ ["--peer-color" as string]: p.color }}
                title={`${p.name} ${p.active ? "is recording" : "armed this track"}`}
              >
                {p.active ? "● " : ""}
                {p.name}
              </span>
            ))}
          </div>
        )}
        <label
          className={`slider-row${auto.automated(trackId, "volume") ? " automated" : ""}`}
          title={auto.automated(trackId, "volume") ? "Volume follows its automation lane" : "Volume (double-click to reset)"}
        >
          <span>Vol</span>
          <input
            type="range"
            min={-60}
            max={6}
            step={0.5}
            value={volume}
            onChange={(e) => setVolume(Number(e.target.value))}
            onDoubleClick={() => setVolume(0)}
          />
          <output>{formatDb(volume)}</output>
        </label>
        <label
          className={`slider-row${auto.automated(trackId, "pan") ? " automated" : ""}`}
          title={auto.automated(trackId, "pan") ? "Pan follows its automation lane" : "Pan (double-click to centre)"}
        >
          <span>Pan</span>
          <input
            type="range"
            min={-1}
            max={1}
            step={0.01}
            value={pan}
            onChange={(e) => setPan(Number(e.target.value))}
            onDoubleClick={() => setPan(0)}
          />
          <output>{formatPan(pan)}</output>
        </label>
      </div>
    </div>
  );
}
