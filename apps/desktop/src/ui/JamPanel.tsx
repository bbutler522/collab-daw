// The toolbar's live jam control: a button showing who's jamming, and a
// popover to join or leave, pick the mode, and see how each player is
// connected and how far behind they're heard.

import { useEffect, useState } from "react";
import type { JamMode, JamOptions, JamState, JamStats } from "../collab/jam";

interface Props {
  state: JamState;
  /** Live numbers from the Rust side, while in the jam. */
  stats: JamStats | null;
  options: JamOptions;
  onOptions(o: Partial<JamOptions>): void;
  /** People in the project who are in the jam (from presence), when we aren't. */
  othersJamming: number;
  /** Whether an audio input is open (needed to send it). */
  inputOpen: boolean;
  canJam: boolean;
  onJoin(): void;
  onLeave(): void;
}

const MODE_HELP: Record<JamMode, string> = {
  tight: "Hear the others as soon as the network allows. For players on the same network or in the same city.",
  bar: "Hear the others exactly one bar late, in time with the song. Works at any distance.",
};

const STATE_TEXT: Record<string, string> = {
  new: "Connecting…",
  connecting: "Connecting…",
  connected: "Connected",
  disconnected: "Reconnecting…",
  failed: "Couldn't connect",
  closed: "Left",
};

function delayText(p: { delayMs: number | null; bars: number | null }, mode: JamMode) {
  if (p.delayMs == null) return "";
  if (mode === "bar" && p.bars) return p.bars === 1 ? "1 bar behind" : `${p.bars} bars behind`;
  return `${Math.round(p.delayMs)} ms behind`;
}

export function JamPanel(p: Props) {
  const [open, setOpen] = useState(false);
  const on = p.state.status !== "off";
  const count = on ? p.state.peers.length + 1 : p.othersJamming;
  // Short hold on each player's level so a note is visible.
  const [levels, setLevels] = useState<Record<string, number>>({});
  useEffect(() => {
    if (!p.stats) return;
    setLevels((prev) => {
      const next: Record<string, number> = {};
      for (const peer of p.stats!.peers) next[peer.id] = Math.max(peer.peak, (prev[peer.id] ?? 0) * 0.8);
      return next;
    });
  }, [p.stats]);

  const listener = on && p.state.self && !p.state.self.canPlay;
  const label = on ? `Jamming · ${count}` : count > 0 ? `Jam · ${count}` : "Jam";

  return (
    <div className="jam">
      <button
        className={`jam-button${on ? " on" : ""}${!on && count > 0 ? " live" : ""}`}
        onClick={() => setOpen((o) => !o)}
        disabled={!p.canJam}
        title={p.canJam ? "Play live with the others in this project" : "Share or open a shared project to jam"}
      >
        {label}
      </button>
      {open && (
        <div className="popover jam-popover" role="dialog" aria-label="Live jam">
          {!on && (
            <div className="stack">
              <div className="collab-heading">Play live together</div>
              <small>
                Everyone hears themselves straight away and the others a little later. Takes you record during a
                jam are your own full-quality audio, added to the song as usual.
              </small>
              <button className="primary" onClick={p.onJoin}>
                {p.othersJamming > 0
                  ? `Join the jam (${p.othersJamming} ${p.othersJamming === 1 ? "player" : "players"})`
                  : "Start a jam"}
              </button>
            </div>
          )}
          {on && (
            <div className="stack">
              <div className="row spread">
                <span className="collab-heading">
                  {p.state.status === "joining" ? "Joining…" : listener ? "Listening" : "Jamming"}
                </span>
                <button className="link danger" onClick={p.onLeave}>
                  Leave jam
                </button>
              </div>
              {listener && (
                <small className="jam-note">You can view this project, so you can listen to the jam but not play.</small>
              )}
              <fieldset className="jam-mode" aria-label="Jam mode">
                {(["tight", "bar"] as JamMode[]).map((m) => (
                  <label key={m} className={p.options.mode === m ? "on" : ""}>
                    <input
                      type="radio"
                      name="jam-mode"
                      checked={p.options.mode === m}
                      onChange={() => p.onOptions({ mode: m })}
                    />
                    {m === "tight" ? "Tight" : "One bar behind"}
                  </label>
                ))}
              </fieldset>
              <small>{MODE_HELP[p.options.mode]}</small>
              {!listener && (
                <label className="check">
                  <input
                    type="checkbox"
                    checked={p.options.sendInput}
                    onChange={(e) => p.onOptions({ sendInput: e.target.checked })}
                  />
                  Send my audio input
                  {p.options.sendInput && !p.inputOpen && <span className="jam-warn"> (choose one under Input)</span>}
                </label>
              )}
              {!listener && (
                <small>Others always hear the instrument track you're playing live.</small>
              )}
              <label>
                Others' volume
                <input
                  type="range"
                  min={0}
                  max={1.5}
                  step={0.05}
                  value={p.options.gain}
                  onChange={(e) => p.onOptions({ gain: Number(e.target.value) })}
                  aria-label="Volume of the other players"
                />
              </label>
              <ul className="jam-peers" aria-label="Players">
                {p.state.self && (
                  <li>
                    <span className="jam-name">{p.state.self.name} (you)</span>
                    <span className="jam-detail">{p.state.self.canPlay ? "Monitoring live" : "Listener"}</span>
                  </li>
                )}
                {p.state.peers.map((peer) => {
                  const s = p.stats?.peers.find((x) => x.id === peer.id);
                  const level = levels[peer.id] ?? 0;
                  return (
                    <li key={peer.id}>
                      <span className="jam-name">
                        <span
                          className={`jam-level${s?.receiving ? " on" : ""}`}
                          style={{ opacity: 0.3 + Math.min(1, level * 2) * 0.7 }}
                          aria-hidden="true"
                        />
                        {peer.name}
                        {!peer.canPlay && <span className="jam-role"> · listener</span>}
                      </span>
                      <span className="jam-detail">
                        {s ? (STATE_TEXT[s.state] ?? s.state) : "Connecting…"}
                        {s?.state === "connected" && s.rttMs != null && ` · ${Math.round(s.rttMs)} ms round trip`}
                        {s?.state === "connected" && peer.canPlay && s.delayMs != null && ` · ${delayText(s, p.options.mode)}`}
                        {s?.state === "connected" && peer.canPlay && s.delayMs == null && " · not playing yet"}
                      </span>
                    </li>
                  );
                })}
                {p.state.peers.length === 0 && p.state.status === "on" && (
                  <li className="jam-detail">Waiting for others to join…</li>
                )}
              </ul>
              {p.options.mode === "tight" &&
                p.stats?.peers.some((s) => s.state === "connected" && (s.rttMs ?? 0) > 40) && (
                  <small className="jam-warn">
                    Someone is far away for tight playing. "One bar behind" keeps everyone in time.
                  </small>
                )}
              {p.state.error && <div className="record-error">{p.state.error}</div>}
              <small>Play and stop start and stop everyone together while you're in the jam.</small>
            </div>
          )}
        </div>
      )}
    </div>
  );
}
