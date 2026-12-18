import { useState } from "react";
import { type Peer, initials } from "../collab/presence";
import { type SessionStatus, parseJoinCode } from "../collab/session";

export interface CollabSettings {
  serverUrl: string;
  token: string;
  userName: string;
  color: string;
}

interface Props {
  settings: CollabSettings;
  onSettings(s: CollabSettings): void;
  /** The join code of the shared project we're in, or null. */
  code: string | null;
  status: SessionStatus | null;
  peers: Peer[];
  me: { name: string; color: string };
  onShare(): void;
  onJoin(code: string): void;
  onLeave(): void;
}

const STATUS_TEXT: Record<SessionStatus, string> = {
  connecting: "Connecting…",
  connected: "Live",
  offline: "Offline, edits will sync on reconnect",
  unauthorized: "The server refused the token",
};

/** Toolbar presence avatars plus a popover to share, join or leave. */
export function CollabPanel(p: Props) {
  const [open, setOpen] = useState(false);
  const [joinText, setJoinText] = useState("");
  const [copied, setCopied] = useState(false);
  const s = p.settings;
  const update = (patch: Partial<CollabSettings>) => p.onSettings({ ...s, ...patch });
  const joinValid = parseJoinCode(joinText) !== null;

  return (
    <div className="collab">
      {p.code && (
        <div className="avatars" aria-label="People in this project">
          <span className="avatar me" style={{ background: p.me.color }} title={`${p.me.name} (you)`}>
            {initials(p.me.name)}
          </span>
          {p.peers.map((peer) => (
            <span
              key={peer.clientId}
              className="avatar"
              style={{ background: peer.user.color }}
              title={`${peer.user.name}${peer.playhead?.playing ? " (playing)" : ""}`}
            >
              {initials(peer.user.name)}
            </span>
          ))}
        </div>
      )}
      <button
        className={`collab-button ${p.status ?? "solo"}`}
        onClick={() => setOpen((o) => !o)}
        title="Collaborate"
      >
        {p.code ? (p.status === "connected" ? "● Live" : "● " + (p.status ?? "")) : "Share"}
      </button>

      {open && (
        <div className="collab-popover" role="dialog" aria-label="Collaborate">
          <label>
            Your name
            <input value={s.userName} onChange={(e) => update({ userName: e.target.value })} />
          </label>

          {p.code ? (
            <>
              <div className={`collab-status ${p.status}`}>{p.status ? STATUS_TEXT[p.status] : ""}</div>
              <label>
                Join code (send it, with the server token, to collaborators)
                <div className="row">
                  <input readOnly value={p.code} onFocus={(e) => e.target.select()} />
                  <button
                    onClick={() => {
                      void navigator.clipboard?.writeText(p.code!).then(() => {
                        setCopied(true);
                        window.setTimeout(() => setCopied(false), 1500);
                      });
                    }}
                  >
                    {copied ? "Copied" : "Copy"}
                  </button>
                </div>
              </label>
              <div className="collab-people">
                {p.peers.length === 0
                  ? "Nobody else is here yet."
                  : `${p.peers.length} other ${p.peers.length === 1 ? "person" : "people"} here.`}
              </div>
              <button onClick={p.onLeave}>Leave shared project</button>
            </>
          ) : (
            <>
              <label>
                Sync server
                <input
                  value={s.serverUrl}
                  onChange={(e) => update({ serverUrl: e.target.value.trim() })}
                  placeholder="ws://localhost:1234"
                />
              </label>
              <label>
                Server token
                <input
                  type="password"
                  value={s.token}
                  onChange={(e) => update({ token: e.target.value })}
                  placeholder="(none for a local dev server)"
                />
              </label>
              <button
                className="primary"
                disabled={!/^wss?:\/\//.test(s.serverUrl)}
                onClick={() => {
                  p.onShare();
                  setOpen(true);
                }}
              >
                Share this project
              </button>
              <div className="divider">or join someone else's</div>
              <div className="row">
                <input
                  value={joinText}
                  onChange={(e) => setJoinText(e.target.value)}
                  placeholder="ws://server:1234#projectid"
                  aria-label="Join code"
                />
                <button disabled={!joinValid} onClick={() => p.onJoin(joinText.trim())}>
                  Join
                </button>
              </div>
            </>
          )}
        </div>
      )}
    </div>
  );
}
