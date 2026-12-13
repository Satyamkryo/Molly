import { describe, expect, it } from "vitest";
import { canSendNow, sendKeyAction } from "./Composer";

describe("composer keys", () => {
  it("Enter sends and Shift+Enter starts a new line", () => {
    expect(sendKeyAction("Enter", false)).toBe("send");
    expect(sendKeyAction("Enter", true)).toBe("newline");
    expect(sendKeyAction("a", false)).toBeNull();
    expect(sendKeyAction("Escape", false)).toBeNull();
  });

  it("send needs text and no streaming reply", () => {
    expect(canSendNow("make a chest", false)).toBe(true);
    expect(canSendNow("   ", false)).toBe(false);
    expect(canSendNow("make a chest", true)).toBe(false);
  });
});
