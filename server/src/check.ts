// `npm run check` (or `node dist/check.js` in the container): checks that
// the server's configuration actually works, before people rely on it.
// Reads the same environment variables as the server and touches each
// service the way the server will:
//
//   Supabase Auth   signing keys reachable (or the legacy secret set)
//   Postgres        connects, as collab_sync, with the grants it needs
//   Object storage  write, presigned download, delete; the uploads/ cleanup rule
//   TURN            credentials work: a real relay allocation over UDP
//
// Exits 1 if anything fails. Warnings don't fail it.

import { randomBytes } from "node:crypto";
import {
  DeleteObjectCommand,
  GetBucketLifecycleConfigurationCommand,
  GetObjectCommand,
  type LifecycleRule,
  PutObjectCommand,
} from "@aws-sdk/client-s3";
import { getSignedUrl } from "@aws-sdk/s3-request-presigner";
import { S3BlobStore } from "./blobStore.js";
import { type Config, ConfigError, configFromEnv } from "./config.js";
import { createPool } from "./db.js";
import { turnCredentials } from "./jam.js";
import { CloudflareTurn } from "./turn.js";
import { probeTurn, udpTurnTarget } from "./turnProbe.js";

type Outcome = "ok" | "warn" | "fail";
let failed = false;

function report(outcome: Outcome, name: string, detail: string) {
  const mark = { ok: "ok  ", warn: "warn", fail: "FAIL" }[outcome];
  console.log(`${mark}  ${name}: ${detail}`);
  if (outcome === "fail") failed = true;
}

class Warn extends Error {}

async function check(name: string, fn: () => Promise<string>) {
  try {
    report("ok", name, await fn());
  } catch (e) {
    report(e instanceof Warn ? "warn" : "fail", name, (e as Error).message);
  }
}

async function auth(config: Config) {
  const url = `${config.auth.supabaseUrl}/auth/v1/.well-known/jwks.json`;
  const res = await fetch(url, { signal: AbortSignal.timeout(10_000) });
  if (!res.ok) throw new Error(`${url}: HTTP ${res.status}`);
  const keys = ((await res.json()) as { keys?: unknown[] }).keys ?? [];
  if (keys.length) return `${keys.length} signing key(s) at ${config.auth.supabaseUrl}`;
  if (config.auth.jwtSecret) return "no signing keys published; using SUPABASE_JWT_SECRET (legacy HS256)";
  throw new Error(
    "the project publishes no signing keys and SUPABASE_JWT_SECRET isn't set, so no sign-in would be accepted",
  );
}

async function database(config: Config) {
  const pool = createPool(config.databaseUrl);
  try {
    const { rows } = await pool.query<{ user: string }>("select current_user as user");
    const user = rows[0].user;
    const need: Array<[string, string]> = [
      ["public.project_members", "select"],
      ["public.project_assets", "select"],
      ["public.project_assets", "insert"],
      ["public.documents", "select"],
      ["public.documents", "insert"],
      ["public.documents", "update"],
      ["public.document_updates", "insert"],
      ["public.document_updates", "delete"],
    ];
    const missing: string[] = [];
    for (const [table, privilege] of need) {
      const r = await pool.query<{ ok: boolean }>("select has_table_privilege($1, $2) as ok", [table, privilege]);
      if (!r.rows[0].ok) missing.push(`${privilege} on ${table}`);
    }
    if (missing.length) throw new Error(`connected as ${user} but missing ${missing.join(", ")} (migrations applied?)`);
    if (user !== "collab_sync") {
      throw new Warn(`works, but connected as ${user}; use the least-privileged collab_sync role in production`);
    }
    return "connected as collab_sync with the grants it needs";
  } catch (e) {
    if (e instanceof Warn) throw e;
    const msg = (e as Error).message;
    if (/relation .* does not exist/.test(msg)) throw new Error(`${msg} (run supabase db push)`);
    throw new Error(msg);
  } finally {
    await pool.end();
  }
}

async function storage(config: Config) {
  if (!config.s3) {
    throw new Warn(`assets are stored on local disk at ${config.dataDir}; it must be a persistent volume`);
  }
  const s3 = config.s3;
  const client = new S3BlobStore(s3, config.maxAssetBytes).client;
  const key = `${s3.uploadPrefix}_check/${randomBytes(8).toString("hex")}`;
  const body = randomBytes(32);
  await client.send(new PutObjectCommand({ Bucket: s3.bucket, Key: key, Body: body }));
  try {
    const url = await getSignedUrl(client, new GetObjectCommand({ Bucket: s3.bucket, Key: key }), { expiresIn: 60 });
    const res = await fetch(url, { signal: AbortSignal.timeout(10_000) });
    if (!res.ok) throw new Error(`presigned download: HTTP ${res.status}`);
    if (!Buffer.from(await res.arrayBuffer()).equals(body)) throw new Error("presigned download returned other bytes");
  } finally {
    await client.send(new DeleteObjectCommand({ Bucket: s3.bucket, Key: key }));
  }
  return `s3://${s3.bucket} write, presigned download and delete work`;
}

async function cleanupRule(config: Config) {
  if (!config.s3) return "not needed without object storage";
  const s3 = config.s3;
  const client = new S3BlobStore(s3, config.maxAssetBytes).client;
  let rules: LifecycleRule[];
  try {
    rules = (await client.send(new GetBucketLifecycleConfigurationCommand({ Bucket: s3.bucket }))).Rules ?? [];
  } catch (e) {
    const name = (e as Error).name;
    if (name === "NoSuchLifecycleConfiguration") rules = [];
    else
      throw new Warn(
        `couldn't read the bucket's lifecycle rules (${name}); a bucket-scoped token usually can't. Check by hand that objects under ${s3.uploadPrefix} expire`,
      );
  }
  const rule = rules.find(
    (r) =>
      r.Status === "Enabled" &&
      r.Expiration?.Days !== undefined &&
      s3.uploadPrefix.startsWith(r.Filter?.Prefix ?? r.Prefix ?? ""),
  );
  if (!rule) throw new Warn(`no rule expires objects under ${s3.uploadPrefix}; unfinished uploads will pile up`);
  return `objects under ${s3.uploadPrefix} expire after ${rule.Expiration?.Days} day(s)`;
}

async function turn(config: Config) {
  const jam = config.jam;
  let urls: string[];
  let username: string;
  let credential: string;
  let source: string;
  if (jam.cloudflareTurn) {
    const cf = new CloudflareTurn({ ...jam.cloudflareTurn, ttlSeconds: 600 });
    await cf.refresh();
    const relay = cf.current()?.find((s) => s.username && s.credential);
    if (!relay) throw new Error("Cloudflare returned no TURN credentials");
    ({ urls } = relay);
    username = relay.username!;
    credential = relay.credential!;
    source = "Cloudflare";
  } else if (jam.turnUrls.length && jam.turnSecret) {
    urls = jam.turnUrls;
    ({ username, credential } = turnCredentials(jam.turnSecret, "collab-daw-check", 600));
    source = "TURN_SECRET";
  } else {
    throw new Warn("no TURN relay configured; players behind strict NATs won't hear each other");
  }
  const target = udpTurnTarget(urls);
  if (!target) throw new Error(`no turn: URL over UDP in ${urls.join(", ")}; the app's WebRTC needs one`);
  const relayed = await probeTurn(target, username, credential);
  return `${target.host}:${target.port} relayed for ${source} credentials (relay address ${relayed})`;
}

async function main() {
  let config: Config;
  try {
    config = configFromEnv();
  } catch (e) {
    if (e instanceof ConfigError) {
      report("fail", "configuration", e.message);
      process.exit(1);
    }
    throw e;
  }
  await check("Supabase Auth", () => auth(config));
  await check("Postgres", () => database(config));
  await check("Object storage", () => storage(config));
  await check("Upload cleanup", () => cleanupRule(config));
  await check("TURN relay", () => turn(config));
  process.exit(failed ? 1 : 0);
}

await main();
