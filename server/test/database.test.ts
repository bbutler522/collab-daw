// The rules the desktop app relies on, checked in Postgres as a signed-in
// user would see them through Supabase (role "authenticated", auth.uid()
// from the token's claims).

import { afterAll, describe, expect, it } from "vitest";
import { type TestUser, admin, createUser } from "./helpers.js";

afterAll(() => admin.end());

/** Runs `sql` as `user` in a transaction that is rolled back unless `commit`. */
async function as<T = Record<string, unknown>>(
  user: TestUser | null,
  sql: string,
  params: unknown[] = [],
  commit = true,
): Promise<T[]> {
  const client = await admin.connect();
  try {
    await client.query("begin");
    if (user) {
      await client.query("select set_config('request.jwt.claims', $1, true)", [
        JSON.stringify({ sub: user.id, role: "authenticated" }),
      ]);
      await client.query("set local role authenticated");
    } else {
      await client.query("set local role anon");
    }
    const { rows } = await client.query(sql, params);
    await client.query(commit ? "commit" : "rollback");
    return rows as T[];
  } catch (e) {
    await client.query("rollback").catch(() => {});
    throw e;
  } finally {
    client.release();
  }
}

async function newProject(owner: TestUser, name = "Song") {
  const [p] = await as<{ id: string }>(owner, "select id from public.create_project($1)", [name]);
  return p.id;
}

const invite = async (owner: TestUser, project: string, role: string, ...more: unknown[]) =>
  (
    await as<{ code: string }>(
      owner,
      `select public.create_invite($1, $2::public.project_role${more.length ? ", $3::interval" : ""}${more.length > 1 ? ", $4" : ""}) as code`,
      [project, role, ...more],
    )
  )[0].code;

const accept = async (user: TestUser, code: string) =>
  (await as<{ id: string }>(user, "select public.accept_invite($1) as id", [code]))[0].id;

const myProjects = (user: TestUser) =>
  as<{ id: string; role: string }>(user, "select id, role from public.list_my_projects()");

describe("projects and invites", () => {
  it("makes the creator the owner and hides the project from others", async () => {
    const ana = await createUser("ana");
    const eve = await createUser("eve");
    const project = await newProject(ana);
    expect(await myProjects(ana)).toContainEqual({ id: project, role: "owner" });
    expect(await as(eve, "select * from public.projects where id = $1", [project])).toEqual([]);
    expect(await as(eve, "select * from public.project_members where project_id = $1", [project])).toEqual([]);
    expect(await as(eve, "select * from public.list_members($1)", [project])).toEqual([]);
  });

  it("lets people join with an invite, in the invite's role", async () => {
    const ana = await createUser("ana");
    const ben = await createUser("ben");
    const vic = await createUser("vic");
    const project = await newProject(ana);
    const editorCode = await invite(ana, project, "editor");
    const viewerCode = await invite(ana, project, "viewer");
    expect(editorCode).toMatch(/^cdaw-[0-9a-f]{64}$/);

    expect(await accept(ben, editorCode)).toBe(project);
    expect(await accept(vic, viewerCode)).toBe(project);
    expect(await myProjects(ben)).toContainEqual({ id: project, role: "editor" });
    expect(await myProjects(vic)).toContainEqual({ id: project, role: "viewer" });

    // Members see each other's names; only the owner sees emails.
    const seenByBen = await as<{ user_id: string; email: string | null }>(
      ben,
      "select user_id, email from public.list_members($1)",
      [project],
    );
    expect(seenByBen.map((m) => m.user_id).sort()).toEqual([ana.id, ben.id, vic.id].sort());
    expect(seenByBen.find((m) => m.user_id === vic.id)!.email).toBeNull();
    expect(seenByBen.find((m) => m.user_id === ben.id)!.email).toBe(ben.email);
    const seenByAna = await as<{ email: string | null }>(ana, "select email from public.list_members($1)", [project]);
    expect(seenByAna.every((m) => m.email)).toBe(true);

    // Accepting a viewer invite never downgrades an editor.
    await accept(ben, viewerCode);
    expect(await myProjects(ben)).toContainEqual({ id: project, role: "editor" });
  });

  it("refuses expired, revoked, used-up and made-up invites", async () => {
    const ana = await createUser("ana");
    const [ben, cam, dan] = [await createUser("ben"), await createUser("cam"), await createUser("dan")];
    const project = await newProject(ana);

    const once = await invite(ana, project, "editor", "7 days", 1);
    await accept(ben, once);
    await expect(accept(cam, once)).rejects.toThrow(/not valid/);

    const revoked = await invite(ana, project, "viewer");
    const [{ id }] = await as<{ id: string }>(
      ana,
      "select id from public.project_invites where project_id = $1 and revoked_at is null and max_uses is null",
      [project],
    );
    await as(ana, "select public.revoke_invite($1)", [id]);
    await expect(accept(cam, revoked)).rejects.toThrow(/not valid/);

    const expiring = await invite(ana, project, "viewer", "1 second");
    await admin.query("update public.project_invites set expires_at = now() - interval '1 minute' where expires_at < now() + interval '1 minute'");
    await expect(accept(dan, expiring)).rejects.toThrow(/not valid/);

    await expect(accept(dan, "cdaw-" + "0".repeat(64))).rejects.toThrow(/not valid/);
    await expect(invite(ana, project, "owner")).rejects.toThrow(/editors or viewers/);
    await expect(invite(ana, project, "editor", "90 days")).rejects.toThrow(/30 days/);
  });

  it("keeps invites, roles and removals to the owner", async () => {
    const ana = await createUser("ana");
    const ben = await createUser("ben");
    const vic = await createUser("vic");
    const project = await newProject(ana);
    await accept(ben, await invite(ana, project, "editor"));
    await accept(vic, await invite(ana, project, "viewer"));

    await expect(invite(ben, project, "editor")).rejects.toThrow(/only the project owner/);
    await expect(as(ben, "select public.set_member_role($1, $2, 'editor')", [project, vic.id])).rejects.toThrow(
      /only the project owner/,
    );
    await expect(as(ben, "select public.remove_member($1, $2)", [project, vic.id])).rejects.toThrow(
      /only the project owner/,
    );
    expect(await as(ben, "select * from public.project_invites where project_id = $1", [project])).toEqual([]);

    await as(ana, "select public.set_member_role($1, $2, 'editor')", [project, vic.id]);
    expect(await myProjects(vic)).toContainEqual({ id: project, role: "editor" });
    await expect(as(ana, "select public.set_member_role($1, $2, 'viewer')", [project, ana.id])).rejects.toThrow();

    // Members can leave; the owner can't, and can't be removed.
    await as(vic, "select public.remove_member($1, $2)", [project, vic.id]);
    expect(await myProjects(vic)).toEqual([]);
    await expect(as(ana, "select public.remove_member($1, $2)", [project, ana.id])).rejects.toThrow();
    await as(ana, "select public.remove_member($1, $2)", [project, ben.id]);
    expect(await myProjects(ben)).toEqual([]);
  });

  it("transfers ownership", async () => {
    const ana = await createUser("ana");
    const ben = await createUser("ben");
    const project = await newProject(ana);
    await accept(ben, await invite(ana, project, "viewer"));
    await as(ana, "select public.transfer_project($1, $2)", [project, ben.id]);
    expect(await myProjects(ben)).toContainEqual({ id: project, role: "owner" });
    expect(await myProjects(ana)).toContainEqual({ id: project, role: "editor" });
    await expect(invite(ana, project, "viewer")).rejects.toThrow(/only the project owner/);
  });

  it("lets clients rename but not take over projects, and never touch documents", async () => {
    const ana = await createUser("ana");
    const ben = await createUser("ben");
    const project = await newProject(ana);
    await accept(ben, await invite(ana, project, "editor"));

    await as(ana, "update public.projects set name = 'Renamed' where id = $1", [project]);
    expect((await as<{ name: string }>(ben, "select name from public.projects where id = $1", [project]))[0].name).toBe(
      "Renamed",
    );
    // Editors can't rename (RLS filters the row out) or reassign ownership.
    await as(ben, "update public.projects set name = 'Mine' where id = $1", [project]);
    expect((await as<{ name: string }>(ana, "select name from public.projects where id = $1", [project]))[0].name).toBe(
      "Renamed",
    );
    await expect(as(ana, "update public.projects set owner_id = $2 where id = $1", [project, ben.id])).rejects.toThrow(
      /permission denied/,
    );
    await expect(
      as(ben, "insert into public.project_members values ($1, $2, 'owner')", [project, ben.id]),
    ).rejects.toThrow(/permission denied/);
    await expect(as(ana, "select * from public.documents")).rejects.toThrow(/permission denied/);
    await expect(as(ana, "select * from public.document_updates")).rejects.toThrow(/permission denied/);
    await expect(as(null, "select public.create_project('x')")).rejects.toThrow(/permission denied/);
    await expect(as(null, "select * from public.projects")).rejects.toThrow(/permission denied/);
  });

  it("gives every user a profile, visible to collaborators only", async () => {
    const ana = await createUser("ana");
    const ben = await createUser("ben");
    const eve = await createUser("eve");
    const project = await newProject(ana);
    await accept(ben, await invite(ana, project, "viewer"));
    const visible = async (viewer: TestUser) =>
      (await as<{ id: string }>(viewer, "select id from public.profiles")).map((p) => p.id);
    expect(await visible(ben)).toEqual(expect.arrayContaining([ana.id, ben.id]));
    expect(await visible(eve)).toEqual([eve.id]);
    await as(ben, "update public.profiles set display_name = 'Benny' where id = $1", [ben.id]);
    await as(ben, "update public.profiles set display_name = 'Hacked' where id = $1", [ana.id]);
    const names = await as<{ id: string; display_name: string }>(ana, "select id, display_name from public.profiles");
    expect(names.find((p) => p.id === ben.id)!.display_name).toBe("Benny");
    expect(names.find((p) => p.id === ana.id)!.display_name).not.toBe("Hacked");
  });
});
