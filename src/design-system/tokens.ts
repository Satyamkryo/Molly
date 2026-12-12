// Molly design tokens for the React app. Generated from tokens.json.
export const themeIds = ["charcoal-teal", "charcoal-orange", "charcoal-violet", "midnight-mint", "plum-apricot", "navy-sky", "espresso-gold", "ivory-orange", "ember-dark", "ember-light"] as const;
export type ThemeId = typeof themeIds[number];
export const defaultTheme: ThemeId = "charcoal-teal";

export const themeNames: Record<ThemeId, string> = {
  "charcoal-teal": "Charcoal Teal",
  "charcoal-orange": "Charcoal Orange",
  "charcoal-violet": "Charcoal Violet",
  "midnight-mint": "Midnight Mint",
  "plum-apricot": "Plum Apricot",
  "navy-sky": "Navy Sky",
  "espresso-gold": "Espresso Gold",
  "ivory-orange": "Ivory Orange (light)",
  "ember-dark": "Ember Dark",
  "ember-light": "Ember Light"
};

export const colors: Record<ThemeId, Record<string, string>> = {
  "charcoal-teal": {
    "bg": "#1b1a17",
    "surface": "#2a2825",
    "surface-raised": "#34312c",
    "podium": "#151412",
    "line": "#3a3733",
    "ink": "#edebe6",
    "ink-muted": "#a09c93",
    "accent": "#2fb8a6",
    "accent-ink": "#03201b",
    "focus": "#2fb8a6",
    "accent-soft": "#17332e",
    "running": "#6aa6e8",
    "success": "#7ccf9a",
    "success-text": "#7ccf9a",
    "warning": "#e5a23a",
    "danger": "#ef6f6c",
    "skill": "#6aa6e8"
  },
  "charcoal-orange": {
    "bg": "#1b1a17",
    "surface": "#2a2825",
    "surface-raised": "#34312c",
    "podium": "#151412",
    "line": "#3a3733",
    "ink": "#edebe6",
    "ink-muted": "#a09c93",
    "accent": "#e0662f",
    "accent-ink": "#1a0b03",
    "focus": "#e0662f",
    "accent-soft": "#3a2418",
    "running": "#6aa6e8",
    "success": "#4fb59a",
    "success-text": "#4fb59a",
    "warning": "#e5a23a",
    "danger": "#ef6f6c",
    "skill": "#6aa6e8"
  },
  "charcoal-violet": {
    "bg": "#1a1920",
    "surface": "#272630",
    "surface-raised": "#32313d",
    "podium": "#131218",
    "line": "#3b3a47",
    "ink": "#ecebf2",
    "ink-muted": "#a09fb0",
    "accent": "#9a7cf0",
    "accent-ink": "#120a2e",
    "focus": "#9a7cf0",
    "accent-soft": "#2a2347",
    "running": "#6aa6e8",
    "success": "#4fb59a",
    "success-text": "#4fb59a",
    "warning": "#e5a23a",
    "danger": "#ef6f6c",
    "skill": "#6aa6e8"
  },
  "midnight-mint": {
    "bg": "#0f1318",
    "surface": "#161c24",
    "surface-raised": "#1f2630",
    "podium": "#0a0d11",
    "line": "#2a3340",
    "ink": "#e9eef2",
    "ink-muted": "#9aa8b5",
    "accent": "#5ee0b0",
    "accent-ink": "#04231a",
    "focus": "#5ee0b0",
    "accent-soft": "#12302a",
    "running": "#7db4ff",
    "success": "#5ee0b0",
    "success-text": "#5ee0b0",
    "warning": "#e5a23a",
    "danger": "#ef6f6c",
    "skill": "#7db4ff"
  },
  "plum-apricot": {
    "bg": "#171220",
    "surface": "#201a2c",
    "surface-raised": "#2a2338",
    "podium": "#100c18",
    "line": "#3a3149",
    "ink": "#f1ecf5",
    "ink-muted": "#b0a6c0",
    "accent": "#ff9f68",
    "accent-ink": "#2a1204",
    "focus": "#ff9f68",
    "accent-soft": "#3a2418",
    "running": "#8fb4ff",
    "success": "#6fd1a6",
    "success-text": "#6fd1a6",
    "warning": "#e5a23a",
    "danger": "#ef6f6c",
    "skill": "#8fb4ff"
  },
  "navy-sky": {
    "bg": "#121722",
    "surface": "#1b2232",
    "surface-raised": "#252d41",
    "podium": "#0d111a",
    "line": "#2f3850",
    "ink": "#e8ecf5",
    "ink-muted": "#97a2bb",
    "accent": "#5aa9ff",
    "accent-ink": "#04162e",
    "focus": "#5aa9ff",
    "accent-soft": "#15294a",
    "running": "#5aa9ff",
    "success": "#4fc3a1",
    "success-text": "#4fc3a1",
    "warning": "#e5a23a",
    "danger": "#ef6f6c",
    "skill": "#5aa9ff"
  },
  "espresso-gold": {
    "bg": "#1c1713",
    "surface": "#2b231d",
    "surface-raised": "#372d25",
    "podium": "#14100d",
    "line": "#40352b",
    "ink": "#f1e9df",
    "ink-muted": "#aa9d8d",
    "accent": "#e3b341",
    "accent-ink": "#251a02",
    "focus": "#e3b341",
    "accent-soft": "#3a2e12",
    "running": "#6aa6e8",
    "success": "#6fc9a0",
    "success-text": "#6fc9a0",
    "warning": "#e5a23a",
    "danger": "#ef6f6c",
    "skill": "#6aa6e8"
  },
  "ivory-orange": {
    "bg": "#f5f3ee",
    "surface": "#ffffff",
    "surface-raised": "#ebe8e1",
    "podium": "#e4e1d8",
    "line": "#d8d4c9",
    "ink": "#1e1c18",
    "ink-muted": "#5e5a52",
    "accent": "#b84a14",
    "accent-ink": "#ffffff",
    "focus": "#b84a14",
    "accent-soft": "#f6dccd",
    "running": "#2a64b0",
    "success": "#1f7a63",
    "success-text": "#1f7a63",
    "warning": "#8a5a00",
    "danger": "#b3302d",
    "skill": "#2a64b0"
  },
  "ember-dark": {
    "bg": "#0f0f0f",
    "surface": "#181818",
    "surface-raised": "#262626",
    "podium": "#0a0a0a",
    "line": "#2f2f2f",
    "ink": "#ffffff",
    "ink-muted": "#a7a7a7",
    "accent": "#ee7c37",
    "accent-ink": "#181818",
    "focus": "#ee7c37",
    "accent-soft": "#432c1e",
    "running": "#ad7bf9",
    "success": "#40c977",
    "success-text": "#40c977",
    "warning": "#e5a23a",
    "danger": "#fa423e",
    "skill": "#ad7bf9"
  },
  "ember-light": {
    "bg": "#f4f4f4",
    "surface": "#ffffff",
    "surface-raised": "#e8e8e9",
    "podium": "#e0e0e1",
    "line": "#d3d4d4",
    "ink": "#1a1c1f",
    "ink-muted": "#5a5c5e",
    "accent": "#ee7c37",
    "accent-ink": "#1a1c1f",
    "focus": "#b84a14",
    "accent-soft": "#fce7db",
    "running": "#6e40b6",
    "success": "#00a240",
    "success-text": "#1a1c1f",
    "warning": "#8a5a00",
    "danger": "#ba2623",
    "skill": "#924ff7"
  }
};

export const spacing = {
  "space-1": "4px",
  "space-2": "8px",
  "space-3": "12px",
  "space-4": "16px",
  "space-5": "24px",
  "space-6": "32px",
  "fade-size": "32px",
  "space-7": "48px"
} as const;
export const radius = {
  "radius-sm": "6px",
  "radius-md": "10px",
  "radius-lg": "16px",
  "radius-xl": "24px",
  "radius-pill": "999px"
} as const;

export const fontFamilies = {
  "display": "\"Instrument Sans\", \"Segoe UI\", system-ui, sans-serif",
  "body": "\"Instrument Sans\", \"Segoe UI\", system-ui, sans-serif",
  "mono": "\"JetBrains Mono\", Consolas, monospace"
} as const;

/** Apply a theme app-wide. tokens.css must be imported once at the app root. */
export function applyTheme(id: ThemeId): void {
  document.documentElement.setAttribute('data-theme', id);
  try { localStorage.setItem('molly-theme', id); } catch { /* storage may be unavailable */ }
}

export function loadTheme(): ThemeId {
  try {
    const saved = localStorage.getItem('molly-theme') as ThemeId | null;
    if (saved && (themeIds as readonly string[]).includes(saved)) return saved;
  } catch { /* ignore */ }
  return defaultTheme;
}
