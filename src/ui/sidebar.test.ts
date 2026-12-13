import { describe, expect, it } from "vitest";
import { filterChats, resolveChatSelection } from "./Sidebar";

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
});
