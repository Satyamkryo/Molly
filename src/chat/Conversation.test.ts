import { describe, expect, it } from "vitest";
import {
  followScrollTarget,
  isFollowing,
  isNearBottom,
  THINKING_LABELS,
  WORKING_LABELS,
} from "./Conversation";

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

  it("has short working labels for the background brief step", () => {
    expect(WORKING_LABELS.length).toBeGreaterThan(1);
    expect(WORKING_LABELS).toContain("Thinking");
    expect(WORKING_LABELS).toContain("Curating");
    // Prompt work is named on the picture / job card stages, not here.
    expect(WORKING_LABELS.some((label) => /prompt/i.test(label))).toBe(false);
    for (const label of WORKING_LABELS) {
      expect(label.trim()).toBe(label);
      expect(label.length).toBeGreaterThan(0);
    }
  });
});

describe("follow target with a pinned brief", () => {
  it("is the bottom without a brief or when the brief fits", () => {
    expect(followScrollTarget(3000, 600, null)).toBe(2400);
    // Reply ends at 2900; a short brief below fits: bottom.
    expect(followScrollTarget(3000, 600, 2900)).toBe(2400);
  });

  it("keeps the reply in view when the brief is taller than the window", () => {
    // Reply ends at 1500, then a 1500px brief: scrolling to the
    // bottom (2400) would hide the reply entirely.
    const target = followScrollTarget(3000, 600, 1500);
    expect(target).toBeLessThan(1500);
    expect(target + 600).toBeGreaterThan(1500);
  });

  it("stops following when the reader scrolls into a tall brief", () => {
    // Height 3000, window 600, reply ends at 1500: target 1110.
    const target = followScrollTarget(3000, 600, 1500);
    expect(isFollowing(3000, target, 600, target)).toBe(true);
    expect(isFollowing(3000, target + 40, 600, target)).toBe(true);
    // Down into the brief, or at its end: the reader took over.
    expect(isFollowing(3000, 1800, 600, target)).toBe(false);
    expect(isFollowing(3000, 2400, 600, target)).toBe(false);
    // Up into earlier messages: also left alone.
    expect(isFollowing(3000, 400, 600, target)).toBe(false);
    // No tall brief: near the bottom is following, as before.
    expect(isFollowing(3000, 2350, 600, 2400)).toBe(true);
    expect(isFollowing(3000, 1000, 600, 2400)).toBe(false);
  });

  it("never goes below zero", () => {
    expect(followScrollTarget(300, 600, 100)).toBe(0);
  });
});
