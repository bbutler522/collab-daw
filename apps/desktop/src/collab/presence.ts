// What each person shares about themselves while in a project. Positions
// are in ticks and track ids, so they mean the same thing at any zoom level
// or scroll position on every machine.

import { useEffect, useState } from "react";
import type { Awareness } from "y-protocols/awareness";
import type { TempoMap } from "../project/tempo";
import type { PluginPresence } from "../project/plugins";
import type { Id } from "../project/types";

export interface LocalPresence {
  user: { name: string; color: string };
  /** Mouse position over the timeline; null when outside it. */
  cursor: { tick: number; trackId: Id | null } | null;
  selection: { trackId: Id; clipId: Id } | null;
  /** Where their transport is. While playing it is sent a few times a second. */
  playhead: { tick: number; playing: boolean } | null;
  /**
   * Tracks they have armed, and whether they're recording now (with the
   * take's start). Arming is per person: it says which tracks *their*
   * input will record onto, so it lives here and not in the document.
   */
  recording?: { armed: Id[]; active: boolean; startTick: number | null } | null;
  /**
   * Which of the project's plugins they lack, and whether they can render
   * freezes. Decides who keeps frozen renders up to date.
   */
  plugins?: PluginPresence | null;
  /** Whether they're in the project's live jam. */
  jamming?: boolean;
}

export interface Peer extends LocalPresence {
  clientId: number;
  /** performance.now() when their playhead last changed here. */
  playheadAt: number;
}

export const PRESENCE_COLORS = [
  "#f472b6",
  "#34d399",
  "#fbbf24",
  "#a78bfa",
  "#60a5fa",
  "#fb923c",
  "#4ade80",
  "#e879f9",
];

export const randomPresenceColor = () =>
  PRESENCE_COLORS[Math.floor(Math.random() * PRESENCE_COLORS.length)];

function isPresence(s: unknown): s is LocalPresence {
  const p = s as LocalPresence | null;
  return !!p && typeof p.user?.name === "string" && typeof p.user?.color === "string";
}

/** Other people in the project, updated live. */
export function usePeers(awareness: Awareness | null): Peer[] {
  const [peers, setPeers] = useState<Peer[]>([]);
  useEffect(() => {
    if (!awareness) {
      setPeers([]);
      return;
    }
    const playheadAt = new Map<number, number>();
    const lastPlayhead = new Map<number, string>();
    const update = () => {
      const now = performance.now();
      const next: Peer[] = [];
      for (const [clientId, state] of awareness.getStates()) {
        if (clientId === awareness.clientID || !isPresence(state)) continue;
        const key = JSON.stringify(state.playhead);
        if (lastPlayhead.get(clientId) !== key) {
          lastPlayhead.set(clientId, key);
          playheadAt.set(clientId, now);
        }
        next.push({ ...state, clientId, playheadAt: playheadAt.get(clientId) ?? now });
      }
      next.sort((a, b) => a.clientId - b.clientId);
      setPeers(next);
    };
    awareness.on("change", update);
    update();
    return () => awareness.off("change", update);
  }, [awareness]);
  return peers;
}

/** Longest we extrapolate a playing peer's playhead without hearing from them. */
const MAX_EXTRAPOLATE_SECS = 1;

/** A peer's playhead now, extrapolated from their last update while playing. */
export function peerPlayheadTick(peer: Peer, tempo: TempoMap, now = performance.now()): number | null {
  const ph = peer.playhead;
  if (!ph) return null;
  if (!ph.playing) return ph.tick;
  const elapsed = Math.min((now - peer.playheadAt) / 1000, MAX_EXTRAPOLATE_SECS);
  return tempo.secondsToTick(tempo.tickToSeconds(ph.tick) + elapsed);
}

export const initials = (name: string) =>
  name
    .split(/\s+/)
    .filter(Boolean)
    .slice(0, 2)
    .map((w) => w[0]!.toUpperCase())
    .join("") || "?";
