import { useState } from "react";
import type { Brief } from "./reducer";

interface Props {
  brief: Brief;
  onSave: (brief: Brief) => void;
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
 * The short brief the user checks before any generation. Editing
 * here saves the persisted brief (validated in the core); "Make it"
 * is the explicit confirmation action — conversation alone never
 * starts a job.
 */
export default function BriefCard({ brief, onSave, onConfirm, onReference }: Props) {
  const [title, setTitle] = useState(brief.title);
  const [intendedUse, setIntendedUse] = useState(brief.intendedUse);
  const [style, setStyle] = useState(brief.style);
  const [materials, setMaterials] = useState(brief.materials.join(", "));
  const [mustHaves, setMustHaves] = useState(brief.mustHaves.join("\n"));
  const [preferences, setPreferences] = useState(brief.preferences.join("\n"));
  const [polygon, setPolygon] = useState(
    brief.polygonTarget === null ? "" : String(brief.polygonTarget),
  );

  const form = (): Brief => ({
    title: title.trim(),
    intendedUse: intendedUse.trim(),
    mustHaves: splitLines(mustHaves),
    preferences: splitLines(preferences),
    style: style.trim(),
    materials: splitCommas(materials),
    polygonTarget: polygon.trim() ? Number(polygon) : null,
  });

  return (
    <div className="brief-card" aria-label="Your brief">
      <span className="who">Your brief — check it before Molly makes anything</span>
      <label>
        Making
        <input value={title} onChange={(e) => setTitle(e.target.value)} aria-label="Making" />
      </label>
      <label>
        For
        <input
          value={intendedUse}
          onChange={(e) => setIntendedUse(e.target.value)}
          aria-label="Intended use"
        />
      </label>
      <label>
        Must have (one per line)
        <textarea
          value={mustHaves}
          onChange={(e) => setMustHaves(e.target.value)}
          rows={2}
          aria-label="Must haves"
        />
      </label>
      <label>
        Would like (one per line)
        <textarea
          value={preferences}
          onChange={(e) => setPreferences(e.target.value)}
          rows={2}
          aria-label="Preferences"
        />
      </label>
      <div className="brief-row">
        <label>
          Style
          <input value={style} onChange={(e) => setStyle(e.target.value)} aria-label="Style" />
        </label>
        <label>
          Materials (comma separated)
          <input
            value={materials}
            onChange={(e) => setMaterials(e.target.value)}
            aria-label="Materials"
          />
        </label>
        <label>
          About how many triangles
          <input
            value={polygon}
            onChange={(e) => setPolygon(e.target.value)}
            inputMode="numeric"
            aria-label="Polygon target"
          />
        </label>
      </div>
      <div className="brief-actions">
        <button type="button" onClick={() => onSave(form())}>
          Save brief
        </button>
        <button type="button" onClick={() => onReference(form())}>
          Create a reference picture first
        </button>
        <button type="button" className="primary" onClick={() => onConfirm(form())}>
          Make it
        </button>
      </div>
    </div>
  );
}
