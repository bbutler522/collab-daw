import { describe, expect, it } from "vitest";
import { TempoMap } from "../project/tempo";
import { type Peer, initials, peerPlayheadTick } from "./presence";
import { PROJECT_ID, joinCode, newProjectId, parseJoinCode } from "./session";

const peer = (playhead: Peer["playhead"], playheadAt = 0): Peer => ({
  clientId: 1,
  user: { name: "Ana", color: "#f00" },
  cursor: null,
  selection: null,
  playhead,
  playheadAt,
});

describe("join codes", () => {
  it("round-trip server and project", () => {
    const code = joinCode("wss://sync.example.com/", "abc_123");
    expect(code).toBe("wss://sync.example.com#abc_123");
    expect(parseJoinCode(` ${code} `)).toEqual({ serverUrl: "wss://sync.example.com", project: "abc_123" });
  });

  it("reject anything else", () => {
    for (const bad of ["", "abc", "http://x#y", "ws://x#", "ws://x#../etc", "ws://x#a b"]) {
      expect(parseJoinCode(bad)).toBeNull();
    }
  });

  it("new project ids are valid on the server", () => {
    for (let i = 0; i < 50; i++) expect(newProjectId()).toMatch(PROJECT_ID);
  });
});

describe("presence", () => {
  const tempo = new TempoMap(960, [{ tick: 0, bpm: 120, timeSig: [4, 4] }]);

  it("extrapolates a playing peer's playhead, capped at one second", () => {
    // 120 BPM: one second is two beats, 1920 ticks.
    expect(peerPlayheadTick(peer({ tick: 960, playing: true }, 1000), tempo, 1500)).toBeCloseTo(1920);
    expect(peerPlayheadTick(peer({ tick: 960, playing: true }, 1000), tempo, 9000)).toBeCloseTo(2880);
    expect(peerPlayheadTick(peer({ tick: 960, playing: false }, 1000), tempo, 9000)).toBe(960);
    expect(peerPlayheadTick(peer(null), tempo)).toBeNull();
  });

  it("makes initials", () => {
    expect(initials("Ana Lopez")).toBe("AL");
    expect(initials("ben")).toBe("B");
    expect(initials("  ")).toBe("?");
  });
});
