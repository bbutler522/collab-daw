import { createHash, randomBytes, randomUUID } from "node:crypto";
import { CreateBucketCommand, ListObjectsV2Command, PutObjectCommand } from "@aws-sdk/client-s3";
import { afterAll, afterEach, describe, expect, it } from "vitest";
import { S3BlobStore } from "../src/blobStore.js";
import type { S3Config } from "../src/config.js";
import { type TestUser, admin, createProject, createUser, startServer } from "./helpers.js";

const sha = (b: Uint8Array) => createHash("sha256").update(b).digest("hex");

type Started = Awaited<ReturnType<typeof startServer>>;
let s: Started | null = null;
afterEach(async () => {
  await s?.stop();
  s = null;
});
afterAll(() => admin.end());

function api(path: string, init: RequestInit = {}, user?: TestUser | string) {
  const headers = new Headers(init.headers);
  if (user) headers.set("authorization", `Bearer ${typeof user === "string" ? user : user.token}`);
  return fetch(new URL(path, s!.app.httpUrl), { ...init, headers, redirect: "manual" });
}

/** The desktop client's upload flow (crates/daw-assets): ask, PUT, complete. */
async function upload(project: string, user: TestUser, bytes: Buffer) {
  const id = sha(bytes);
  const base = `/projects/${project}`;
  const ask = await api(`${base}/assets/${id}/upload`, { method: "POST", body: JSON.stringify({ size: bytes.length }) }, user);
  if (ask.status !== 200) return { status: ask.status, step: "ask" as const };
  const target = await ask.json();
  if (target.exists) return { status: 200, step: "exists" as const };
  const sameServer = target.url.startsWith("/");
  const headers = new Headers(target.headers);
  if (sameServer) headers.set("authorization", `Bearer ${user.token}`);
  const put = await fetch(sameServer ? new URL(base + target.url, s!.app.httpUrl) : target.url, {
    method: "PUT",
    body: new Uint8Array(bytes),
    headers,
  });
  if (!put.ok) return { status: put.status, step: "put" as const };
  if (target.complete) {
    const done = await api(base + target.complete, { method: "POST" }, user);
    return { status: done.status, step: "complete" as const };
  }
  return { status: put.status, step: "put" as const };
}

/** Downloads through the server, following a redirect to object storage without our token. */
async function download(project: string, user: TestUser | string, id: string) {
  const res = await api(`/projects/${project}/assets/${id}`, {}, user);
  if (res.status === 302) {
    const location = res.headers.get("location")!;
    const direct = await fetch(location);
    return { status: direct.status, bytes: new Uint8Array(await direct.arrayBuffer()), location };
  }
  return { status: res.status, bytes: new Uint8Array(await res.arrayBuffer()), location: null };
}

async function people() {
  const owner = await createUser("owner");
  const editor = await createUser("editor");
  const viewer = await createUser("viewer");
  const stranger = await createUser("stranger");
  const project = await createProject(owner, [
    [editor, "editor"],
    [viewer, "viewer"],
  ]);
  return { owner, editor, viewer, stranger, project };
}

/** Behaviour every blob store must have. */
function accessRules(start: () => Promise<Started>) {
  it("uploads, dedupes and downloads by sha256 within a project", async () => {
    s = await start();
    const { editor, viewer, project } = await people();
    const bytes = randomBytes(200_000);
    const id = sha(bytes);

    expect((await download(project, viewer, id)).status).toBe(404);
    expect((await upload(project, editor, bytes)).status).toBeLessThan(300);
    // Second time: the project already has it, so no bytes are sent.
    expect((await upload(project, editor, bytes)).step).toBe("exists");

    const got = await download(project, viewer, id);
    expect(got.status).toBe(200);
    expect(sha(got.bytes)).toBe(id);
  });

  it("only lets editors upload and members download", async () => {
    s = await start();
    const { owner, editor, viewer, stranger, project } = await people();
    const bytes = randomBytes(1000);
    const id = sha(bytes);

    expect((await upload(project, viewer, bytes)).status).toBe(403);
    expect((await upload(project, stranger, bytes)).status).toBe(403);
    expect((await upload(project, owner, bytes)).status).toBeLessThan(300);

    expect((await download(project, editor, id)).status).toBe(200);
    expect((await download(project, stranger, id)).status).toBe(403);
    expect((await api(`/projects/${project}/assets/${id}`)).status).toBe(401);
    expect((await api(`/projects/${project}/assets/${id}`, {}, "garbage")).status).toBe(401);
  });

  it("doesn't let another project read a blob by knowing its hash", async () => {
    s = await start();
    const a = await people();
    const b = await people();
    const secret = randomBytes(5000);
    const id = sha(secret);
    await upload(a.project, a.editor, secret);

    // Project B can't read it, and asking to upload it doesn't grant access:
    // the server wants the bytes.
    expect((await download(b.project, b.editor, id)).status).toBe(404);
    const ask = await (
      await api(`/projects/${b.project}/assets/${id}/upload`, { method: "POST", body: JSON.stringify({ size: 5000 }) }, b.editor)
    ).json();
    expect(ask.exists).toBe(false);
    if (ask.complete) {
      // Completing without uploading anything is refused.
      expect((await api(`/projects/${b.project}${ask.complete}`, { method: "POST" }, b.editor)).status).toBe(409);
    }
    expect((await download(b.project, b.editor, id)).status).toBe(404);

    // Someone in B who really has the file can add it to B.
    expect((await upload(b.project, b.editor, secret)).status).toBeLessThan(300);
    expect(sha((await download(b.project, b.viewer, id)).bytes)).toBe(id);
  });

  it("rejects malformed ids", async () => {
    s = await start();
    const { editor, project } = await people();
    expect((await api(`/projects/${project}/assets/not-a-hash`, {}, editor)).status).toBe(400);
    expect((await api(`/projects/${project}/assets/${"A".repeat(64)}`, {}, editor)).status).toBe(400);
    expect((await api(`/projects/not-a-project/assets/${"a".repeat(64)}`, {}, editor)).status).toBe(400);
    expect((await api(`/projects/${randomUUID()}/assets/${"a".repeat(64)}`, {}, editor)).status).toBe(403);
    expect((await api(`/health`)).status).toBe(200);
  });
}

describe("asset storage (filesystem)", () => {
  accessRules(() => startServer());

  it("rejects bytes that don't match the name, and oversized uploads", async () => {
    s = await startServer({ maxAssetBytes: 1000 });
    const { editor, viewer, project } = await people();
    const wrong = sha(randomBytes(10));
    const put = await api(`/projects/${project}/assets/${wrong}`, { method: "PUT", body: randomBytes(500) }, editor);
    expect(put.status).toBe(400);
    expect((await download(project, viewer, wrong)).status).toBe(404);

    const big = randomBytes(5000);
    expect((await api(`/projects/${project}/assets/${sha(big)}`, { method: "PUT", body: big }, editor)).status).toBe(413);
  });
});

describe("asset storage (S3 presigning)", () => {
  it("presigns uploads to a per-project key that pins the sha256", async () => {
    const store = new S3BlobStore(
      {
        bucket: "daw",
        endpoint: "https://example.r2.cloudflarestorage.com",
        region: "auto",
        accessKeyId: "AKIDEXAMPLE",
        secretAccessKey: "secret",
        prefix: "assets/",
        uploadPrefix: "uploads/",
      },
      1 << 30,
    );
    const id = sha(Buffer.from("hello"));
    const project = randomUUID();
    const target = await store.uploadTarget(project, id, 5);
    const url = new URL(target.url);
    expect(url.host).toBe("example.r2.cloudflarestorage.com");
    expect(url.pathname).toBe(`/daw/uploads/${project}/${id}`);
    const signed = url.searchParams.get("X-Amz-SignedHeaders")!.split(";");
    expect(signed).toContain("x-amz-checksum-sha256");
    expect(target.headers["x-amz-checksum-sha256"]).toBe(Buffer.from(id, "hex").toString("base64"));
    expect(target.complete).toBe(`/assets/${id}/complete`);
    await expect(store.uploadTarget(project, id, 2 ** 31)).rejects.toThrow(/larger/);
  });
});

// Against a real S3-compatible server. CI runs Versity S3 Gateway in
// docker; locally:
//   docker run -d -p 7070:7070 -e ROOT_ACCESS_KEY=testkey -e ROOT_SECRET_KEY=testsecret123 \
//     -v /tmp/vgw:/data versity/versitygw posix /data
//   S3_TEST_ENDPOINT=http://127.0.0.1:7070 npm test
const endpoint = process.env.S3_TEST_ENDPOINT;
describe.skipIf(!endpoint)("asset storage (S3-compatible server)", () => {
  const config = (): S3Config => ({
    bucket: `collab-daw-test-${randomUUID().slice(0, 8)}`,
    endpoint,
    region: "us-east-1",
    accessKeyId: process.env.S3_TEST_ACCESS_KEY_ID ?? "testkey",
    secretAccessKey: process.env.S3_TEST_SECRET_ACCESS_KEY ?? "testsecret123",
    prefix: "assets/",
    uploadPrefix: "uploads/",
  });
  async function start(overrides: { maxAssetBytes?: number } = {}) {
    const s3 = config();
    const started = await startServer({ s3, ...overrides });
    await (started.app.blobs as S3BlobStore).client.send(new CreateBucketCommand({ Bucket: s3.bucket }));
    return started;
  }

  accessRules(() => start());

  it("refuses bytes that don't match the signed checksum", async () => {
    s = await start();
    const { editor, viewer, project } = await people();
    const claimed = randomBytes(1000);
    const id = sha(claimed);
    const target = await (
      await api(`/projects/${project}/assets/${id}/upload`, { method: "POST", body: JSON.stringify({ size: 1000 }) }, editor)
    ).json();
    const put = await fetch(target.url, { method: "PUT", body: randomBytes(1000), headers: target.headers });
    expect(put.ok).toBe(false);
    expect((await api(`/projects/${project}${target.complete}`, { method: "POST" }, editor)).status).toBe(409);
    expect((await download(project, viewer, id)).status).toBe(404);
  });

  it("checks staged objects itself, and moves good ones to the permanent key", async () => {
    s = await start();
    const store = s.app.blobs as S3BlobStore;
    const { editor, project } = await people();
    const bucket = (store as unknown as { config: S3Config }).config.bucket;

    // An object that skipped the checksum (as if the store ignored it).
    const forged = randomBytes(800);
    const forgedId = sha(randomBytes(8));
    await store.client.send(
      new PutObjectCommand({ Bucket: bucket, Key: store.uploadKey(project, forgedId), Body: forged }),
    );
    expect((await api(`/projects/${project}/assets/${forgedId}/complete`, { method: "POST" }, editor)).status).toBe(400);

    const good = randomBytes(800);
    expect((await upload(project, editor, good)).status).toBe(200);
    const keys = (await store.client.send(new ListObjectsV2Command({ Bucket: bucket }))).Contents?.map((o) => o.Key);
    expect(keys).toEqual([store.key(sha(good))]);
  });

  it("serves downloads as short-lived signed URLs", async () => {
    s = await start();
    const { editor, viewer, project } = await people();
    const bytes = randomBytes(3000);
    await upload(project, editor, bytes);
    const got = await download(project, viewer, sha(bytes));
    expect(got.status).toBe(200);
    expect(sha(got.bytes)).toBe(sha(bytes));
    const url = new URL(got.location!);
    expect(url.searchParams.get("X-Amz-Expires")).toBe("600");
    // Without the signature the bucket refuses.
    expect((await fetch(`${url.origin}${url.pathname}`)).status).toBe(403);
  });
});
