import { describe, expect, it } from "vitest";
import {
  clampPanelWidth,
  limitToChatRoom,
  CHAT_PANEL_MIN,
  parsePanelWidths,
  DEFAULT_PANEL_WIDTHS,
  PODIUM_WIDTH_MAX,
  PODIUM_WIDTH_MIN,
  SIDEBAR_WIDTH_MAX,
  SIDEBAR_WIDTH_MIN,
} from "./ResizeHandle";

describe("panel widths", () => {
  it("clamps widths to their range and rounds", () => {
    expect(clampPanelWidth(100, SIDEBAR_WIDTH_MIN, SIDEBAR_WIDTH_MAX)).toBe(
      SIDEBAR_WIDTH_MIN,
    );
    expect(clampPanelWidth(9999, SIDEBAR_WIDTH_MIN, SIDEBAR_WIDTH_MAX)).toBe(
      SIDEBAR_WIDTH_MAX,
    );
    expect(clampPanelWidth(321.6, SIDEBAR_WIDTH_MIN, SIDEBAR_WIDTH_MAX)).toBe(322);
    expect(clampPanelWidth(Number.NaN, PODIUM_WIDTH_MIN, PODIUM_WIDTH_MAX)).toBe(
      PODIUM_WIDTH_MIN,
    );
  });

  it("falls back to defaults for missing or malformed stored widths", () => {
    expect(parsePanelWidths(null)).toEqual(DEFAULT_PANEL_WIDTHS);
    expect(parsePanelWidths("not json")).toEqual(DEFAULT_PANEL_WIDTHS);
    expect(parsePanelWidths("42")).toEqual(DEFAULT_PANEL_WIDTHS);
    expect(parsePanelWidths("{}")).toEqual(DEFAULT_PANEL_WIDTHS);
    expect(parsePanelWidths('{"sidebar":"wide","podium":null}')).toEqual(
      DEFAULT_PANEL_WIDTHS,
    );
  });

  it("keeps stored widths and clamps out-of-range ones", () => {
    expect(parsePanelWidths('{"sidebar":400,"podium":700}')).toEqual({
      sidebar: 400,
      podium: 700,
    });
    expect(parsePanelWidths('{"sidebar":50,"podium":5000}')).toEqual({
      sidebar: SIDEBAR_WIDTH_MIN,
      podium: PODIUM_WIDTH_MAX,
    });
  });
});

describe("chat room limit", () => {
  it("lets a panel grow only into the chat's spare room", () => {
    // Chat is 600 wide: 180 to spare above the minimum.
    expect(limitToChatRoom(900, 500, CHAT_PANEL_MIN + 180, 320)).toBe(680);
    expect(limitToChatRoom(600, 500, CHAT_PANEL_MIN + 180, 320)).toBe(600);
  });

  it("stops growth when the chat is already at its minimum", () => {
    expect(limitToChatRoom(700, 500, CHAT_PANEL_MIN, 320)).toBe(500);
    expect(limitToChatRoom(700, 500, CHAT_PANEL_MIN - 50, 320)).toBe(500);
  });

  it("never limits shrinking", () => {
    expect(limitToChatRoom(340, 500, CHAT_PANEL_MIN - 50, 320)).toBe(340);
  });

  it("never returns less than the panel minimum", () => {
    expect(limitToChatRoom(400, 200, CHAT_PANEL_MIN, 320)).toBe(320);
  });
});
