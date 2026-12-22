import { describe, expect, it } from "vitest";
import { canSendNow, dragHasFiles, sendKeyAction } from "./Composer";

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

describe("composer drops", () => {
  it("only a drag carrying files is a drop target", () => {
    expect(dragHasFiles(["Files"])).toBe(true);
    expect(dragHasFiles(["text/plain", "Files"])).toBe(true);
    expect(dragHasFiles(["text/plain"])).toBe(false);
    expect(dragHasFiles([])).toBe(false);
  });
});
