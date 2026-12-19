// Persists each project's Yjs document in Postgres, as a snapshot plus a
// log of updates appended since.
//
// Hocuspocus calls `store` a couple of seconds after edits stop (and at
// least every 10 s while they don't). Each call appends only what changed
// since the last one, as a Yjs update computed against the state vector
// stored last time, so a long session writes small rows instead of the
// whole document every few seconds. Once a project has `compactAfter`
// updates, they are folded into the snapshot in one transaction.
//
// One sync server instance owns a document at a time (Hocuspocus keeps it
// in memory). Running several instances needs Hocuspocus's Redis extension
// so they share documents; see docs/deployment.md.

import type pg from "pg";
import * as Y from "yjs";
import { isProjectId } from "./names.js";

export interface DocStore {
  load(projectId: string): Promise<Uint8Array | null>;
  store(projectId: string, doc: Y.Doc): Promise<void>;
  /** Forget per-document bookkeeping once the server unloads it. */
  unloaded(projectId: string): void;
}

function checkId(projectId: string) {
  if (!isProjectId(projectId)) throw new Error(`invalid project id ${JSON.stringify(projectId)}`);
}

/** An update that changes nothing: no structs, empty delete set. */
const isEmptyUpdate = (u: Uint8Array) => u.length <= 2;

export class PgDocStore implements DocStore {
  /** State vector of what is in Postgres for each loaded document. */
  private readonly stored = new Map<string, Uint8Array>();
  /** Updates in the log per document, so we know when to compact. */
  private readonly logLength = new Map<string, number>();
  /** Serializes stores per document. */
  private readonly queue = new Map<string, Promise<void>>();

  constructor(
    private readonly pool: pg.Pool,
    private readonly compactAfter = 100,
  ) {}

  async load(projectId: string): Promise<Uint8Array | null> {
    checkId(projectId);
    const snap = await this.pool.query<{ snapshot: Buffer }>(
      "select snapshot from public.documents where project_id = $1",
      [projectId],
    );
    const log = await this.pool.query<{ data: Buffer }>(
      "select data from public.document_updates where project_id = $1 order by id",
      [projectId],
    );
    const parts = [
      ...(snap.rows[0] ? [snap.rows[0].snapshot] : []),
      ...log.rows.map((r) => r.data),
    ].map((b) => new Uint8Array(b));
    this.logLength.set(projectId, log.rows.length);
    if (parts.length === 0) {
      this.stored.set(projectId, Y.encodeStateVector(new Y.Doc()));
      return null;
    }
    const merged = parts.length === 1 ? parts[0] : Y.mergeUpdates(parts);
    this.stored.set(projectId, Y.encodeStateVectorFromUpdate(merged));
    return merged;
  }

  store(projectId: string, doc: Y.Doc): Promise<void> {
    checkId(projectId);
    const previous = this.queue.get(projectId) ?? Promise.resolve();
    const next = previous.catch(() => {}).then(() => this.storeNow(projectId, doc));
    this.queue.set(projectId, next);
    void next.finally(() => {
      if (this.queue.get(projectId) === next) this.queue.delete(projectId);
    });
    return next;
  }

  private async storeNow(projectId: string, doc: Y.Doc): Promise<void> {
    const since = this.stored.get(projectId);
    const vector = Y.encodeStateVector(doc);
    const length = this.logLength.get(projectId) ?? 0;

    if (since) {
      const update = Y.encodeStateAsUpdate(doc, since);
      if (isEmptyUpdate(update)) return;
      if (length + 1 < this.compactAfter) {
        await this.pool.query(
          "insert into public.document_updates (project_id, data) values ($1, $2)",
          [projectId, Buffer.from(update)],
        );
        this.stored.set(projectId, vector);
        this.logLength.set(projectId, length + 1);
        return;
      }
    }

    // Compact: the full state becomes the snapshot and the log empties.
    // Without a known state vector (never loaded here) this is also the
    // safe choice, since a full state never loses anything.
    const state = Y.encodeStateAsUpdate(doc);
    const client = await this.pool.connect();
    try {
      await client.query("begin");
      await client.query(
        `insert into public.documents (project_id, snapshot, updated_at) values ($1, $2, now())
         on conflict (project_id) do update set snapshot = excluded.snapshot, updated_at = now()`,
        [projectId, Buffer.from(state)],
      );
      await client.query("delete from public.document_updates where project_id = $1", [projectId]);
      await client.query("commit");
    } catch (e) {
      await client.query("rollback").catch(() => {});
      throw e;
    } finally {
      client.release();
    }
    this.stored.set(projectId, vector);
    this.logLength.set(projectId, 0);
  }

  unloaded(projectId: string): void {
    // A store still queued keeps using the values it captured.
    if (this.queue.has(projectId)) return;
    this.stored.delete(projectId);
    this.logLength.delete(projectId);
  }
}
