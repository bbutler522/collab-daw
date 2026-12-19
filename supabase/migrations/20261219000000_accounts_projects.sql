-- Milestone 6: accounts, projects owned by users, invites with roles, and
-- server-side storage for project documents and the asset index.
--
-- Who may do what:
--   * Clients (the desktop app, signed in through Supabase Auth) read their
--     projects, members and invites through row-level security, and change
--     them only through the security-definer functions below, which check
--     the caller's role.
--   * The sync server connects with its own Postgres role (collab_sync, or
--     the postgres role in local development). It reads memberships to
--     authorize connections and is the only writer of documents and the
--     asset index. Clients cannot read or write those tables at all.

-- ------------------------------------------------------------------ types

create type public.project_role as enum ('owner', 'editor', 'viewer');

-- --------------------------------------------------------------- profiles

create table public.profiles (
  id uuid primary key references auth.users (id) on delete cascade,
  display_name text not null default '' check (char_length(display_name) <= 80),
  created_at timestamptz not null default now()
);

comment on table public.profiles is 'Public part of a user: what collaborators see.';

-- Every new user gets a profile named after their email's local part.
create function public.handle_new_user() returns trigger
language plpgsql security definer set search_path = '' as $$
begin
  insert into public.profiles (id, display_name)
  values (new.id, left(coalesce(new.raw_user_meta_data ->> 'display_name', split_part(new.email, '@', 1), ''), 80));
  return new;
end;
$$;

create trigger on_auth_user_created
  after insert on auth.users
  for each row execute function public.handle_new_user();

-- --------------------------------------------------------------- projects

create table public.projects (
  -- Also the sync server's document name.
  id uuid primary key default gen_random_uuid(),
  name text not null check (char_length(name) between 1 and 120),
  owner_id uuid not null references auth.users (id) on delete cascade,
  created_at timestamptz not null default now(),
  updated_at timestamptz not null default now()
);

create index projects_owner_idx on public.projects (owner_id);

create table public.project_members (
  project_id uuid not null references public.projects (id) on delete cascade,
  user_id uuid not null references auth.users (id) on delete cascade,
  -- 'owner' exactly when user_id = projects.owner_id; the functions below
  -- keep that true, and clients cannot write this table directly.
  role public.project_role not null,
  created_at timestamptz not null default now(),
  primary key (project_id, user_id)
);

create index project_members_user_idx on public.project_members (user_id);

create table public.project_invites (
  id uuid primary key default gen_random_uuid(),
  project_id uuid not null references public.projects (id) on delete cascade,
  role public.project_role not null check (role <> 'owner'),
  -- SHA-256 of the invite code. The code itself is shown once, to the
  -- owner who made it, and never stored.
  token_hash bytea not null unique,
  created_by uuid references auth.users (id) on delete set null,
  created_at timestamptz not null default now(),
  expires_at timestamptz not null,
  max_uses integer check (max_uses is null or max_uses > 0),
  use_count integer not null default 0,
  revoked_at timestamptz
);

create index project_invites_project_idx on public.project_invites (project_id);

-- ------------------------------------------- documents and the asset index

-- One Yjs document per project: a compacted snapshot plus the updates
-- stored since. The sync server appends to document_updates and folds them
-- into the snapshot every so often.
create table public.documents (
  project_id uuid primary key references public.projects (id) on delete cascade,
  snapshot bytea not null,
  updated_at timestamptz not null default now()
);

create table public.document_updates (
  id bigint generated always as identity primary key,
  project_id uuid not null references public.projects (id) on delete cascade,
  data bytea not null,
  created_at timestamptz not null default now()
);

create index document_updates_project_idx on public.document_updates (project_id, id);

-- Which content-addressed blobs (audio, peaks, plugin state) each project
-- may read. A blob is stored once however many projects use it; access is
-- granted per project, and only after someone in that project proved they
-- had the bytes by uploading them.
create table public.project_assets (
  project_id uuid not null references public.projects (id) on delete cascade,
  sha256 text not null check (sha256 ~ '^[0-9a-f]{64}$'),
  size bigint not null check (size >= 0),
  added_by uuid references auth.users (id) on delete set null,
  created_at timestamptz not null default now(),
  primary key (project_id, sha256)
);

create index project_assets_sha_idx on public.project_assets (sha256);

-- ------------------------------------------------------------ RLS helpers

-- The caller's role in a project, or null. Security definer so policies on
-- project_members can use it without recursing into themselves.
create function public.my_project_role(p_project uuid) returns public.project_role
language sql stable security definer set search_path = '' as $$
  select role from public.project_members
  where project_id = p_project and user_id = (select auth.uid());
$$;

-- ------------------------------------------------------ row-level security

alter table public.profiles enable row level security;
alter table public.projects enable row level security;
alter table public.project_members enable row level security;
alter table public.project_invites enable row level security;
alter table public.documents enable row level security;
alter table public.document_updates enable row level security;
alter table public.project_assets enable row level security;

-- Profiles: your own, and those of people you share a project with.
create policy "profiles: read own and collaborators'" on public.profiles
  for select to authenticated using (
    id = (select auth.uid())
    or exists (
      select 1 from public.project_members mine
      join public.project_members theirs on theirs.project_id = mine.project_id
      where mine.user_id = (select auth.uid()) and theirs.user_id = profiles.id
    )
  );

create policy "profiles: update own" on public.profiles
  for update to authenticated
  using (id = (select auth.uid()))
  with check (id = (select auth.uid()));

-- Projects: members read; the owner renames.
create policy "projects: members read" on public.projects
  for select to authenticated using (public.my_project_role(id) is not null);

create policy "projects: owner updates" on public.projects
  for update to authenticated
  using (owner_id = (select auth.uid()))
  with check (owner_id = (select auth.uid()));

create policy "projects: owner deletes" on public.projects
  for delete to authenticated using (owner_id = (select auth.uid()));

-- Members: anyone in the project sees who else is.
create policy "members: members read" on public.project_members
  for select to authenticated using (public.my_project_role(project_id) is not null);

-- Invites: only the owner lists them.
create policy "invites: owner reads" on public.project_invites
  for select to authenticated using (public.my_project_role(project_id) = 'owner');

-- Asset index: members read (handy for quota displays); only the server writes.
create policy "assets: members read" on public.project_assets
  for select to authenticated using (public.my_project_role(project_id) is not null);

-- documents and document_updates: no policies, so no client access.

-- Column-level: clients may only rename a project or a profile.
revoke all on public.profiles, public.projects, public.project_members, public.project_invites,
  public.documents, public.document_updates, public.project_assets from anon, authenticated;
grant select on public.profiles, public.projects, public.project_members, public.project_invites,
  public.project_assets to authenticated;
grant update (display_name) on public.profiles to authenticated;
grant update (name) on public.projects to authenticated;
grant delete on public.projects to authenticated;

create function public.touch_updated_at() returns trigger
language plpgsql set search_path = '' as $$
begin
  new.updated_at = now();
  return new;
end;
$$;

create trigger projects_touch before update on public.projects
  for each row execute function public.touch_updated_at();

-- -------------------------------------------------------------- functions
--
-- All take the caller from auth.uid() and check their role themselves.

create function public.create_project(p_name text) returns public.projects
language plpgsql security definer set search_path = '' as $$
declare
  uid uuid := (select auth.uid());
  result public.projects;
begin
  if uid is null then
    raise exception 'sign in first' using errcode = '28000';
  end if;
  insert into public.projects (name, owner_id) values (trim(p_name), uid) returning * into result;
  insert into public.project_members (project_id, user_id, role) values (result.id, uid, 'owner');
  return result;
end;
$$;

-- Returns the invite code, shown once. Owners only.
create function public.create_invite(
  p_project uuid,
  p_role public.project_role,
  p_expires_in interval default interval '7 days',
  p_max_uses integer default null
) returns text
language plpgsql security definer set search_path = '' as $$
declare
  code text;
begin
  if public.my_project_role(p_project) is distinct from 'owner' then
    raise exception 'only the project owner can invite people' using errcode = '42501';
  end if;
  if p_role = 'owner' then
    raise exception 'invites are for editors or viewers' using errcode = '22023';
  end if;
  if p_expires_in <= interval '0' or p_expires_in > interval '30 days' then
    raise exception 'invites expire within 30 days' using errcode = '22023';
  end if;
  -- 244 random bits from two v4 UUIDs.
  code := 'cdaw-' || replace(gen_random_uuid()::text || gen_random_uuid()::text, '-', '');
  insert into public.project_invites (project_id, role, token_hash, created_by, expires_at, max_uses)
  values (p_project, p_role, sha256(convert_to(code, 'UTF8')), (select auth.uid()), now() + p_expires_in, p_max_uses);
  return code;
end;
$$;

-- Joins the project an invite code is for and returns its id. Joining a
-- project you're already in never lowers your role.
create function public.accept_invite(p_code text) returns uuid
language plpgsql security definer set search_path = '' as $$
declare
  uid uuid := (select auth.uid());
  inv public.project_invites;
  current_role_ public.project_role;
begin
  if uid is null then
    raise exception 'sign in first' using errcode = '28000';
  end if;
  select * into inv from public.project_invites
  where token_hash = sha256(convert_to(trim(p_code), 'UTF8'))
  for update;
  if not found or inv.revoked_at is not null or inv.expires_at <= now()
     or (inv.max_uses is not null and inv.use_count >= inv.max_uses) then
    raise exception 'this invite is not valid any more' using errcode = '22023';
  end if;

  select role into current_role_ from public.project_members
  where project_id = inv.project_id and user_id = uid;
  if current_role_ is null then
    insert into public.project_members (project_id, user_id, role) values (inv.project_id, uid, inv.role);
    update public.project_invites set use_count = use_count + 1 where id = inv.id;
  elsif current_role_ = 'viewer' and inv.role = 'editor' then
    update public.project_members set role = 'editor' where project_id = inv.project_id and user_id = uid;
    update public.project_invites set use_count = use_count + 1 where id = inv.id;
  end if;
  return inv.project_id;
end;
$$;

create function public.revoke_invite(p_invite uuid) returns void
language plpgsql security definer set search_path = '' as $$
declare
  proj uuid;
begin
  select project_id into proj from public.project_invites where id = p_invite;
  if proj is null or public.my_project_role(proj) is distinct from 'owner' then
    raise exception 'only the project owner can revoke invites' using errcode = '42501';
  end if;
  update public.project_invites set revoked_at = now() where id = p_invite and revoked_at is null;
end;
$$;

create function public.set_member_role(p_project uuid, p_user uuid, p_role public.project_role)
returns void
language plpgsql security definer set search_path = '' as $$
begin
  if public.my_project_role(p_project) is distinct from 'owner' then
    raise exception 'only the project owner can change roles' using errcode = '42501';
  end if;
  if p_role = 'owner' then
    raise exception 'use transfer_project to change the owner' using errcode = '22023';
  end if;
  update public.project_members set role = p_role
  where project_id = p_project and user_id = p_user and role <> 'owner';
  if not found then
    raise exception 'no such member, or that is the owner' using errcode = '22023';
  end if;
end;
$$;

-- The owner removes someone, or a member leaves. The owner can't leave
-- their own project; they transfer or delete it.
create function public.remove_member(p_project uuid, p_user uuid) returns void
language plpgsql security definer set search_path = '' as $$
declare
  uid uuid := (select auth.uid());
begin
  if p_user <> uid and public.my_project_role(p_project) is distinct from 'owner' then
    raise exception 'only the project owner can remove people' using errcode = '42501';
  end if;
  delete from public.project_members
  where project_id = p_project and user_id = p_user and role <> 'owner';
  if not found then
    raise exception 'no such member, or that is the owner' using errcode = '22023';
  end if;
end;
$$;

-- Hands the project to another member, who becomes owner; the old owner
-- stays on as an editor.
create function public.transfer_project(p_project uuid, p_new_owner uuid) returns void
language plpgsql security definer set search_path = '' as $$
declare
  uid uuid := (select auth.uid());
begin
  if public.my_project_role(p_project) is distinct from 'owner' then
    raise exception 'only the project owner can transfer it' using errcode = '42501';
  end if;
  if not exists (select 1 from public.project_members where project_id = p_project and user_id = p_new_owner) then
    raise exception 'the new owner must already be a member' using errcode = '22023';
  end if;
  update public.project_members set role = 'editor' where project_id = p_project and user_id = uid;
  update public.project_members set role = 'owner' where project_id = p_project and user_id = p_new_owner;
  update public.projects set owner_id = p_new_owner where id = p_project;
end;
$$;

-- Members with names, for the sharing panel. Emails are shown to the
-- owner only, who needs them to tell people apart.
create function public.list_members(p_project uuid)
returns table (user_id uuid, role public.project_role, display_name text, email text, joined_at timestamptz)
language sql stable security definer set search_path = '' as $$
  select m.user_id, m.role, coalesce(p.display_name, ''),
         case when public.my_project_role(p_project) = 'owner' or m.user_id = (select auth.uid())
              then u.email::text end,
         m.created_at
  from public.project_members m
  left join public.profiles p on p.id = m.user_id
  left join auth.users u on u.id = m.user_id
  where m.project_id = p_project and public.my_project_role(p_project) is not null
  order by (m.role = 'owner') desc, m.created_at;
$$;

-- My projects with my role in each, newest activity first.
create function public.list_my_projects()
returns table (id uuid, name text, role public.project_role, owner_name text, updated_at timestamptz)
language sql stable security definer set search_path = '' as $$
  select pr.id, pr.name, m.role, coalesce(op.display_name, ''),
         greatest(pr.updated_at, d.updated_at, u.last_edit)
  from public.project_members m
  join public.projects pr on pr.id = m.project_id
  left join public.profiles op on op.id = pr.owner_id
  left join public.documents d on d.project_id = pr.id
  left join lateral (
    select max(created_at) as last_edit from public.document_updates where project_id = pr.id
  ) u on true
  where m.user_id = (select auth.uid())
  order by 5 desc;
$$;

revoke execute on all functions in schema public from public, anon;
grant execute on function
  public.create_project(text),
  public.create_invite(uuid, public.project_role, interval, integer),
  public.accept_invite(text),
  public.revoke_invite(uuid),
  public.set_member_role(uuid, uuid, public.project_role),
  public.remove_member(uuid, uuid),
  public.transfer_project(uuid, uuid),
  public.list_members(uuid),
  public.list_my_projects(),
  public.my_project_role(uuid)
to authenticated;

-- ------------------------------------------------------- sync server role
--
-- The least the sync server needs. In production, give it a password and
-- connect as it (see docs/deployment.md); local development connects as
-- postgres.

do $$
begin
  if not exists (select 1 from pg_roles where rolname = 'collab_sync') then
    create role collab_sync nologin;
  end if;
end;
$$;

-- Lets the postgres role act as collab_sync (SET ROLE), which local
-- development and the server's tests use to run with exactly these grants.
grant collab_sync to postgres;

grant usage on schema public to collab_sync;
grant select on public.projects, public.project_members to collab_sync;
grant select, insert, update, delete on public.documents, public.document_updates to collab_sync;
grant select, insert on public.project_assets to collab_sync;
-- RLS applies to every role without bypassrls; the server is trusted with
-- these tables, so it gets policies that let it through.
create policy "sync server: all" on public.documents for all to collab_sync using (true) with check (true);
create policy "sync server: all" on public.document_updates for all to collab_sync using (true) with check (true);
create policy "sync server: all" on public.project_assets for all to collab_sync using (true) with check (true);
create policy "sync server: read" on public.projects for select to collab_sync using (true);
create policy "sync server: read" on public.project_members for select to collab_sync using (true);
