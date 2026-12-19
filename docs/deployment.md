# Deploying Collab DAW's backend

Everything audio happens on people's computers, so the backend is small:

| Piece | What it does | Suggested |
| --- | --- | --- |
| Supabase | Accounts and sign-in, projects, members, invites, stored documents | A Supabase project |
| Sync server | Live document relay, access checks, asset upload and download URLs | `server/` in a container on any host with WebSockets (Fly.io, Render, Railway, a VM) |
| Object storage | Audio, waveforms, plugin state, frozen renders | A private Cloudflare R2 bucket (no egress fees), or S3 |

Nothing here has been created yet. This is the checklist for doing it. You
don't need any of it to develop: `supabase start` plus `npm run dev` in
`server/` is a complete local backend (see [server/README.md](../server/README.md)).

## 1. Supabase

1. Create a project at [supabase.com](https://supabase.com). Note its
   reference id (the `<ref>` in `https://<ref>.supabase.co`).
2. Apply the schema from your machine:
   ```sh
   supabase login
   supabase link --project-ref <ref>
   supabase db push          # applies supabase/migrations
   ```
3. **Sign-in emails.** The app signs in with a 6-digit code, so the emails
   must contain the code. In the dashboard, *Authentication > Emails >
   Templates*, set both **Magic link** and **Confirm signup** to include
   `{{ .Token }}`. The local versions are in
   [supabase/templates/sign-in-code.html](../supabase/templates/sign-in-code.html);
   paste that in.
4. **SMTP.** Supabase's built-in mailer is for testing only and heavily
   rate-limited. Under *Authentication > Emails > SMTP settings*, add a real
   provider (Resend, Postmark, SES, SendGrid) before inviting anyone.
5. **Sign-in settings** (*Authentication > Sign In / Providers*): keep Email
   enabled. The local stack runs with "Confirm email" off; with it on, a new
   person's first code arrives in the *Confirm signup* email, which is why
   that template needs the code too. Try a first sign-in with a fresh
   address after setting this up. Leave other providers off for now;
   Google and Apple sign-in need the system-browser flow, which the app
   doesn't do yet.
6. **Keys.** From *Project Settings > API Keys*, copy the **publishable
   key** for the app. Never ship the secret key; the app doesn't need it.
7. **Signing keys.** Current projects sign access tokens with asymmetric
   keys, published at `https://<ref>.supabase.co/auth/v1/.well-known/jwks.json`;
   the sync server fetches them itself, so there's nothing to copy. If the
   project still uses the legacy shared JWT secret (*Project Settings > JWT
   Keys*), either migrate to signing keys or give the server
   `SUPABASE_JWT_SECRET`.
8. **A database login for the sync server.** The migration creates a
   `collab_sync` role that can only read memberships and write documents
   and the asset index. Give it a password in the SQL editor:
   ```sql
   alter role collab_sync with login password '<a long random password>';
   ```
   Its connection string is the **session pooler** one from *Connect* in
   the dashboard, with the user changed to `collab_sync.<ref>`:
   ```
   postgresql://collab_sync.<ref>:<password>@aws-0-<region>.pooler.supabase.com:5432/postgres
   ```
   (Or the direct connection, `db.<ref>.supabase.co:5432`, if the host can
   reach IPv6.)

## 2. Object storage (Cloudflare R2)

1. In the Cloudflare dashboard, *R2 > Create bucket*, e.g.
   `collab-daw-assets`. Leave public access **off**: every download goes
   through a short-lived signed URL.
2. *R2 > Manage API tokens > Create API token*, permission **Object Read &
   Write**, limited to that bucket. Note the access key id, secret, and the
   S3 endpoint `https://<account-id>.r2.cloudflarestorage.com`.
3. Add a lifecycle rule on the bucket that deletes objects under
   `uploads/` after 1 day. Uploads wait there until the server checks them
   in; this clears ones that never finished.
4. No CORS rules are needed: the desktop app uploads and downloads from
   its Rust side, not from a browser page.

S3 works the same way: a private bucket, an IAM user limited to
`s3:GetObject`, `s3:PutObject`, `s3:DeleteObject` and `s3:ListBucket` on it,
the same lifecycle rule, and no `S3_ENDPOINT`.

## 3. Sync server

Build the container from `server/Dockerfile` and run one instance with:

```sh
DATABASE_URL=postgresql://collab_sync.<ref>:<password>@aws-0-<region>.pooler.supabase.com:5432/postgres
SUPABASE_URL=https://<ref>.supabase.co
S3_BUCKET=collab-daw-assets
S3_ENDPOINT=https://<account-id>.r2.cloudflarestorage.com
S3_ACCESS_KEY_ID=<r2 key id>
S3_SECRET_ACCESS_KEY=<r2 secret>
```

- Put it behind TLS (most platforms terminate it for you) so clients use
  `wss://`. The platform must allow long-lived WebSocket connections.
- Run **one instance**. Hocuspocus holds open documents in memory, so a
  second instance would split a project in two. Scaling out needs its
  Redis extension and routing each project to one instance.
- `GET /health` is the health check. Stopping it with SIGTERM flushes
  pending document writes first.
- Logs: it prints failures only (`QUIET=1` also hides the start banner).

### TURN for live jamming (optional)

Jam audio goes directly between players. Most home connections manage
that through STUN, but some networks (strict NATs, many offices and
mobile hotspots) need a relay. Run [coturn](https://github.com/coturn/coturn)
on a small VM near your players with `use-auth-secret` and a
`static-auth-secret`, open UDP 3478 (and TCP 5349 for `turns:`), then set:

```sh
TURN_URLS=turn:turn.example.com:3478,turns:turn.example.com:5349
TURN_SECRET=<the static-auth-secret>
```

The server hands each player credentials that expire after 12 hours
(`TURN_TTL_SECONDS`). Relayed jam audio costs about 130 kbit/s per player
per listener each way; only players who can't connect directly use it.

On Fly.io, for example: `fly launch --dockerfile server/Dockerfile`, set
the variables with `fly secrets set`, keep `min_machines_running = 1` and a
single machine.

## 4. The desktop app

Release builds bake in where the backend is. Set these when building
(`apps/desktop/.env.production`, or CI environment variables):

```sh
VITE_SUPABASE_URL=https://<ref>.supabase.co
VITE_SUPABASE_KEY=<publishable key>
VITE_SYNC_URL=wss://<your sync host>
```

The publishable key is public by design; row-level security and the
database functions are what protect the data. People can still point a
build elsewhere under *Share > Servers*.

## 5. Check it

1. Sign in from the app with your email; the code should arrive.
2. Share a project, create an "Can edit" invite, and join it from a second
   machine or account. Edits and audio should flow both ways.
3. Change that person to "Can view": within about 15 seconds their app
   shows *View only* and stops accepting edits. Remove them: they lose
   access.
4. In R2, imported audio appears under `assets/` and nothing lingers in
   `uploads/`.
5. In Supabase, `documents` and `document_updates` fill as you edit.
6. Both machines open *Jam* and join. Each shows the other as *Connected*
   with a round trip time; play notes on one and the other hears them.
   Try it from two different networks too, to check STUN (or TURN).

## Costs to watch

- **R2 storage** grows with every take; egress is free. Quotas per project
  and cleanup of blobs no project references are not built yet.
- **Supabase**: the free tier pauses inactive projects; use a paid plan for
  anything people rely on.
- **Email**: one sign-in email per sign-in; sessions refresh themselves, so
  people rarely sign in again.
