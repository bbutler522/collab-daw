import { describe, expect, it } from "vitest";
import { configFromEnv } from "../src/config.js";
import { iceServers } from "../src/jam.js";
import { CloudflareTurn } from "../src/turn.js";
import { udpTurnTarget } from "../src/turnProbe.js";

const reply = {
  iceServers: [
    { urls: ["stun:stun.cloudflare.com:3478", "stun:stun.cloudflare.com:443"] },
    {
      urls: ["turn:turn.cloudflare.com:3478?transport=udp", "turns:turn.cloudflare.com:5349?transport=tcp"],
      username: "u1",
      credential: "c1",
    },
  ],
};

function fakeFetch(responses: Array<() => Response>) {
  const calls: Array<{ url: string; init: RequestInit }> = [];
  const fn = (async (url: string, init: RequestInit) => {
    calls.push({ url, init });
    const next = responses.shift();
    if (!next) throw new Error("unexpected fetch");
    return next();
  }) as unknown as typeof fetch;
  return { fn, calls };
}

const json = (body: unknown, status = 201) => () =>
  new Response(JSON.stringify(body), { status, headers: { "Content-Type": "application/json" } });

const jam = {
  stunUrls: ["stun:stun.l.google.com:19302"],
  turnUrls: [],
  turnSecret: null,
  turnTtlSeconds: 3600,
  cloudflareTurn: { keyId: "key", apiToken: "tok" },
};

describe("Cloudflare TURN", () => {
  it("asks for credentials with the key's token and the TTL", async () => {
    const f = fakeFetch([json(reply)]);
    const cf = new CloudflareTurn({ keyId: "key 1", apiToken: "tok", ttlSeconds: 7200 }, f.fn);
    expect(cf.current()).toBeNull();
    await cf.refresh();
    expect(f.calls[0].url).toBe(
      "https://rtc.live.cloudflare.com/v1/turn/keys/key%201/credentials/generate-ice-servers",
    );
    expect(f.calls[0].init.method).toBe("POST");
    expect((f.calls[0].init.headers as Record<string, string>).Authorization).toBe("Bearer tok");
    expect(JSON.parse(f.calls[0].init.body as string)).toEqual({ ttl: 7200 });
    expect(cf.current()).toEqual(reply.iceServers);
  });

  it("forgets credentials once they expire", async () => {
    let now = 1_000_000;
    const cf = new CloudflareTurn({ keyId: "k", apiToken: "t", ttlSeconds: 60 }, fakeFetch([json(reply)]).fn, () => now);
    await cf.refresh();
    now += 59_000;
    expect(cf.current()).not.toBeNull();
    now += 2_000;
    expect(cf.current()).toBeNull();
  });

  it("keeps the last good set when a refresh fails", async () => {
    const f = fakeFetch([json(reply), json({ errors: ["bad token"] }, 401)]);
    const cf = new CloudflareTurn({ keyId: "k", apiToken: "t", ttlSeconds: 60 }, f.fn);
    await cf.refresh();
    await expect(cf.refresh()).rejects.toThrow(/HTTP 401/);
    expect(cf.current()).toEqual(reply.iceServers);
  });

  it("accepts the older single-object reply", async () => {
    const cf = new CloudflareTurn(
      { keyId: "k", apiToken: "t", ttlSeconds: 60 },
      fakeFetch([json({ iceServers: reply.iceServers[1] })]).fn,
    );
    await cf.refresh();
    expect(cf.current()).toEqual([reply.iceServers[1]]);
  });

  it("hands players Cloudflare's servers plus configured STUN, or STUN alone before the first fetch", async () => {
    const cf = new CloudflareTurn({ keyId: "k", apiToken: "t", ttlSeconds: 60 }, fakeFetch([json(reply)]).fn);
    expect(iceServers(jam, "u", cf)).toEqual([{ urls: ["stun:stun.l.google.com:19302"] }]);
    await cf.refresh();
    expect(iceServers(jam, "u", cf)).toEqual([{ urls: ["stun:stun.l.google.com:19302"] }, ...reply.iceServers]);
    expect(iceServers({ ...jam, stunUrls: ["stun:stun.cloudflare.com:3478"] }, "u", cf)).toEqual(reply.iceServers);
  });

  it("is configured from the environment", () => {
    const base = { DATABASE_URL: "postgres://x", SUPABASE_URL: "https://x.supabase.co" };
    expect(configFromEnv(base).jam.cloudflareTurn).toBeNull();
    expect(
      configFromEnv({ ...base, CLOUDFLARE_TURN_KEY_ID: "k", CLOUDFLARE_TURN_API_TOKEN: "t" }).jam.cloudflareTurn,
    ).toEqual({ keyId: "k", apiToken: "t" });
    expect(() => configFromEnv({ ...base, CLOUDFLARE_TURN_KEY_ID: "k" })).toThrow(/go together/);
  });

  it("finds the plain-UDP TURN server to probe", () => {
    expect(udpTurnTarget(reply.iceServers[1].urls)).toEqual({ host: "turn.cloudflare.com", port: 3478 });
    expect(udpTurnTarget(["turns:t:5349", "turn:t:3478?transport=tcp"])).toBeNull();
    expect(udpTurnTarget(["turn:t"])).toEqual({ host: "t", port: 3478 });
    expect(udpTurnTarget(["turn:[2001:db8::1]:3479"])).toEqual({ host: "2001:db8::1", port: 3479 });
  });
});
