// TURN relays from Cloudflare Realtime, as an alternative to running coturn.
//
// Cloudflare hands out short-lived credentials from an API call
// (https://developers.cloudflare.com/realtime/turn/generate-credentials/).
// Calling it on every jam join would make joining depend on Cloudflare
// answering quickly, so the server keeps one set and renews it in the
// background well before it expires. Everyone shares that set; what it
// unlocks is relaying, and only for its lifetime.

import type { IceServer } from "./jam.js";

export interface CloudflareTurnConfig {
  keyId: string;
  apiToken: string;
  /** How long each fetched set of credentials lasts. */
  ttlSeconds: number;
}

const API = "https://rtc.live.cloudflare.com/v1/turn/keys";

/** Retry a failed fetch after this long. */
const RETRY_MS = 60_000;

export class CloudflareTurn {
  private servers: IceServer[] | null = null;
  private expiresAt = 0;
  private timer: NodeJS.Timeout | null = null;
  private inFlight: Promise<void> | null = null;

  constructor(
    private readonly config: CloudflareTurnConfig,
    private readonly fetchFn: typeof fetch = fetch,
    private readonly now: () => number = Date.now,
  ) {}

  /**
   * The current ICE servers, or null before the first successful fetch or
   * once the last set has expired.
   */
  current(): IceServer[] | null {
    return this.servers && this.now() < this.expiresAt ? this.servers : null;
  }

  /** Fetches a fresh set now. Rejects if Cloudflare refuses or doesn't answer. */
  refresh(): Promise<void> {
    this.inFlight ??= this.fetchOnce().finally(() => {
      this.inFlight = null;
    });
    return this.inFlight;
  }

  private async fetchOnce() {
    const res = await this.fetchFn(
      `${API}/${encodeURIComponent(this.config.keyId)}/credentials/generate-ice-servers`,
      {
        method: "POST",
        headers: { Authorization: `Bearer ${this.config.apiToken}`, "Content-Type": "application/json" },
        body: JSON.stringify({ ttl: this.config.ttlSeconds }),
        signal: AbortSignal.timeout(10_000),
      },
    );
    if (!res.ok) {
      throw new Error(`Cloudflare TURN credentials: HTTP ${res.status} ${(await res.text()).slice(0, 200)}`);
    }
    const body = (await res.json()) as { iceServers?: unknown };
    const servers = parseIceServers(body.iceServers);
    if (!servers.length) throw new Error("Cloudflare TURN credentials: no ICE servers in the reply");
    this.servers = servers;
    this.expiresAt = this.now() + this.config.ttlSeconds * 1000;
  }

  /**
   * Fetches now and keeps the set fresh: it's renewed once half its
   * lifetime has passed, so credentials handed to a player always have at
   * least half the TTL left.
   */
  start() {
    const schedule = (ms: number) => {
      this.timer = setTimeout(tick, ms);
      this.timer.unref();
    };
    const tick = () => {
      this.refresh().then(
        () => schedule((this.config.ttlSeconds * 1000) / 2),
        (e) => {
          console.error((e as Error).message);
          schedule(RETRY_MS);
        },
      );
    };
    tick();
  }

  stop() {
    if (this.timer) clearTimeout(this.timer);
    this.timer = null;
  }
}

function parseIceServers(value: unknown): IceServer[] {
  // The older `credentials/generate` endpoint returned a single object.
  const list = Array.isArray(value) ? value : value ? [value] : [];
  const out: IceServer[] = [];
  for (const item of list) {
    if (!item || typeof item !== "object") continue;
    const { urls, username, credential } = item as Record<string, unknown>;
    const urlList = (Array.isArray(urls) ? urls : [urls]).filter((u): u is string => typeof u === "string");
    if (!urlList.length) continue;
    const server: IceServer = { urls: urlList };
    if (typeof username === "string") server.username = username;
    if (typeof credential === "string") server.credential = credential;
    out.push(server);
  }
  return out;
}
