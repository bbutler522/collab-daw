import { createServer } from "node:http";
import type { AddressInfo } from "node:net";
import { SignJWT, exportJWK, generateKeyPair } from "jose";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { AuthError, type Authenticator, bearer, createAuthenticator } from "../src/auth.js";

// A stand-in Supabase that publishes an ES256 key, as current projects do.
let url = "";
let close: () => void = () => {};
let privateKey: CryptoKey;
let otherKey: CryptoKey;
let authenticate: Authenticator;

beforeAll(async () => {
  const pair = await generateKeyPair("ES256");
  privateKey = pair.privateKey;
  otherKey = (await generateKeyPair("ES256")).privateKey;
  const jwk = { ...(await exportJWK(pair.publicKey)), kid: "key-1", alg: "ES256", use: "sig" };
  const server = createServer((req, res) => {
    if (req.url === "/auth/v1/.well-known/jwks.json") {
      res.writeHead(200, { "content-type": "application/json" }).end(JSON.stringify({ keys: [jwk] }));
    } else res.writeHead(404).end();
  });
  await new Promise<void>((r) => server.listen(0, "127.0.0.1", r));
  url = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
  close = () => server.close();
  authenticate = createAuthenticator({ supabaseUrl: url, jwtSecret: null });
});
afterAll(() => close());

const sign = (key: CryptoKey, claims: { sub?: string; iss?: string; exp?: string } = {}) => {
  const jwt = new SignJWT({ email: "ana@example.com", role: "authenticated" })
    .setProtectedHeader({ alg: "ES256", kid: "key-1" })
    .setIssuer(claims.iss ?? `${url}/auth/v1`)
    .setAudience("authenticated")
    .setIssuedAt()
    .setExpirationTime(claims.exp ?? "1h");
  if (claims.sub !== "") jwt.setSubject(claims.sub ?? "4b1f8a52-7f3e-4a8e-9a43-0f8b0c3e9d11");
  return jwt.sign(key);
};

describe("access tokens", () => {
  it("accepts tokens signed with the project's published key", async () => {
    expect(await authenticate(await sign(privateKey))).toEqual({
      id: "4b1f8a52-7f3e-4a8e-9a43-0f8b0c3e9d11",
      email: "ana@example.com",
    });
  });

  it("refuses other keys, issuers, expired tokens and tokens without a user", async () => {
    await expect(authenticate(await sign(otherKey))).rejects.toBeInstanceOf(AuthError);
    await expect(authenticate(await sign(privateKey, { iss: "https://x.supabase.co/auth/v1" }))).rejects.toThrow(
      /invalid token/,
    );
    await expect(authenticate(await sign(privateKey, { exp: "-10m" }))).rejects.toThrow(/expired/);
    await expect(authenticate(await sign(privateKey, { sub: "" }))).rejects.toThrow(/no user/);
    await expect(authenticate(null)).rejects.toThrow(/sign in/);
  });

  it("refuses HS256 tokens unless the legacy secret is configured", async () => {
    const secret = "legacy-secret-that-is-at-least-32-chars!";
    const hs = await new SignJWT({})
      .setProtectedHeader({ alg: "HS256" })
      .setSubject("4b1f8a52-7f3e-4a8e-9a43-0f8b0c3e9d11")
      .setIssuer(`${url}/auth/v1`)
      .setAudience("authenticated")
      .setExpirationTime("1h")
      .sign(new TextEncoder().encode(secret));
    await expect(authenticate(hs)).rejects.toThrow(/SUPABASE_JWT_SECRET/);
    const legacy = createAuthenticator({ supabaseUrl: url, jwtSecret: secret });
    expect((await legacy(hs)).id).toBe("4b1f8a52-7f3e-4a8e-9a43-0f8b0c3e9d11");
  });

  it("reads bearer headers", () => {
    expect(bearer("Bearer abc.def")).toBe("abc.def");
    expect(bearer("bearer x")).toBe("x");
    expect(bearer("Basic x")).toBeNull();
    expect(bearer(undefined)).toBeNull();
  });
});
