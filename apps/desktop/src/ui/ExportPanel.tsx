import { open as openDialog, save as saveDialog } from "@tauri-apps/plugin-dialog";
import { useEffect, useState } from "react";
import { type BouncedMix, engine } from "../engine/bridge";
import {
  DEFAULT_EXPORT_SETTINGS,
  type ExportProgress,
  type ExportResult,
  type ExportSettings,
  NORMALIZE_DB,
  type RangeRequest,
  SAMPLE_FORMAT_LABELS,
  describeLevels,
  fileExtension,
  rangeFor,
  safeFileName,
  sampleFormatsFor,
  songEndTick,
  stemTracks,
} from "../project/export";
import { validLoop } from "../project/markers";
import type { TempoMap } from "../project/tempo";
import type { Id, ProjectJSON } from "../project/types";

const SETTINGS_KEY = "collab-daw.export";

function loadSettings(): ExportSettings {
  try {
    return { ...DEFAULT_EXPORT_SETTINGS, ...JSON.parse(localStorage.getItem(SETTINGS_KEY) ?? "{}") };
  } catch {
    return DEFAULT_EXPORT_SETTINGS;
  }
}

const baseName = (path: string) => path.split(/[\\/]/).pop() ?? path;

interface Props {
  project: ProjectJSON;
  tempo: TempoMap;
  /** The audio device's rate (renders happen at it). */
  deviceRate: number;
  canExport: boolean;
  /** Places a bounced mix on a new track at `range.startTick`. */
  onBounced(bounce: BouncedMix, range: RangeRequest): void;
  onMessage(text: string): void;
}

/**
 * Toolbar button and popover: export the mix and/or stems to files, or
 * bounce the mix into the project as a new track.
 */
export function ExportPanel(p: Props) {
  const [open, setOpen] = useState(false);
  const [s, setS] = useState(loadSettings);
  useEffect(() => localStorage.setItem(SETTINGS_KEY, JSON.stringify(s)), [s]);
  const update = (patch: Partial<ExportSettings>) => setS((prev) => ({ ...prev, ...patch }));

  const candidates = stemTracks(p.project);
  const [stems, setStems] = useState<Set<Id> | null>(null);
  const chosenStems = candidates.filter((id) => (stems ? stems.has(id) : true));

  const [running, setRunning] = useState(false);
  const [progress, setProgress] = useState<ExportProgress | null>(null);
  const [result, setResult] = useState<ExportResult | null>(null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => engine.onExportProgress(setProgress), []);

  const wantsMix = s.what !== "stems";
  const wantsStems = s.what !== "mix";
  const formats = sampleFormatsFor(s.fileFormat);
  const sampleFormat = formats.includes(s.sampleFormat) ? s.sampleFormat : "int24";
  const empty = songEndTick(p.project) <= 0;
  const perBar = p.tempo.ticksPerBar();
  const endBar = Math.max(1, Math.ceil(songEndTick(p.project) / perBar));

  const run = async () => {
    setError(null);
    setResult(null);
    const song = safeFileName(p.project.meta.name);
    const ext = fileExtension(s.fileFormat);
    let mixPath: string | null = null;
    let stemsDir: string | null = null;
    if (wantsMix) {
      mixPath = await saveDialog({
        title: "Export mix",
        defaultPath: `${song}.${ext}`,
        filters: [{ name: s.fileFormat === "wav" ? "WAV audio" : "FLAC audio", extensions: [ext] }],
      });
      if (!mixPath) return;
      if (!mixPath.toLowerCase().endsWith(`.${ext}`)) mixPath += `.${ext}`;
    }
    if (wantsStems) {
      const dir = await openDialog({ title: "Folder for the stems", directory: true });
      if (!dir || Array.isArray(dir)) return;
      stemsDir = dir;
    }
    setProgress({ label: "Starting", fraction: 0 });
    setRunning(true);
    try {
      const r = await engine.exportAudio(p.project, {
        mixPath,
        stemsDir,
        stems: wantsStems ? chosenStems : [],
        masterFxOnStems: s.masterFxOnStems,
        range: rangeFor(s, p.tempo, validLoop(p.project)),
        fileFormat: s.fileFormat,
        sampleFormat,
        sampleRate: s.sampleRate || null,
        normalizeDb: wantsMix && s.normalize ? NORMALIZE_DB : null,
      });
      setResult(r);
      p.onMessage(`Exported ${r.files.length} file${r.files.length === 1 ? "" : "s"}.`);
    } catch (e) {
      if (!/export cancelled/.test(String(e))) setError(String(e));
    } finally {
      setRunning(false);
    }
  };

  const bounce = async () => {
    setError(null);
    setResult(null);
    const range = rangeFor(s, p.tempo, validLoop(p.project));
    const n = Object.values(p.project.tracks).filter((t) => t.name.startsWith("Mix bounce")).length + 1;
    setProgress({ label: "Bounce", fraction: 0 });
    setRunning(true);
    try {
      const b = await engine.bounceMix(p.project, range, `Mix bounce ${n}`);
      p.onBounced(b, range);
      if (b.warnings.length) setError(b.warnings.join("\n"));
      p.onMessage(`Added Mix bounce ${n} as a muted track.`);
    } catch (e) {
      if (!/export cancelled/.test(String(e))) setError(String(e));
    } finally {
      setRunning(false);
    }
  };

  const trackName = (id: Id | null) => (id ? (p.project.tracks[id]?.name ?? "Track") : "Mix");

  return (
    <div className="export-setup">
      <button
        onClick={() => setOpen((o) => !o)}
        disabled={!p.canExport}
        title={p.canExport ? "Export the song to audio files" : "Export needs the desktop app"}
        aria-expanded={open}
      >
        Export{running && progress ? ` ${Math.round(progress.fraction * 100)}%` : ""}
      </button>
      {open && (
        <div className="popover export-popover" role="dialog" aria-label="Export audio">
          <label>
            Export
            <select value={s.what} onChange={(e) => update({ what: e.target.value as ExportSettings["what"] })}>
              <option value="mix">Mix (one stereo file)</option>
              <option value="stems">Stems (a file per track)</option>
              <option value="both">Mix and stems</option>
            </select>
          </label>
          {wantsStems && (
            <div className="stem-list" role="group" aria-label="Stems">
              {candidates.length === 0 && <small>No unmuted tracks with clips.</small>}
              {candidates.map((id) => (
                <label key={id} className="check">
                  <input
                    type="checkbox"
                    checked={chosenStems.includes(id)}
                    onChange={(e) => {
                      const next = new Set(chosenStems);
                      if (e.target.checked) next.add(id);
                      else next.delete(id);
                      setStems(next);
                    }}
                  />
                  {p.project.tracks[id].name}
                </label>
              ))}
              <label className="check">
                <input
                  type="checkbox"
                  checked={s.masterFxOnStems}
                  onChange={(e) => update({ masterFxOnStems: e.target.checked })}
                />
                Through the master's effects
              </label>
            </div>
          )}
          <label>
            Range
            <select value={s.range} onChange={(e) => update({ range: e.target.value as ExportSettings["range"] })}>
              <option value="song">Whole song, with tails</option>
              <option value="bars">Bars…</option>
              <option value="loop" disabled={!validLoop(p.project)}>
                Loop range{validLoop(p.project) ? "" : " (none set)"}
              </option>
            </select>
          </label>
          {s.range === "bars" && (
            <div className="row">
              <span>From bar</span>
              <input
                type="number"
                min={1}
                value={s.fromBar}
                onChange={(e) => update({ fromBar: Number(e.target.value) || 1 })}
                aria-label="From bar"
              />
              <span>to</span>
              <input
                type="number"
                min={2}
                value={s.toBar}
                onChange={(e) => update({ toBar: Number(e.target.value) || 2 })}
                aria-label="To bar"
              />
              <small>(the song ends in bar {endBar})</small>
            </div>
          )}
          <div className="row">
            <label>
              Format
              <select
                value={s.fileFormat}
                onChange={(e) => update({ fileFormat: e.target.value as ExportSettings["fileFormat"] })}
              >
                <option value="wav">WAV</option>
                <option value="flac">FLAC</option>
              </select>
            </label>
            <label>
              Bit depth
              <select
                value={sampleFormat}
                onChange={(e) => update({ sampleFormat: e.target.value as ExportSettings["sampleFormat"] })}
              >
                {formats.map((f) => (
                  <option key={f} value={f}>
                    {SAMPLE_FORMAT_LABELS[f]}
                  </option>
                ))}
              </select>
            </label>
            <label>
              Sample rate
              <select value={s.sampleRate} onChange={(e) => update({ sampleRate: Number(e.target.value) })}>
                <option value={0}>{p.deviceRate / 1000} kHz (device)</option>
                {[44_100, 48_000, 88_200, 96_000]
                  .filter((r) => r !== p.deviceRate)
                  .map((r) => (
                    <option key={r} value={r}>
                      {r / 1000} kHz
                    </option>
                  ))}
              </select>
            </label>
          </div>
          {wantsMix && (
            <label className="check">
              <input type="checkbox" checked={s.normalize} onChange={(e) => update({ normalize: e.target.checked })} />
              Normalize the mix to {NORMALIZE_DB} dBFS peak{wantsStems ? " (stems get the same gain)" : ""}
            </label>
          )}
          <small>
            Renders faster than real time with fresh copies of every plugin, so you can keep playing. Clips still
            downloading and plugins not installed here are left out (frozen renders stand in where there are any).
          </small>
          {running ? (
            <div className="export-progress">
              <div className="bar">
                <div style={{ width: `${Math.round((progress?.fraction ?? 0) * 100)}%` }} />
              </div>
              <span>{progress?.label}</span>
              <button onClick={() => void engine.cancelExport()}>Cancel</button>
            </div>
          ) : (
            <div className="row spread">
              <button
                onClick={() => void bounce()}
                disabled={empty}
                title="Render the mix (or the bars) onto a new muted track everyone in the project gets"
              >
                Bounce to track
              </button>
              <button
                className="primary"
                onClick={() => void run()}
                disabled={empty || (wantsStems && !wantsMix && chosenStems.length === 0)}
              >
                Export…
              </button>
            </div>
          )}
          {error && <div className="record-error export-error">{error}</div>}
          {result && (
            <div className="export-result" aria-live="polite">
              {result.files.map((f) => (
                <div key={f.path} title={f.path}>
                  <strong>{trackName(f.trackId)}</strong> · {baseName(f.path)}
                  <br />
                  <small>
                    {f.seconds.toFixed(1)} s · {result.sampleRate / 1000} kHz · {describeLevels(f, sampleFormat)}
                  </small>
                </div>
              ))}
              {result.warnings.map((w) => (
                <div key={w} className="warn">
                  {w}
                </div>
              ))}
            </div>
          )}
        </div>
      )}
    </div>
  );
}
