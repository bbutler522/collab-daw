# Collab DAW sync server

One small Node service that does two jobs:

1. **Relays project documents.** A [Hocuspocus](https://tiptap.dev/docs/hocuspocus)
   server speaking the y-websocket protocol. Each shared project is one Yjs
   document named by its project id. The server fans out updates and
   presence (Yjs awareness) to everyone in the project and stores the
   document, so a project survives everyone leaving. It never interprets the
   song.
2. **Stores audio by SHA-256.** Clients upload each file once and download
   files they don't have. Bytes are checked against their hash on the way in.

## Run

```sh
npm install
npm run dev                 # development, restarts on change
npm run build && npm start  # production
```

| Variable | Default | Meaning |
| --- | --- | --- |
| `PORT` | `1234` | HTTP and WebSocket port |
| `HOST` | `0.0.0.0` | Bind address |
| `DATA_DIR` | `./data` | Documents (`docs/`) and, without S3, assets (`assets/`) |
| `COLLAB_TOKEN` | unset | Shared secret every client must send. **Unset means anyone who can reach the server can join any project.** Set it for anything beyond local development. |
| `MAX_ASSET_BYTES` | 2 GiB | Largest audio file accepted |
| `S3_BUCKET` | unset | Store assets in S3-compatible storage instead of `DATA_DIR` |
| `S3_ENDPOINT` | AWS | For Cloudflare R2: `https://<account-id>.r2.cloudflarestorage.com` |
| `S3_REGION` | `auto` | |
| `S3_ACCESS_KEY_ID`, `S3_SECRET_ACCESS_KEY` | | Bucket credentials (or the SDK's usual sources) |
| `S3_PREFIX` | `assets/` | Key prefix; keys are `<prefix><sha256>` |

Put it behind TLS (a reverse proxy, or a platform that terminates it) and
give clients the `wss://` URL.

## Asset API

All `/assets` requests need `Authorization: Bearer <COLLAB_TOKEN>` when a
token is set.

| Request | Response |
| --- | --- |
| `POST /assets/<sha256>/upload` `{ "size": n }` | `{ "exists": true }`, or `{ "exists": false, "url", "method": "PUT", "headers" }` |
| `PUT <url>` with the bytes and `headers` | 201. With S3 the URL is presigned and pins the SHA-256, so the bucket rejects other bytes |
| `GET /assets/<sha256>` | The bytes, or a 302 to a presigned object-storage URL |
| `GET /health` | `{ "ok": true }` |

The desktop app's client is `crates/daw-assets`; it hashes every download
before using it.

## Not yet

- **Accounts and roles.** One shared token for the whole server. Supabase
  sign-in, per-project membership and read-only roles replace it, as in the
  architecture doc.
- **Postgres update log.** Documents are stored as one state file each
  (`src/docStore.ts`). The `DocStore` interface is where Postgres goes.
- **Asset access per project.** Anyone with the token can fetch any asset
  whose hash they know.
- The S3 path is covered by a presigning test but has not been run against a
  real R2 bucket yet.
