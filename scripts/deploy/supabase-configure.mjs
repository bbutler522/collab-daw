#!/usr/bin/env node
// Configures a hosted Supabase project for Collab DAW through the
// Management API (https://supabase.com/docs/reference/api), after
// `supabase db push` has applied the migrations:
//
//   - gives the sync server's `collab_sync` role a login password
//   - sets the sign-in email templates (6-digit code) and, if SMTP_HOST is
//     set, the SMTP provider
//   - looks up the session-pooler connection string and the publishable key
//
// Environment:
//   SUPABASE_ACCESS_TOKEN   personal access token (supabase.com/dashboard/account/tokens)
//   SUPABASE_PROJECT_REF    the <ref> in https://<ref>.supabase.co
//   SUPABASE_DB_PASSWORD    the database password chosen when creating the project;
//                           collab_sync's password is derived from it unless
//                           COLLAB_SYNC_DB_PASSWORD is set
//   SMTP_HOST, SMTP_PORT, SMTP_USER, SMTP_PASS, SMTP_SENDER   optional
//
// Prints the values for the sync server and the app. In GitHub Actions it
// writes them as step outputs instead (database_url masked).

import { createHmac } from "node:crypto";
import { appendFileSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const root = join(dirname(fileURLToPath(import.meta.url)), "../..");
const env = process.env;

function need(name) {
  if (!env[name]) {
    console.error(`${name} is not set. See docs/deployment.md.`);
    process.exit(1);
  }
  return env[name];
}

const token = need("SUPABASE_ACCESS_TOKEN");
const ref = need("SUPABASE_PROJECT_REF").trim();
if (!/^[a-z0-9]{20}$/.test(ref)) {
  console.error(`SUPABASE_PROJECT_REF "${ref}" doesn't look like a project ref (20 lowercase letters and digits).`);
  process.exit(1);
}
const syncPassword =
  env.COLLAB_SYNC_DB_PASSWORD ||
  // Stable across runs, so redeploying doesn't change it, and it reveals
  // nothing about the database password.
  createHmac("sha256", need("SUPABASE_DB_PASSWORD")).update("collab-daw:collab_sync").digest("hex");
if (!/^[A-Za-z0-9_\-.~]{16,}$/.test(syncPassword)) {
  console.error("COLLAB_SYNC_DB_PASSWORD must be at least 16 characters of letters, digits and - _ . ~");
  process.exit(1);
}

async function api(method, path, body) {
  const res = await fetch(`https://api.supabase.com/v1/projects/${ref}${path}`, {
    method,
    headers: { Authorization: `Bearer ${token}`, "Content-Type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
    signal: AbortSignal.timeout(30_000),
  });
  const text = await res.text();
  if (!res.ok) throw new Error(`${method} ${path}: HTTP ${res.status} ${text.slice(0, 300)}`);
  return text ? JSON.parse(text) : null;
}

const sql = (query) => api("POST", "/database/query", { query });

// 1. The project exists and the migrations are in.
const project = await api("GET", "");
if (project.status !== "ACTIVE_HEALTHY") {
  console.error(`Project ${ref} is ${project.status}; wait until it's running (or restore it if paused).`);
  process.exit(1);
}
const [{ ok }] = await sql("select to_regrole('collab_sync') is not null as ok");
if (!ok) {
  console.error("The collab_sync role doesn't exist yet: apply the migrations first (supabase db push).");
  process.exit(1);
}
console.log(`Project ${project.name} (${ref}, ${project.region}) is running and migrated.`);

// 2. The sync server's login.
await sql(`alter role collab_sync with login password '${syncPassword}'`);
console.log("Set the collab_sync role's password.");

// 3. Sign-in emails: the app signs in with a 6-digit code.
const template = readFileSync(join(root, "supabase/templates/sign-in-code.html"), "utf8");
const subject = "Your Collab DAW sign-in code";
const authConfig = {
  external_email_enabled: true,
  mailer_otp_length: 6,
  mailer_otp_exp: 3600,
  mailer_subjects_magic_link: subject,
  mailer_templates_magic_link_content: template,
  mailer_subjects_confirmation: subject,
  mailer_templates_confirmation_content: template,
};
if (env.SMTP_HOST) {
  for (const name of ["SMTP_USER", "SMTP_PASS", "SMTP_SENDER"]) need(name);
  Object.assign(authConfig, {
    smtp_host: env.SMTP_HOST,
    smtp_port: env.SMTP_PORT || "587",
    smtp_user: env.SMTP_USER,
    smtp_pass: env.SMTP_PASS,
    smtp_admin_email: env.SMTP_SENDER,
    smtp_sender_name: "Collab DAW",
    // The built-in mailer allows a handful of emails an hour; a real
    // provider can take a sign-in per person per minute.
    rate_limit_email_sent: 100,
  });
}
await api("PATCH", "/config/auth", authConfig);
console.log(
  env.SMTP_HOST
    ? `Set the sign-in email templates and SMTP (${env.SMTP_HOST}).`
    : "Set the sign-in email templates. No SMTP_HOST: Supabase's test mailer only sends a few emails an hour.",
);

// 4. Where the sync server connects: the session pooler, as collab_sync.
const poolers = await api("GET", "/config/database/pooler");
const pooler = (Array.isArray(poolers) ? poolers : [poolers]).find((p) => p.database_type === "PRIMARY") ?? poolers[0];
if (!pooler?.db_host) throw new Error("no connection pooler found for the project");
const databaseUrl = `postgresql://collab_sync.${ref}:${syncPassword}@${pooler.db_host}:5432/${pooler.db_name || "postgres"}`;

// 5. The app's key: the publishable key, or the legacy anon key.
const keys = await api("GET", "/api-keys");
const publishable =
  keys.find((k) => k.type === "publishable")?.api_key ??
  keys.find((k) => k.type === "legacy" && k.name === "anon")?.api_key;
if (!publishable) throw new Error("the project has no publishable (or anon) API key");

const out = {
  supabase_url: `https://${ref}.supabase.co`,
  publishable_key: publishable,
  database_url: databaseUrl,
};
if (env.GITHUB_OUTPUT) {
  console.log(`::add-mask::${syncPassword}`);
  console.log(`::add-mask::${databaseUrl}`);
  appendFileSync(env.GITHUB_OUTPUT, Object.entries(out).map(([k, v]) => `${k}=${v}\n`).join(""));
  console.log("Wrote supabase_url, publishable_key and database_url as step outputs.");
} else {
  console.log("\nFor the sync server:");
  console.log(`  SUPABASE_URL=${out.supabase_url}`);
  console.log(`  DATABASE_URL=${out.database_url}`);
  console.log("For the app (VITE_ variables):");
  console.log(`  VITE_SUPABASE_URL=${out.supabase_url}`);
  console.log(`  VITE_SUPABASE_KEY=${out.publishable_key}`);
}
