// Gets plugins sounding the same for everyone in a shared project.
//
//   * Saved plugin states (`state/<sha256>`) travel like audio: uploaded
//     by whoever has them, downloaded by whoever doesn't. The engine picks
//     a state up as soon as its file lands in the cache.
//   * Each person tells the others which of the project's plugins they
//     lack. For every track that uses a plugin, one person who has them
//     all (the lowest client id) keeps the track's frozen render up to
//     date: a few seconds after the last change, with the transport
//     stopped. Anyone missing a plugin plays the render instead. The
//     render is an ordinary asset, so it syncs through useAssetSync.

import { useEffect, useRef, useState } from "react";
import type * as Y from "yjs";
import {
  type AssetServer,
  type PluginInfo,
  engine,
  isNotCached,
  isNotOnServer,
} from "../engine/bridge";
import { BACKGROUND_ORIGIN, setFreeze } from "../project/doc";
import {
  type PluginPresence,
  electRenderer,
  freezeHash,
  freezePlugins,
  pluginKey,
  pluginSlots,
  staleFreezes,
} from "../project/plugins";
import type { Id, ProjectJSON } from "../project/types";
import type { Peer } from "./presence";
import type { CollabSession } from "./session";

const RETRY_MS = 4000;
/** A track must sit unchanged this long before its freeze is refreshed. */
const FREEZE_IDLE_MS = 5000;

const stateSha = (key: string) => key.replace(/^state\//, "");

interface Options {
  doc: Y.Doc;
  project: ProjectJSON;
  session: CollabSession | null;
  server: AssetServer | null;
  peers: Peer[];
  installed: PluginInfo[];
  hostFound: boolean;
  playing: boolean;
  onError(message: string): void;
}

export function usePluginSync({
  doc,
  project,
  session,
  server,
  peers,
  installed,
  hostFound,
  playing,
  onError,
}: Options) {
  const onErrorRef = useRef(onError);
  onErrorRef.current = onError;
  const [retryTick, setRetryTick] = useState(0);
  const handled = useRef(new Set<string>());
  const serverKey = server ? `${server.url}|${server.token ?? ""}` : "";
  useEffect(() => {
    handled.current = new Set();
  }, [serverKey]);

  // ------------------------------------------------------------ states

  const stateKeys = [...new Set(pluginSlots(project).flatMap((s) => (s.stateKey ? [s.stateKey] : [])))].sort();
  const stateKeysJoined = stateKeys.join(",");
  useEffect(() => {
    if (!server || !engine.native) return;
    for (const key of stateKeysJoined ? stateKeysJoined.split(",") : []) {
      if (handled.current.has(key)) continue;
      handled.current.add(key);
      const sha = stateSha(key);
      void (async () => {
        try {
          // Ours: make sure the server has it. Not ours: fetch it.
          await engine.uploadAsset(server, sha);
        } catch (e) {
          if (!isNotCached(e)) {
            handled.current.delete(key);
            onErrorRef.current(`Couldn't upload plugin settings: ${e}`);
            return;
          }
          try {
            await engine.fetchAsset(server, sha, "plugin.state");
          } catch (e2) {
            handled.current.delete(key);
            if (isNotOnServer(e2)) window.setTimeout(() => setRetryTick((n) => n + 1), RETRY_MS);
            else onErrorRef.current(`Couldn't download plugin settings: ${e2}`);
          }
        }
      })();
    }
  }, [server, stateKeysJoined, retryTick]);

  // ---------------------------------------------------------- presence

  const installedKeys = new Set(installed.map(pluginKey));
  const missing = [...new Set(pluginSlots(project).map((s) => pluginKey(s.plugin)))]
    .filter((k) => !installedKeys.has(k))
    .sort();
  const mine: PluginPresence = { canFreeze: engine.native && hostFound, missing };
  const mineJoined = JSON.stringify(mine);
  useEffect(() => {
    session?.setPresence({ plugins: JSON.parse(mineJoined) as PluginPresence });
  }, [session, mineJoined]);

  // ------------------------------------------------------------ freezes

  const [rendering, setRendering] = useState<Set<Id>>(new Set());
  const renderingRef = useRef(rendering);
  renderingRef.current = rendering;
  /** When each stale track's hash last changed. */
  const changedAt = useRef(new Map<Id, { hash: string; at: number }>());
  const [clock, setClock] = useState(0);
  const projectRef = useRef(project);
  projectRef.current = project;

  const freezeNow = async (trackId: Id, origin: string = BACKGROUND_ORIGIN) => {
    if (renderingRef.current.has(trackId)) return;
    const snapshot = projectRef.current;
    const hash = freezeHash(snapshot, trackId);
    if (!hash) return;
    setRendering((prev) => new Set(prev).add(trackId));
    try {
      const frozen = await engine.freezeTrack(snapshot, trackId);
      // Only store it if nothing it depends on changed meanwhile.
      if (freezeHash(projectRef.current, trackId) === hash) {
        setFreeze(doc, trackId, { asset: frozen.asset, throughInsert: frozen.throughInsert, hash }, origin);
      }
    } catch (e) {
      onErrorRef.current(`Couldn't freeze ${snapshot.tracks[trackId]?.name ?? "the track"}: ${e}`);
      // Don't retry a failing render until the track changes.
      changedAt.current.set(trackId, { hash, at: Infinity });
    } finally {
      setRendering((prev) => {
        const next = new Set(prev);
        next.delete(trackId);
        return next;
      });
    }
  };
  const freezeNowRef = useRef(freezeNow);
  freezeNowRef.current = freezeNow;

  const stale = staleFreezes(project);
  const myId = session?.awareness.clientID ?? null;
  useEffect(() => {
    if (!session || myId === null || !mine.canFreeze) return;
    const now = performance.now();
    for (const id of [...changedAt.current.keys()]) if (!stale.includes(id)) changedAt.current.delete(id);
    let wait = Infinity;
    for (const trackId of stale) {
      const hash = freezeHash(project, trackId)!;
      const seen = changedAt.current.get(trackId);
      if (!seen || seen.hash !== hash) {
        changedAt.current.set(trackId, { hash, at: now });
        wait = Math.min(wait, FREEZE_IDLE_MS);
        continue;
      }
      const left = seen.at + FREEZE_IDLE_MS - now;
      if (left > 0) {
        wait = Math.min(wait, left);
        continue;
      }
      if (playing || renderingRef.current.has(trackId)) continue;
      const people = [{ clientId: myId, plugins: mine }, ...peers];
      if (electRenderer(freezePlugins(project.tracks[trackId]), people) !== myId) continue;
      void freezeNowRef.current(trackId);
    }
    if (wait === Infinity) return;
    const t = window.setTimeout(() => setClock((n) => n + 1), wait + 50);
    return () => window.clearTimeout(t);
    // `clock` re-runs this once a track has been idle long enough.
  }, [session, myId, project, peers, playing, mineJoined, clock, stale.join(",")]);

  return {
    /** Tracks being rendered on this machine now. */
    rendering,
    /** Renders a track's freeze now, as an undoable edit. */
    freeze: (trackId: Id) => freezeNow(trackId, "local-user"),
    /** Plugins in the project this machine doesn't have. */
    missing,
  };
}
