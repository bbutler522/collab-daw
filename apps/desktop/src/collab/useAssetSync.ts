// Gets every asset the project references onto this machine and into the
// engine, and sends this machine's assets to everyone else.
//
// For each asset in the document, in order of preference:
//   1. it is already in the local cache: decode it;
//   2. the project was saved by milestone 1 with a local path: copy that
//      file into the cache;
//   3. we are in a shared project: download it from the server's storage.
//      If nobody has uploaded it yet (a collaborator is still uploading),
//      the clip shows "waiting for audio" and we try again shortly.
// While connected, every asset this machine has is uploaded once per
// session. The server skips ones it already has, so this costs one small
// request per asset.

import { useEffect, useRef, useState } from "react";
import {
  type AssetServer,
  type LoadedAudio,
  engine,
  isNotCached,
  isNotOnServer,
} from "../engine/bridge";
import type { Asset, Id } from "../project/types";

export type AssetStatus = "ready" | "loading" | "downloading" | "waiting" | "missing";

const RETRY_MS = 4000;

interface Options {
  assets: Record<Id, Asset>;
  /** Null when not in a shared project. */
  server: AssetServer | null;
  legacyPaths: Map<Id, string>;
  onLoaded(loaded: LoadedAudio): void;
  onError(message: string): void;
}

export function useAssetSync({ assets, server, legacyPaths, onLoaded, onError }: Options) {
  const [status, setStatus] = useState<Map<Id, AssetStatus>>(new Map());
  const statusRef = useRef(status);
  const inFlight = useRef(new Set<Id>());
  const uploaded = useRef(new Set<string>());
  const [retryTick, setRetryTick] = useState(0);
  const callbacks = useRef({ onLoaded, onError });
  callbacks.current = { onLoaded, onError };

  const set = (id: Id, s: AssetStatus) => {
    const next = new Map(statusRef.current).set(id, s);
    statusRef.current = next;
    setStatus(next);
  };

  // A new server (or none), or newly known file locations, means another
  // attempt at anything missing, and fresh uploads.
  const serverKey = server ? `${server.url}|${server.token ?? ""}` : "";
  useEffect(() => {
    uploaded.current = new Set();
    const next = new Map(statusRef.current);
    for (const [id, s] of next) if (s === "missing" || s === "waiting") next.delete(id);
    statusRef.current = next;
    setStatus(next);
  }, [serverKey, legacyPaths]);

  // Load whatever isn't loaded yet.
  useEffect(() => {
    if (!engine.native) return;
    for (const asset of Object.values(assets)) {
      const id = asset.sha256;
      const current = statusRef.current.get(id);
      if (inFlight.current.has(id) || current === "ready" || current === "missing") continue;
      inFlight.current.add(id);
      void (async () => {
        try {
          set(id, "loading");
          const loaded = await loadOne(asset, server, legacyPaths.get(id), () => set(id, "downloading"));
          callbacks.current.onLoaded(loaded);
          set(id, "ready");
        } catch (e) {
          if (isNotOnServer(e)) {
            set(id, "waiting");
            window.setTimeout(() => setRetryTick((n) => n + 1), RETRY_MS);
          } else {
            set(id, "missing");
            if (!isNotCached(e)) callbacks.current.onError(`${asset.name}: ${e}`);
          }
        } finally {
          inFlight.current.delete(id);
        }
      })();
    }
    // retryTick re-runs this effect for assets still waiting on an upload.
  }, [assets, server, legacyPaths, retryTick]);

  // Upload what this machine has.
  useEffect(() => {
    if (!server || !engine.native) return;
    for (const [id, s] of status) {
      const key = `${serverKey}|${id}`;
      if (s !== "ready" || uploaded.current.has(key)) continue;
      uploaded.current.add(key);
      engine.uploadAsset(server, id).catch((e) => {
        uploaded.current.delete(key);
        callbacks.current.onError(`Couldn't upload ${assets[id]?.name ?? id}: ${e}`);
      });
    }
  }, [status, server, serverKey, assets]);

  /** Marks an asset this machine just imported, so it isn't loaded twice. */
  const markReady = (id: Id) => set(id, "ready");

  return { status, markReady };
}

async function loadOne(
  asset: Asset,
  server: AssetServer | null,
  legacyPath: string | undefined,
  onDownloading: () => void,
): Promise<LoadedAudio> {
  try {
    return await engine.loadCachedAudio(asset.sha256, asset.name);
  } catch (e) {
    if (!isNotCached(e)) throw e;
  }
  if (legacyPath) {
    try {
      const loaded = await engine.importAudio(legacyPath);
      if (loaded.asset.sha256 === asset.sha256) return { ...loaded, asset };
      throw new Error("the file has changed on disk since it was imported");
    } catch (e) {
      if (!server) throw e;
    }
  }
  if (!server) throw new Error(`asset ${asset.sha256} is not in the local cache`);
  onDownloading();
  await engine.fetchAsset(server, asset.sha256, asset.name);
  return engine.loadCachedAudio(asset.sha256, asset.name);
}
