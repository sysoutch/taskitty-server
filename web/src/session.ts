/** Browser-session helpers shared by public and Backstage routes.
 *
 * Tokens intentionally remain in sessionStorage. Treat an expired or malformed
 * token as signed out and remove it, rather than leaving stale UI controls
 * visible until an API request fails.
 */
export const tokenKey = "taskitty-console-token";

export function hasActiveSession(): boolean {
  const token = sessionStorage.getItem(tokenKey);
  if (!token) return false;
  try {
    const encoded = token.split(".")[1];
    if (!encoded) throw new Error("missing JWT payload");
    const payload = encoded.replace(/-/g, "+").replace(/_/g, "/");
    const claims = JSON.parse(atob(payload)) as { exp?: number };
    if (typeof claims.exp === "number" && claims.exp * 1000 > Date.now()) return true;
  } catch {
    // Falls through to clear an invalid session below.
  }
  sessionStorage.removeItem(tokenKey);
  return false;
}

export function activeToken(): string | null {
  return hasActiveSession() ? sessionStorage.getItem(tokenKey) : null;
}
