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
      if (typeof value === "string" && value.length > 0) out[key] = value;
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
    localStorage.setItem(DRAFTS_STORAGE_KEY, JSON.stringify(drafts));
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
  if (drafts[key] === text) return drafts;
  return { ...drafts, [key]: text };
}
