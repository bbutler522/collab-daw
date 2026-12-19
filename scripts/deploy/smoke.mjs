#!/usr/bin/env node
// Checks a deployed sync server from outside: `node scripts/deploy/smoke.mjs wss://sync.example.com`
//
//   - GET /health answers over HTTPS
//   - a WebSocket upgrade goes through the host's proxy and stays open
//
// Retries for up to a minute, so it can run right after a deploy.

const arg = process.argv[2];
if (!arg) {
  console.error("usage: node scripts/deploy/smoke.mjs <wss:// or https:// address of the sync server>");
  process.exit(2);
}
const base = new URL(arg.replace(/^ws/, "http"));
const wsUrl = base.href.replace(/^http/, "ws");

async function health() {
  const res = await fetch(new URL("/health", base), { signal: AbortSignal.timeout(10_000) });
  if (!res.ok) throw new Error(`/health: HTTP ${res.status}`);
  return (await res.text()).trim();
}

function websocket() {
  return new Promise((resolve, reject) => {
    const ws = new WebSocket(wsUrl);
    const timer = setTimeout(() => {
      ws.close();
      reject(new Error("WebSocket didn't open within 10 s"));
    }, 10_000);
    ws.addEventListener("open", () => {
      // Hold it a few seconds: some proxies accept the upgrade, then cut it.
      setTimeout(() => {
        clearTimeout(timer);
        const open = ws.readyState === WebSocket.OPEN;
        ws.close();
        open ? resolve() : reject(new Error("WebSocket closed right after opening"));
      }, 3000);
    });
    ws.addEventListener("error", () => {
      clearTimeout(timer);
      reject(new Error("WebSocket upgrade failed"));
    });
  });
}

const deadline = Date.now() + 60_000;
for (;;) {
  try {
    const h = await health();
    console.log(`ok  ${base.origin}/health: ${h}`);
    await websocket();
    console.log(`ok  ${wsUrl}: WebSocket upgrade works`);
    break;
  } catch (e) {
    if (Date.now() > deadline) {
      console.error(`FAIL  ${e.message}`);
      process.exit(1);
    }
    await new Promise((r) => setTimeout(r, 5000));
  }
}
