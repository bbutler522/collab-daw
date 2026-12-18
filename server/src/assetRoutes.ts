// HTTP endpoints for audio assets, served on the same port as the sync
// socket:
//
//   POST /assets/<sha256>/upload   { size } -> { exists: true }
//                                            | { exists: false, url, method, headers }
//   PUT  /assets/<sha256>          raw bytes (only when assets live on this server)
//   GET  /assets/<sha256>          the bytes, or a redirect to object storage
//   HEAD /assets/<sha256>
//   GET  /health
//
// Every /assets request needs `Authorization: Bearer <token>` when the
// server has a token.

import type { IncomingMessage, ServerResponse } from "node:http";
import { type BlobStore, FsBlobStore, HashMismatchError, TooLargeError } from "./blobStore.js";
import { isSha256 } from "./names.js";

export interface AssetRouteOptions {
  blobs: BlobStore;
  token: string | null;
}

const ROUTE = /^\/assets\/([^/]+)(\/upload)?$/;

function send(res: ServerResponse, status: number, body?: unknown) {
  if (body === undefined) {
    res.writeHead(status).end();
    return;
  }
  const text = JSON.stringify(body);
  res.writeHead(status, { "content-type": "application/json" }).end(text);
}

async function readJson(req: IncomingMessage, limit = 16 * 1024): Promise<unknown> {
  let text = "";
  for await (const chunk of req) {
    text += chunk;
    if (text.length > limit) throw new Error("request body too large");
  }
  return text ? JSON.parse(text) : {};
}

export function authorized(header: string | undefined, token: string | null): boolean {
  if (token === null) return true;
  return header === `Bearer ${token}`;
}

/**
 * Handles the request if it is one of ours and returns true; returns false
 * so the caller can fall through to its default response.
 */
export async function handleAssetRequest(
  req: IncomingMessage,
  res: ServerResponse,
  { blobs, token }: AssetRouteOptions,
): Promise<boolean> {
  const url = new URL(req.url ?? "/", "http://localhost");
  if (url.pathname === "/health") {
    send(res, 200, { ok: true });
    return true;
  }
  const match = ROUTE.exec(url.pathname);
  if (!match) return false;

  if (!authorized(req.headers.authorization, token)) {
    send(res, 401, { error: "unauthorized" });
    return true;
  }
  const [, sha256, upload] = match;
  if (!isSha256(sha256)) {
    send(res, 400, { error: "asset ids are lowercase hex SHA-256" });
    return true;
  }

  try {
    if (upload) {
      if (req.method !== "POST") return send(res, 405), true;
      const body = (await readJson(req)) as { size?: unknown };
      const size = Number(body.size);
      if (!Number.isSafeInteger(size) || size < 0) {
        send(res, 400, { error: "size (bytes) is required" });
        return true;
      }
      if (await blobs.exists(sha256)) {
        send(res, 200, { exists: true });
        return true;
      }
      send(res, 200, { exists: false, ...(await blobs.uploadTarget(sha256, size)) });
      return true;
    }

    switch (req.method) {
      case "PUT": {
        if (!(blobs instanceof FsBlobStore)) {
          send(res, 405, { error: "upload to the URL from POST /assets/<sha256>/upload" });
          return true;
        }
        if (await blobs.exists(sha256)) {
          // Already stored; drain and accept. Content addressing makes this safe.
          req.resume();
          send(res, 200, { stored: true });
          return true;
        }
        await blobs.write(sha256, req);
        send(res, 201, { stored: true });
        return true;
      }
      case "GET":
      case "HEAD": {
        if (blobs instanceof FsBlobStore) {
          if (!(await blobs.exists(sha256))) return send(res, 404, { error: "not found" }), true;
          res.writeHead(200, {
            "content-type": "application/octet-stream",
            "content-length": String(await blobs.size(sha256)),
            // Content-addressed, so the bytes behind a URL never change.
            "cache-control": "private, max-age=31536000, immutable",
          });
          if (req.method === "HEAD") res.end();
          else blobs.read(sha256).pipe(res);
          return true;
        }
        const location = await blobs.downloadUrl(sha256);
        if (!location) return send(res, 404, { error: "not found" }), true;
        res.writeHead(302, { location }).end();
        return true;
      }
      default:
        send(res, 405);
        return true;
    }
  } catch (e) {
    if (e instanceof HashMismatchError) send(res, 400, { error: e.message });
    else if (e instanceof TooLargeError) send(res, 413, { error: e.message });
    else {
      console.error("asset request failed", e);
      if (!res.headersSent) send(res, 500, { error: "internal error" });
      else res.destroy();
    }
    return true;
  }
}
