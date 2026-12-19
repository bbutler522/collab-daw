# Releasing desktop builds

`.github/workflows/release.yml` builds the installers:

| Platform | Runner | Output |
|---|---|---|
| macOS 11+, Apple Silicon and Intel | `macos-latest` | `Collab DAW_<version>_universal.dmg` (and the `.app` as a `.tar.gz` for the updater) |
| Windows 10/11 x64 | `windows-latest` | `Collab DAW_<version>_x64-setup.exe` (NSIS) and `Collab DAW_<version>_x64_en-US.msi` |

Both include the out-of-process plugin host (`collab-daw-plugin-host`) next
to the app's executable, built with the VST3 SDK, so CLAP and VST3 both work.
On macOS the host is a universal binary too.

## Making a release

1. Pick a version, e.g. `0.2.0`. You don't need to edit any file: the
   workflow takes the version from the tag.
2. `git tag v0.2.0 && git push origin v0.2.0`
3. The workflow makes a draft release, builds both platforms into it, and
   publishes it when both succeed. If one fails, the draft stays; fix it and
   re-run the failed job (or delete the tag and the draft and tag again).

A tag with a hyphen (`v0.2.0-beta.1`) is published as a prerelease. Windows
MSI only accepts a numeric prerelease (`v0.2.0-1`), so other prerelease tags
ship the NSIS installer alone. The updater only offers full releases, since
it follows GitHub's "latest release".

To try a build without releasing, run the **Release** workflow from the
Actions tab (Run workflow). The installers are attached to the run as
artifacts. Pull requests that change the packaging files run it too.

## Building one locally

```sh
bash scripts/fetch-vst3-sdk.sh                          # once
TARGET=universal-apple-darwin bash scripts/stage-plugin-host.sh   # or leave TARGET unset for this machine
node scripts/release-config.mjs universal-apple-darwin  # writes src-tauri/tauri.release.conf.json
cd apps/desktop && npm ci
npx tauri build --target universal-apple-darwin --config src-tauri/tauri.release.conf.json
```

The same environment variables as in CI switch on signing locally.

## Backend addresses

Release builds bake in where the backend is (see
[deployment.md](deployment.md)). Once the backend's repository settings
exist (`SUPABASE_PROJECT_REF`, `SUPABASE_ACCESS_TOKEN`, `FLY_APP`), the
workflow works the addresses out itself (`scripts/deploy/backend-env.mjs`).
To override them, e.g. for a custom domain, set these repository
**variables**; the Supabase key is the public publishable key:

| Variable | Value |
|---|---|
| `VITE_SUPABASE_URL` | `https://<ref>.supabase.co` |
| `VITE_SUPABASE_KEY` | The Supabase publishable key |
| `VITE_SYNC_URL` | `wss://<your sync host>` |

With none of it set the installers look for a local Supabase and sync
server, so sign-in won't work for anyone else until they change it under
*Share > Servers*. A half-configured backend fails the build rather than
shipping an app that can't sign in.

## Without any secrets

Everything below is optional. With no secrets the workflow still produces
working installers, but:

- **macOS**: the app is ad-hoc signed, not notarized. After downloading,
  macOS refuses to open it the first time. Right-click the app, choose
  **Open**, then **Open** again (on macOS 15+: try to open it, then System
  Settings, Privacy & Security, **Open Anyway**). If it says the app is
  damaged, run `xattr -cr "/Applications/Collab DAW.app"`.
- **Windows**: SmartScreen shows "Windows protected your PC". Click **More
  info**, then **Run anyway**.
- **No auto-update**: people download new versions by hand.

## Secrets and certificates

Add these under the repository's **Settings, Secrets and variables,
Actions**. Each group switches on when all its required entries are set.

### macOS signing and notarization

You need an **Apple Developer Program** membership (USD 99/year,
<https://developer.apple.com/programs/>). Enrolling as an organization needs
a D-U-N-S number; as an individual the certificate shows your own name.

**Certificate**: a **Developer ID Application** certificate (not "Apple
Development" or "Mac App Distribution"). Only the account holder can create
one. On a Mac: Xcode, Settings, Accounts, Manage Certificates, +, Developer
ID Application. Or make a CSR in Keychain Access and create it at
<https://developer.apple.com/account/resources/certificates>. Then in
Keychain Access, under My Certificates, right-click it (with its private
key), Export, `.p12`, with a password.

| Secret | Value |
|---|---|
| `APPLE_CERTIFICATE` | The `.p12`, base64: `base64 -i cert.p12 \| pbcopy` |
| `APPLE_CERTIFICATE_PASSWORD` | The password you exported it with |
| `APPLE_SIGNING_IDENTITY` | Optional. e.g. `Developer ID Application: Your Name (ABCDE12345)`; Tauri reads it from the certificate if left out |

**Notarization** (needs the certificate). Either an App Store Connect API key,
which is recommended because it doesn't depend on a person's password:

| Secret | Value |
|---|---|
| `APPLE_API_KEY` | The key ID, e.g. `2X9R4HXF34` |
| `APPLE_API_ISSUER` | The issuer ID (a UUID) shown above the keys list |
| `APPLE_API_PRIVATE_KEY` | The whole contents of the downloaded `AuthKey_<id>.p8` |

Create it at <https://appstoreconnect.apple.com/access/integrations/api>
(Team Keys, role **Developer**). The `.p8` can only be downloaded once.

Or an Apple ID with an app-specific password:

| Secret | Value |
|---|---|
| `APPLE_ID` | The Apple ID email of a member of the developer team |
| `APPLE_PASSWORD` | An app-specific password from <https://account.apple.com> (Sign-In and Security, App-Specific Passwords), not the account password |
| `APPLE_TEAM_ID` | The 10-character team ID from <https://developer.apple.com/account> (Membership details) |

The signed app runs with the hardened runtime and the entitlements in
`apps/desktop/src-tauri/Entitlements.plist`: microphone input, and loading
third-party plugins that other developers signed (`disable-library-validation`),
which every DAW that hosts plugins needs.

### Windows signing

Pick one. **Azure Artifact Signing** (formerly Trusted Signing) is the
cheapest and simplest today, around USD 10/month, and builds SmartScreen
reputation quickly. It is open to organizations, and to individuals in the
US and Canada, after Microsoft verifies your identity
(<https://learn.microsoft.com/azure/artifact-signing/quickstart>):

1. In the Azure portal create an **Artifact Signing account** and a
   **Public Trust** certificate profile (after identity validation).
2. Create an app registration (Microsoft Entra ID, App registrations) with a
   client secret, and give it the **Certificate Profile Signer** role on the signing
   account (Access control (IAM) on the account).

| Secret | Value |
|---|---|
| `AZURE_CLIENT_ID` | The app registration's application (client) ID |
| `AZURE_CLIENT_SECRET` | Its client secret value |
| `AZURE_TENANT_ID` | Your directory (tenant) ID |
| `AZURE_ARTIFACT_SIGNING_ENDPOINT` | The account's region endpoint, e.g. `https://eus.codesigning.azure.net` |
| `AZURE_ARTIFACT_SIGNING_ACCOUNT` | The signing account's name |
| `AZURE_ARTIFACT_SIGNING_CERTIFICATE_PROFILE` | The certificate profile's name |

**Or a code signing certificate as a `.pfx`.** Since 2023 certificate
authorities only issue code signing keys on hardware tokens or cloud HSMs, so
a new OV or EV certificate usually can't be exported as a `.pfx` at all; use
this only if you already have an exportable one.

| Secret | Value |
|---|---|
| `WINDOWS_CERTIFICATE` | The `.pfx`, base64: `[Convert]::ToBase64String([IO.File]::ReadAllBytes("cert.pfx"))` in PowerShell |
| `WINDOWS_CERTIFICATE_PASSWORD` | Its password |

If both are set, Azure Artifact Signing wins. The app, the plugin host and
both installers are signed.

### Auto-updater

The updater checks once at launch, asks, then downloads, installs and
restarts. Update bundles are signed with a key pair of your own (separate
from Apple's or Microsoft's), so a compromised download server can't push
code. Make one:

```sh
cd apps/desktop && npx tauri signer generate -w ~/.tauri/collab-daw.key
```

Keep the private key and its password safe: if you lose them, installed
copies can never update again.

| Name | Kind | Value |
|---|---|---|
| `TAURI_SIGNING_PRIVATE_KEY` | Secret | Contents of `~/.tauri/collab-daw.key` |
| `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` | Secret | The password you chose (leave out if none) |
| `TAURI_UPDATER_PUBKEY` | Variable (or secret) | Contents of `~/.tauri/collab-daw.key.pub` |
| `UPDATER_ENDPOINT` | Variable, optional | Where the app looks for `latest.json`; see below |

With both keys set, the build turns on the app's `updater` feature, writes the
public key and endpoint into the app, and uploads signed update bundles and a
`latest.json` to the release.

**The repository is private, which matters here.** By default the app asks
`https://github.com/bbutler522/collab-daw/releases/latest/download/latest.json`,
and GitHub serves private repositories' release files only to signed-in
members, so the check fails quietly for everyone else. Before turning the
updater on, choose one:

- make the repository public, or
- publish releases from a separate public repository (only installers, no
  code), or
- copy `latest.json` and the update bundles to public storage (the R2 or S3
  bucket the sync server already uses works) and set `UPDATER_ENDPOINT` to
  its `latest.json`. The URLs inside `latest.json` must point there too.

Whichever you choose also decides where people download the installers, so
the private-repo question applies to them as well.

## What hasn't been checked yet

The workflow runs on GitHub's Mac and Windows machines, but nobody has
installed the results on a real machine yet. Worth checking on the first
release: the app opens, audio plays, the microphone prompt appears when
recording, a CLAP and a VST3 plugin load (that proves the sidecar was found
and allowed to load them), and, once the updater is on, that an older
version offers the newer one.
