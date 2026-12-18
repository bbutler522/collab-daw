import { useEffect, useRef } from "react";
import type { Peaks } from "../project/types";

/** Largest canvas we draw at full resolution; wider clips are stretched. */
const MAX_CANVAS_PX = 8192;

interface Props {
  peaks: Peaks | undefined;
  /** Source seconds at the clip's left edge. */
  offsetSecs: number;
  /** Source seconds the clip spans. */
  durationSecs: number;
  width: number;
  height: number;
  color: string;
}

export function Waveform({ peaks, offsetSecs, durationSecs, width, height, color }: Props) {
  const ref = useRef<HTMLCanvasElement>(null);

  useEffect(() => {
    const canvas = ref.current;
    if (!canvas || !peaks || width <= 0) return;
    const dpr = window.devicePixelRatio || 1;
    const w = Math.max(1, Math.min(Math.round(width * dpr), MAX_CANVAS_PX));
    const h = Math.max(1, Math.round(height * dpr));
    canvas.width = w;
    canvas.height = h;
    const ctx = canvas.getContext("2d");
    if (!ctx) return;
    ctx.clearRect(0, 0, w, h);
    ctx.fillStyle = color;

    const peaksPerSec = peaks.sampleRate / peaks.samplesPerPeak;
    const first = offsetSecs * peaksPerSec;
    const perPx = (durationSecs * peaksPerSec) / w;
    const mid = h / 2;
    for (let x = 0; x < w; x++) {
      const a = Math.floor(first + x * perPx);
      const b = Math.max(a + 1, Math.floor(first + (x + 1) * perPx));
      let lo = 0;
      let hi = 0;
      for (let i = a; i < b && i < peaks.min.length; i++) {
        if (peaks.min[i] < lo) lo = peaks.min[i];
        if (peaks.max[i] > hi) hi = peaks.max[i];
      }
      const top = mid - hi * mid;
      const bottom = mid - lo * mid;
      ctx.fillRect(x, top, 1, Math.max(1, bottom - top));
    }
  }, [peaks, offsetSecs, durationSecs, width, height, color]);

  return <canvas ref={ref} className="waveform" style={{ width, height }} />;
}
