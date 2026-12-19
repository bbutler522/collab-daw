// Live jamming signaling.
//
// Jam audio goes peer to peer over WebRTC; the server only introduces the
// players and passes each connection's offer and answer along. It rides on
// the project's existing socket as Hocuspocus stateless messages, so only
// project members can take part, and the server attaches every player's
// role-derived `canPlay` itself: owners and editors play, viewers listen.
// Clients never send their own `canPlay`, so a viewer can't claim to play.
//
// Messages (JSON, always with a `jam` field):
//   client → server
//     { jam: "join", peer, name }      enter the jam (peer: a random id)
//     { jam: "signal", to, data }      pass `data` (an offer or answer) to a player
//     { jam: "leave" }
//   server → client
//     { jam: "joined", self, peers, iceServers }   reply to join
//     { jam: "peer", peer }                        someone joined
//     { jam: "left", peer }                        someone left (id)
//     { jam: "signal", from, data }                `from` is { id, name, canPlay }
//     { jam: "error", message }
//
// Whoever joins sends offers to everyone already there; they answer. Only
// one side ever offers, so two offers never cross.

import { createHmac } from "node:crypto";
import type { Connection } from "@hocuspocus/server";
import { type Role, canEdit } from "./db.js";
import type { CloudflareTurn } from "./turn.js";

export interface JamConfig {
  /** STUN servers, e.g. stun:stun.l.google.com:19302. */
  stunUrls: string[];
  /** TURN servers (turn: or turns: URLs) sharing one secret. */
  turnUrls: string[];
  /** coturn's `static-auth-secret` (use-auth-secret / TURN REST API). */
  turnSecret: string | null;
  /** How long TURN credentials last. */
  turnTtlSeconds: number;
  /**
   * Cloudflare Realtime TURN instead of coturn: the TURN key's id and API
   * token (see turn.ts). Its reply includes Cloudflare's STUN servers.
   */
  cloudflareTurn: { keyId: string; apiToken: string } | null;
}

export interface IceServer {
  urls: string[];
  username?: string;
  credential?: string;
}

export interface JamPeer {
  id: string;
  name: string;
  canPlay: boolean;
}

/** What the jam keeps on each connection's context. */
export interface JamContext {
  user: { id: string };
  role: Role;
  jam?: { id: string; name: string };
}

const PEER_ID = /^[A-Za-z0-9_-]{8,64}$/;
/** An SDP with a few dozen candidates is a few KB; leave plenty of room. */
const MAX_SIGNAL_BYTES = 64 * 1024;

/**
 * Short-lived TURN credentials in coturn's REST format: the username is
 * `<expiry unix time>:<user id>` and the password is the base64 HMAC-SHA1
 * of the username under the shared secret.
 */
export function turnCredentials(secret: string, userId: string, ttlSeconds: number, now = Date.now()) {
  const username = `${Math.floor(now / 1000) + ttlSeconds}:${userId}`;
  const credential = createHmac("sha1", secret).update(username).digest("base64");
  return { username, credential };
}

export function iceServers(config: JamConfig, userId: string, cloudflare?: CloudflareTurn | null): IceServer[] {
  const servers: IceServer[] = [];
  const relayed = cloudflare?.current();
  if (relayed) {
    // Cloudflare's list already has STUN; add any configured ones it lacks.
    const theirs = new Set(relayed.flatMap((s) => s.urls));
    const extra = config.stunUrls.filter((u) => !theirs.has(u));
    return extra.length ? [{ urls: extra }, ...relayed] : relayed;
  }
  if (config.stunUrls.length) servers.push({ urls: config.stunUrls });
  if (config.turnUrls.length && config.turnSecret) {
    servers.push({ urls: config.turnUrls, ...turnCredentials(config.turnSecret, userId, config.turnTtlSeconds) });
  }
  return servers;
}

function cleanName(name: unknown): string {
  const s = typeof name === "string" ? name.replace(/[\u0000-\u001f]/g, "").trim() : "";
  return s.slice(0, 64) || "Someone";
}

type Conn = Connection<JamContext>;

/** The players in each document's jam, by peer id. */
export class JamRooms {
  private rooms = new Map<string, Map<string, Conn>>();

  constructor(
    private config: JamConfig,
    private cloudflare: CloudflareTurn | null = null,
  ) {}

  private room(doc: string) {
    let r = this.rooms.get(doc);
    if (!r) {
      r = new Map();
      this.rooms.set(doc, r);
    }
    return r;
  }

  private describe(conn: Conn): JamPeer | null {
    const ctx = conn.context;
    if (!ctx?.jam) return null;
    return { id: ctx.jam.id, name: ctx.jam.name, canPlay: canEdit(ctx.role) };
  }

  private send(conn: Conn, message: object) {
    conn.sendStateless(JSON.stringify(message));
  }

  /** Handles a stateless message; returns false if it isn't a jam message. */
  handle(documentName: string, conn: Conn, payload: string): boolean {
    let msg: { jam?: unknown; [k: string]: unknown };
    try {
      msg = JSON.parse(payload);
    } catch {
      return false;
    }
    if (typeof msg !== "object" || msg === null || typeof msg.jam !== "string") return false;
    const ctx = conn.context;
    if (!ctx?.user) return true;
    switch (msg.jam) {
      case "join": {
        const id = msg.peer;
        if (typeof id !== "string" || !PEER_ID.test(id)) {
          this.send(conn, { jam: "error", message: "bad peer id" });
          return true;
        }
        const room = this.room(documentName);
        const taken = room.get(id);
        if (taken && taken !== conn) {
          this.send(conn, { jam: "error", message: "peer id in use" });
          return true;
        }
        this.leave(documentName, conn);
        ctx.jam = { id, name: cleanName(msg.name) };
        const self = this.describe(conn)!;
        const peers = [...room.values()].map((c) => this.describe(c)).filter((p): p is JamPeer => !!p);
        for (const other of room.values()) this.send(other, { jam: "peer", peer: self });
        room.set(id, conn);
        this.send(conn, { jam: "joined", self, peers, iceServers: iceServers(this.config, ctx.user.id, this.cloudflare) });
        return true;
      }
      case "signal": {
        const from = this.describe(conn);
        const target = typeof msg.to === "string" ? this.rooms.get(documentName)?.get(msg.to) : undefined;
        if (!from || !target || target === conn) return true;
        if (JSON.stringify(msg.data ?? null).length > MAX_SIGNAL_BYTES) {
          this.send(conn, { jam: "error", message: "signal too large" });
          return true;
        }
        this.send(target, { jam: "signal", from, data: msg.data });
        return true;
      }
      case "leave":
        this.leave(documentName, conn);
        return true;
      default:
        return true;
    }
  }

  /** Takes a connection out of its document's jam and tells the others. */
  leave(documentName: string, conn: Conn) {
    const ctx = conn.context;
    const id = ctx?.jam?.id;
    if (!id) return;
    ctx.jam = undefined;
    const room = this.rooms.get(documentName);
    if (!room || room.get(id) !== conn) return;
    room.delete(id);
    for (const other of room.values()) this.send(other, { jam: "left", peer: id });
    if (room.size === 0) this.rooms.delete(documentName);
  }

  /** On disconnect: the connection is gone, so look it up by its context. */
  disconnected(documentName: string, context: JamContext | undefined) {
    const id = context?.jam?.id;
    const room = id ? this.rooms.get(documentName) : undefined;
    const conn = id ? room?.get(id) : undefined;
    if (conn && conn.context === context) this.leave(documentName, conn);
  }

  /** Players in a document's jam (tests). */
  players(documentName: string): JamPeer[] {
    return [...(this.rooms.get(documentName)?.values() ?? [])]
      .map((c) => this.describe(c))
      .filter((p): p is JamPeer => !!p);
  }
}
