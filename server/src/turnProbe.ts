// Checks that a TURN server relays for a username and password, by asking
// it for an allocation over UDP the way a WebRTC client would (RFC 8656),
// then releasing it. Used by `npm run check`.

import { createHash, createHmac, randomBytes } from "node:crypto";
import { createSocket } from "node:dgram";

const MAGIC = 0x2112a442;
const ALLOCATE = 0x0003;
const REFRESH = 0x0004;
const SUCCESS = 0x0100;
const ERROR = 0x0110;
const ATTR = {
  USERNAME: 0x0006,
  MESSAGE_INTEGRITY: 0x0008,
  ERROR_CODE: 0x0009,
  LIFETIME: 0x000d,
  REALM: 0x0014,
  NONCE: 0x0015,
  XOR_RELAYED_ADDRESS: 0x0016,
  REQUESTED_TRANSPORT: 0x0019,
};

export interface TurnTarget {
  host: string;
  port: number;
}

/** The first plain-UDP TURN server in a list of ICE URLs, if any. */
export function udpTurnTarget(urls: string[]): TurnTarget | null {
  for (const url of urls) {
    const m = /^turn:(\[[^\]]+\]|[^:?]+)(?::(\d+))?(?:\?transport=(\w+))?$/i.exec(url.trim());
    if (!m || (m[3] && m[3].toLowerCase() !== "udp")) continue;
    return { host: m[1].replace(/^\[|\]$/g, ""), port: Number(m[2] || 3478) };
  }
  return null;
}

interface Attr {
  type: number;
  value: Buffer;
}

function encode(method: number, txid: Buffer, attrs: Attr[], key?: Buffer): Buffer {
  const parts: Buffer[] = [];
  for (const a of attrs) {
    const head = Buffer.alloc(4);
    head.writeUInt16BE(a.type, 0);
    head.writeUInt16BE(a.value.length, 2);
    parts.push(head, a.value, Buffer.alloc((4 - (a.value.length % 4)) % 4));
  }
  let body = Buffer.concat(parts);
  const header = Buffer.alloc(20);
  header.writeUInt16BE(method, 0);
  header.writeUInt32BE(MAGIC, 4);
  txid.copy(header, 8);
  if (key) {
    // The length covers the integrity attribute that follows (4 + 20 bytes).
    header.writeUInt16BE(body.length + 24, 2);
    const mac = createHmac("sha1", key).update(Buffer.concat([header, body])).digest();
    const head = Buffer.alloc(4);
    head.writeUInt16BE(ATTR.MESSAGE_INTEGRITY, 0);
    head.writeUInt16BE(20, 2);
    body = Buffer.concat([body, head, mac]);
  }
  header.writeUInt16BE(body.length, 2);
  return Buffer.concat([header, body]);
}

function decode(msg: Buffer) {
  if (msg.length < 20 || msg.readUInt32BE(4) !== MAGIC) return null;
  const type = msg.readUInt16BE(0);
  const txid = msg.subarray(8, 20);
  const attrs = new Map<number, Buffer>();
  let i = 20;
  const end = Math.min(msg.length, 20 + msg.readUInt16BE(2));
  while (i + 4 <= end) {
    const t = msg.readUInt16BE(i);
    const len = msg.readUInt16BE(i + 2);
    attrs.set(t, msg.subarray(i + 4, i + 4 + len));
    i += 4 + len + ((4 - (len % 4)) % 4);
  }
  return { type, txid, attrs };
}

function errorText(value: Buffer | undefined): string {
  if (!value || value.length < 4) return "unknown error";
  return `${(value[2] & 7) * 100 + value[3]} ${value.subarray(4).toString("utf8")}`.trim();
}

function xorAddress(value: Buffer | undefined): string {
  if (!value || value.length < 8) return "?";
  const port = value.readUInt16BE(2) ^ (MAGIC >>> 16);
  if (value[1] === 1) {
    const ip = (value.readUInt32BE(4) ^ MAGIC) >>> 0;
    return `${ip >>> 24}.${(ip >> 16) & 255}.${(ip >> 8) & 255}.${ip & 255}:${port}`;
  }
  return `[ipv6]:${port}`;
}

/**
 * Asks for a relay allocation and releases it. Resolves to the relayed
 * address the server offered; rejects with the server's error (e.g.
 * "401 Unauthorized" for wrong credentials) or a timeout.
 */
export async function probeTurn(
  target: TurnTarget,
  username: string,
  password: string,
  timeoutMs = 5000,
): Promise<string> {
  const socket = createSocket(target.host.includes(":") ? "udp6" : "udp4");
  const pending = new Map<string, (m: NonNullable<ReturnType<typeof decode>>) => void>();
  socket.on("message", (data) => {
    const m = decode(data);
    if (m) pending.get(m.txid.toString("hex"))?.(m);
  });
  const request = (method: number, attrs: Attr[], key?: Buffer) =>
    new Promise<NonNullable<ReturnType<typeof decode>>>((resolve, reject) => {
      const txid = randomBytes(12);
      const packet = encode(method, txid, attrs, key);
      let tries = 0;
      const send = () => socket.send(packet, target.port, target.host, (e) => e && reject(e));
      // UDP: resend a few times before giving up.
      const resend = setInterval(() => (++tries < 4 ? send() : undefined), timeoutMs / 4);
      const timer = setTimeout(() => {
        clearInterval(resend);
        pending.delete(txid.toString("hex"));
        reject(new Error(`no answer from ${target.host}:${target.port} (UDP blocked, or not a TURN server)`));
      }, timeoutMs);
      pending.set(txid.toString("hex"), (m) => {
        clearInterval(resend);
        clearTimeout(timer);
        pending.delete(txid.toString("hex"));
        resolve(m);
      });
      send();
    });

  const transport: Attr = { type: ATTR.REQUESTED_TRANSPORT, value: Buffer.from([17, 0, 0, 0]) };
  try {
    // The first request is refused with the realm and a nonce to sign with.
    const challenge = await request(ALLOCATE, [transport]);
    if (challenge.type !== (ALLOCATE | ERROR)) throw new Error("server allocated without credentials");
    const realm = challenge.attrs.get(ATTR.REALM);
    const nonce = challenge.attrs.get(ATTR.NONCE);
    if (!realm || !nonce) throw new Error(`refused: ${errorText(challenge.attrs.get(ATTR.ERROR_CODE))}`);
    const key = createHash("md5").update(`${username}:${realm.toString("utf8")}:${password}`).digest();
    const signed = [
      { type: ATTR.USERNAME, value: Buffer.from(username, "utf8") },
      { type: ATTR.REALM, value: realm },
      { type: ATTR.NONCE, value: nonce },
    ];
    const reply = await request(ALLOCATE, [transport, ...signed], key);
    if (reply.type !== (ALLOCATE | SUCCESS)) throw new Error(errorText(reply.attrs.get(ATTR.ERROR_CODE)));
    const relayed = xorAddress(reply.attrs.get(ATTR.XOR_RELAYED_ADDRESS));
    // Release it (lifetime 0). Best effort.
    await request(REFRESH, [{ type: ATTR.LIFETIME, value: Buffer.alloc(4) }, ...signed], key).catch(() => {});
    return relayed;
  } finally {
    socket.close();
  }
}
