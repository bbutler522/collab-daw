// A live connection between this machine's project document and a shared
// project on the sync server.
//
// The Y.Doc is the same object the UI already edits; the provider sends
// local updates to the server and applies everyone else's, so nothing in
// the edit functions or the engine path changes. A local IndexedDB copy
// keeps the project usable offline and merges back on reconnect.
//
// Presence (who is here, their cursor, selection and playhead) travels on
// the same socket as Yjs awareness and is never stored.

import { HocuspocusProvider, WebSocketStatus } from "@hocuspocus/provider";
import { IndexeddbPersistence } from "y-indexeddb";
import type * as Y from "yjs";
import type { AssetServer } from "../engine/bridge";
import type { LocalPresence } from "./presence";

export interface SessionConfig {
  /** ws:// or wss:// URL of the sync server. */
  serverUrl: string;
  /** Project id on the server: letters, digits, - and _. */
  project: string;
  token: string;
  user: { name: string; color: string };
}

export type SessionStatus = "connecting" | "connected" | "offline" | "unauthorized";

export const PROJECT_ID = /^[A-Za-z0-9_-]{1,64}$/;

/** A short random project id that is easy to read out or paste. */
export function newProjectId(): string {
  const alphabet = "abcdefghijkmnpqrstuvwxyz23456789";
  const bytes = crypto.getRandomValues(new Uint8Array(10));
  return Array.from(bytes, (b) => alphabet[b % alphabet.length]).join("");
}

/**
 * A join code carries everything another person needs except the token:
 * `<server url>#<project id>`.
 */
export function joinCode(serverUrl: string, project: string): string {
  return `${serverUrl.replace(/\/+$/, "")}#${project}`;
}

export function parseJoinCode(code: string): { serverUrl: string; project: string } | null {
  const m = /^(wss?:\/\/[^#\s]+)#([A-Za-z0-9_-]{1,64})$/.exec(code.trim());
  return m ? { serverUrl: m[1], project: m[2] } : null;
}

export class CollabSession {
  readonly provider: HocuspocusProvider;
  private readonly persistence: IndexeddbPersistence | null;
  private statusValue: SessionStatus = "connecting";
  private listeners = new Set<() => void>();
  private syncedOnce = false;

  constructor(
    readonly doc: Y.Doc,
    readonly config: SessionConfig,
  ) {
    // Offline copy, per project. Unavailable outside a browser context (tests).
    this.persistence =
      typeof indexedDB === "undefined"
        ? null
        : new IndexeddbPersistence(`collab-daw:${config.serverUrl}#${config.project}`, doc);

    this.provider = new HocuspocusProvider({
      url: config.serverUrl,
      name: config.project,
      document: doc,
      token: config.token || null,
      onStatus: ({ status }) => {
        if (this.statusValue === "unauthorized") return;
        this.setStatus(
          status === WebSocketStatus.Connected && this.syncedOnce
            ? "connected"
            : status === WebSocketStatus.Disconnected
              ? "offline"
              : "connecting",
        );
      },
      onSynced: ({ state }) => {
        if (!state) return;
        this.syncedOnce = true;
        this.setStatus("connected");
      },
      onAuthenticationFailed: () => this.setStatus("unauthorized"),
    });
    this.setPresence({ user: config.user, cursor: null, selection: null, playhead: null });
  }

  get status(): SessionStatus {
    return this.statusValue;
  }

  get assetServer(): AssetServer {
    return { url: this.config.serverUrl, token: this.config.token || null };
  }

  get code(): string {
    return joinCode(this.config.serverUrl, this.config.project);
  }

  get awareness() {
    // Always present: we never pass `awareness: null`.
    return this.provider.awareness!;
  }

  /** Resolves once the server's copy has arrived (or the offline copy, if never connected). */
  whenLoaded(): Promise<void> {
    return new Promise((resolve) => {
      if (this.syncedOnce) return resolve();
      this.provider.on("synced", () => resolve());
    });
  }

  /** Merges fields into this person's presence. */
  setPresence(fields: Partial<LocalPresence>) {
    const current = (this.awareness.getLocalState() ?? {}) as Partial<LocalPresence>;
    this.awareness.setLocalState({ ...current, ...fields });
  }

  subscribe(cb: () => void): () => void {
    this.listeners.add(cb);
    return () => this.listeners.delete(cb);
  }

  private setStatus(s: SessionStatus) {
    if (s === this.statusValue) return;
    this.statusValue = s;
    for (const cb of this.listeners) cb();
  }

  destroy() {
    // Tell the others we left right away instead of letting presence time out.
    this.awareness.setLocalState(null);
    this.provider.destroy();
    void this.persistence?.destroy();
    this.listeners.clear();
  }
}
