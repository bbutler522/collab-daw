// Where the app finds its backend: Supabase (accounts, projects, invites)
// and the sync server (live documents and audio).
//
// Builds take defaults from VITE_SUPABASE_URL, VITE_SUPABASE_KEY and
// VITE_SYNC_URL (see apps/desktop/.env.example). Without them the app
// points at a local `supabase start` and `npm run dev` in server/. The
// sharing panel can override them, which is handy for testing against
// another deployment.

export interface ServiceConfig {
  supabaseUrl: string;
  /** The project's publishable ("anon") key. Public by design: RLS guards the data. */
  supabaseKey: string;
  /** ws:// or wss:// URL of the sync server. */
  syncUrl: string;
}

/** What `supabase start` prints as the local publishable key. */
const LOCAL_SUPABASE_KEY = "sb_publishable_ACJWlzQHlZjBrEguHvfOxg_3BJgxAaH";

export const DEFAULT_SERVICES: ServiceConfig = {
  supabaseUrl: import.meta.env.VITE_SUPABASE_URL || "http://127.0.0.1:54321",
  supabaseKey: import.meta.env.VITE_SUPABASE_KEY || LOCAL_SUPABASE_KEY,
  syncUrl: import.meta.env.VITE_SYNC_URL || "ws://localhost:1234",
};

const KEY = "collab-daw:services";

export function loadServices(): ServiceConfig {
  try {
    const saved = JSON.parse(localStorage.getItem(KEY) ?? "{}") as Partial<ServiceConfig>;
    return { ...DEFAULT_SERVICES, ...saved };
  } catch {
    return DEFAULT_SERVICES;
  }
}

export function saveServices(config: ServiceConfig) {
  const changed = Object.fromEntries(
    Object.entries(config).filter(([k, v]) => v !== DEFAULT_SERVICES[k as keyof ServiceConfig]),
  );
  if (Object.keys(changed).length) localStorage.setItem(KEY, JSON.stringify(changed));
  else localStorage.removeItem(KEY);
}

export const isValidServices = (c: ServiceConfig) =>
  /^https?:\/\/\S+$/.test(c.supabaseUrl) && c.supabaseKey.length > 10 && /^wss?:\/\/\S+$/.test(c.syncUrl);
