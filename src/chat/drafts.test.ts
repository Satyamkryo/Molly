import { describe, expect, it } from "vitest";
import {
  HOME_DRAFT_KEY,
  draftKeyFor,
  parseDraftCache,
  withDraft,
} from "./drafts";

describe("draft cache", () => {
  it("keys the home surface separately from workspaces", () => {
    expect(draftKeyFor(true, "ws-1")).toBe(HOME_DRAFT_KEY);
    expect(draftKeyFor(false, null)).toBe(HOME_DRAFT_KEY);
    expect(draftKeyFor(false, "ws-1")).toBe("ws-1");
  });

  it("parses only string entries and ignores junk", () => {
    expect(parseDraftCache(null)).toEqual({});
    expect(parseDraftCache("not json")).toEqual({});
    expect(parseDraftCache("[]")).toEqual({});
    expect(parseDraftCache('{"a":"hi","b":42,"c":"","d":null}')).toEqual({
      a: "hi",
    });
  });

  it("sets, replaces, and clears per-surface drafts", () => {
    const home = withDraft({}, HOME_DRAFT_KEY, "unsent home text");
    expect(home).toEqual({ [HOME_DRAFT_KEY]: "unsent home text" });
    const other = withDraft(home, "ws-1", "chat text");
    expect(other).toEqual({
      [HOME_DRAFT_KEY]: "unsent home text",
      "ws-1": "chat text",
    });
    // Clearing the home draft (sent) leaves other drafts intact.
    expect(withDraft(other, HOME_DRAFT_KEY, "")).toEqual({ "ws-1": "chat text" });
    // No-op updates keep reference equality for callers that care.
    expect(withDraft(other, "ws-1", "chat text")).toBe(other);
  });
});
