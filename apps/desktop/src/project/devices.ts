// Built-in effects and instruments, shared with the engine through
// crates/daw-model/devices.json so ids, ranges and defaults always agree.

import devicesJson from "../../../../crates/daw-model/devices.json";

export interface ParamSpec {
  id: string;
  label: string;
  min: number;
  max: number;
  default: number;
  unit: string;
  /** "log" for frequencies and times: the control moves in ratios. */
  scale?: "log";
  step?: number;
  /** Names for a stepped parameter's values. */
  choices?: string[];
}

export interface DeviceSpec {
  label: string;
  params: ParamSpec[];
}

interface Devices {
  effects: Record<string, DeviceSpec>;
  instruments: Record<string, DeviceSpec>;
}

export const DEVICES = devicesJson as Devices;

export const EFFECT_KINDS = Object.keys(DEVICES.effects);

export function deviceSpec(kind: string): DeviceSpec | undefined {
  return DEVICES.effects[kind] ?? DEVICES.instruments[kind];
}

export function defaultParams(kind: string): Record<string, number> {
  const spec = deviceSpec(kind);
  return Object.fromEntries((spec?.params ?? []).map((p) => [p.id, p.default]));
}

/** A parameter's value, falling back to its default and clamped. */
export function paramValue(spec: ParamSpec, stored: Record<string, number> | undefined): number {
  const v = stored?.[spec.id];
  const value = typeof v === "number" && Number.isFinite(v) ? v : spec.default;
  return Math.min(spec.max, Math.max(spec.min, value));
}

/** Maps a value to a 0..1 control position, and back. */
export function toPosition(spec: ParamSpec, value: number): number {
  if (spec.scale === "log" && spec.min > 0) {
    return Math.log(value / spec.min) / Math.log(spec.max / spec.min);
  }
  return (value - spec.min) / (spec.max - spec.min);
}

export function fromPosition(spec: ParamSpec, pos: number): number {
  const p = Math.min(1, Math.max(0, pos));
  let v =
    spec.scale === "log" && spec.min > 0
      ? spec.min * Math.pow(spec.max / spec.min, p)
      : spec.min + p * (spec.max - spec.min);
  if (spec.step) v = Math.round(v / spec.step) * spec.step;
  return v;
}

export function formatParam(spec: ParamSpec, value: number): string {
  if (spec.choices) return spec.choices[Math.round(value)] ?? String(value);
  switch (spec.unit) {
    case "%":
      return `${Math.round(value * 100)}%`;
    case "Hz":
      return value >= 1000 ? `${(value / 1000).toFixed(value >= 10000 ? 1 : 2)} kHz` : `${Math.round(value)} Hz`;
    case "ms":
      return value >= 1000 ? `${(value / 1000).toFixed(2)} s` : `${value < 10 ? value.toFixed(1) : Math.round(value)} ms`;
    case "dB":
      return `${value > 0 ? "+" : ""}${value.toFixed(1)} dB`;
    case ":1":
      return `${value.toFixed(1)}:1`;
    default:
      return value.toFixed(2);
  }
}
