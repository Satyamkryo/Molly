/**
 * Unsent composer drafts, cached per surface so typing survives
 * navigation: the home (new-chat) surface under HOME_DRAFT_KEY and
 * each started chat under its workspace id. A draft is cleared
 * when its message is sent. The cache persists locally between
 * restarts; anything malformed is ignored.
 */

export const HOME_DRAFT_KEY = "__home__";
export const DRAFTS_STORAGE_KEY = "molly-drafts";

export type DraftCache = Record<string, string>;

export function draftKeyFor(atHome: boolean, workspaceId: string | null): string {
  return atHome || !workspaceId ? HOME_DRAFT_KEY : workspaceId;
}

/** Parses a persisted draft cache; only string values survive. */
export function parseDraftCache(raw: string | null): DraftCache {
  if (!raw) return {};
  try {
    const parsed = JSON.parse(raw) as unknown;
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return {};
    const out: DraftCache = {};
    for (const [key, value] of Object.entries(parsed as Record<string, unknown>)) {
      if (typeof value === "string" && value.length > 0 && !looksLikeSecret(value)) out[key] = value;
    }
    return out;
  } catch {
    return {};
  }
}

export function loadDraftCache(): DraftCache {
  try {
    return parseDraftCache(localStorage.getItem(DRAFTS_STORAGE_KEY));
  } catch {
    return {};
  }
}

export function saveDraftCache(drafts: DraftCache): void {
  try {
    // Scrub any secret-looking entries before writing (defence in
    // depth for caches written before the `withDraft` guard).
    const clean: DraftCache = {};
    for (const [key, value] of Object.entries(drafts)) {
      if (typeof value === "string" && value.length > 0 && !looksLikeSecret(value)) {
        clean[key] = value;
      }
    }
    localStorage.setItem(DRAFTS_STORAGE_KEY, JSON.stringify(clean));
  } catch {
    // Storage may be unavailable; drafts just will not persist.
  }
}

/** Returns a new cache with one surface's draft replaced; an empty
 *  draft removes the entry so the cache stays small. */
export function withDraft(
  drafts: DraftCache,
  key: string,
  text: string,
): DraftCache {
  if (text.length === 0) {
    if (!(key in drafts)) return drafts;
    const next = { ...drafts };
    delete next[key];
    return next;
  }
  // Never persist secret-looking text to localStorage: a pasted
  // key typed but not yet sent must not land in WebView storage.
  // Ordinary drafts are unaffected; the credential entry is simply
  // not cached (any existing cached draft for the surface is dropped).
  if (looksLikeSecret(text)) {
    if (!(key in drafts)) return drafts;
    const next = { ...drafts };
    delete next[key];
    return next;
  }
  if (drafts[key] === text) return drafts;
  return { ...drafts, [key]: text };
}

/** Heuristic for secret material that must never be written to
 * localStorage. Conservative: only well-known secret shapes, with
 * or without JSON-style quotes around the key. */
export function looksLikeSecret(text: string): boolean {
  if (/-----BEGIN .*PRIVATE KEY-----/i.test(text)) return true;
  if (/\bsk-[A-Za-z0-9\-_]{10,}/.test(text)) return true;
  // Assignment keys with optional quotes: `api_key=…`, `"api_key": …`,
  // `'token': …` — quoted or unquoted, before `:` or `=`.
  if (/(?:^|[^A-Za-z0-9_])["']?(api[_-]?key|secret|token|password)["']?\s*[:=]\s*\S{8,}/i.test(text)) return true;
  if (/Bearer\s+[A-Za-z0-9\-._~+/=]{10,}/i.test(text)) return true;
  return false;
}
