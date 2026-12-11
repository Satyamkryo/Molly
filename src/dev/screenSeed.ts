import { themeIds, type ThemeId } from "../design-system/tokens";

/**
 * Dev-only screen seed for capturing screenshots of the running
 * window (`?screen=gallery&theme=ivory-orange` under `tauri:dev`).
 * Inert in production builds: Vite sets DEV=false there and this
 * module returns null. It changes no data — every screen still
 * renders from the real store.
 */

export type SeedScreen =
  | "main"
  | "conversation"
  | "image"
  | "podium"
  | "gallery"
  | "models"
  | "appearance";

const SCREENS: SeedScreen[] = [
  "main",
  "conversation",
  "image",
  "podium",
  "gallery",
  "models",
  "appearance",
];

export function screenSeed(): SeedScreen | null {
  if (!import.meta.env.DEV) return null;
  const value = new URLSearchParams(window.location.search).get("screen");
  return value !== null && (SCREENS as string[]).includes(value)
    ? (value as SeedScreen)
    : null;
}

export function themeSeed(): ThemeId | null {
  if (!import.meta.env.DEV) return null;
  const value = new URLSearchParams(window.location.search).get("theme");
  return value !== null && (themeIds as readonly string[]).includes(value)
    ? (value as ThemeId)
    : null;
}
