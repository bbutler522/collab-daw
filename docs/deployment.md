# Deploying Collab DAW's backend

Everything audio happens on people's computers, so the backend is small:

| Piece | What it does | Where |
| --- | --- | --- |
| Supabase | Accounts and sign-in, projects, members, invites, stored documents | A Supabase project |
| Sync server | Live document relay, access checks, asset upload and download URLs, jam signaling | `server/` on [Fly.io](https://fly.io) (`server/fly.toml`), or any container host with WebSockets |
| Object storage | Audio, waveforms, plugin state, frozen renders | A private Cloudflare R2 bucket (no egress fees), or S3 |
| TURN relay | Carries jam audio for players whose networks block direct connections | Cloudflare Realtime TURN, or your own coturn (`deploy/coturn/`) |
| Email | Sign-in codes | Any SMTP provider (Resend, Postmark, SES, SendGrid) |

You don't need any of it to develop: `supabase start` plus `npm run dev` in
`server/` is a complete local backend (see [server/README.md](../server/README.md)).

The **Deploy backend** workflow (`.github/workflows/deploy-backend.yml`)
does the deploying. You create the accounts and paste their keys into the
repository's settings once; after that, every push to `main` that changes
the server or the migrations redeploys it, and release builds point at it
automatically.

## 1. Create the accounts

### Supabase

1. Create a project at [supabase.com/dashboard](https://supabase.com/dashboard)
   (*New project*). Pick the region nearest your players and a strong
   **database password**; save it, you'll need it below. Use a paid plan
   for anything people rely on: free projects pause after a week idle.
2. Note the project's **reference id**: the `<ref>` in its URL,
   `https://supabase.com/dashboard/project/<ref>`.
3. Create a **personal access token** at
   [supabase.com/dashboard/account/tokens](https://supabase.com/dashboard/account/tokens).
4. *Authentication > Sign In / Providers*: keep **Email** on. Leave other
   providers off for now (Google and Apple sign-in need a browser flow the
   app doesn't have yet).

The workflow applies the migrations, gives the sync server its own
least-privileged database login, sets the sign-in code emails, and adds
your SMTP provider.

### Email (SMTP)

Supabase's built-in mailer only sends a few emails an hour, enough for you
and one tester. Before inviting more people, sign up with an SMTP provider
and verify a domain you own with it. With [Resend](https://resend.com), for
example: add your domain, add the DNS records it shows, create an API key,
then use host `smtp.resend.com`, port `465` or `587`, user `resend`, the API
key as the password, and a sender like `no-reply@yourdomain.com`.

### Cloudflare (R2 storage and TURN)

1. Sign up at [dash.cloudflare.com](https://dash.cloudflare.com) and open
   **R2 Object Storage** (it asks for a payment method; the free tier covers
   10 GB). Note your **account id** on the R2 overview page.
2. **Create bucket**, e.g. `collab-daw-assets`. Leave public access **off**:
   every download goes through a short-lived signed URL. No CORS rules are
   needed.
3. In the bucket's **Settings**, add an **object lifecycle rule**: prefix
   `uploads/`, delete objects after **1 day**. Uploads wait there until the
   server checks them in; this clears ones that never finished.
4. Back on the R2 overview, **Manage API tokens > Create API token**:
   permission **Object Read & Write**, applied to that bucket only. Copy the
   **Access Key ID** and **Secret Access Key** (shown once).
5. For TURN: **Realtime > TURN Server > Create**. Copy the key's **id** and
   its **API token** (shown once). The first 1,000 GB a month of relayed
   traffic are free, then USD 0.05/GB; only players who can't connect
   directly use it.

### Fly.io

1. Sign up at [fly.io](https://fly.io) and add a payment method. The server
   runs on one `shared-cpu-1x` machine with 512 MB, a few dollars a month.
2. Create a deploy token: *Dashboard > Tokens > Create token* (an org
   token for your personal organization), or `fly tokens create org`.
3. Pick an **app name**. It becomes the server's address,
   `wss://<app>.fly.dev`, so it must be unique across Fly, e.g.
   `collab-daw-sync-yourname`. The workflow creates the app.
4. Pick a [region](https://fly.io/docs/reference/regions/) near your
   players, e.g. `iad` (Virginia), `ord` (Chicago), `lhr` (London),
   `fra` (Frankfurt).

## 2. Add the repository settings

In the repository: *Settings > Secrets and variables > Actions*. Secrets go
under **Secrets**, the rest under **Variables**.

| Name | Kind | Value |
| --- | --- | --- |
| `SUPABASE_PROJECT_REF` | Variable | The project's reference id |
| `SUPABASE_ACCESS_TOKEN` | Secret | The personal access token |
| `SUPABASE_DB_PASSWORD` | Secret | The database password from creating the project |
| `R2_ACCOUNT_ID` | Variable | Your Cloudflare account id |
| `R2_BUCKET` | Variable | e.g. `collab-daw-assets` |
| `R2_ACCESS_KEY_ID` | Secret | From the R2 API token |
| `R2_SECRET_ACCESS_KEY` | Secret | From the R2 API token |
| `CLOUDFLARE_TURN_KEY_ID` | Variable | The TURN key's id |
| `CLOUDFLARE_TURN_API_TOKEN` | Secret | The TURN key's API token |
| `FLY_APP` | Variable | The app name |
| `FLY_REGION` | Variable | e.g. `iad` (default) |
| `FLY_API_TOKEN` | Secret | The deploy token |
| `SMTP_HOST` | Variable | e.g. `smtp.resend.com` (optional; leave out for the test mailer) |
| `SMTP_PORT` | Variable | e.g. `587` |
| `SMTP_USER` | Variable | e.g. `resend` |
| `SMTP_SENDER` | Variable | e.g. `no-reply@yourdomain.com` |
| `SMTP_PASS` | Secret | The provider's password or API key |

`FLY_ORG` (variable) picks a Fly organization other than `personal`. The
TURN entries are optional too: without them jams use STUN only.

## 3. Deploy

*Actions > Deploy backend > Run workflow*. It:

1. applies `supabase/migrations` to the project;
2. sets the `collab_sync` role's password (derived from the database
   password, so it stays the same across runs), the sign-in email templates
   (from `supabase/templates/sign-in-code.html`) and SMTP;
3. runs the server's own check (`server/src/check.ts`) against the real
   services: signing keys, Postgres as `collab_sync` with the right grants,
   an R2 write, signed download and delete, the `uploads/` lifecycle rule,
   and a real TURN allocation over UDP. Nothing is deployed if it fails;
4. stores the server's settings as Fly secrets and deploys `server/` to a
   single always-on machine;
5. checks `https://<app>.fly.dev/health` and a WebSocket from outside.

The run's summary shows the Supabase URL, the sync address and the
publishable key. Release builds derive the same values themselves
(`scripts/deploy/backend-env.mjs`), so there's nothing more to set; the
`VITE_SUPABASE_URL`, `VITE_SUPABASE_KEY` and `VITE_SYNC_URL` variables
still win if you set them, e.g. for a custom domain.

The check warns, without failing, when it can't read the bucket's
lifecycle rules: a token limited to objects usually isn't allowed to. Make
sure you added the rule in step 1.

## 4. Check it

1. Build or download a release (see [releasing.md](releasing.md)) and sign
   in with your email; the code should arrive. Try a fresh address too:
   with *Confirm email* on, a new person's first code comes in the
   *Confirm signup* email, which has the code as well.
2. Share a project, create a "Can edit" invite, and join it from a second
   machine or account. Edits and audio should flow both ways.
3. Change that person to "Can view": within about 15 seconds their app
   shows *View only* and stops accepting edits. Remove them: they lose
   access.
4. In R2, imported audio appears under `assets/` and nothing lingers in
   `uploads/`.
5. In Supabase's table editor, `documents` and `document_updates` fill as
   you edit.
6. Both machines open *Jam* and join, ideally from two different networks
   (a phone hotspot works). Each shows the other as *Connected* with a round
   trip time; play notes on one and the other hears them.

## Running it elsewhere

### By hand, without the workflow

From the repository root, with the same values exported in your shell:

```sh
supabase db push --remote=$SUPABASE_PROJECT_REF --password "$SUPABASE_DB_PASSWORD"
node scripts/deploy/supabase-configure.mjs   # prints DATABASE_URL, SUPABASE_URL and the publishable key
```

Then give the server (any host) these and run `npm run check` in `server/`
with them before starting it:

```sh
DATABASE_URL=<printed above>
SUPABASE_URL=https://<ref>.supabase.co
S3_BUCKET=collab-daw-assets
S3_ENDPOINT=https://<account-id>.r2.cloudflarestorage.com
S3_ACCESS_KEY_ID=<r2 key id>
S3_SECRET_ACCESS_KEY=<r2 secret>
CLOUDFLARE_TURN_KEY_ID=<turn key id>
CLOUDFLARE_TURN_API_TOKEN=<turn api token>
```

On Fly: `fly deploy server --config server/fly.toml --app <app> --ha=false`
after `fly secrets import --app <app> < server.env`. Afterwards,
`node scripts/deploy/smoke.mjs wss://<host>` checks it from outside.

Whatever the host:

- Put it behind TLS so clients use `wss://`, and allow long-lived
  WebSocket connections.
- Run **one instance**. Hocuspocus holds open documents in memory, so a
  second instance would split a project in two. Scaling out needs its
  Redis extension and routing each project to one instance.
- `GET /health` is the health check. SIGTERM flushes pending document
  writes before exiting.
- Logs show failures only (`QUIET=1` also hides the start banner).

### The connection string, by hand

`supabase-configure.mjs` builds it from the project's **session pooler**
(*Connect* in the dashboard), with the user changed to `collab_sync.<ref>`:
`postgresql://collab_sync.<ref>:<password>@aws-0-<region>.pooler.supabase.com:5432/postgres`.
To set the password yourself instead, run
`alter role collab_sync with login password '<long random password>';` in
the SQL editor (or set `COLLAB_SYNC_DB_PASSWORD` for the script).

If the project still signs tokens with the legacy shared JWT secret
(*Project Settings > JWT Keys*), migrate it to signing keys, or give the
server `SUPABASE_JWT_SECRET`. The check tells you which.

### Your own TURN server

Instead of Cloudflare, run coturn on a small VM with a public IP; see
[deploy/coturn/compose.yml](../deploy/coturn/compose.yml). Give the server:

```sh
TURN_URLS=turn:turn.example.com:3478?transport=udp,turn:turn.example.com:3478?transport=tcp
TURN_SECRET=<the same secret>
```

Players get credentials valid for `TURN_TTL_SECONDS` (12 hours). The app's
WebRTC stack doesn't use `turns:` (TURN over TLS) URLs, so a TLS listener
doesn't help it. Relayed jam audio is about 130 kbit/s per player per
listener each way.

### S3 instead of R2

A private bucket, an IAM user limited to `s3:GetObject`, `s3:PutObject`,
`s3:DeleteObject` and `s3:ListBucket` on it, the same `uploads/` lifecycle
rule, `S3_REGION` set to the bucket's region, and no `S3_ENDPOINT`.

## Costs to watch

- **R2 storage** grows with every take; egress is free. Quotas per project
  and cleanup of blobs no project references are not built yet.
- **Supabase**: the free tier pauses inactive projects.
- **Fly.io**: one small machine, always on.
- **TURN**: relayed traffic past Cloudflare's free 1,000 GB a month.
- **Email**: one sign-in email per sign-in; sessions refresh themselves, so
  people rarely sign in again.
