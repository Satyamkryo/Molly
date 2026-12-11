import { existsSync, readFileSync } from "fs";
import { afterEach, describe, expect, it, vi } from "vitest";
import { applyTheme, colors, loadTheme, themeIds } from "./tokens";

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

// The sidebar sits on the podium background in every theme. Its
// inactive chat names (ink-muted), the Running status (running) and
// the Ready status (ink) must stay readable there at >= 4.5:1.
function luminance(hex: string): number {
  const channels = [0, 2, 4].map((i) => {
    const c = parseInt(hex.slice(i + 1, i + 3), 16) / 255;
    return c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * channels[0] + 0.7152 * channels[1] + 0.0722 * channels[2];
}

function contrastRatio(fg: string, bg: string): number {
  const a = luminance(fg);
  const b = luminance(bg);
  const [hi, lo] = a >= b ? [a, b] : [b, a];
  return (hi + 0.05) / (lo + 0.05);
}

interface TokensJson {
  color: {
    themes: { id: string }[];
    tokens: { name: string; value: Record<string, string> }[];
  };
}

/** Theme colours from the design tokens.json source of truth when it
 * is present in the tree, otherwise the generated copy in tokens.ts. */
function themeColorsFromJson(): Record<string, Record<string, string>> {
  const path = new URL("../../../design/design-system/tokens.json", import.meta.url);
  if (!existsSync(path)) return colors;
  const parsed = JSON.parse(readFileSync(path, "utf8")) as TokensJson;
  const out: Record<string, Record<string, string>> = {};
  for (const theme of parsed.color.themes) out[theme.id] = {};
  for (const token of parsed.color.tokens) {
    for (const theme of parsed.color.themes) {
      const value = token.value[theme.id];
      if (value) out[theme.id][token.name] = value;
    }
  }
  return out;
}

describe("sidebar contrast in all themes", () => {
  it("ink-muted, running and ink all pass 4.5:1 on the podium background", () => {
    const byTheme = themeColorsFromJson();
    for (const id of themeIds) {
      const theme = byTheme[id];
      expect(theme, id).toBeDefined();
      const podium = theme.podium;
      for (const name of ["ink-muted", "running", "ink"] as const) {
        const fg = theme[name];
        expect(fg, `${id} ${name}`).toBeDefined();
        const ratio = contrastRatio(fg, podium);
        expect(ratio, `${id}: ${name} ${fg} on podium ${podium}`).toBeGreaterThanOrEqual(4.5);
      }
      // The generated copy must not drift from the source for these.
      expect(colors[id]["ink-muted"]).toBe(theme["ink-muted"]);
      expect(colors[id].running).toBe(theme.running);
      expect(colors[id].podium).toBe(podium);
    }
  });
});
