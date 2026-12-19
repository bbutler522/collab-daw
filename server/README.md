# Collab DAW sync server

One small Node service that does two jobs:

1. **Relays project documents.** A [Hocuspocus](https://tiptap.dev/docs/hocuspocus)
   server speaking the y-websocket protocol. Each shared project is one Yjs
   document named by its project id (the `projects.id` uuid in Supabase).
   The server fans out updates and presence (Yjs awareness) to everyone in
   the project and stores the document in Postgres, so a project survives
   everyone leaving. It never interprets the song.
2. **Stores blobs by SHA-256** (audio, waveform peaks, plugin state).
   Clients upload each file once and download files they don't have. Bytes
   are checked against their hash on the way in.

Accounts, projects, members and invites live in Supabase
([supabase/migrations](../supabase/migrations)). The desktop app talks to
Supabase directly for those; this server only reads memberships.

## Who may do what

Every WebSocket connection and every asset request carries the user's
Supabase access token. The server checks its signature (the project's JWKS
keys, or the legacy HS256 secret if configured), issuer, audience and
expiry, then looks up the user's role in that project:

| Role | Document | Presence | Download assets | Upload assets |
| --- | --- | --- | --- | --- |
| owner | read and write | yes | yes | yes |
| editor | read and write | yes | yes | yes |
| viewer | read only (updates dropped) | yes | yes | no |
| anyone else | refused | | | |

Open connections are re-checked every `ACCESS_RECHECK_MS`: someone removed
from a project is disconnected and refused on reconnect, and someone whose
role changes reconnects with the new one.

## Run locally

You need Docker and the [Supabase CLI](https://supabase.com/docs/guides/local-development).
From the repository root:

```sh
supabase start            # Postgres, Auth and a mail catcher (http://127.0.0.1:54324)
cd server
npm install
cp .env.example .env      # local defaults; nothing to change
npm run dev               # ws://localhost:1234, restarts on change
```

`supabase start` applies the migrations. After changing them, run
`supabase db reset`. Sign-in codes sent by the local stack show up in the
mail catcher at http://127.0.0.1:54324.

## Configuration

| Variable | Default | Meaning |
| --- | --- | --- |
| `DATABASE_URL` | required | Postgres connection string. Locally `postgresql://postgres:postgres@127.0.0.1:54322/postgres?options=-c%20role%3Dcollab_sync` (runs as the least-privileged `collab_sync` role) |
| `SUPABASE_URL` | required | e.g. `https://<ref>.supabase.co`, or `http://127.0.0.1:54321` locally. Tokens must come from `<url>/auth/v1` |
| `SUPABASE_JWT_SECRET` | unset | Only for projects still signing tokens with the legacy HS256 secret |
| `PORT` | `1234` | HTTP and WebSocket port |
| `HOST` | `0.0.0.0` | Bind address |
| `DATA_DIR` | `./data` | Assets on disk, when S3 isn't configured |
| `MAX_ASSET_BYTES` | 2 GiB | Largest blob accepted |
| `S3_BUCKET` | unset | Store blobs in S3-compatible storage (R2, S3) instead of `DATA_DIR` |
| `S3_ENDPOINT` | AWS | For Cloudflare R2: `https://<account-id>.r2.cloudflarestorage.com` |
| `S3_REGION` | `auto` | |
| `S3_ACCESS_KEY_ID`, `S3_SECRET_ACCESS_KEY` | | Bucket credentials (or the SDK's usual sources) |
| `S3_PREFIX` | `assets/` | Where checked-in blobs live: `<prefix><sha256>` |
| `S3_UPLOAD_PREFIX` | `uploads/` | Where uploads wait to be checked in: `<prefix><project>/<sha256>` |
| `ACCESS_RECHECK_MS` | `15000` | How often open connections are re-checked against memberships |
| `COMPACT_AFTER` | `100` | Fold a document's update log into its snapshot after this many updates |
| `STUN_URLS` | `stun:stun.l.google.com:19302` | Comma-separated STUN servers handed to jam players (empty for none) |
| `TURN_URLS` | unset | Comma-separated TURN servers, e.g. `turn:turn.example.com:3478,turns:turn.example.com:5349` |
| `TURN_SECRET` | unset | coturn's `static-auth-secret`; players get credentials valid for `TURN_TTL_SECONDS` |
| `TURN_TTL_SECONDS` | `43200` | How long TURN credentials last |
| `CLOUDFLARE_TURN_KEY_ID`, `CLOUDFLARE_TURN_API_TOKEN` | unset | Use Cloudflare Realtime TURN instead of `TURN_URLS`/`TURN_SECRET`. The server fetches a set of credentials, shares it, and renews it halfway through its life (twice `TURN_TTL_SECONDS`) |

## Checking a configuration

`npm run check` (or `node dist/check.js` in the container) reads the same
variables and tries each service the way the server will: the Supabase
signing keys, Postgres as `collab_sync` with the grants it needs, an object
write, signed download and delete, the `uploads/` lifecycle rule, and a real
TURN relay allocation over UDP. It exits 1 if anything fails. The deploy
workflow runs it before every deploy.

For a real deployment, see [docs/deployment.md](../docs/deployment.md).

## Live jam signaling

Jam audio goes peer to peer (WebRTC); the server only introduces the
players and relays each connection's offer and answer, as Hocuspocus
stateless messages on the project's socket (`src/jam.ts`). So only members
can jam, and the server stamps every player with `canPlay` from their role:
owners and editors play, viewers listen. Clients never assert their own
role. A removed member's socket closes, which takes them out of the jam.
Joining also hands out the STUN servers and, if configured, short-lived
TURN credentials in coturn's REST format.

## Asset API

All under the project, all with `Authorization: Bearer <access token>`.

| Request | Who | Response |
| --- | --- | --- |
| `POST /projects/<id>/assets/<sha256>/upload` `{ "size": n }` | editors | `{ "exists": true }` if the project already has it, else `{ "exists": false, "url", "method": "PUT", "headers", "complete"? }` |
| `PUT <url>` with the bytes and `headers` | editors | With disk storage the URL is this server's and the upload counts once it returns. With S3 it is presigned for a staging key and pins the SHA-256, so the bucket rejects other bytes |
| `POST /projects/<id>/assets/<sha256>/complete` | editors | S3 only: the server checks the staged object (hashing it itself if the store doesn't report the checksum), moves it to `<S3_PREFIX><sha256>` and adds it to the project |
| `GET /projects/<id>/assets/<sha256>` | members | The bytes, or a 302 to a presigned URL valid for 10 minutes |
| `GET /health` | anyone | `{ "ok": true }` |

A blob is stored once however many projects use it, but a project can only
read blobs one of its editors uploaded. Knowing a hash is not enough: even
when the blob is already stored, a project that doesn't have it must upload
the bytes, which proves the uploader has the file.

The desktop app's client is `crates/daw-assets`; it hashes every download
before using it.

## Documents in Postgres

`public.documents` holds one compacted snapshot per project and
`public.document_updates` the Yjs updates stored since. Each store appends
only what changed since the last one; after `COMPACT_AFTER` updates the log
is folded into the snapshot in one transaction.

## Tests

```sh
supabase start   # or: supabase db start (Postgres only)
npm test
```

The tests run against that Postgres (override with `DATABASE_URL`), as the
`collab_sync` role. To include the S3 tests, run an S3-compatible store and
point `S3_TEST_ENDPOINT` at it, as CI does:

```sh
docker run -d -p 7070:7070 -e ROOT_ACCESS_KEY=testkey -e ROOT_SECRET_KEY=testsecret123 \
  -v /tmp/s3data:/data versity/versitygw posix /data
S3_TEST_ENDPOINT=http://127.0.0.1:7070 npm test
```

## Not yet

- **One instance per deployment.** Hocuspocus keeps open documents in
  memory, so two instances would each hold their own copy. Scaling out
  needs its Redis extension (and sticky routing per project).
- **Tokens are checked when a connection opens.** A connection stays open
  after its token expires; membership is what's re-checked. Signing out
  closes the app's connection.
- **Storage quotas and cleanup** of blobs no project references.
