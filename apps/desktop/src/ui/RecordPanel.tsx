import { useEffect, useState } from "react";
import type { InputDevice, InputStatus, MidiInput, TransportState } from "../engine/bridge";

/** This person's recording setup. Device-specific, so kept on this machine. */
export interface RecordSettings {
  /** Input device id, or null for none. */
  inputId: string | null;
  countInBars: number;
  metronome: boolean;
  metronomeVolume: number;
  /** Added to the latency the devices report; positive moves takes earlier. */
  offsetMs: number;
  /** MIDI input port name, or null for none. */
  midiInputId: string | null;
}

export const DEFAULT_RECORD_SETTINGS: RecordSettings = {
  inputId: null,
  countInBars: 1,
  metronome: false,
  metronomeVolume: 0.6,
  offsetMs: 0,
  midiInputId: null,
};

interface Props {
  settings: RecordSettings;
  onSettings(s: RecordSettings): void;
  input: InputStatus | null;
  inputError: string | null;
  transport: TransportState;
  canRecord: boolean;
  onRecord(): void;
  listDevices(): Promise<InputDevice[]>;
  midiInput: MidiInput | null;
  midiError: string | null;
  listMidiInputs(): Promise<MidiInput[]>;
}

/** Peak level as a 0..1 meter fill on a -60..0 dB scale. */
const meterFill = (peak: number) => {
  if (peak <= 0) return 0;
  const db = 20 * Math.log10(peak);
  return Math.min(1, Math.max(0, (db + 60) / 60));
};

/** Record button, metronome and count-in, and a popover to set up the input. */
export function RecordPanel(p: Props) {
  const [open, setOpen] = useState(false);
  const [devices, setDevices] = useState<InputDevice[]>([]);
  const s = p.settings;
  const update = (patch: Partial<RecordSettings>) => p.onSettings({ ...s, ...patch });
  const t = p.transport;
  const active = t.recording || t.countingIn;

  const [midiInputs, setMidiInputs] = useState<MidiInput[]>([]);
  useEffect(() => {
    if (!open) return;
    void p.listDevices().then(setDevices).catch(() => setDevices([]));
    void p.listMidiInputs().then(setMidiInputs).catch(() => setMidiInputs([]));
  }, [open, p.listDevices, p.listMidiInputs]);

  const [meter, setMeter] = useState({ l: 0, r: 0 });
  useEffect(() => {
    setMeter((m) => ({
      l: Math.max(meterFill(t.inputPeakL), m.l * 0.85),
      r: Math.max(meterFill(t.inputPeakR), m.r * 0.85),
    }));
  }, [t]);

  const countInLabel = t.countingIn ? `${t.countInSeconds.toFixed(1)}s` : null;
  const selectedKnown = devices.some((d) => d.id === s.inputId);

  return (
    <div className="group record">
      <button
        className={`record-button${t.recording ? " recording" : ""}${t.countingIn ? " counting" : ""}`}
        onClick={p.onRecord}
        disabled={!p.canRecord && !active}
        title={
          p.canRecord || active
            ? active
              ? "Stop recording (R)"
              : "Record onto armed tracks (R)"
            : "Recording needs the desktop app"
        }
        aria-label={active ? "Stop recording" : "Record"}
      >
        ●
      </button>
      {countInLabel && <span className="count-in">Count-in {countInLabel}</span>}
      <button
        className={`toggle metronome${s.metronome ? " on" : ""}`}
        onClick={() => update({ metronome: !s.metronome })}
        title="Metronome while playing and recording"
        aria-label="Metronome"
      >
        ♩
      </button>
      <label className="count-in-select" title="Count-in before recording from a stopped transport">
        <select
          value={s.countInBars}
          onChange={(e) => update({ countInBars: Number(e.target.value) })}
          aria-label="Count-in"
        >
          <option value={0}>No count-in</option>
          <option value={1}>Count 1 bar</option>
          <option value={2}>Count 2 bars</option>
        </select>
      </label>
      <div className="input-setup">
        <button
          className={`input-button${p.input ? " on" : ""}${p.inputError ? " error" : ""}`}
          onClick={() => setOpen((o) => !o)}
          title={p.input ? `Input: ${p.input.name}` : "Choose an audio input"}
        >
          <span className="input-meter" aria-hidden="true">
            <span style={{ height: `${meter.l * 100}%` }} />
            <span style={{ height: `${meter.r * 100}%` }} />
          </span>
          Input
        </button>
        {open && (
          <div className="popover record-popover" role="dialog" aria-label="Recording setup">
            <label>
              Audio input
              <select
                value={s.inputId ?? ""}
                onChange={(e) => update({ inputId: e.target.value || null })}
                disabled={active}
                aria-label="Audio input device"
              >
                <option value="">Off</option>
                {s.inputId && !selectedKnown && <option value={s.inputId}>{p.input?.name ?? s.inputId}</option>}
                {devices.map((d) => (
                  <option key={d.id} value={d.id}>
                    {d.name}
                    {d.isDefault ? " (default)" : ""} · {d.channels} ch
                  </option>
                ))}
              </select>
            </label>
            {p.inputError && <div className="record-error">{p.inputError}</div>}
            {p.input && (
              <div className="input-level">
                <span>Level</span>
                <div className="meter wide">
                  <div style={{ width: `${meter.l * 100}%` }} />
                  <div style={{ width: `${meter.r * 100}%` }} />
                </div>
              </div>
            )}
            <label>
              MIDI input
              <select
                value={s.midiInputId ?? ""}
                onChange={(e) => update({ midiInputId: e.target.value || null })}
                aria-label="MIDI input device"
              >
                <option value="">{midiInputs.length === 0 ? "None found" : "Off"}</option>
                {s.midiInputId && !midiInputs.some((m) => m.id === s.midiInputId) && (
                  <option value={s.midiInputId}>{s.midiInputId}</option>
                )}
                {midiInputs.map((m) => (
                  <option key={m.id} value={m.id}>
                    {m.name}
                  </option>
                ))}
              </select>
              <small>
                Notes play the focused instrument track (or the armed one). No keyboard? Turn on Keys in the
                bottom panel and play with A–K.
              </small>
            </label>
            {p.midiError && <div className="record-error">{p.midiError}</div>}
            <label>
              Latency compensation
              <div className="row">
                <span className="latency">{t.latencyMs.toFixed(1)} ms reported +</span>
                <input
                  type="number"
                  step={0.5}
                  value={s.offsetMs}
                  onChange={(e) => update({ offsetMs: Number(e.target.value) || 0 })}
                  aria-label="Extra latency offset in milliseconds"
                />
                <span>ms</span>
              </div>
              <small>
                If takes land late, raise the offset. Measure it once by recording the metronome through a
                cable from output to input.
              </small>
            </label>
            <label>
              Metronome volume
              <input
                type="range"
                min={0}
                max={1}
                step={0.05}
                value={s.metronomeVolume}
                onChange={(e) => update({ metronomeVolume: Number(e.target.value) })}
              />
            </label>
          </div>
        )}
      </div>
    </div>
  );
}

/** Choices for which input channels a track records: each mono channel, then stereo pairs. */
export function channelChoices(inputChannels: number): { label: string; channels: number[] }[] {
  const n = Math.max(1, inputChannels);
  const out: { label: string; channels: number[] }[] = [];
  for (let i = 0; i < n; i++) out.push({ label: `In ${i + 1}`, channels: [i] });
  for (let i = 0; i + 1 < n; i += 2) out.push({ label: `In ${i + 1}+${i + 2}`, channels: [i, i + 1] });
  return out;
}
