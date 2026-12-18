import type { DeviceSpec, ParamSpec } from "../project/devices";
import { formatParam, fromPosition, paramValue, toPosition } from "../project/devices";

const STEPS = 1000;

/** One parameter: a slider in control space (log where it helps) and its value. */
export function ParamControl({
  spec,
  value,
  onChange,
}: {
  spec: ParamSpec;
  value: number;
  onChange(v: number): void;
}) {
  if (spec.choices) {
    return (
      <label className="param">
        <span>{spec.label}</span>
        <select value={Math.round(value)} onChange={(e) => onChange(Number(e.target.value))} aria-label={spec.label}>
          {spec.choices.map((c, i) => (
            <option key={c} value={i}>
              {c}
            </option>
          ))}
        </select>
      </label>
    );
  }
  return (
    <label className="param" title={`${spec.label} (double-click to reset)`}>
      <span>{spec.label}</span>
      <input
        type="range"
        min={0}
        max={STEPS}
        step={1}
        value={Math.round(toPosition(spec, value) * STEPS)}
        onChange={(e) => onChange(fromPosition(spec, Number(e.target.value) / STEPS))}
        onDoubleClick={() => onChange(spec.default)}
        aria-label={spec.label}
        data-param={spec.id}
      />
      <output>{formatParam(spec, value)}</output>
    </label>
  );
}

/** Every parameter of a built-in effect or instrument. */
export function DeviceEditor({
  title,
  spec,
  params,
  onParam,
  onClose,
}: {
  title: string;
  spec: DeviceSpec;
  params: Record<string, number> | undefined;
  onParam(id: string, value: number): void;
  onClose(): void;
}) {
  return (
    <div className="device-editor" role="group" aria-label={title}>
      <div className="device-editor-head">
        <strong>{title}</strong>
        <button className="icon-button" onClick={onClose} aria-label="Close editor">
          ✕
        </button>
      </div>
      <div className="device-params">
        {spec.params.map((p) => (
          <ParamControl key={p.id} spec={p} value={paramValue(p, params)} onChange={(v) => onParam(p.id, v)} />
        ))}
      </div>
    </div>
  );
}
