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
//
// The connection authenticates with the signed-in user's Supabase access
// token. The server says whether we may write (owners and editors) or only
// read (viewers); a read-only session makes the document read-only here
// too, so the screen never shows edits nobody else will see.

import { HocuspocusProvider, WebSocketStatus } from "@hocuspocus/provider";
import { IndexeddbPersistence } from "y-indexeddb";
import type * as Y from "yjs";
import type { AssetServer } from "../engine/bridge";
import { setDocReadOnly } from "../project/doc";
import type { LocalPresence } from "./presence";

export interface SessionConfig {
  /** ws:// or wss:// URL of the sync server. */
  serverUrl: string;
  /** The project's id (its row in Supabase). */
  project: string;
  /** A valid access token for the signed-in user; called on every (re)connect. */
  freshToken(): Promise<string>;
  /** The current access token, for asset requests. */
  accessToken(): string | null;
  user: { name: string; color: string };
}

/**
 * `readonly`: connected as a viewer, so edits are refused.
 * `unauthorized`: the server refused us (signed out, or no longer a member).
 */
export type SessionStatus = "connecting" | "connected" | "readonly" | "offline" | "unauthorized";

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
      token: () => config.freshToken(),
      onStatus: ({ status }) => {
        if (this.statusValue === "unauthorized") return;
        this.setStatus(
          status === WebSocketStatus.Connected && this.syncedOnce
            ? this.connectedStatus()
            : status === WebSocketStatus.Disconnected
              ? "offline"
              : "connecting",
        );
      },
      onAuthenticated: ({ scope }) => {
        this.readOnly = scope === "readonly";
        setDocReadOnly(doc, this.readOnly);
        if (this.syncedOnce) this.setStatus(this.connectedStatus());
      },
      onSynced: ({ state }) => {
        if (!state) return;
        this.syncedOnce = true;
        this.setStatus(this.connectedStatus());
      },
      onAuthenticationFailed: () => this.setStatus("unauthorized"),
    });
    this.setPresence({ user: config.user, cursor: null, selection: null, playhead: null });
  }

  private readOnly = false;

  private connectedStatus(): SessionStatus {
    return this.readOnly ? "readonly" : "connected";
  }

  get status(): SessionStatus {
    return this.statusValue;
  }

  /** Where this project's audio lives; the token is read at each request. */
  get assetServer(): AssetServer {
    const { serverUrl, project, accessToken } = this.config;
    return {
      url: `${serverUrl.replace(/\/+$/, "")}/projects/${project}`,
      get token() {
        return accessToken();
      },
    };
  }

  get project(): string {
    return this.config.project;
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
    // The document stays open as a local copy, which can be edited again.
    setDocReadOnly(this.doc, false);
    void this.persistence?.destroy();
    this.listeners.clear();
  }
}
