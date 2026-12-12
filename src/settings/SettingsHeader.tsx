interface Props {
  active: "models" | "appearance";
  onModels: () => void;
  onAppearance: () => void;
}

/** The Models / Appearance switch shown at the top-right of both
 * Settings screens. Switching sections replaces this header (each
 * screen renders its own), so after a switch focus is moved to
 * the replacement header's selected-tab button instead of being
 * dropped on a removed element. */
export default function SettingsHeader({ active, onModels, onAppearance }: Props) {
  const switchTo = (tab: "models" | "appearance", call: () => void) => {
    call();
    requestAnimationFrame(() => {
      document
        .querySelector<HTMLButtonElement>(`[data-settings-tab="${tab}"]`)
        ?.focus();
    });
  };
  return (
    <div className="pill-tabs settings-tabs" aria-label="Settings sections">
      <button
        type="button"
        className={active === "models" ? "pill-tab active" : "pill-tab"}
        aria-pressed={active === "models"}
        data-settings-tab="models"
        onClick={() => switchTo("models", onModels)}
      >
        Models
      </button>
      <button
        type="button"
        className={active === "appearance" ? "pill-tab active" : "pill-tab"}
        aria-pressed={active === "appearance"}
        data-settings-tab="appearance"
        onClick={() => switchTo("appearance", onAppearance)}
      >
        Appearance
      </button>
    </div>
  );
}
