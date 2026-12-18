// The Collab DAW sync server: a Hocuspocus (y-websocket protocol) relay for
// project documents, plus HTTP endpoints for content-addressed audio.
//
// The server never interprets the song. It authenticates, relays Yjs
// updates and awareness (presence) between clients, and persists each
// document so a project survives everyone leaving.

import { join } from "node:path";
import { Server } from "@hocuspocus/server";
import * as Y from "yjs";
import { handleAssetRequest } from "./assetRoutes.js";
import { type BlobStore, FsBlobStore, S3BlobStore } from "./blobStore.js";
import type { Config } from "./config.js";
import { type DocStore, FsDocStore } from "./docStore.js";
import { isProjectName } from "./names.js";

export interface CollabServer {
  server: Server;
  blobs: BlobStore;
  docs: DocStore;
  listen(): Promise<void>;
  /** ws:// URL clients connect to. */
  readonly url: string;
  /** http:// base for asset requests. */
  readonly httpUrl: string;
  destroy(): Promise<void>;
}

export function createCollabServer(config: Config): CollabServer {
  const docs: DocStore = new FsDocStore(join(config.dataDir, "docs"));
  const blobs: BlobStore = config.s3
    ? new S3BlobStore(config.s3, config.maxAssetBytes)
    : new FsBlobStore(join(config.dataDir, "assets"), config.maxAssetBytes);

  const server = new Server({
    port: config.port,
    address: config.host,
    quiet: config.quiet,
    stopOnSignals: false,
    // Persist at most every 2 s while editing, and always within 10 s.
    debounce: 2000,
    maxDebounce: 10000,

    async onAuthenticate({ token, documentName }) {
      if (!isProjectName(documentName)) {
        throw new Error("invalid project name");
      }
      if (config.token !== null && token !== config.token) {
        throw new Error("unauthorized");
      }
    },

    async onLoadDocument({ document, documentName }) {
      const state = await docs.load(documentName);
      if (state) Y.applyUpdate(document, state);
    },

    async onStoreDocument({ document, documentName }) {
      await docs.store(documentName, Y.encodeStateAsUpdate(document));
    },

    async onRequest({ request, response }) {
      if (await handleAssetRequest(request, response, { blobs, token: config.token })) {
        // Hocuspocus convention: rejecting with null means "handled".
        throw null;
      }
    },
  });

  return {
    server,
    blobs,
    docs,
    async listen() {
      await server.listen();
    },
    get url() {
      return server.webSocketURL;
    },
    get httpUrl() {
      return server.httpURL;
    },
    destroy: () => server.destroy(),
  };
}
