// Content-addressed storage for audio assets, peaks and plugin state,
// keyed by SHA-256.
//
// Clients never send bytes through the sync socket. They ask the server
// where to upload (`uploadTarget`) and where to download (`downloadUrl`):
//   * FsBlobStore answers with this server's own URL and verifies the hash
//     itself as the bytes stream in.
//   * S3BlobStore (Cloudflare R2, AWS S3, any S3-compatible store) answers
//     with presigned URLs, so audio goes straight between the client and
//     the bucket. An upload goes to a per-project staging key, signed with
//     the expected SHA-256 so the bucket rejects other bytes; the client
//     then asks the server to complete it, and the server checks the
//     object and moves it to its permanent key.
//
// Uploading is also how a project gets access to a blob (see
// assetRoutes.ts), so even a blob that is already stored has to be
// uploaded again by a project that doesn't have it yet. That is what keeps
// someone who merely knows a hash from reading another project's audio.

import { createHash } from "node:crypto";
import { createReadStream, createWriteStream } from "node:fs";
import { mkdir, rename, rm, stat } from "node:fs/promises";
import { join } from "node:path";
import type { Readable } from "node:stream";
import { pipeline } from "node:stream/promises";
import {
  ChecksumMode,
  CopyObjectCommand,
  DeleteObjectCommand,
  GetObjectCommand,
  HeadObjectCommand,
  PutObjectCommand,
  S3Client,
} from "@aws-sdk/client-s3";
import { getSignedUrl } from "@aws-sdk/s3-request-presigner";
import type { S3Config } from "./config.js";
import { isProjectId, isSha256 } from "./names.js";

export interface UploadTarget {
  /** Absolute, or relative to the project's asset base URL. */
  url: string;
  method: "PUT";
  headers: Record<string, string>;
  /**
   * When set, POST here (relative to the project's asset base URL) after
   * the PUT succeeds; the upload only counts once that returns.
   */
  complete?: string;
}

export interface BlobStore {
  exists(sha256: string): Promise<boolean>;
  uploadTarget(projectId: string, sha256: string, size: number): Promise<UploadTarget>;
  /** Absolute or server-relative URL, or null if the asset isn't stored. */
  downloadUrl(sha256: string): Promise<string | null>;
}

export class HashMismatchError extends Error {}
export class TooLargeError extends Error {}

/** Upload URLs stay valid this long: long enough for a slow upload to start. */
const UPLOAD_URL_SECONDS = 60 * 60;
/** Download URLs are short-lived; a download only has to start in time. */
const DOWNLOAD_URL_SECONDS = 10 * 60;

function checkSha(sha256: string) {
  if (!isSha256(sha256)) throw new Error(`invalid sha256 ${JSON.stringify(sha256)}`);
}

function checkProject(projectId: string) {
  if (!isProjectId(projectId)) throw new Error(`invalid project id ${JSON.stringify(projectId)}`);
}

/** Passes chunks through while hashing and counting them. */
function hashing(maxBytes: number, onDone: (sha256: string, bytes: number) => void) {
  return async function* (source: AsyncIterable<Buffer>) {
    const hash = createHash("sha256");
    let bytes = 0;
    for await (const chunk of source) {
      bytes += chunk.length;
      if (bytes > maxBytes) throw new TooLargeError(`asset is larger than ${maxBytes} bytes`);
      hash.update(chunk);
      yield chunk;
    }
    onDone(hash.digest("hex"), bytes);
  };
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

  async uploadTarget(projectId: string, sha256: string): Promise<UploadTarget> {
    checkProject(projectId);
    checkSha(sha256);
    return { url: `/assets/${sha256}`, method: "PUT", headers: {} };
  }

  async downloadUrl(sha256: string): Promise<string | null> {
    return (await this.exists(sha256)) ? `/assets/${sha256}` : null;
  }

  /**
   * Streams `body` in, hashing as it goes, and returns its size once the
   * hash has been checked. The file only appears under its name after
   * that. If the blob is already stored, the bytes are still read and
   * checked (they prove the uploader has the file) but not written again.
   */
  async receive(sha256: string, body: Readable): Promise<number> {
    const dest = this.path(sha256);
    let actual = "";
    let size = 0;
    const check = hashing(this.maxBytes, (h, n) => {
      actual = h;
      size = n;
    });
    const verify = () => {
      if (actual !== sha256) throw new HashMismatchError(`content hashes to ${actual}, not ${sha256}`);
    };

    if (await this.exists(sha256)) {
      await pipeline(body, check, async (source: AsyncIterable<Buffer>) => {
        for await (const _ of source);
      });
      verify();
      return size;
    }

    await mkdir(join(this.dir, sha256.slice(0, 2)), { recursive: true });
    const tmp = `${dest}.${process.pid}.${Date.now()}.part`;
    try {
      await pipeline(body, check, createWriteStream(tmp));
      verify();
      await rename(tmp, dest);
      return size;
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

const httpStatus = (e: unknown) => (e as { $metadata?: { httpStatusCode?: number } }).$metadata?.httpStatusCode;
const isNotFound = (e: unknown) =>
  httpStatus(e) === 404 || ["NotFound", "NoSuchKey"].includes((e as Error).name);

export class S3BlobStore implements BlobStore {
  readonly client: S3Client;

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
        // Path-style works everywhere (R2, other S3-compatible stores) and
        // avoids DNS per bucket.
        forcePathStyle: true,
        // Only add checksums we ask for; R2 rejects some SDK defaults.
        requestChecksumCalculation: "WHEN_REQUIRED",
        responseChecksumValidation: "WHEN_REQUIRED",
      });
  }

  /** Where a blob lives once it's checked in. */
  key(sha256: string): string {
    checkSha(sha256);
    return `${this.config.prefix}${sha256}`;
  }

  /** Where a project's upload waits to be checked in. */
  uploadKey(projectId: string, sha256: string): string {
    checkProject(projectId);
    checkSha(sha256);
    return `${this.config.uploadPrefix}${projectId}/${sha256}`;
  }

  private async head(key: string, withChecksum = false) {
    try {
      return await this.client.send(
        new HeadObjectCommand({
          Bucket: this.config.bucket,
          Key: key,
          ChecksumMode: withChecksum ? ChecksumMode.ENABLED : undefined,
        }),
      );
    } catch (e) {
      if (isNotFound(e)) return null;
      throw e;
    }
  }

  async exists(sha256: string): Promise<boolean> {
    return (await this.head(this.key(sha256))) !== null;
  }

  async uploadTarget(projectId: string, sha256: string, size: number): Promise<UploadTarget> {
    if (size > this.maxBytes) throw new TooLargeError(`asset is larger than ${this.maxBytes} bytes`);
    const checksum = Buffer.from(sha256, "hex").toString("base64");
    const command = new PutObjectCommand({
      Bucket: this.config.bucket,
      Key: this.uploadKey(projectId, sha256),
      ContentLength: size,
      ContentType: "application/octet-stream",
      ChecksumSHA256: checksum,
    });
    const url = await getSignedUrl(this.client, command, {
      expiresIn: UPLOAD_URL_SECONDS,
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
      complete: `/assets/${sha256}/complete`,
    };
  }

  /**
   * Checks in a project's upload: confirms the staged object exists and
   * hashes to `sha256`, moves it to the blob's permanent key (unless that
   * already exists) and returns its size. Returns null when nothing was
   * uploaded.
   */
  async completeUpload(projectId: string, sha256: string): Promise<number | null> {
    const staged = this.uploadKey(projectId, sha256);
    const head = await this.head(staged, true);
    if (!head) return null;
    const remove = () =>
      this.client.send(new DeleteObjectCommand({ Bucket: this.config.bucket, Key: staged }));

    const size = head.ContentLength ?? 0;
    if (size > this.maxBytes) {
      await remove();
      throw new TooLargeError(`asset is larger than ${this.maxBytes} bytes`);
    }
    // The signed checksum header means the bucket refused other bytes. If
    // the store doesn't report the checksum back, hash the object here
    // rather than trust it.
    const expected = Buffer.from(sha256, "hex").toString("base64");
    if (head.ChecksumSHA256 !== expected) {
      const actual = await this.hashObject(staged);
      if (actual !== sha256) {
        await remove();
        throw new HashMismatchError(`content hashes to ${actual}, not ${sha256}`);
      }
    }
    if (!(await this.exists(sha256))) {
      await this.client.send(
        new CopyObjectCommand({
          Bucket: this.config.bucket,
          Key: this.key(sha256),
          CopySource: `${this.config.bucket}/${staged}`,
          ContentType: "application/octet-stream",
          MetadataDirective: "REPLACE",
        }),
      );
    }
    await remove();
    return size;
  }

  private async hashObject(key: string): Promise<string> {
    const object = await this.client.send(new GetObjectCommand({ Bucket: this.config.bucket, Key: key }));
    let sha = "";
    await pipeline(
      object.Body as Readable,
      hashing(this.maxBytes, (h) => {
        sha = h;
      }),
      async (source: AsyncIterable<Buffer>) => {
        for await (const _ of source);
      },
    );
    return sha;
  }

  async downloadUrl(sha256: string): Promise<string | null> {
    if (!(await this.exists(sha256))) return null;
    return getSignedUrl(
      this.client,
      new GetObjectCommand({ Bucket: this.config.bucket, Key: this.key(sha256) }),
      { expiresIn: DOWNLOAD_URL_SECONDS },
    );
  }
}
