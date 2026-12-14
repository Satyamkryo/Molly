import { describe, expect, it } from "vitest";
import { isNearBottom, THINKING_LABELS } from "./Conversation";

describe("transcript auto-scroll", () => {
  it("follows new content only while the reader is at the latest message", () => {
    // At the very end.
    expect(isNearBottom(2000, 1400, 600)).toBe(true);
    // A little above the end still counts.
    expect(isNearBottom(2000, 1320, 600)).toBe(true);
    // Scrolled well up to read earlier messages: left alone.
    expect(isNearBottom(2000, 800, 600)).toBe(false);
    // Content shorter than the box is always "at the end".
    expect(isNearBottom(400, 0, 600)).toBe(true);
  });
});

describe("thinking indicator", () => {
  it("cycles through plain labels", () => {
    expect(THINKING_LABELS.length).toBeGreaterThan(1);
    for (const label of THINKING_LABELS) {
      expect(label.trim()).toBe(label);
      expect(label.length).toBeGreaterThan(0);
    }
  });
});
