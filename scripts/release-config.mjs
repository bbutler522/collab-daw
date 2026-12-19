#!/usr/bin/env node
// Writes apps/desktop/src-tauri/tauri.release.conf.json, the config overlay
// the release workflow passes to `tauri build --config`. Tauri merges it over
// tauri.conf.json (JSON merge patch), so it only holds what depends on the
// build: the version, the plugin host sidecar, signing and the updater.
//
// Everything optional is switched on by environment variables, which the
// workflow fills from repository secrets and variables. With none set this
// still makes a working, unsigned build. See docs/releasing.md.
//
// Usage: node scripts/release-config.mjs <rust target>
// Prints `updater=true|false` to $GITHUB_OUTPUT when that is set.

import { appendFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const target = process.argv[2] ?? "";
const env = (name) => (process.env[name] ?? "").trim();
const notes = [];

const conf = {
  bundle: {
    // Built by scripts/stage-plugin-host.sh before bundling.
    externalBin: ["binaries/collab-daw-plugin-host"],
    macOS: {},
    windows: {},
  },
};

// Version: from the tag (v1.2.3 -> 1.2.3), else tauri.conf.json's.
const version = env("APP_VERSION").replace(/^v/, "");
if (version) {
  if (!/^\d+\.\d+\.\d+(-[0-9A-Za-z.-]+)?$/.test(version)) {
    throw new Error(`APP_VERSION "${version}" is not semver like 1.2.3 or 1.2.3-beta.1`);
  }
  conf.version = version;
}

// Bundles. MSI only accepts a numeric prerelease (1.2.3-4), so a tag like
// v1.2.3-beta.1 ships the NSIS installer alone on Windows.
let bundles;
if (target.includes("apple-darwin")) {
  bundles = ["app", "dmg"];
} else if (target.includes("windows")) {
  const pre = version.split("-")[1];
  bundles = pre && !/^\d+$/.test(pre) ? ["nsis"] : ["nsis", "msi"];
  if (bundles.length === 1) notes.push(`MSI skipped: "${version}" has a non-numeric prerelease`);
}
if (bundles) conf.bundle.targets = bundles;

// macOS signing. The Tauri bundler itself reads APPLE_CERTIFICATE (and the
// notarization variables), so all this decides is the fallback: without a
// Developer ID certificate, sign ad hoc. Apple Silicon Macs then show the
// "unidentified developer" prompt instead of calling the app damaged.
if (target.includes("apple-darwin")) {
  if (env("APPLE_CERTIFICATE")) {
    notes.push("macOS: signing with the Developer ID certificate");
    const notarize =
      (env("APPLE_ID") && env("APPLE_PASSWORD") && env("APPLE_TEAM_ID")) ||
      (env("APPLE_API_KEY") && env("APPLE_API_ISSUER") && env("APPLE_API_KEY_PATH"));
    notes.push(notarize ? "macOS: notarizing" : "macOS: NOT notarizing (no Apple ID or API key)");
  } else {
    conf.bundle.macOS.signingIdentity = "-";
    notes.push("macOS: ad-hoc signed (no APPLE_CERTIFICATE), not notarized");
  }
}

// Windows signing: Azure Artifact Signing (formerly Trusted Signing), or a
// certificate the workflow imported into the store, found by thumbprint.
if (target.includes("windows")) {
  const endpoint = env("AZURE_ARTIFACT_SIGNING_ENDPOINT");
  const account = env("AZURE_ARTIFACT_SIGNING_ACCOUNT");
  const profile = env("AZURE_ARTIFACT_SIGNING_CERTIFICATE_PROFILE");
  const thumbprint = env("WINDOWS_CERTIFICATE_THUMBPRINT");
  if (endpoint && account && profile && env("AZURE_CLIENT_ID")) {
    conf.bundle.windows.signCommand = {
      cmd: "artifact-signing-cli",
      args: ["-e", endpoint, "-a", account, "-c", profile, "-d", "Collab DAW", "%1"],
    };
    notes.push("Windows: signing with Azure Artifact Signing");
  } else if (thumbprint) {
    conf.bundle.windows.certificateThumbprint = thumbprint;
    conf.bundle.windows.digestAlgorithm = "sha256";
    conf.bundle.windows.timestampUrl = env("WINDOWS_TIMESTAMP_URL") || "http://timestamp.digicert.com";
    notes.push("Windows: signing with the imported certificate");
  } else {
    notes.push("Windows: unsigned (SmartScreen will warn)");
  }
}

// Updater: needs both halves of the key pair. The public key goes in the
// app; the private key signs the update bundles at build time.
const pubkey = env("TAURI_UPDATER_PUBKEY");
const privkey = env("TAURI_SIGNING_PRIVATE_KEY");
const updater = Boolean(pubkey && privkey);
if (updater) {
  const repo = env("GITHUB_REPOSITORY") || "bbutler522/collab-daw";
  const endpoint =
    env("UPDATER_ENDPOINT") || `https://github.com/${repo}/releases/latest/download/latest.json`;
  conf.bundle.createUpdaterArtifacts = true;
  conf.plugins = { updater: { pubkey, endpoints: [endpoint] } };
  notes.push(`Updater: on, checking ${endpoint}`);
} else if (pubkey || privkey) {
  throw new Error(
    "Only one of TAURI_UPDATER_PUBKEY and TAURI_SIGNING_PRIVATE_KEY is set; set both or neither",
  );
} else {
  notes.push("Updater: off (no updater key)");
}

const out = join(root, "apps/desktop/src-tauri/tauri.release.conf.json");
writeFileSync(out, JSON.stringify(conf, null, 2) + "\n");
console.log(`Wrote ${out}`);
for (const n of notes) console.log(`  ${n}`);

if (process.env.GITHUB_OUTPUT) {
  appendFileSync(process.env.GITHUB_OUTPUT, `updater=${updater}\n`);
}
if (process.env.GITHUB_STEP_SUMMARY) {
  const lines = [`### ${target || "build"} ${version || "(version from tauri.conf.json)"}`, ""];
  appendFileSync(process.env.GITHUB_STEP_SUMMARY, lines.concat(notes.map((n) => `- ${n}`)).join("\n") + "\n\n");
}
