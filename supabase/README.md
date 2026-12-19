# Supabase

Accounts, projects, members, invites and stored documents for Collab DAW.

- `migrations/` is the database schema, row-level security and the
  functions the desktop app calls. `supabase start` (or `supabase db reset`)
  applies it locally; `supabase db push` applies it to a hosted project.
- `templates/` holds the sign-in email, which carries the 6-digit code the
  app asks for.
- `config.jsonc` is the local stack. Realtime, Storage, edge functions and
  analytics are off: documents sync through `server/` and audio lives in
  R2/S3.

Locally, sign-in emails land in the mail catcher at http://127.0.0.1:54324.
See [docs/deployment.md](../docs/deployment.md) for a hosted project.
