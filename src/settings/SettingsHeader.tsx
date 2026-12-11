interface Props {
  active: "models" | "appearance";
  onModels: () => void;
  onAppearance: () => void;
}

/** The Models / Appearance switch shown at the top-right of both
 * Settings screens. */
export default function SettingsHeader({ active, onModels, onAppearance }: Props) {
  return (
    <div className="pill-tabs settings-tabs" aria-label="Settings sections">
      <button
        type="button"
        className={active === "models" ? "pill-tab active" : "pill-tab"}
        aria-pressed={active === "models"}
        onClick={onModels}
      >
        Models
      </button>
      <button
        type="button"
        className={active === "appearance" ? "pill-tab active" : "pill-tab"}
        aria-pressed={active === "appearance"}
        onClick={onAppearance}
      >
        Appearance
      </button>
    </div>
  );
}
