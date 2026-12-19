// The server's view of Postgres: who may open which project, and which
// blobs each project may read. Schema: supabase/migrations.

import pg from "pg";
import { isProjectId } from "./names.js";

export type Role = "owner" | "editor" | "viewer";

export const canEdit = (role: Role | null): boolean => role === "owner" || role === "editor";

export function createPool(databaseUrl: string): pg.Pool {
  const pool = new pg.Pool({ connectionString: databaseUrl, max: 10 });
  // An idle client losing its connection must not crash the server.
  pool.on("error", (e) => console.error("postgres pool error", e.message));
  return pool;
}

export class Access {
  constructor(private readonly pool: pg.Pool) {}

  /** The user's role in a project, or null if they aren't in it (or it doesn't exist). */
  async role(projectId: string, userId: string): Promise<Role | null> {
    if (!isProjectId(projectId)) return null;
    const { rows } = await this.pool.query<{ role: Role }>(
      "select role from public.project_members where project_id = $1 and user_id = $2",
      [projectId, userId],
    );
    return rows[0]?.role ?? null;
  }

  /** Every member's role, for re-checking open connections in one query. */
  async roles(projectId: string): Promise<Map<string, Role>> {
    const { rows } = await this.pool.query<{ user_id: string; role: Role }>(
      "select user_id, role from public.project_members where project_id = $1",
      [projectId],
    );
    return new Map(rows.map((r) => [r.user_id, r.role]));
  }
}

export class AssetIndex {
  constructor(private readonly pool: pg.Pool) {}

  async has(projectId: string, sha256: string): Promise<boolean> {
    const { rowCount } = await this.pool.query(
      "select 1 from public.project_assets where project_id = $1 and sha256 = $2",
      [projectId, sha256],
    );
    return (rowCount ?? 0) > 0;
  }

  /** Lets the project read the blob. Idempotent. */
  async add(projectId: string, sha256: string, size: number, userId: string): Promise<void> {
    await this.pool.query(
      `insert into public.project_assets (project_id, sha256, size, added_by)
       values ($1, $2, $3, $4) on conflict do nothing`,
      [projectId, sha256, size, userId],
    );
  }
}
