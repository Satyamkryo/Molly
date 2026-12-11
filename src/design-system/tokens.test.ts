import { afterEach, describe, expect, it, vi } from "vitest";
import { applyTheme, loadTheme } from "./tokens";

function stubBrowser(saved: string | null) {
  const attrs = new Map<string, string>();
  const store = new Map<string, string>();
  if (saved !== null) store.set("molly-theme", saved);
  vi.stubGlobal("document", {
    documentElement: {
      setAttribute: (name: string, value: string) => attrs.set(name, value),
      getAttribute: (name: string) => attrs.get(name) ?? null,
    },
  });
  vi.stubGlobal("localStorage", {
    getItem: (key: string) => store.get(key) ?? null,
    setItem: (key: string, value: string) => {
      store.set(key, value);
    },
  });
  return { attrs, store };
}

describe("theme apply and persist", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it("applies the theme to the root element and persists the choice", () => {
    const { attrs, store } = stubBrowser(null);
    applyTheme("ivory-orange");
    expect(attrs.get("data-theme")).toBe("ivory-orange");
    expect(store.get("molly-theme")).toBe("ivory-orange");
    expect(loadTheme()).toBe("ivory-orange");
  });

  it("loads a saved valid theme and falls back to the default otherwise", () => {
    stubBrowser("navy-sky");
    expect(loadTheme()).toBe("navy-sky");
    stubBrowser("not-a-theme");
    expect(loadTheme()).toBe("charcoal-teal");
    stubBrowser(null);
    expect(loadTheme()).toBe("charcoal-teal");
  });
});
