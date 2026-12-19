// The Collab DAW sync server: a Hocuspocus (y-websocket protocol) relay for
// project documents, plus HTTP endpoints for content-addressed blobs.
//
// The server never interprets the song. It checks who is connecting and
// what they may do in the project, relays Yjs updates and awareness
// (presence) between them, and persists each document in Postgres so a
// project survives everyone leaving.
//
// Access: every connection presents a Supabase access token. Owners and
// editors get a read-write connection, viewers a read-only one (the server
// drops their document updates but relays their presence), and anyone else
// is refused. Live jams (jam.ts) use the same sockets: players are
// introduced to each other and their WebRTC offers relayed, with owners and
// editors marked as players and viewers as listeners. Open connections are re-checked against the database every
// `accessRecheckMs`, so removing someone or changing their role applies
// within seconds: a removed member is disconnected, and someone whose role
// changes reconnects with the new one.

import { join } from "node:path";
import { Server } from "@hocuspocus/server";
import type pg from "pg";
import * as Y from "yjs";
import { handleAssetRequest } from "./assetRoutes.js";
import { AuthError, type Authenticator, type User, createAuthenticator } from "./auth.js";
import { type BlobStore, FsBlobStore, S3BlobStore } from "./blobStore.js";
import type { Config } from "./config.js";
import { Access, AssetIndex, type Role, canEdit, createPool } from "./db.js";
import { type DocStore, PgDocStore } from "./docStore.js";
import { JamRooms } from "./jam.js";
import { CloudflareTurn } from "./turn.js";
import { isProjectId } from "./names.js";

/** Per-connection context, set when the connection is authenticated. */
export interface ConnectionContext {
  user: User;
  role: Role;
  /** Set while this connection is in the project's live jam. */
  jam?: { id: string; name: string };
}

export interface CollabServer {
  server: Server<ConnectionContext>;
  blobs: BlobStore;
  docs: DocStore;
  pool: pg.Pool;
  /** Live jam signaling (see jam.ts). */
  jams: JamRooms;
  listen(): Promise<void>;
  /** Runs one access re-check now (tests; normally on a timer). */
  recheckAccess(): Promise<void>;
  /** ws:// URL clients connect to. */
  readonly url: string;
  /** http:// base for asset requests. */
  readonly httpUrl: string;
  destroy(): Promise<void>;
}

/**
 * Closes a client's socket so it reconnects and authenticates again: a
 * removed member is then refused, and someone whose role changed learns
 * their new scope (and a new editor's document resyncs). The app opens one
 * socket per project, so this affects only this project.
 */
function reconnect(connection: { webSocket: { close(code?: number, reason?: string): void } }) {
  connection.webSocket.close(4205, "Access changed");
}

export interface ServerDeps {
  pool?: pg.Pool;
  authenticate?: Authenticator;
  /** Overrides the Cloudflare TURN client made from config (tests). */
  cloudflareTurn?: CloudflareTurn | null;
}

export function createCollabServer(config: Config, deps: ServerDeps = {}): CollabServer {
  const pool = deps.pool ?? createPool(config.databaseUrl);
  const ownsPool = !deps.pool;
  const authenticate = deps.authenticate ?? createAuthenticator(config.auth);
  const access = new Access(pool);
  const index = new AssetIndex(pool);
  const docs: DocStore = new PgDocStore(pool, config.compactAfter);
  const blobs: BlobStore = config.s3
    ? new S3BlobStore(config.s3, config.maxAssetBytes)
    : new FsBlobStore(join(config.dataDir, "assets"), config.maxAssetBytes);
  // Credentials last twice the TTL players are promised, renewed halfway.
  const cloudflareTurn =
    deps.cloudflareTurn !== undefined
      ? deps.cloudflareTurn
      : config.jam.cloudflareTurn
        ? new CloudflareTurn({ ...config.jam.cloudflareTurn, ttlSeconds: 2 * config.jam.turnTtlSeconds })
        : null;
  const jams = new JamRooms(config.jam, cloudflareTurn);

  const server = new Server<ConnectionContext>({
    port: config.port,
    address: config.host,
    quiet: config.quiet,
    stopOnSignals: false,
    // Persist at most every 2 s while editing, and always within 10 s.
    debounce: 2000,
    maxDebounce: 10000,

    async onAuthenticate({ token, documentName, connectionConfig }): Promise<ConnectionContext> {
      if (!isProjectId(documentName)) throw new Error("invalid project id");
      let user: User;
      try {
        user = await authenticate(token);
      } catch (e) {
        if (e instanceof AuthError) throw new Error(e.message);
        throw e;
      }
      const role = await access.role(documentName, user.id);
      if (!role) throw new Error("not a member of this project");
      connectionConfig.readOnly = !canEdit(role);
      return { user, role };
    },

    async onLoadDocument({ document, documentName }) {
      const state = await docs.load(documentName);
      if (state) Y.applyUpdate(document, state);
    },

    async onStoreDocument({ document, documentName }) {
      await docs.store(documentName, document);
    },

    // Live jam signaling rides on the project socket (stateless messages).
    async onStateless({ connection, documentName, payload }) {
      jams.handle(documentName, connection, payload);
    },

    async onDisconnect({ documentName, context }) {
      jams.disconnected(documentName, context);
    },

    async afterUnloadDocument({ documentName }) {
      docs.unloaded(documentName);
    },

    async onRequest({ request, response }) {
      if (await handleAssetRequest(request, response, { blobs, authenticate, access, index })) {
        // Hocuspocus convention: rejecting with null means "handled".
        throw null;
      }
    },
  });

  async function recheckAccess() {
    for (const [name, document] of server.hocuspocus.documents) {
      const connections = document.getConnections();
      if (connections.length === 0) continue;
      let roles: Map<string, Role>;
      try {
        roles = await access.roles(name);
      } catch (e) {
        // Keep everyone connected through a database hiccup.
        console.error("access re-check failed", (e as Error).message);
        continue;
      }
      for (const connection of connections) {
        const context = connection.context as ConnectionContext | undefined;
        if (!context?.user) continue;
        const role = roles.get(context.user.id);
        if (!role) {
          // Drop their edits from now on; the reconnect is then refused.
          connection.readOnly = true;
          reconnect(connection);
          continue;
        }
        if (canEdit(role) !== canEdit(context.role)) {
          connection.readOnly = !canEdit(role);
          reconnect(connection);
        }
        context.role = role;
      }
    }
  }

  let timer: NodeJS.Timeout | null = null;
  let checking = false;

  return {
    server,
    blobs,
    docs,
    pool,
    jams,
    async listen() {
      await server.listen();
      cloudflareTurn?.start();
      timer = setInterval(() => {
        if (checking) return;
        checking = true;
        void recheckAccess().finally(() => {
          checking = false;
        });
      }, config.accessRecheckMs);
      timer.unref();
    },
    recheckAccess,
    get url() {
      return server.webSocketURL;
    },
    get httpUrl() {
      return server.httpURL;
    },
    async destroy() {
      if (timer) clearInterval(timer);
      cloudflareTurn?.stop();
      // Flushes pending document stores before the pool goes away.
      await server.destroy();
      if (ownsPool) await pool.end();
    },
  };
}
