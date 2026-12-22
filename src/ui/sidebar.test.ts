import { describe, expect, it } from "vitest";
import { filterChats, orderChatsNewestFirst, resolveChatSelection } from "./Sidebar";

const chats = [
  { id: "1", title: "Worn treasure chest" },
  { id: "2", title: "Homepage robot" },
  { id: "3", title: "Potion bottle" },
];

describe("sidebar chat list", () => {
  it("filters by title, case-insensitively", () => {
    expect(filterChats(chats, "")).toHaveLength(3);
    expect(filterChats(chats, "ROBOT").map((c) => c.id)).toEqual(["2"]);
    expect(filterChats(chats, "zzz")).toEqual([]);
  });

  it("only switches to a chat that still exists", () => {
    expect(resolveChatSelection(chats, "2")).toBe("2");
    expect(resolveChatSelection(chats, "gone")).toBeNull();
  });

  it("lists the newest activity first, so a new chat is at the top", () => {
    const list = [
      { id: "old", createdAtMs: 1, updatedAtMs: 10 },
      { id: "new", createdAtMs: 2, updatedAtMs: 30 },
      { id: "mid", createdAtMs: 3, updatedAtMs: 20 },
    ];
    expect(orderChatsNewestFirst(list).map((c) => c.id)).toEqual(["new", "mid", "old"]);
    // Equal times fall back to the newer chat first.
    expect(
      orderChatsNewestFirst([
        { id: "a", createdAtMs: 1 },
        { id: "b", createdAtMs: 2 },
      ]).map((c) => c.id),
    ).toEqual(["b", "a"]);
  });
});
