// Server configuration, read from environment variables.

export interface S3Config {
  bucket: string;
  /** For Cloudflare R2: https://<account-id>.r2.cloudflarestorage.com */
  endpoint?: string;
  region: string;
  accessKeyId?: string;
  secretAccessKey?: string;
  /** Prefix for stored blobs, e.g. "assets/". Keys are `<prefix><sha256>`. */
  prefix: string;
  /**
   * Prefix for uploads that haven't been checked in yet:
   * `<uploadPrefix><project>/<sha256>`. Give it a lifecycle rule that
   * deletes objects after a day, for uploads that never completed.
   */
  uploadPrefix: string;
}

import type { JamConfig } from "./jam.js";

export interface AuthConfig {
  /**
   * The Supabase project URL, e.g. https://abcd.supabase.co or
   * http://127.0.0.1:54321. Tokens must be issued by `<url>/auth/v1`, and
   * asymmetric signing keys are fetched from its JWKS endpoint.
   */
  supabaseUrl: string;
  /**
   * The legacy shared JWT secret, for projects that still sign tokens with
   * HS256. Unset means only asymmetric (JWKS) tokens are accepted.
   */
  jwtSecret: string | null;
}

export interface Config {
  host: string;
  port: number;
  /** Postgres connection string: documents, memberships, the asset index. */
  databaseUrl: string;
  auth: AuthConfig;
  /** Without S3, assets are stored on disk here. */
  dataDir: string;
  /** Largest asset accepted, in bytes. */
  maxAssetBytes: number;
  /** Object storage for assets; null stores them in dataDir. */
  s3: S3Config | null;
  /**
   * How often open connections are checked against current memberships,
   * so removing someone or changing their role takes effect without
   * waiting for them to reconnect.
   */
  accessRecheckMs: number;
  /** Fold a document's update log into its snapshot after this many updates. */
  compactAfter: number;
  /** STUN and TURN servers handed to jam players. */
  jam: JamConfig;
  quiet: boolean;
}

export class ConfigError extends Error {}

function required(env: NodeJS.ProcessEnv, name: string): string {
  const value = env[name];
  if (!value) throw new ConfigError(`${name} is required (see server/README.md)`);
  return value;
}

function list(value: string): string[] {
  return value
    .split(",")
    .map((s) => s.trim())
    .filter(Boolean);
}

export function configFromEnv(env: NodeJS.ProcessEnv = process.env): Config {
  if (!!env.CLOUDFLARE_TURN_KEY_ID !== !!env.CLOUDFLARE_TURN_API_TOKEN) {
    throw new ConfigError("CLOUDFLARE_TURN_KEY_ID and CLOUDFLARE_TURN_API_TOKEN go together");
  }
  const s3: S3Config | null = env.S3_BUCKET
    ? {
        bucket: env.S3_BUCKET,
        endpoint: env.S3_ENDPOINT || undefined,
        region: env.S3_REGION || "auto",
        accessKeyId: env.S3_ACCESS_KEY_ID || undefined,
        secretAccessKey: env.S3_SECRET_ACCESS_KEY || undefined,
        prefix: env.S3_PREFIX ?? "assets/",
        uploadPrefix: env.S3_UPLOAD_PREFIX ?? "uploads/",
      }
    : null;
  if (s3 && s3.uploadPrefix.startsWith(s3.prefix)) {
    throw new ConfigError("S3_UPLOAD_PREFIX must not be inside S3_PREFIX");
  }
  return {
    host: env.HOST || "0.0.0.0",
    port: Number(env.PORT || 1234),
    databaseUrl: required(env, "DATABASE_URL"),
    auth: {
      supabaseUrl: required(env, "SUPABASE_URL").replace(/\/+$/, ""),
      jwtSecret: env.SUPABASE_JWT_SECRET || null,
    },
    dataDir: env.DATA_DIR || "./data",
    maxAssetBytes: Number(env.MAX_ASSET_BYTES || 2 * 1024 ** 3),
    s3,
    accessRecheckMs: Number(env.ACCESS_RECHECK_MS || 15_000),
    compactAfter: Number(env.COMPACT_AFTER || 100),
    jam: {
      stunUrls: list(env.STUN_URLS ?? "stun:stun.l.google.com:19302"),
      turnUrls: list(env.TURN_URLS ?? ""),
      turnSecret: env.TURN_SECRET || null,
      turnTtlSeconds: Number(env.TURN_TTL_SECONDS || 12 * 3600),
      cloudflareTurn:
        env.CLOUDFLARE_TURN_KEY_ID && env.CLOUDFLARE_TURN_API_TOKEN
          ? { keyId: env.CLOUDFLARE_TURN_KEY_ID, apiToken: env.CLOUDFLARE_TURN_API_TOKEN }
          : null,
    },
    quiet: env.QUIET === "1",
  };
}
