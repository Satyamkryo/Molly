import { colors, themeIds, themeNames, type ThemeId } from "../design-system/tokens";
import SettingsHeader from "./SettingsHeader";

interface Props {
  theme: ThemeId;
  onPick: (id: ThemeId) => void;
  onOpenModels: () => void;
}

/** The note under a theme name, as in the design: the default and
 * the light theme are marked; the selected one says so instead. */
export function themeNote(id: ThemeId, selected: ThemeId): string {
  if (id === selected) return "Selected";
  if (id === "charcoal-teal") return "Default";
  if (id === "ivory-orange" || id === "ember-light") return "Light";
  return "";
}

/**
 * Settings → Appearance: the ten-theme picker. Each card previews
 * the theme with its own token colours; picking one applies it at
 * once (the caller persists it). The selected card is ringed with
 * the accent shadow.
 */
export default function Appearance({ theme, onPick, onOpenModels }: Props) {
  return (
    <div className="settings-screen" aria-label="Settings, Appearance">
      <div className="settings-head">
        <h1 className="screen-title">Appearance</h1>
        <SettingsHeader
          active="appearance"
          onModels={onOpenModels}
          onAppearance={() => {}}
        />
      </div>
      <div className="settings-scroll">
      <p className="settings-intro">
        Pick a color theme. Charcoal Teal is the default. Your choice applies to every screen.
      </p>
      <div className="theme-grid">
        {themeIds.map((id) => {
          const c = colors[id];
          const selected = id === theme;
          return (
            <button
              key={id}
              type="button"
              className={selected ? "theme-card selected" : "theme-card"}
              aria-pressed={selected}
              aria-label={`${themeNames[id]} theme${selected ? ", selected" : ""}`}
              onClick={() => onPick(id)}
            >
              <span
                className="theme-preview"
                style={{ background: c.bg }}
                aria-hidden="true"
              >
                <span className="theme-preview-rail" style={{ background: c.podium }} />
                <span className="theme-preview-main">
                  <span className="theme-preview-bubble" style={{ background: c.surface }} />
                  <span className="theme-preview-composer" style={{ background: c.surface }}>
                    <span className="theme-preview-send" style={{ background: c.accent }} />
                  </span>
                </span>
              </span>
              <span className="theme-card-labels">
                <span className="theme-card-name">{themeNames[id]}</span>
                <span className="theme-card-note">{themeNote(id, theme)}</span>
              </span>
            </button>
          );
        })}
      </div>
      <p className="settings-intro">
        Applies at once to chat, cards and the podium. Your choice is saved on this computer.
      </p>
      </div>
    </div>
  );
}
