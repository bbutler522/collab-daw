#!/usr/bin/env node
// Works out where release builds find the backend, for CI.
//
// Each VITE_ variable wins if set. Otherwise it's derived from the
// variables the "Deploy backend" workflow already uses, so setting up the
// backend once is enough:
//
//   VITE_SUPABASE_URL  <- https://$SUPABASE_PROJECT_REF.supabase.co
//   VITE_SUPABASE_KEY  <- the project's publishable key, looked up with SUPABASE_ACCESS_TOKEN
//   VITE_SYNC_URL      <- wss://$FLY_APP.fly.dev
//
// Writes the results to $GITHUB_ENV (or prints them). With nothing set,
// writes nothing and the build falls back to a local backend.

import { appendFileSync } from "node:fs";

const env = process.env;
const out = {
  VITE_SUPABASE_URL: env.VITE_SUPABASE_URL || (env.SUPABASE_PROJECT_REF ? `https://${env.SUPABASE_PROJECT_REF}.supabase.co` : ""),
  VITE_SUPABASE_KEY: env.VITE_SUPABASE_KEY || "",
  VITE_SYNC_URL: env.VITE_SYNC_URL || (env.FLY_APP ? `wss://${env.FLY_APP}.fly.dev` : ""),
};

if (!out.VITE_SUPABASE_KEY && env.SUPABASE_PROJECT_REF && env.SUPABASE_ACCESS_TOKEN) {
  const res = await fetch(`https://api.supabase.com/v1/projects/${env.SUPABASE_PROJECT_REF}/api-keys`, {
    headers: { Authorization: `Bearer ${env.SUPABASE_ACCESS_TOKEN}` },
    signal: AbortSignal.timeout(30_000),
  });
  if (!res.ok) {
    console.error(`Looking up the publishable key: HTTP ${res.status} ${(await res.text()).slice(0, 200)}`);
    process.exit(1);
  }
  const keys = await res.json();
  out.VITE_SUPABASE_KEY =
    keys.find((k) => k.type === "publishable")?.api_key ??
    keys.find((k) => k.type === "legacy" && k.name === "anon")?.api_key ??
    "";
}

const set = Object.entries(out).filter(([, v]) => v);
if (set.length === 0) {
  console.log("::warning::No backend configured: this build will look for a local Supabase and sync server. See docs/deployment.md.");
  process.exit(0);
}
if (set.length < 3) {
  const missing = Object.keys(out).filter((k) => !out[k]);
  console.error(`::error::Backend half configured; missing ${missing.join(", ")}. See docs/deployment.md.`);
  process.exit(1);
}
const lines = set.map(([k, v]) => `${k}=${v}`);
for (const line of lines) console.log(line);
if (env.GITHUB_ENV) appendFileSync(env.GITHUB_ENV, lines.map((l) => `${l}\n`).join(""));
