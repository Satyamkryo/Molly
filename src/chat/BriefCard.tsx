import { useState } from "react";
import type { Brief } from "./reducer";

interface Props {
  brief: Brief;
  confirmed: boolean;
  confirmPending?: boolean;
  /** A reference picture is already being requested. */
  referencePending?: boolean;
  /** A picture is being drawn in this chat: a second one would only
   *  be a duplicate, so that button waits for it. */
  pictureRunning?: boolean;
  /** A model is already being made in this chat: a second "Make it"
   *  would only start a duplicate run, so the button is disabled. */
  jobRunning?: boolean;
  onSave: (brief: Brief) => Promise<void> | void;
  onConfirm: (brief: Brief) => void;
  onReference: (brief: Brief) => void;
}

function splitLines(text: string): string[] {
  return text
    .split("\n")
    .map((line) => line.trim())
    .filter(Boolean);
}

function splitCommas(text: string): string[] {
  return text
    .split(",")
    .map((part) => part.trim())
    .filter(Boolean);
}

/**
 * The short brief shown before any generation. Summary first
 * (For / Must have / Look / Preference, as designed), with Edit
 * opening the same fields the core validates. "Make it" is the
 * explicit confirmation action: ordinary chat never starts a job.
 */
export default function BriefCard({ brief, confirmed, confirmPending = false, referencePending = false, pictureRunning = false, jobRunning = false, onSave, onConfirm, onReference }: Props) {
  const [editing, setEditing] = useState(false);
  const [title, setTitle] = useState(brief.title);
  const [intendedUse, setIntendedUse] = useState(brief.intendedUse);
  const [style, setStyle] = useState(brief.style);
  const [materials, setMaterials] = useState(brief.materials.join(", "));
  const [mustHaves, setMustHaves] = useState(brief.mustHaves.join("\n"));
  const [preferences, setPreferences] = useState(brief.preferences.join("\n"));
  const [polygon, setPolygon] = useState(
    brief.polygonTarget === null ? "" : String(brief.polygonTarget),
  );
  const [saveError, setSaveError] = useState("");

  // Restores every field from the saved brief: Back discards
  // edits, and reopening Edit always shows the saved values.
  const resetFromBrief = () => {
    setTitle(brief.title);
    setIntendedUse(brief.intendedUse);
    setStyle(brief.style);
    setMaterials(brief.materials.join(", "));
    setMustHaves(brief.mustHaves.join("\n"));
    setPreferences(brief.preferences.join("\n"));
    setPolygon(brief.polygonTarget === null ? "" : String(brief.polygonTarget));
    setSaveError("");
  };

  const form = (): Brief => ({
    title: title.trim(),
    intendedUse: intendedUse.trim(),
    mustHaves: splitLines(mustHaves),
    preferences: splitLines(preferences),
    style: style.trim(),
    materials: splitCommas(materials),
    polygonTarget: polygon.trim() ? Number(polygon) : null,
  });

  if (!editing) {
    const styleText = brief.style.trim();
    const extraMaterials = brief.materials.filter(
      (m) => !styleText.toLowerCase().includes(m.trim().toLowerCase()),
    );
    const look = [styleText, extraMaterials.join(", ")]
      .filter(Boolean)
      .join(" · ");
    const rows: { label: string; value: string }[] = [];
    if (brief.title.trim()) rows.push({ label: "Making", value: brief.title });
    if (brief.intendedUse.trim()) rows.push({ label: "For", value: brief.intendedUse });
    if (brief.mustHaves.length > 0)
      rows.push({ label: "Must have", value: brief.mustHaves.join(", ") });
    if (look) rows.push({ label: "Look", value: look });
    if (brief.preferences.length > 0)
      rows.push({ label: "Preference", value: brief.preferences.join(", ") });
    if (brief.polygonTarget !== null)
      rows.push({ label: "Size", value: `About ${brief.polygonTarget.toLocaleString()} triangles` });
    return (
      <div className="brief-card" aria-label="Your brief">
        <div className="brief-head">
          <span className="brief-title">Brief</span>
          {confirmed ? <span className="badge badge-success">Confirmed</span> : null}
        </div>
        {rows.length > 0 ? (
          <div className="brief-grid">
            {rows.map((row) => (
              <div key={row.label} className="brief-cell">
                <span className="brief-cell-label">{row.label} ·</span> {row.value}
              </div>
            ))}
          </div>
        ) : (
          <p className="brief-cell">Tell Molly a little more and she will fill this in.</p>
        )}
        <div className="brief-actions">
          {/* Confirming runs a capability check and the Creator
              prompt before the job card appears; the button says
              so instead of just going quiet. */}
          <button
            type="button"
            className="btn btn-primary"
            disabled={confirmPending || referencePending || jobRunning}
            onClick={() => onConfirm(brief)}
          >
            {confirmPending ? "Starting…" : jobRunning ? "Making…" : "Make it"}
          </button>
          <button
            type="button"
            className="btn"
            disabled={confirmPending || referencePending || pictureRunning}
            onClick={() => onReference(brief)}
          >
            {referencePending || pictureRunning ? "Creating picture…" : "Create a reference picture first"}
          </button>
          <button
            type="button"
            className="btn btn-ghost"
            disabled={confirmPending}
            onClick={() => {
              resetFromBrief();
              setEditing(true);
            }}
          >
            Edit brief
          </button>
        </div>
      </div>
    );
  }

  return (
    <div
      className="brief-card"
      aria-label="Edit your brief"
      onChangeCapture={() => setSaveError("")}
    >
      <div className="brief-head">
        <span className="brief-title">Your brief — check it before Molly makes anything</span>
      </div>
      <label className="brief-field">
        Making
        <input value={title} onChange={(e) => setTitle(e.target.value)} aria-label="Making" />
      </label>
      <label className="brief-field">
        For
        <input
          value={intendedUse}
          onChange={(e) => setIntendedUse(e.target.value)}
          aria-label="Intended use"
        />
      </label>
      <label className="brief-field">
        Must have (one per line)
        <textarea
          value={mustHaves}
          onChange={(e) => setMustHaves(e.target.value)}
          rows={2}
          aria-label="Must haves"
        />
      </label>
      <label className="brief-field">
        Would like (one per line)
        <textarea
          value={preferences}
          onChange={(e) => setPreferences(e.target.value)}
          rows={2}
          aria-label="Preferences"
        />
      </label>
      <div className="brief-row">
        <label className="brief-field">
          Style
          <input value={style} onChange={(e) => setStyle(e.target.value)} aria-label="Style" />
        </label>
        <label className="brief-field">
          Materials (comma separated)
          <input
            value={materials}
            onChange={(e) => setMaterials(e.target.value)}
            aria-label="Materials"
          />
        </label>
        <label className="brief-field">
          About how many triangles
          <input
            value={polygon}
            onChange={(e) => setPolygon(e.target.value)}
            inputMode="numeric"
            aria-label="Polygon target"
          />
        </label>
      </div>
      {saveError ? (
        <p className="reference-note reference-error" role="alert">
          {saveError}
        </p>
      ) : null}
      <div className="brief-actions">
        <button
          type="button"
          className="btn btn-primary"
          onClick={async () => {
            setSaveError("");
            try {
              await onSave(form());
              setEditing(false);
            } catch (error) {
              // Keep the fields open so the user can fix and retry;
              // the error clears on the next edit or save attempt.
              setSaveError(String(error));
            }
          }}
        >
          Save brief
        </button>
        <button
          type="button"
          className="btn"
          disabled={referencePending || pictureRunning || confirmPending}
          onClick={() => onReference(form())}
        >
          {referencePending || pictureRunning ? "Creating picture…" : "Create a reference picture first"}
        </button>
        <button
          type="button"
          className="btn btn-ghost"
          onClick={() => {
            resetFromBrief();
            setEditing(false);
          }}
        >
          Back
        </button>
      </div>
    </div>
  );
}
