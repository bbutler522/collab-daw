// Persists each project's Yjs document as one binary state file.
//
// The architecture doc's target is an update log in Postgres with periodic
// snapshots. This store keeps the same interface (load the full state,
// store the full state) so swapping it out touches nothing else.

import { mkdir, readFile, rename, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { isProjectName } from "./names.js";

export interface DocStore {
  load(name: string): Promise<Uint8Array | null>;
  store(name: string, state: Uint8Array): Promise<void>;
}

export class FsDocStore implements DocStore {
  constructor(private readonly dir: string) {}

  private path(name: string): string {
    // Hocuspocus has already rejected bad names in onAuthenticate; check
    // again because this one becomes a file path.
    if (!isProjectName(name)) throw new Error(`invalid project name ${JSON.stringify(name)}`);
    return join(this.dir, `${name}.ydoc`);
  }

  async load(name: string): Promise<Uint8Array | null> {
    try {
      return new Uint8Array(await readFile(this.path(name)));
    } catch (e) {
      if ((e as NodeJS.ErrnoException).code === "ENOENT") return null;
      throw e;
    }
  }

  async store(name: string, state: Uint8Array): Promise<void> {
    const path = this.path(name);
    await mkdir(this.dir, { recursive: true });
    // Write then rename, so a crash never leaves a half-written document.
    const tmp = `${path}.${process.pid}.${Date.now()}.tmp`;
    await writeFile(tmp, state);
    await rename(tmp, path);
  }
}
