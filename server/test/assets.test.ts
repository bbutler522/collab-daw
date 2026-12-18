import { createHash, randomBytes } from "node:crypto";
import { afterEach, describe, expect, it } from "vitest";
import { S3BlobStore } from "../src/blobStore.js";
import { startServer } from "./helpers.js";

const sha = (b: Uint8Array) => createHash("sha256").update(b).digest("hex");

type Started = Awaited<ReturnType<typeof startServer>>;
let s: Started | null = null;
afterEach(async () => {
  await s?.stop();
  s = null;
});

async function api(path: string, init: RequestInit = {}, token?: string) {
  const headers = new Headers(init.headers);
  if (token) headers.set("authorization", `Bearer ${token}`);
  return fetch(new URL(path, s!.app.httpUrl), { ...init, headers });
}

describe("asset storage (filesystem)", () => {
  it("uploads, dedupes and downloads by sha256", async () => {
    s = await startServer();
    const bytes = randomBytes(200_000);
    const id = sha(bytes);

    const before = await (await api(`/assets/${id}/upload`, { method: "POST", body: JSON.stringify({ size: bytes.length }) })).json();
    expect(before).toEqual({ exists: false, url: `/assets/${id}`, method: "PUT", headers: {} });

    const put = await api(before.url, { method: "PUT", body: bytes });
    expect(put.status).toBe(201);

    const after = await (await api(`/assets/${id}/upload`, { method: "POST", body: JSON.stringify({ size: bytes.length }) })).json();
    expect(after).toEqual({ exists: true });

    const head = await api(`/assets/${id}`, { method: "HEAD" });
    expect(head.headers.get("content-length")).toBe(String(bytes.length));

    const got = new Uint8Array(await (await api(`/assets/${id}`)).arrayBuffer());
    expect(sha(got)).toBe(id);
  });

  it("rejects bytes that don't match the name", async () => {
    s = await startServer();
    const bytes = randomBytes(1000);
    const wrong = sha(randomBytes(10));
    const put = await api(`/assets/${wrong}`, { method: "PUT", body: bytes });
    expect(put.status).toBe(400);
    expect((await api(`/assets/${wrong}`)).status).toBe(404);
  });

  it("rejects oversized uploads and malformed ids", async () => {
    s = await startServer({ maxAssetBytes: 1000 });
    const bytes = randomBytes(5000);
    expect((await api(`/assets/${sha(bytes)}`, { method: "PUT", body: bytes })).status).toBe(413);
    expect((await api(`/assets/not-a-hash`)).status).toBe(400);
    expect((await api(`/assets/${"A".repeat(64)}`)).status).toBe(400);
  });

  it("requires the token when one is set", async () => {
    s = await startServer({ token: "secret" });
    const id = sha(Buffer.from("x"));
    expect((await api(`/assets/${id}`)).status).toBe(401);
    expect((await api(`/assets/${id}`, {}, "wrong")).status).toBe(401);
    expect((await api(`/assets/${id}`, {}, "secret")).status).toBe(404);
    expect((await api(`/health`)).status).toBe(200);
  });
});

describe("asset storage (S3 / R2)", () => {
  it("presigns uploads that pin the sha256", async () => {
    const store = new S3BlobStore(
      {
        bucket: "daw",
        endpoint: "https://example.r2.cloudflarestorage.com",
        region: "auto",
        accessKeyId: "AKIDEXAMPLE",
        secretAccessKey: "secret",
        prefix: "assets/",
      },
      1 << 30,
    );
    const id = sha(Buffer.from("hello"));
    const target = await store.uploadTarget(id, 5);
    const url = new URL(target.url);
    expect(url.host).toBe("example.r2.cloudflarestorage.com");
    expect(url.pathname).toBe(`/daw/assets/${id}`);
    const signed = url.searchParams.get("X-Amz-SignedHeaders")!.split(";");
    expect(signed).toContain("x-amz-checksum-sha256");
    expect(target.headers["x-amz-checksum-sha256"]).toBe(Buffer.from(id, "hex").toString("base64"));
    await expect(store.uploadTarget(id, 2 ** 31)).rejects.toThrow(/larger/);
  });
});
