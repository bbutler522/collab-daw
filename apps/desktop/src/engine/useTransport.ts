import { useCallback, useEffect, useRef, useState } from "react";
import { STOPPED, type TransportState, engine } from "./bridge";

/** Latest engine transport state (about 30 updates a second). */
export function useTransport(): TransportState {
  const [state, setState] = useState(STOPPED);
  useEffect(() => engine.onTransport(setState), []);
  return state;
}

/**
 * The playhead position, interpolated between engine updates so it moves
 * smoothly at display refresh rate. Returns a ref read inside animation
 * frames, to avoid re-rendering React at 60 Hz.
 */
export function useSmoothPlayhead(transport: TransportState) {
  const anchor = useRef({ seconds: 0, at: 0, playing: false });
  useEffect(() => {
    anchor.current = {
      seconds: transport.seconds,
      at: performance.now(),
      playing: transport.playing,
    };
  }, [transport]);
  return useCallback(() => {
    const a = anchor.current;
    if (!a.playing) return a.seconds;
    // Never extrapolate more than two update intervals ahead.
    return a.seconds + Math.min(performance.now() - a.at, 70) / 1000;
  }, []);
}
