import { describe, expect, it } from "vitest";
import {
  axisPresetView,
  axisViewDirection,
  boundingSphereRadius,
  cameraPosition,
  cameraPositionForView,
  dot,
  fitDistance,
  keyboardViewCommand,
  length,
  normalize,
  viewDirection,
  type Vec3,
} from "./camera";

function expectVecClose(actual: Vec3, expected: Vec3, eps = 1e-9) {
  expect(actual[0]).toBeCloseTo(expected[0], 6);
  expect(actual[1]).toBeCloseTo(expected[1], 6);
  expect(actual[2]).toBeCloseTo(expected[2], 6);
  void eps;
}

describe("axis gizmo snap directions", () => {
  it("clicking X snaps the camera to +X (right view)", () => {
    expectVecClose(axisViewDirection("x"), [1, 0, 0]);
    expect(axisPresetView("x")).toBe("right");
    const pos = cameraPosition(axisViewDirection("x"), [0, 0, 0], 5);
    expectVecClose(pos, [5, 0, 0]);
  });

  it("clicking Y snaps the camera to +Y (top view)", () => {
    expectVecClose(axisViewDirection("y"), [0, 1, 0]);
    expect(axisPresetView("y")).toBe("top");
    const pos = cameraPosition(axisViewDirection("y"), [1, 2, 3], 4);
    expectVecClose(pos, [1, 6, 3]);
  });

  it("clicking Z snaps the camera to +Z (front view)", () => {
    expectVecClose(axisViewDirection("z"), [0, 0, 1]);
    expect(axisPresetView("z")).toBe("front");
    const pos = cameraPosition(axisViewDirection("z"), [0, 0, 0], 5);
    expectVecClose(pos, [0, 0, 5]);
  });

  it("negative axis ends snap to the opposite views", () => {
    expectVecClose(axisViewDirection("x", -1), [-1, 0, 0]);
    expect(axisPresetView("x", -1)).toBe("left");
    expect(axisPresetView("y", -1)).toBe("bottom");
    expect(axisPresetView("z", -1)).toBe("back");
  });

  it("axis views match the preset view directions", () => {
    expectVecClose(axisViewDirection("x"), viewDirection("right"));
    expectVecClose(axisViewDirection("y"), viewDirection("top"));
    expectVecClose(axisViewDirection("z"), viewDirection("front"));
  });
});

describe("preset views", () => {
  it("opposite views are antiparallel", () => {
    expect(dot(viewDirection("front"), viewDirection("back"))).toBeCloseTo(-1, 9);
    expect(dot(viewDirection("right"), viewDirection("left"))).toBeCloseTo(-1, 9);
    expect(dot(viewDirection("top"), viewDirection("bottom"))).toBeCloseTo(-1, 9);
  });

  it("every preset direction is unit length", () => {
    for (const view of ["iso", "front", "back", "right", "left", "top", "bottom"] as const) {
      expect(length(viewDirection(view))).toBeCloseTo(1, 9);
    }
  });

  it("iso looks from above-front-right", () => {
    const dir = viewDirection("iso");
    expect(dir[0]).toBeGreaterThan(0);
    expect(dir[1]).toBeGreaterThan(0);
    expect(dir[2]).toBeGreaterThan(0);
  });

  it("camera position sits at the requested distance along the view", () => {
    const pos = cameraPositionForView("front", [0, 0, 0], 7);
    expectVecClose(pos, [0, 0, 7]);
    const top = cameraPositionForView("top", [2, 0, 2], 3);
    expectVecClose(top, [2, 3, 2]);
  });
});

describe("fit distance", () => {
  it("fits a sphere of the given radius with margin", () => {
    const dist = fitDistance(2, 45);
    expect(dist).toBeGreaterThan(2);
    // radius / sin(fov/2) * 1.25 with a square aspect.
    expect(dist).toBeCloseTo((2 / Math.sin((45 * Math.PI) / 360)) * 1.25, 6);
  });

  it("grows with the model radius", () => {
    expect(fitDistance(10, 45)).toBeGreaterThan(fitDistance(1, 45));
  });

  it("a wider aspect (portrait-tall model space) never shrinks the fit", () => {
    expect(fitDistance(2, 45, 2)).toBeLessThanOrEqual(fitDistance(2, 45, 0.5));
  });

  it("degenerate radii fall back safely", () => {
    expect(fitDistance(0, 45)).toBeGreaterThan(0);
    expect(Number.isFinite(fitDistance(0, 45))).toBe(true);
  });
});

describe("bounds and normalize", () => {
  it("bounding sphere radius is half the diagonal", () => {
    expect(boundingSphereRadius([0, 0, 0], [2, 2, 2])).toBeCloseTo(Math.hypot(2, 2, 2) / 2, 9);
    expect(boundingSphereRadius([-1, -1, -1], [1, 1, 1])).toBeCloseTo(Math.hypot(2, 2, 2) / 2, 9);
  });

  it("normalize handles the zero vector", () => {
    expectVecClose(normalize([0, 0, 0]), [0, 0, 1]);
    expectVecClose(normalize([3, 0, 4]), [0.6, 0, 0.8]);
  });
});

describe("keyboard view commands", () => {
  it("arrows turn, Shift+arrows move, +/- zoom", () => {
    expect(keyboardViewCommand("ArrowLeft", false)?.kind).toBe("orbit");
    expect(keyboardViewCommand("ArrowUp", true)?.kind).toBe("pan");
    const zoomIn = keyboardViewCommand("+", false);
    const zoomOut = keyboardViewCommand("-", false);
    expect(zoomIn?.kind === "zoom" && zoomIn.factor < 1).toBe(true);
    expect(zoomOut?.kind === "zoom" && zoomOut.factor > 1).toBe(true);
  });

  it("letters show named views and Home resets", () => {
    expect(keyboardViewCommand("f", false)).toEqual({ kind: "view", view: "front" });
    expect(keyboardViewCommand("R", true)).toEqual({ kind: "view", view: "right" });
    expect(keyboardViewCommand("t", false)).toEqual({ kind: "view", view: "top" });
    expect(keyboardViewCommand("Home", false)).toEqual({ kind: "reset" });
  });

  it("leaves other keys to the page", () => {
    expect(keyboardViewCommand("Tab", false)).toBeNull();
    expect(keyboardViewCommand("Enter", false)).toBeNull();
    expect(keyboardViewCommand("x", false)).toBeNull();
  });
});
