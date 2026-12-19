// HTTP endpoints for a project's blobs (audio, waveform peaks, plugin
// state), served on the same port as the sync socket. Every route is under
// the project, and every request needs `Authorization: Bearer <Supabase
// access token>` from a member of it:
//
//   POST /projects/<id>/assets/<sha256>/upload    editors  { size }
//        -> { exists: true }
//         | { exists: false, url, method, headers, complete? }
//   PUT  /projects/<id>/assets/<sha256>            editors  raw bytes (disk storage only)
//   POST /projects/<id>/assets/<sha256>/complete   editors  (object storage only)
//   GET  /projects/<id>/assets/<sha256>            members  the bytes, or a redirect
//   HEAD /projects/<id>/assets/<sha256>            members
//   GET  /health
//
// A project can read a blob once one of its editors has uploaded it: the
// upload is checked against the hash and then recorded in the project's
// asset index. Blobs are still stored once, however many projects use
// them, but knowing a hash is never enough to read it.

import type { IncomingMessage, ServerResponse } from "node:http";
import { AuthError, type Authenticator, bearer } from "./auth.js";
import { type BlobStore, FsBlobStore, HashMismatchError, S3BlobStore, TooLargeError } from "./blobStore.js";
import { type Access, type AssetIndex, canEdit } from "./db.js";
import { isProjectId, isSha256 } from "./names.js";

export interface AssetRouteOptions {
  blobs: BlobStore;
  authenticate: Authenticator;
  access: Access;
  index: AssetIndex;
}

const ROUTE = /^\/projects\/([^/]+)\/assets\/([^/]+)(\/upload|\/complete)?$/;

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

/**
 * Handles the request if it is one of ours and returns true; returns false
 * so the caller can fall through to its default response.
 */
export async function handleAssetRequest(
  req: IncomingMessage,
  res: ServerResponse,
  { blobs, authenticate, access, index }: AssetRouteOptions,
): Promise<boolean> {
  const url = new URL(req.url ?? "/", "http://localhost");
  if (url.pathname === "/health") {
    send(res, 200, { ok: true });
    return true;
  }
  const match = ROUTE.exec(url.pathname);
  if (!match) return false;
  const [, projectId, sha256, action] = match;

  try {
    let user;
    try {
      user = await authenticate(bearer(req.headers.authorization));
    } catch (e) {
      if (!(e instanceof AuthError)) throw e;
      send(res, 401, { error: e.message });
      return true;
    }
    if (!isProjectId(projectId)) {
      send(res, 400, { error: "project ids are uuids" });
      return true;
    }
    if (!isSha256(sha256)) {
      send(res, 400, { error: "asset ids are lowercase hex SHA-256" });
      return true;
    }
    const role = await access.role(projectId, user.id);
    if (!role) {
      send(res, 403, { error: "you are not a member of this project" });
      return true;
    }
    const writing = action !== undefined || req.method === "PUT";
    if (writing && !canEdit(role)) {
      send(res, 403, { error: "viewers can't upload" });
      return true;
    }

    if (action === "/upload") {
      if (req.method !== "POST") return send(res, 405), true;
      const body = (await readJson(req)) as { size?: unknown };
      const size = Number(body.size);
      if (!Number.isSafeInteger(size) || size < 0) {
        send(res, 400, { error: "size (bytes) is required" });
        return true;
      }
      if (await index.has(projectId, sha256)) {
        send(res, 200, { exists: true });
        return true;
      }
      send(res, 200, { exists: false, ...(await blobs.uploadTarget(projectId, sha256, size)) });
      return true;
    }

    if (action === "/complete") {
      if (req.method !== "POST") return send(res, 405), true;
      if (!(blobs instanceof S3BlobStore)) return send(res, 404), true;
      req.resume();
      const size = await blobs.completeUpload(projectId, sha256);
      if (size === null) {
        // Already checked in (a retried request) is fine.
        if (await index.has(projectId, sha256)) return send(res, 200, { stored: true }), true;
        send(res, 409, { error: "nothing was uploaded for this asset" });
        return true;
      }
      await index.add(projectId, sha256, size, user.id);
      send(res, 200, { stored: true });
      return true;
    }

    switch (req.method) {
      case "PUT": {
        if (!(blobs instanceof FsBlobStore)) {
          send(res, 405, { error: "upload to the URL from POST .../upload" });
          return true;
        }
        const size = await blobs.receive(sha256, req);
        await index.add(projectId, sha256, size, user.id);
        send(res, 201, { stored: true });
        return true;
      }
      case "GET":
      case "HEAD": {
        if (!(await index.has(projectId, sha256))) {
          send(res, 404, { error: "not found" });
          return true;
        }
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
        res.writeHead(302, { location, "cache-control": "no-store" }).end();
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
