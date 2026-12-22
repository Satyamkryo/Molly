import { describe, expect, it } from "vitest";
import {
  briefArrived,
  isOlderTurn,
  offscreenActionPlan,
  turnAwaitingBrief,
} from "./briefUpdates";

describe("background updates that arrive for a chat that is off screen", () => {
  it("runs the picture once now, and never again on return", () => {
    expect(offscreenActionPlan("create_reference_image")).toBe("start_picture");
  });

  it("never pulls the user to another screen when they come back", () => {
    for (const action of ["open_settings", "open_gallery", "new_chat"]) {
      expect(offscreenActionPlan(action)).toBe("skip");
    }
  });

  it("still applies the choices that do not move the user", () => {
    for (const action of ["set_theme", "switch_image_model", "switch_3d_model"]) {
      expect(offscreenActionPlan(action)).toBe("run");
    }
    expect(offscreenActionPlan("add_connection")).toBe("reload_connections");
  });
});

describe("overlapping turns", () => {
  it("an older turn's update keeps the newer turn's working row", () => {
    const pending = turnAwaitingBrief({}, "A", 2, 0);
    expect(briefArrived(pending, "A", 1)).toEqual({ A: 2 });
    expect(briefArrived(pending, "A", 2)).toEqual({});
  });

  it("each chat has its own working row", () => {
    const pending = turnAwaitingBrief(turnAwaitingBrief({}, "A", 1, 0), "B", 4, 0);
    expect(briefArrived(pending, "B", 4)).toEqual({ A: 1 });
  });

  it("an update that beat its own turn's result leaves no row stuck", () => {
    expect(turnAwaitingBrief({}, "A", 3, 3)).toEqual({});
  });

  it("knows an update is old when a newer message was sent or answered", () => {
    expect(isOlderTurn(1, 2, false)).toBe(true);
    expect(isOlderTurn(2, 2, true)).toBe(true);
    expect(isOlderTurn(2, 2, false)).toBe(false);
  });
});
