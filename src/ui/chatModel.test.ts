import { describe, expect, it } from "vitest";
import {
  chatTitleFromUserText,
  hasConnectedChatModel,
  selectChatProfile,
  startupChatId,
  type ChatProfileLike,
} from "./chatModel";

function chat(id: string, modelId: string | null, activeChat = false): ChatProfileLike {
  return { id, kind: "chat", modelId, activeChat };
}

describe("home banner rule: only a connected chat model dismisses it", () => {
  it("no profiles at all: banner shows", () => {
    expect(selectChatProfile([], null)).toBeNull();
    expect(hasConnectedChatModel([], null)).toBe(false);
  });

  it("a saved chat service with no model chosen yet: banner shows", () => {
    const profiles = [chat("p1", null)];
    expect(selectChatProfile(profiles, null)).toBeNull();
    expect(hasConnectedChatModel(profiles, null)).toBe(false);
  });

  it("generation services alone never dismiss the banner", () => {
    const profiles: ChatProfileLike[] = [
      { id: "g1", kind: "generation", modelId: "model-3d-x" },
      { id: "g2", kind: "generation", modelId: "picture-x" },
    ];
    expect(selectChatProfile(profiles, null)).toBeNull();
    expect(hasConnectedChatModel(profiles, null)).toBe(false);
  });

  it("the moment a chat model is saved+selected, the banner is gone", () => {
    const profiles = [chat("p1", "muse-ember-1.1")];
    expect(selectChatProfile(profiles, null)?.id).toBe("p1");
    expect(hasConnectedChatModel(profiles, null)).toBe(true);
  });

  it("the persisted active choice wins; a stale selection falls back", () => {
    const profiles = [chat("p1", "model-a"), chat("p2", "model-b", true)];
    expect(selectChatProfile(profiles, null)?.id).toBe("p2");
    // Explicit in-app selection beats the persisted choice.
    expect(
      selectChatProfile(profiles, { profileId: "p1", modelId: "model-a" })?.id,
    ).toBe("p1");
    // A selection naming a model the profile no longer has falls back.
    expect(
      selectChatProfile(profiles, { profileId: "p1", modelId: "gone-model" })?.id,
    ).toBe("p2");
  });

  it("chat titles come from the user's message, whitespace collapsed", () => {
    expect(chatTitleFromUserText("  make a   worn\ntreasure chest  ")).toBe(
      "make a worn treasure chest",
    );
    expect(chatTitleFromUserText("hi")).toBe("hi");
    expect(chatTitleFromUserText("   ")).toBe("");
    expect(chatTitleFromUserText("x".repeat(80))).toHaveLength(60);
  });

  it("whitespace-only model ids do not count as connected", () => {
    expect(hasConnectedChatModel([chat("p1", "   ")], null)).toBe(false);
  });
});

describe("startup chat", () => {
  const chats = [
    { id: "empty", messageCount: 0 },
    { id: "started", messageCount: 3 },
  ];

  it("always starts on the home screen", () => {
    expect(startupChatId(chats, null)).toBeNull();
    expect(startupChatId([], null)).toBeNull();
  });

  it("opens the first started chat only for a dev screenshot seed", () => {
    expect(startupChatId(chats, "conversation")).toBe("started");
    expect(startupChatId([{ id: "empty", messageCount: 0 }], "podium")).toBeNull();
  });
});
