import { describe, expect, it } from "vitest";
import { containRect, fractionFromPoint } from "./imageRect";

describe("containRect", () => {
  it("centers a wide picture with horizontal letterbox excluded", () => {
    // 200x100 box, square natural picture: visible 100x100 centered.
    const rect = containRect({ width: 200, height: 100 }, { width: 50, height: 50 });
    expect(rect).toEqual({ x: 50, y: 0, width: 100, height: 100 });
  });

  it("centers a tall picture with vertical letterbox excluded", () => {
    const rect = containRect({ width: 100, height: 200 }, { width: 50, height: 50 });
    expect(rect).toEqual({ x: 0, y: 50, width: 100, height: 100 });
  });

  it("fills the box when aspects match", () => {
    const rect = containRect({ width: 300, height: 150 }, { width: 600, height: 300 });
    expect(rect).toEqual({ x: 0, y: 0, width: 300, height: 150 });
  });

  it("falls back to the full box for unknown natural size", () => {
    expect(containRect({ width: 120, height: 80 }, { width: 0, height: 0 })).toEqual({
      x: 0,
      y: 0,
      width: 120,
      height: 80,
    });
    expect(containRect({ width: 0, height: 80 }, { width: 10, height: 10 }).width).toBe(0);
  });
});

describe("fractionFromPoint", () => {
  it("normalizes against the visible rect, not the element", () => {
    // Visible rect starts at client (150, 100) and is 100x100.
    const origin = { x: 150, y: 100 };
    const size = { width: 100, height: 100 };
    expect(fractionFromPoint(150, 100, origin.x, origin.y, size)).toEqual({ x: 0, y: 0 });
    expect(fractionFromPoint(200, 150, origin.x, origin.y, size)).toEqual({ x: 0.5, y: 0.5 });
    expect(fractionFromPoint(250, 200, origin.x, origin.y, size)).toEqual({ x: 1, y: 1 });
  });

  it("clamps points in the letterbox margins to the picture edge", () => {
    const size = { width: 100, height: 100 };
    expect(fractionFromPoint(0, 50, 150, 100, size)).toEqual({ x: 0, y: 0 });
    expect(fractionFromPoint(9999, 9999, 150, 100, size)).toEqual({ x: 1, y: 1 });
  });

  it("returns null for a degenerate rect", () => {
    expect(fractionFromPoint(1, 1, 0, 0, { width: 0, height: 10 })).toBeNull();
  });
});
