// Checks Supabase Auth access tokens.
//
// The desktop app signs in with Supabase and sends its access token (a
// JWT) when it opens a project's socket and with every asset request. A
// token is accepted when it is signed by the project's key, issued by
// `<SUPABASE_URL>/auth/v1`, meant for signed-in users (aud
// "authenticated"), and not expired. Current Supabase projects sign with
// asymmetric keys published at a JWKS endpoint; older ones use a shared
// HS256 secret, which is accepted only when SUPABASE_JWT_SECRET is set.

import { type JWTPayload, type JWTVerifyGetKey, createRemoteJWKSet, errors, jwtVerify } from "jose";
import type { AuthConfig } from "./config.js";

export interface User {
  id: string;
  email: string | null;
}

export class AuthError extends Error {}

export type Authenticator = (token: string | null | undefined) => Promise<User>;

export function createAuthenticator(config: AuthConfig): Authenticator {
  const issuer = `${config.supabaseUrl}/auth/v1`;
  const jwks = createRemoteJWKSet(new URL(`${issuer}/.well-known/jwks.json`), {
    // Keys rotate rarely; refetch at most every 10 minutes unless an
    // unknown key id shows up.
    cacheMaxAge: 10 * 60 * 1000,
  });
  const secret = config.jwtSecret ? new TextEncoder().encode(config.jwtSecret) : null;

  const key: JWTVerifyGetKey = async (header, token) => {
    if (header.alg?.startsWith("HS")) {
      if (!secret) throw new AuthError("HS256 tokens need SUPABASE_JWT_SECRET");
      return secret;
    }
    return jwks(header, token);
  };

  return async (token) => {
    if (!token) throw new AuthError("sign in first");
    let payload: JWTPayload;
    try {
      ({ payload } = await jwtVerify(token, key, {
        issuer,
        audience: "authenticated",
        algorithms: ["ES256", "RS256", "EdDSA", "HS256"],
        // A little slack for clocks that are slightly off.
        clockTolerance: 30,
      }));
    } catch (e) {
      if (e instanceof AuthError) throw e;
      if (e instanceof errors.JWTExpired) throw new AuthError("token expired");
      if (e instanceof errors.JOSEError) throw new AuthError(`invalid token (${e.code})`);
      throw e;
    }
    if (typeof payload.sub !== "string" || !payload.sub) throw new AuthError("token has no user");
    const email = typeof payload.email === "string" ? payload.email : null;
    return { id: payload.sub, email };
  };
}

/** The token from an `Authorization: Bearer <token>` header, or null. */
export function bearer(header: string | undefined): string | null {
  const m = /^Bearer\s+(\S+)$/i.exec(header ?? "");
  return m ? m[1] : null;
}
