import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { HocuspocusProvider } from "@hocuspocus/provider";
import * as Y from "yjs";
import type { Config } from "../src/config.js";
import { type CollabServer, createCollabServer } from "../src/server.js";

export async function startServer(overrides: Partial<Config> = {}, dataDir?: string) {
  const dir = dataDir ?? (await mkdtemp(join(tmpdir(), "collab-daw-test-")));
  const app = createCollabServer({
    host: "127.0.0.1",
    port: 0,
    dataDir: dir,
    token: null,
    maxAssetBytes: 1024 * 1024,
    s3: null,
    quiet: true,
    ...overrides,
  });
  await app.listen();
  return {
    app,
    dir,
    async stop(keepData = false) {
      await app.destroy();
      if (!keepData) await rm(dir, { recursive: true, force: true });
    },
  };
}

export function connect(app: CollabServer, name: string, token: string | null = null) {
  const doc = new Y.Doc();
  const provider = new HocuspocusProvider({ url: app.url, name, document: doc, token });
  return { doc, provider };
}

export function synced(provider: HocuspocusProvider): Promise<void> {
  if (provider.isSynced) return Promise.resolve();
  return new Promise((resolve) => provider.on("synced", () => resolve()));
}

export async function until(check: () => boolean, ms = 3000): Promise<void> {
  const start = Date.now();
  while (!check()) {
    if (Date.now() - start > ms) throw new Error("timed out waiting for condition");
    await new Promise((r) => setTimeout(r, 10));
  }
}
