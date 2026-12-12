import { existsSync, readFileSync } from "fs";
import { afterEach, describe, expect, it, vi } from "vitest";
import { applyTheme, colors, defaultTheme, loadTheme, themeIds, themeNames } from "./tokens";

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

  it("applies and restores each ember theme", () => {
    for (const id of ["ember-dark", "ember-light"] as const) {
      const { attrs, store } = stubBrowser(null);
      applyTheme(id);
      expect(attrs.get("data-theme")).toBe(id);
      expect(store.get("molly-theme")).toBe(id);
      expect(loadTheme()).toBe(id);
    }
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
  const path = new URL("../../design/design-system/tokens.json", import.meta.url);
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

describe("ember themes", () => {
  it("are registered after the default, with Charcoal Teal still first and default", () => {
    expect(defaultTheme).toBe("charcoal-teal");
    expect(themeIds[0]).toBe("charcoal-teal");
    expect(themeIds).toContain("ember-dark");
    expect(themeIds).toContain("ember-light");
    expect(themeNames["ember-dark"]).toBe("Ember Dark");
    expect(themeNames["ember-light"]).toBe("Ember Light");
  });

  it("carry the given surface, ink, accent, success, danger and skill colours", () => {
    expect(colors["ember-dark"]).toMatchObject({
      surface: "#181818",
      ink: "#ffffff",
      accent: "#ee7c37",
      success: "#40c977",
      danger: "#fa423e",
      skill: "#ad7bf9",
    });
    expect(colors["ember-light"]).toMatchObject({
      surface: "#ffffff",
      ink: "#1a1c1f",
      accent: "#ee7c37",
      success: "#00a240",
      danger: "#ba2623",
      skill: "#924ff7",
    });
  });

  it("set exactly the same tokens as every other theme, in the source and the generated copy", () => {
    const byTheme = themeColorsFromJson();
    const wanted = Object.keys(colors["charcoal-teal"]).sort();
    for (const id of themeIds) {
      expect(Object.keys(colors[id]).sort(), id).toEqual(wanted);
      expect(Object.keys(byTheme[id]).sort(), id).toEqual(wanted);
      for (const name of wanted) {
        expect(colors[id][name], `${id} ${name}`).toBe(byTheme[id][name]);
      }
    }
  });

  it("set every token variable in tokens.css, matching the generated copy", () => {
    const cssPath = new URL("./tokens.css", import.meta.url);
    const css = readFileSync(cssPath, "utf8");
    // Commented-out theme blocks are not active declarations.
    const active = css.replace(/\/\*[\s\S]*?\*\//g, "");
    const blocks = new Map<string, Map<string, string>>();
    for (const match of active.matchAll(/\[data-theme="([^"]+)"\]\s*\{([^}]*)\}/g)) {
      const vars = new Map<string, string>();
      for (const v of match[2].matchAll(/--([a-z-]+):\s*([^;]+);/g)) {
        vars.set(v[1], v[2].trim());
      }
      blocks.set(match[1], vars);
    }
    expect([...blocks.keys()].sort()).toEqual([...themeIds].sort());
    for (const id of themeIds) {
      const vars = blocks.get(id);
      expect(vars, id).toBeDefined();
      const wanted = [...Object.keys(colors[id]), "shadow-card", "shadow-modal"].sort();
      expect([...vars!.keys()].sort(), id).toEqual(wanted);
      for (const name of Object.keys(colors[id])) {
        expect(vars!.get(name), `${id} ${name}`).toBe(colors[id][name]);
      }
    }
  });

  it("keep accent-ink readable on the accent fill in every theme", () => {
    for (const id of themeIds) {
      const theme = colors[id];
      const ratio = contrastRatio(theme["accent-ink"], theme.accent);
      expect(ratio, `${id}: accent-ink on accent`).toBeGreaterThanOrEqual(4.5);
    }
    // White fails on the ember accent, so both ember themes use dark ink.
    expect(contrastRatio("#ffffff", colors["ember-dark"].accent)).toBeLessThan(4.5);
    expect(colors["ember-dark"]["accent-ink"]).not.toBe("#ffffff");
    expect(colors["ember-light"]["accent-ink"]).not.toBe("#ffffff");
  });

  it("keep the focus indicator visible on bg and surface in every theme", () => {
    for (const id of themeIds) {
      const theme = colors[id];
      for (const bgName of ["bg", "surface"] as const) {
        const ratio = contrastRatio(theme.focus, theme[bgName]);
        expect(ratio, `${id}: focus on ${bgName}`).toBeGreaterThanOrEqual(3);
      }
    }
  });

  it("keep badge text readable on the tinted fill in the ember themes", () => {
    for (const id of ["ember-dark", "ember-light"] as const) {
      const theme = colors[id];
      const ratio = contrastRatio(theme["success-text"], theme["accent-soft"]);
      expect(ratio, `${id}: success-text on accent-soft`).toBeGreaterThanOrEqual(4.5);
    }
  });

  it("keep ink and ink-muted readable on every surface tone in every theme", () => {
    for (const id of themeIds) {
      const theme = colors[id];
      for (const bgName of ["bg", "surface", "surface-raised", "podium"] as const) {
        for (const fgName of ["ink", "ink-muted"] as const) {
          const ratio = contrastRatio(theme[fgName], theme[bgName]);
          expect(ratio, `${id}: ${fgName} on ${bgName}`).toBeGreaterThanOrEqual(4.5);
        }
      }
    }
  });
});
