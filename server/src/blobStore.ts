// Content-addressed storage for audio assets, keyed by SHA-256.
//
// Clients never send bytes through the sync socket. They ask the server
// where to upload (`uploadTarget`) and where to download (`downloadUrl`):
//   * FsBlobStore answers with this server's own /assets/<sha256> URL and
//     verifies the hash itself as the bytes stream in.
//   * S3BlobStore (Cloudflare R2, AWS S3, MinIO) answers with presigned URLs,
//     so audio goes straight between the client and the bucket. The upload
//     URL is signed with the expected SHA-256, so the bucket rejects bytes
//     that don't match the name.

import { createHash } from "node:crypto";
import { createReadStream, createWriteStream } from "node:fs";
import { mkdir, rename, rm, stat } from "node:fs/promises";
import { join } from "node:path";
import type { Readable } from "node:stream";
import { pipeline } from "node:stream/promises";
import {
  GetObjectCommand,
  HeadObjectCommand,
  PutObjectCommand,
  S3Client,
} from "@aws-sdk/client-s3";
import { getSignedUrl } from "@aws-sdk/s3-request-presigner";
import type { S3Config } from "./config.js";
import { isSha256 } from "./names.js";

export interface UploadTarget {
  /** Absolute, or relative to the server's HTTP base URL. */
  url: string;
  method: "PUT";
  headers: Record<string, string>;
}

export interface BlobStore {
  exists(sha256: string): Promise<boolean>;
  uploadTarget(sha256: string, size: number): Promise<UploadTarget>;
  /** Absolute or server-relative URL, or null if the asset isn't stored. */
  downloadUrl(sha256: string): Promise<string | null>;
}

export class HashMismatchError extends Error {}
export class TooLargeError extends Error {}

/** Presigned URLs stay valid this long. Long enough for a slow upload to start. */
const PRESIGN_SECONDS = 60 * 60;

function checkSha(sha256: string) {
  if (!isSha256(sha256)) throw new Error(`invalid sha256 ${JSON.stringify(sha256)}`);
}

export class FsBlobStore implements BlobStore {
  constructor(
    private readonly dir: string,
    private readonly maxBytes: number,
  ) {}

  path(sha256: string): string {
    checkSha(sha256);
    // Two-character fan-out keeps directories small.
    return join(this.dir, sha256.slice(0, 2), sha256);
  }

  async exists(sha256: string): Promise<boolean> {
    try {
      return (await stat(this.path(sha256))).isFile();
    } catch {
      return false;
    }
  }

  async uploadTarget(sha256: string): Promise<UploadTarget> {
    checkSha(sha256);
    return { url: `/assets/${sha256}`, method: "PUT", headers: {} };
  }

  async downloadUrl(sha256: string): Promise<string | null> {
    return (await this.exists(sha256)) ? `/assets/${sha256}` : null;
  }

  /**
   * Streams `body` into the store, hashing as it goes. The file only appears
   * under its name once the hash has been checked.
   */
  async write(sha256: string, body: Readable): Promise<void> {
    const dest = this.path(sha256);
    await mkdir(join(this.dir, sha256.slice(0, 2)), { recursive: true });
    const tmp = `${dest}.${process.pid}.${Date.now()}.part`;
    const hash = createHash("sha256");
    let bytes = 0;
    const maxBytes = this.maxBytes;
    try {
      await pipeline(
        body,
        async function* (source: AsyncIterable<Buffer>) {
          for await (const chunk of source) {
            bytes += chunk.length;
            if (bytes > maxBytes) throw new TooLargeError(`asset is larger than ${maxBytes} bytes`);
            hash.update(chunk);
            yield chunk;
          }
        },
        createWriteStream(tmp),
      );
      const actual = hash.digest("hex");
      if (actual !== sha256) {
        throw new HashMismatchError(`content hashes to ${actual}, not ${sha256}`);
      }
      await rename(tmp, dest);
    } catch (e) {
      await rm(tmp, { force: true });
      throw e;
    }
  }

  read(sha256: string): Readable {
    return createReadStream(this.path(sha256));
  }

  async size(sha256: string): Promise<number> {
    return (await stat(this.path(sha256))).size;
  }
}

export class S3BlobStore implements BlobStore {
  private readonly client: S3Client;

  constructor(
    private readonly config: S3Config,
    private readonly maxBytes: number,
    client?: S3Client,
  ) {
    this.client =
      client ??
      new S3Client({
        region: config.region,
        endpoint: config.endpoint,
        credentials:
          config.accessKeyId && config.secretAccessKey
            ? { accessKeyId: config.accessKeyId, secretAccessKey: config.secretAccessKey }
            : undefined,
        // Path-style works everywhere (R2, MinIO) and avoids DNS per bucket.
        forcePathStyle: true,
        // Only add checksums we ask for; R2 rejects some SDK defaults.
        requestChecksumCalculation: "WHEN_REQUIRED",
        responseChecksumValidation: "WHEN_REQUIRED",
      });
  }

  key(sha256: string): string {
    checkSha(sha256);
    return `${this.config.prefix}${sha256}`;
  }

  async exists(sha256: string): Promise<boolean> {
    try {
      await this.client.send(new HeadObjectCommand({ Bucket: this.config.bucket, Key: this.key(sha256) }));
      return true;
    } catch (e) {
      const status = (e as { $metadata?: { httpStatusCode?: number } }).$metadata?.httpStatusCode;
      if (status === 404 || (e as Error).name === "NotFound") return false;
      throw e;
    }
  }

  async uploadTarget(sha256: string, size: number): Promise<UploadTarget> {
    if (size > this.maxBytes) throw new TooLargeError(`asset is larger than ${this.maxBytes} bytes`);
    const checksum = Buffer.from(sha256, "hex").toString("base64");
    const command = new PutObjectCommand({
      Bucket: this.config.bucket,
      Key: this.key(sha256),
      ContentLength: size,
      ContentType: "application/octet-stream",
      ChecksumSHA256: checksum,
    });
    const url = await getSignedUrl(this.client, command, {
      expiresIn: PRESIGN_SECONDS,
      // Keep these as signed headers rather than query parameters, so the
      // client must send them and the bucket checks the bytes against them.
      unhoistableHeaders: new Set(["x-amz-checksum-sha256"]),
    });
    return {
      url,
      method: "PUT",
      headers: {
        "content-type": "application/octet-stream",
        "x-amz-checksum-sha256": checksum,
      },
    };
  }

  async downloadUrl(sha256: string): Promise<string | null> {
    if (!(await this.exists(sha256))) return null;
    return getSignedUrl(
      this.client,
      new GetObjectCommand({ Bucket: this.config.bucket, Key: this.key(sha256) }),
      { expiresIn: PRESIGN_SECONDS },
    );
  }
}
