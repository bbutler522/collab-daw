// Server configuration, read from environment variables.

export interface S3Config {
  bucket: string;
  /** For Cloudflare R2: https://<account-id>.r2.cloudflarestorage.com */
  endpoint?: string;
  region: string;
  accessKeyId?: string;
  secretAccessKey?: string;
  /** Prefix for object keys, e.g. "assets/". */
  prefix: string;
}

export interface Config {
  host: string;
  port: number;
  /** Where documents (and, without S3, assets) are stored on disk. */
  dataDir: string;
  /**
   * Shared secret clients must present. Unset means anyone who can reach
   * the server can join any project, which is only for local development.
   * Real accounts and per-project roles replace this later.
   */
  token: string | null;
  /** Largest asset accepted, in bytes. */
  maxAssetBytes: number;
  /** Object storage for assets; null stores them in dataDir. */
  s3: S3Config | null;
  quiet: boolean;
}

export function configFromEnv(env: NodeJS.ProcessEnv = process.env): Config {
  const s3: S3Config | null = env.S3_BUCKET
    ? {
        bucket: env.S3_BUCKET,
        endpoint: env.S3_ENDPOINT || undefined,
        region: env.S3_REGION || "auto",
        accessKeyId: env.S3_ACCESS_KEY_ID || undefined,
        secretAccessKey: env.S3_SECRET_ACCESS_KEY || undefined,
        prefix: env.S3_PREFIX ?? "assets/",
      }
    : null;
  return {
    host: env.HOST || "0.0.0.0",
    port: Number(env.PORT || 1234),
    dataDir: env.DATA_DIR || "./data",
    token: env.COLLAB_TOKEN || null,
    maxAssetBytes: Number(env.MAX_ASSET_BYTES || 2 * 1024 ** 3),
    s3,
    quiet: env.QUIET === "1",
  };
}
