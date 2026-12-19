// Accounts, projects, members and invites, through Supabase.
//
// Everything here runs as the signed-in user. Reads go through row-level
// security; changes go through the database functions in
// supabase/migrations, which check the caller's role. Nothing here can do
// more than the user is allowed to.

import { type Session, type SupabaseClient, createClient } from "@supabase/supabase-js";
import type { ServiceConfig } from "./config";

export type Role = "owner" | "editor" | "viewer";

export interface ProjectSummary {
  id: string;
  name: string;
  role: Role;
  ownerName: string;
  updatedAt: string;
}

export interface Member {
  userId: string;
  role: Role;
  displayName: string;
  /** Only shown to the owner (and for yourself). */
  email: string | null;
}

export interface Invite {
  id: string;
  role: Role;
  expiresAt: string;
  maxUses: number | null;
  useCount: number;
}

export const ROLE_LABEL: Record<Role, string> = { owner: "Owner", editor: "Can edit", viewer: "Can view" };

export class Account {
  readonly supabase: SupabaseClient;
  private session: Session | null = null;
  private listeners = new Set<() => void>();
  private ready: Promise<void>;

  constructor(readonly services: ServiceConfig) {
    this.supabase = createClient(services.supabaseUrl, services.supabaseKey, {
      auth: {
        // A separate stored session per Supabase project.
        storageKey: `collab-daw-auth:${services.supabaseUrl}`,
        persistSession: true,
        autoRefreshToken: true,
        detectSessionInUrl: false,
      },
    });
    this.ready = this.supabase.auth.getSession().then(({ data }) => this.setSession(data.session));
    this.supabase.auth.onAuthStateChange((_event, session) => this.setSession(session));
  }

  private setSession(session: Session | null) {
    const changed = session?.user.id !== this.session?.user.id;
    this.session = session;
    if (changed) for (const cb of this.listeners) cb();
  }

  /** Resolves once a stored session (if any) has been restored. */
  whenReady() {
    return this.ready;
  }

  get user() {
    return this.session?.user ?? null;
  }

  /** The current access token, refreshed in the background. */
  get accessToken(): string | null {
    return this.session?.access_token ?? null;
  }

  /** A token that is valid now, refreshing first if it has expired. */
  async freshToken(): Promise<string> {
    const { data, error } = await this.supabase.auth.getSession();
    if (error) throw error;
    if (!data.session) throw new Error("signed out");
    return data.session.access_token;
  }

  subscribe(cb: () => void): () => void {
    this.listeners.add(cb);
    return () => this.listeners.delete(cb);
  }

  // ------------------------------------------------------------- sign-in

  /** Emails a 6-digit code; creates the account on first sign-in. */
  async sendCode(email: string) {
    const { error } = await this.supabase.auth.signInWithOtp({ email, options: { shouldCreateUser: true } });
    if (error) throw error;
  }

  async verifyCode(email: string, code: string) {
    const { error } = await this.supabase.auth.verifyOtp({ email, token: code.trim(), type: "email" });
    if (error) throw error;
  }

  async signOut() {
    await this.supabase.auth.signOut();
  }

  // ------------------------------------------------------------- profile

  async displayName(): Promise<string> {
    if (!this.user) return "";
    const { data, error } = await this.supabase
      .from("profiles")
      .select("display_name")
      .eq("id", this.user.id)
      .single();
    if (error) throw error;
    return data.display_name as string;
  }

  async setDisplayName(name: string) {
    if (!this.user) return;
    const { error } = await this.supabase
      .from("profiles")
      .update({ display_name: name.trim().slice(0, 80) })
      .eq("id", this.user.id);
    if (error) throw error;
  }

  // ------------------------------------------------------------ projects

  async listProjects(): Promise<ProjectSummary[]> {
    const { data, error } = await this.supabase.rpc("list_my_projects");
    if (error) throw error;
    return (data as Array<Record<string, string>>).map((p) => ({
      id: p.id,
      name: p.name,
      role: p.role as Role,
      ownerName: p.owner_name,
      updatedAt: p.updated_at,
    }));
  }

  async createProject(name: string): Promise<string> {
    const { data, error } = await this.supabase.rpc("create_project", { p_name: name.trim() || "Untitled" });
    if (error) throw error;
    return (data as { id: string }).id;
  }

  async renameProject(id: string, name: string) {
    const { error } = await this.supabase.from("projects").update({ name: name.trim() }).eq("id", id);
    if (error) throw error;
  }

  async deleteProject(id: string) {
    const { error } = await this.supabase.from("projects").delete().eq("id", id);
    if (error) throw error;
  }

  // ------------------------------------------------------------- members

  async listMembers(project: string): Promise<Member[]> {
    const { data, error } = await this.supabase.rpc("list_members", { p_project: project });
    if (error) throw error;
    return (data as Array<Record<string, string | null>>).map((m) => ({
      userId: m.user_id!,
      role: m.role as Role,
      displayName: m.display_name ?? "",
      email: m.email,
    }));
  }

  async setRole(project: string, userId: string, role: Exclude<Role, "owner">) {
    const { error } = await this.supabase.rpc("set_member_role", { p_project: project, p_user: userId, p_role: role });
    if (error) throw error;
  }

  /** Removes someone (owner), or yourself (leaving the project). */
  async removeMember(project: string, userId: string) {
    const { error } = await this.supabase.rpc("remove_member", { p_project: project, p_user: userId });
    if (error) throw error;
  }

  // ------------------------------------------------------------- invites

  /** Returns the invite code. It is shown once: only its hash is stored. */
  async createInvite(project: string, role: Exclude<Role, "owner">, days = 7, maxUses: number | null = null) {
    const { data, error } = await this.supabase.rpc("create_invite", {
      p_project: project,
      p_role: role,
      p_expires_in: `${days} days`,
      p_max_uses: maxUses,
    });
    if (error) throw error;
    return data as string;
  }

  async listInvites(project: string): Promise<Invite[]> {
    const { data, error } = await this.supabase
      .from("project_invites")
      .select("id, role, expires_at, max_uses, use_count")
      .eq("project_id", project)
      .is("revoked_at", null)
      .gt("expires_at", new Date().toISOString())
      .order("created_at", { ascending: false });
    if (error) throw error;
    return data
      .filter((i) => i.max_uses === null || i.use_count < i.max_uses)
      .map((i) => ({
        id: i.id,
        role: i.role as Role,
        expiresAt: i.expires_at,
        maxUses: i.max_uses,
        useCount: i.use_count,
      }));
  }

  async revokeInvite(id: string) {
    const { error } = await this.supabase.rpc("revoke_invite", { p_invite: id });
    if (error) throw error;
  }

  /** Joins the project an invite is for; returns its id. */
  async acceptInvite(code: string): Promise<string> {
    const { data, error } = await this.supabase.rpc("accept_invite", { p_code: code.trim() });
    if (error) throw error;
    return data as string;
  }
}

const accounts = new Map<string, Account>();

/** One Account (one Supabase client) per backend, however often React asks. */
export function accountFor(services: ServiceConfig): Account {
  const key = `${services.supabaseUrl}|${services.supabaseKey}`;
  let account = accounts.get(key);
  if (!account) {
    account = new Account(services);
    accounts.set(key, account);
  }
  return account;
}

/** Invite codes as created by create_invite. */
export const isInviteCode = (s: string) => /^cdaw-[0-9a-f]{64}$/.test(s.trim());
