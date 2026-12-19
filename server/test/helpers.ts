// Test fixtures: a real Postgres with the Supabase migrations applied (the
// local Supabase stack, or `supabase db start` in CI), users inserted
// straight into auth.users, and access tokens signed with a test secret
// the server is configured to trust.

import { randomUUID } from "node:crypto";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { HocuspocusProvider } from "@hocuspocus/provider";
import { SignJWT } from "jose";
import pg from "pg";
import * as Y from "yjs";
import type { Config } from "../src/config.js";
import { type CollabServer, createCollabServer } from "../src/server.js";

export const DATABASE_URL =
  process.env.DATABASE_URL ?? "postgresql://postgres:postgres@127.0.0.1:54322/postgres";
export const SUPABASE_URL = "http://supabase.test";
export const JWT_SECRET = "test-secret-that-is-at-least-32-characters";

/** Fixture setup runs as postgres; the server runs as collab_sync, with only its grants. */
export const admin = new pg.Pool({ connectionString: DATABASE_URL, max: 4 });

export function serverPool(): pg.Pool {
  return new pg.Pool({ connectionString: DATABASE_URL, max: 4, options: "-c role=collab_sync" });
}

export interface TestUser {
  id: string;
  email: string;
  token: string;
}

export async function token(
  userId: string,
  opts: { issuer?: string; expiresIn?: string; secret?: string; aud?: string } = {},
): Promise<string> {
  return new SignJWT({ role: "authenticated", email: `${userId}@test.local` })
    .setProtectedHeader({ alg: "HS256" })
    .setSubject(userId)
    .setIssuer(opts.issuer ?? `${SUPABASE_URL}/auth/v1`)
    .setAudience(opts.aud ?? "authenticated")
    .setIssuedAt()
    .setExpirationTime(opts.expiresIn ?? "1h")
    .sign(new TextEncoder().encode(opts.secret ?? JWT_SECRET));
}

export async function createUser(name = "user"): Promise<TestUser> {
  const id = randomUUID();
  const email = `${name}-${id.slice(0, 8)}@test.local`;
  await admin.query(
    "insert into auth.users (id, email, aud, role) values ($1, $2, 'authenticated', 'authenticated')",
    [id, email],
  );
  return { id, email, token: await token(id) };
}

/** A project owned by `owner`, with the other users as members in the given roles. */
export async function createProject(
  owner: TestUser,
  members: Array<[TestUser, "editor" | "viewer"]> = [],
): Promise<string> {
  const { rows } = await admin.query<{ id: string }>(
    "insert into public.projects (name, owner_id) values ('Test song', $1) returning id",
    [owner.id],
  );
  const id = rows[0].id;
  await admin.query("insert into public.project_members values ($1, $2, 'owner')", [id, owner.id]);
  for (const [user, role] of members) {
    await admin.query("insert into public.project_members values ($1, $2, $3)", [id, user.id, role]);
  }
  return id;
}

export async function setRole(project: string, user: TestUser, role: "editor" | "viewer" | null) {
  if (role === null) {
    await admin.query("delete from public.project_members where project_id = $1 and user_id = $2", [
      project,
      user.id,
    ]);
  } else {
    await admin.query("update public.project_members set role = $3 where project_id = $1 and user_id = $2", [
      project,
      user.id,
      role,
    ]);
  }
}

export function testConfig(dataDir: string, overrides: Partial<Config> = {}): Config {
  return {
    host: "127.0.0.1",
    port: 0,
    databaseUrl: DATABASE_URL,
    auth: { supabaseUrl: SUPABASE_URL, jwtSecret: JWT_SECRET },
    dataDir,
    maxAssetBytes: 1024 * 1024,
    s3: null,
    // Tests trigger re-checks themselves.
    accessRecheckMs: 60_000,
    compactAfter: 100,
    jam: { stunUrls: ["stun:stun.example.test:3478"], turnUrls: [], turnSecret: null, turnTtlSeconds: 3600, cloudflareTurn: null },
    quiet: true,
    ...overrides,
  };
}

export async function startServer(overrides: Partial<Config> = {}) {
  const dir = await mkdtemp(join(tmpdir(), "collab-daw-test-"));
  const pool = serverPool();
  const app = createCollabServer(testConfig(dir, overrides), { pool });
  await app.listen();
  return {
    app,
    dir,
    pool,
    async stop() {
      await app.destroy();
      await pool.end();
      await rm(dir, { recursive: true, force: true });
    },
  };
}

export function connect(app: CollabServer, name: string, token: string | null) {
  const doc = new Y.Doc();
  const provider = new HocuspocusProvider({ url: app.url, name, document: doc, token });
  return { doc, provider };
}

/** Resolves "synced", "denied" or "closed", whichever happens first. */
export function outcome(provider: HocuspocusProvider): Promise<"synced" | "denied"> {
  return new Promise((resolve) => {
    if (provider.isSynced) return resolve("synced");
    provider.on("synced", () => resolve("synced"));
    provider.on("authenticationFailed", () => resolve("denied"));
  });
}

export function synced(provider: HocuspocusProvider): Promise<void> {
  return outcome(provider).then((o) => {
    if (o !== "synced") throw new Error(`connection ${o}`);
  });
}

export async function until(check: () => boolean | Promise<boolean>, ms = 4000): Promise<void> {
  const start = Date.now();
  while (!(await check())) {
    if (Date.now() - start > ms) throw new Error("timed out waiting for condition");
    await new Promise((r) => setTimeout(r, 20));
  }
}

export const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
