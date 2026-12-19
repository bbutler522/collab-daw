// The toolbar's sharing control: presence avatars plus a popover to sign
// in, share the open project, open or join shared projects, and (for the
// owner) invite people and manage who can edit.

import type { User } from "@supabase/supabase-js";
import { useCallback, useEffect, useState } from "react";
import {
  type Account,
  type Invite,
  type Member,
  type ProjectSummary,
  ROLE_LABEL,
  type Role,
  isInviteCode,
} from "../account/api";
import { type ServiceConfig, isValidServices } from "../account/config";
import { type Peer, initials } from "../collab/presence";
import type { SessionStatus } from "../collab/session";

export interface PresenceSettings {
  userName: string;
  color: string;
}

interface Props {
  account: Account;
  user: User | null;
  services: ServiceConfig;
  onServices(s: ServiceConfig): void;
  settings: PresenceSettings;
  onSettings(s: PresenceSettings): void;
  /** The shared project that's open, or null. */
  project: { id: string; name: string } | null;
  status: SessionStatus | null;
  peers: Peer[];
  me: { name: string; color: string };
  onShare(): Promise<void>;
  onOpen(projectId: string): void;
  onJoinInvite(code: string): Promise<void>;
  /** Closes the connection; the document stays open as a local copy. */
  onDisconnect(): void;
  onError(message: string): void;
}

const STATUS_TEXT: Record<SessionStatus, string> = {
  connecting: "Connecting…",
  connected: "Live",
  readonly: "Live, view only: you can listen and follow along, not edit",
  offline: "Offline, edits will sync on reconnect",
  unauthorized: "You don't have access to this project any more",
};

const BUTTON_TEXT: Record<SessionStatus, string> = {
  connecting: "Connecting",
  connected: "Live",
  readonly: "View only",
  offline: "Offline",
  unauthorized: "No access",
};

const errorText = (e: unknown) => (e instanceof Error ? e.message : String(e));

/** Toolbar presence avatars plus the sharing popover. */
export function SharePanel(p: Props) {
  const [open, setOpen] = useState(false);
  const label = p.project ? `● ${p.status ? BUTTON_TEXT[p.status] : ""}` : "Share";

  return (
    <div className="collab">
      {p.project && (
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
      <button className={`collab-button ${p.status ?? "solo"}`} onClick={() => setOpen((o) => !o)} title="Collaborate">
        {label}
      </button>
      {open && (
        <div className="collab-popover" role="dialog" aria-label="Collaborate">
          {p.user ? <SignedIn {...p} /> : <SignIn account={p.account} onError={p.onError} />}
          <Servers services={p.services} onServices={p.onServices} />
        </div>
      )}
    </div>
  );
}

// ---------------------------------------------------------------- sign in

function SignIn({ account, onError }: { account: Account; onError(m: string): void }) {
  const [email, setEmail] = useState("");
  const [sentTo, setSentTo] = useState<string | null>(null);
  const [code, setCode] = useState("");
  const [busy, setBusy] = useState(false);

  const run = async (fn: () => Promise<void>) => {
    setBusy(true);
    try {
      await fn();
    } catch (e) {
      onError(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  if (sentTo === null) {
    return (
      <form
        className="stack"
        onSubmit={(e) => {
          e.preventDefault();
          void run(async () => {
            await account.sendCode(email.trim());
            setSentTo(email.trim());
          });
        }}
      >
        <div className="collab-heading">Sign in to share projects</div>
        <label>
          Email
          <input
            type="email"
            autoComplete="email"
            value={email}
            onChange={(e) => setEmail(e.target.value)}
            placeholder="you@example.com"
          />
        </label>
        <button className="primary" disabled={busy || !/^\S+@\S+\.\S+$/.test(email.trim())}>
          Email me a sign-in code
        </button>
        <div className="collab-people">New here? This creates your account.</div>
      </form>
    );
  }
  return (
    <form
      className="stack"
      onSubmit={(e) => {
        e.preventDefault();
        void run(() => account.verifyCode(sentTo, code));
      }}
    >
      <div className="collab-heading">Check your email</div>
      <label>
        6-digit code sent to {sentTo}
        <input
          inputMode="numeric"
          autoComplete="one-time-code"
          value={code}
          onChange={(e) => setCode(e.target.value.replace(/\D/g, "").slice(0, 10))}
          aria-label="Sign-in code"
          autoFocus
        />
      </label>
      <button className="primary" disabled={busy || code.length < 6}>
        Sign in
      </button>
      <button type="button" className="link" onClick={() => setSentTo(null)}>
        Use a different email
      </button>
    </form>
  );
}

// -------------------------------------------------------------- signed in

function SignedIn(p: Props) {
  const [name, setName] = useState(p.settings.userName);
  useEffect(() => setName(p.settings.userName), [p.settings.userName]);
  const saveName = () => {
    const trimmed = name.trim();
    if (!trimmed || trimmed === p.settings.userName) return;
    p.onSettings({ ...p.settings, userName: trimmed });
    p.account.setDisplayName(trimmed).catch((e) => p.onError(errorText(e)));
  };

  return (
    <>
      <div className="row account-row">
        <span className="collab-people" title={p.user!.email ?? ""}>
          Signed in as {p.user!.email}
        </span>
        <button className="link" onClick={() => void p.account.signOut()}>
          Sign out
        </button>
      </div>
      <label>
        Your name
        <input
          value={name}
          onChange={(e) => setName(e.target.value)}
          onBlur={saveName}
          onKeyDown={(e) => e.key === "Enter" && saveName()}
        />
      </label>
      {p.project ? <InProject {...p} project={p.project} /> : <NotInProject {...p} />}
    </>
  );
}

function NotInProject(p: Props) {
  const [projects, setProjects] = useState<ProjectSummary[] | null>(null);
  const [invite, setInvite] = useState("");
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    let live = true;
    p.account.listProjects().then(
      (list) => live && setProjects(list),
      (e) => p.onError(errorText(e)),
    );
    return () => {
      live = false;
    };
  }, [p.account, p.user?.id]);

  const run = async (fn: () => Promise<void>) => {
    setBusy(true);
    try {
      await fn();
    } catch (e) {
      p.onError(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <>
      <button className="primary" disabled={busy} onClick={() => void run(() => p.onShare())}>
        Share this project
      </button>
      <div className="divider">or open a shared project</div>
      {projects === null ? (
        <div className="collab-people">Loading your projects…</div>
      ) : projects.length === 0 ? (
        <div className="collab-people">No shared projects yet.</div>
      ) : (
        <ul className="project-list" aria-label="Your projects">
          {projects.map((proj) => (
            <li key={proj.id}>
              <button onClick={() => p.onOpen(proj.id)} title={`Open ${proj.name}`}>
                <span className="project-name">{proj.name}</span>
                <span className="collab-people">
                  {proj.role === "owner" ? "Yours" : `${proj.ownerName}'s · ${ROLE_LABEL[proj.role].toLowerCase()}`}
                </span>
              </button>
            </li>
          ))}
        </ul>
      )}
      <form
        className="row"
        onSubmit={(e) => {
          e.preventDefault();
          void run(() => p.onJoinInvite(invite.trim()));
        }}
      >
        <input
          value={invite}
          onChange={(e) => setInvite(e.target.value)}
          placeholder="Paste an invite code"
          aria-label="Invite code"
        />
        <button disabled={busy || !isInviteCode(invite)}>Join</button>
      </form>
    </>
  );
}

function InProject(p: Props & { project: { id: string; name: string } }) {
  const [members, setMembers] = useState<Member[]>([]);
  const [invites, setInvites] = useState<Invite[]>([]);
  const [newCode, setNewCode] = useState<{ code: string; role: Role } | null>(null);
  const [inviteRole, setInviteRole] = useState<Exclude<Role, "owner">>("editor");
  const [copied, setCopied] = useState(false);
  const myRole = members.find((m) => m.userId === p.user!.id)?.role ?? null;
  const isOwner = myRole === "owner";
  const project = p.project.id;

  const refresh = useCallback(async () => {
    try {
      const list = await p.account.listMembers(project);
      setMembers(list);
      if (list.find((m) => m.userId === p.user!.id)?.role === "owner") {
        setInvites(await p.account.listInvites(project));
      }
    } catch (e) {
      p.onError(errorText(e));
    }
  }, [p.account, project, p.user]);
  // Refresh when the connection changes or someone arrives or leaves.
  useEffect(() => void refresh(), [refresh, p.status, p.peers.length]);

  const act = (fn: () => Promise<unknown>) =>
    fn()
      .then(refresh)
      .catch((e) => p.onError(errorText(e)));

  const present = new Set(p.peers.map((peer) => peer.user.name));

  return (
    <>
      <div className="collab-heading">{p.project.name}</div>
      <div className={`collab-status ${p.status}`}>{p.status ? STATUS_TEXT[p.status] : ""}</div>
      <div className="collab-people">
        {p.peers.length === 0
          ? "Nobody else is here right now."
          : `${p.peers.length} other ${p.peers.length === 1 ? "person" : "people"} here now.`}
      </div>

      {members.length > 0 && <div className="divider">Members</div>}
      <ul className="member-list" aria-label="Members">
        {members.map((m) => (
          <li key={m.userId}>
            <span className="member-name" title={m.email ?? ""}>
              {m.displayName || m.email || "Someone"}
              {m.userId === p.user!.id ? " (you)" : present.has(m.displayName) ? " ●" : ""}
            </span>
            {isOwner && m.role !== "owner" ? (
              <>
                <select
                  value={m.role}
                  aria-label={`Role for ${m.displayName}`}
                  onChange={(e) => act(() => p.account.setRole(project, m.userId, e.target.value as "editor" | "viewer"))}
                >
                  <option value="editor">{ROLE_LABEL.editor}</option>
                  <option value="viewer">{ROLE_LABEL.viewer}</option>
                </select>
                <button
                  className="icon"
                  title={`Remove ${m.displayName} from the project`}
                  onClick={() => act(() => p.account.removeMember(project, m.userId))}
                >
                  ✕
                </button>
              </>
            ) : (
              <span className="collab-people">{ROLE_LABEL[m.role]}</span>
            )}
          </li>
        ))}
      </ul>

      {isOwner && (
        <>
          <div className="divider">Invite people</div>
          <div className="row">
            <select
              value={inviteRole}
              onChange={(e) => setInviteRole(e.target.value as "editor" | "viewer")}
              aria-label="Invite as"
            >
              <option value="editor">{ROLE_LABEL.editor}</option>
              <option value="viewer">{ROLE_LABEL.viewer}</option>
            </select>
            <button
              onClick={() =>
                act(async () => {
                  const code = await p.account.createInvite(project, inviteRole);
                  setNewCode({ code, role: inviteRole });
                  setCopied(false);
                })
              }
            >
              Create invite
            </button>
          </div>
          {newCode && (
            <label>
              Invite code ({ROLE_LABEL[newCode.role].toLowerCase()}, expires in 7 days). Send it to the person
              you're inviting; it's only shown now.
              <div className="row">
                <input readOnly value={newCode.code} onFocus={(e) => e.target.select()} aria-label="New invite code" />
                <button
                  onClick={() =>
                    void navigator.clipboard?.writeText(newCode.code).then(() => {
                      setCopied(true);
                      window.setTimeout(() => setCopied(false), 1500);
                    })
                  }
                >
                  {copied ? "Copied" : "Copy"}
                </button>
              </div>
            </label>
          )}
          {invites.length > 0 && (
            <ul className="member-list" aria-label="Open invites">
              {invites.map((i) => (
                <li key={i.id}>
                  <span className="collab-people">
                    {ROLE_LABEL[i.role]} invite, until {new Date(i.expiresAt).toLocaleDateString()}
                    {i.useCount > 0 ? `, used ${i.useCount}×` : ""}
                  </span>
                  <button className="link" onClick={() => act(() => p.account.revokeInvite(i.id))}>
                    Revoke
                  </button>
                </li>
              ))}
            </ul>
          )}
        </>
      )}

      <div className="row">
        <button onClick={p.onDisconnect} title="Stop syncing; keep a local copy">
          Disconnect
        </button>
        {myRole && myRole !== "owner" && (
          <button
            className="danger"
            onClick={() => {
              if (!window.confirm(`Leave “${p.project.name}”? You'll need a new invite to come back.`)) return;
              void p.account
                .removeMember(project, p.user!.id)
                .then(p.onDisconnect)
                .catch((e) => p.onError(errorText(e)));
            }}
          >
            Leave project
          </button>
        )}
      </div>
    </>
  );
}

// ---------------------------------------------------------------- servers

function Servers({ services, onServices }: { services: ServiceConfig; onServices(s: ServiceConfig): void }) {
  const [draft, setDraft] = useState(services);
  useEffect(() => setDraft(services), [services]);
  const changed = JSON.stringify(draft) !== JSON.stringify(services);
  return (
    <details className="servers">
      <summary>Servers</summary>
      <label>
        Supabase URL
        <input value={draft.supabaseUrl} onChange={(e) => setDraft({ ...draft, supabaseUrl: e.target.value.trim() })} />
      </label>
      <label>
        Supabase publishable key
        <input value={draft.supabaseKey} onChange={(e) => setDraft({ ...draft, supabaseKey: e.target.value.trim() })} />
      </label>
      <label>
        Sync server
        <input value={draft.syncUrl} onChange={(e) => setDraft({ ...draft, syncUrl: e.target.value.trim() })} />
      </label>
      <button disabled={!changed || !isValidServices(draft)} onClick={() => onServices(draft)}>
        Save
      </button>
    </details>
  );
}
