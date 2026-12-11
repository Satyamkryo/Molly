import { useState } from "react";
import Viewer, { type ViewRequest } from "../viewer/Viewer";
import type { PresetView } from "./camera";
import {
  traitSummary,
  type AssetBundleView,
  type AssetVersionView,
  type ExportDirView,
  type ExportOutcomeView,
} from "./types";

interface PodiumProps {
  bundles: AssetBundleView[];
  selectedVersion: AssetVersionView | null;
  selectedVersionId: string | null;
  viewerUrl: string | null;
  triangles: number | null;
  fps: number | null;
  generationRunning: boolean;
  fpsCap: number;
  busy: boolean;
  exportOutcome: ExportOutcomeView | null;
  exportDir: ExportDirView | null;
  onSelectVersion: (version: AssetVersionView) => void;
  onCollapse: () => void;
  onExportSelected: () => void;
  onExportOriginal: () => void;
  onShowInFolder: () => void;
  onDismissExport: () => void;
  onSaveExportDir: (path: string) => void;
  onTriangles: (n: number) => void;
  onFps: (n: number) => void;
}

const VIEW_BUTTONS: { view: PresetView; label: string }[] = [
  { view: "iso", label: "Iso" },
  { view: "front", label: "Front" },
  { view: "right", label: "Right" },
  { view: "top", label: "Top" },
];

/**
 * The podium: right-hand viewer panel (Milestone 5). Layout
 * follows design/ui's podium screen — asset name top-left over
 * the stage, a version selector top-right, collapse beside it,
 * and the export action centred along the bottom. The reference
 * also shows rig/cleanup actions; those belong to later specs
 * and are deliberately not built here.
 */
export default function Podium(props: PodiumProps) {
  const {
    bundles,
    selectedVersion,
    selectedVersionId,
    viewerUrl,
    triangles,
    fps,
    generationRunning,
    fpsCap,
    busy,
    exportOutcome,
    exportDir,
    onSelectVersion,
    onCollapse,
    onExportSelected,
    onExportOriginal,
    onShowInFolder,
    onDismissExport,
    onSaveExportDir,
    onTriangles,
    onFps,
  } = props;

  const [menuOpen, setMenuOpen] = useState(false);
  const [viewRequest, setViewRequest] = useState<ViewRequest | null>(null);
  const [fitNonce, setFitNonce] = useState(0);
  const [dirInput, setDirInput] = useState<string | null>(null);

  const selectedBundle =
    bundles.find((b) => b.asset.id === selectedVersion?.assetId) ?? null;
  const assetName = selectedBundle?.asset.name ?? "Podium";
  const versions = selectedBundle
    ? [...selectedBundle.versions].sort((a, b) => a.versionNumber - b.versionNumber)
    : [];
  const isOriginal =
    selectedVersion !== null &&
    versions.length > 0 &&
    selectedVersion.id === versions[0].id;

  const snapTo = (view: PresetView) =>
    setViewRequest((prev) => ({ view, nonce: (prev?.nonce ?? 0) + 1 }));

  return (
    <aside className="podium" aria-label="Podium">
      <div className="podium-head">
        <div className="podium-title">
          <span className="podium-name">{assetName}</span>
          {selectedVersion ? (
            <span className="podium-meta">
              Version {selectedVersion.versionNumber} ·{" "}
              {selectedVersion.traits.triangleCount.toLocaleString()} triangles ·{" "}
              {traitSummary(selectedVersion.traits)}
            </span>
          ) : null}
        </div>
        <div className="podium-head-actions">
          {versions.length > 0 ? (
            <div className="version-picker">
              <button
                type="button"
                className="podium-pill"
                aria-haspopup="listbox"
                aria-expanded={menuOpen}
                aria-label={`Choose version, Version ${selectedVersion?.versionNumber ?? "—"} selected`}
                onClick={() => setMenuOpen((v) => !v)}
              >
                Version {selectedVersion?.versionNumber ?? "—"} ▾
              </button>
              {menuOpen ? (
                <div className="version-menu" role="listbox" aria-label="Versions">
                  {versions.map((version) => {
                    const selected = version.id === selectedVersionId;
                    return (
                      <button
                        key={version.id}
                        type="button"
                        role="option"
                        aria-selected={selected}
                        className={selected ? "selected" : undefined}
                        onClick={() => {
                          setMenuOpen(false);
                          onSelectVersion(version);
                        }}
                      >
                        Version {version.versionNumber}
                        <span className="version-menu-meta">
                          {version.traits.triangleCount.toLocaleString()} triangles
                          {selected ? " · selected" : ""}
                        </span>
                      </button>
                    );
                  })}
                </div>
              ) : null}
            </div>
          ) : null}
          <button
            type="button"
            className="podium-pill"
            aria-label="Collapse podium"
            onClick={onCollapse}
          >
            Collapse
          </button>
        </div>
      </div>

      <div className="viewer-wrap">
        <Viewer
          url={viewerUrl}
          active
          fpsCap={fpsCap}
          viewRequest={viewRequest}
          fitNonce={fitNonce}
          onTriangles={onTriangles}
          onFps={onFps}
        />
        <div className="hud" aria-hidden="true">
          <div>
            {triangles !== null
              ? `${triangles.toLocaleString()} triangles`
              : "0 triangles"}
            {generationRunning ? " · preview capped at 30 fps" : ""}
          </div>
          <div>{fps !== null ? `${fps} fps` : "-- fps"}</div>
        </div>
        {!viewerUrl ? (
          <div className="notice">
            Your finished model will appear here. Drag to look around it from
            every side, and click an axis of the corner gizmo to snap to that
            view.
          </div>
        ) : null}

        <div className="podium-controls">
          {exportOutcome ? (
            <div className="export-confirmation" role="status">
              <span>
                Saved as <strong>{exportOutcome.fileName}</strong> in your
                export folder.
              </span>
              <button type="button" onClick={onShowInFolder}>
                Show in folder
              </button>
              <button type="button" onClick={onDismissExport}>
                Done
              </button>
            </div>
          ) : null}
          <div className="podium-row" aria-label="Preset views">
            {VIEW_BUTTONS.map(({ view, label }) => (
              <button
                key={view}
                type="button"
                onClick={() => snapTo(view)}
                disabled={!viewerUrl}
              >
                {label}
              </button>
            ))}
            <button
              type="button"
              onClick={() => setFitNonce((n) => n + 1)}
              disabled={!viewerUrl}
            >
              Fit to model
            </button>
          </div>
          <div className="podium-row">
            <button
              type="button"
              className="primary podium-export"
              onClick={onExportSelected}
              disabled={busy || !selectedVersion}
            >
              Export GLB
            </button>
            <button
              type="button"
              onClick={onExportOriginal}
              disabled={busy || !selectedVersion || isOriginal}
              title={
                isOriginal
                  ? "You are already viewing the exact original"
                  : "Download the untouched first version, exactly as it was generated"
              }
            >
              Download the exact original
            </button>
          </div>
        </div>
      </div>

      <div className="podium-footer">
        <label htmlFor="export-dir">Export folder</label>
        <input
          id="export-dir"
          value={dirInput ?? exportDir?.path ?? ""}
          placeholder={dirInput === null ? "Downloads (system folder)" : ""}
          onChange={(event) => setDirInput(event.target.value)}
          aria-label="Export folder"
        />
        <button
          type="button"
          onClick={() => {
            onSaveExportDir(dirInput ?? exportDir?.path ?? "");
            setDirInput(null);
          }}
        >
          Save
        </button>
        {exportDir && !exportDir.isCustom ? (
          <span className="podium-meta">Downloads folder</span>
        ) : null}
      </div>
    </aside>
  );
}
