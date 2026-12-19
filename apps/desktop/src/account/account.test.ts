import { describe, expect, it } from "vitest";
import * as Y from "yjs";
import { ReadOnlyError, addTrack, createProjectDoc, isDocReadOnly, setAssetPeaksKey, setDocReadOnly } from "../project/doc";
import { isInviteCode } from "./api";
import { DEFAULT_SERVICES, isValidServices } from "./config";

describe("invite codes", () => {
  it("accepts what create_invite makes, and nothing else", () => {
    expect(isInviteCode(`cdaw-${"a1".repeat(32)}`)).toBe(true);
    expect(isInviteCode(`  cdaw-${"0".repeat(64)}\n`)).toBe(true);
    for (const bad of ["", "cdaw-", `cdaw-${"g".repeat(64)}`, `CDAW-${"a".repeat(64)}`, "ws://x#project"]) {
      expect(isInviteCode(bad)).toBe(false);
    }
  });
});

describe("service settings", () => {
  it("defaults to the local Supabase and sync server", () => {
    expect(DEFAULT_SERVICES.supabaseUrl).toBe("http://127.0.0.1:54321");
    expect(DEFAULT_SERVICES.syncUrl).toBe("ws://localhost:1234");
    expect(isValidServices(DEFAULT_SERVICES)).toBe(true);
  });

  it("rejects URLs of the wrong kind", () => {
    expect(isValidServices({ ...DEFAULT_SERVICES, syncUrl: "https://sync.example.com" })).toBe(false);
    expect(isValidServices({ ...DEFAULT_SERVICES, supabaseUrl: "wss://x.supabase.co" })).toBe(false);
    expect(isValidServices({ ...DEFAULT_SERVICES, supabaseKey: "" })).toBe(false);
  });
});

describe("view-only documents", () => {
  it("refuse a person's edits and skip background writes", () => {
    const doc = createProjectDoc("Song");
    const before = Y.encodeStateAsUpdate(doc);
    setDocReadOnly(doc, true);
    expect(isDocReadOnly(doc)).toBe(true);
    expect(() => addTrack(doc, { name: "Vocals" })).toThrow(ReadOnlyError);
    expect(() => setAssetPeaksKey(doc, "a".repeat(64), "peaks/x")).not.toThrow();
    expect(Y.encodeStateAsUpdate(doc)).toEqual(before);

    setDocReadOnly(doc, false);
    addTrack(doc, { name: "Vocals" });
    expect(Y.encodeStateAsUpdate(doc)).not.toEqual(before);
  });
});
