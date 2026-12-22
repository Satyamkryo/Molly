import {
  Component,
  memo,
  useEffect,
  useState,
  type KeyboardEvent,
  type ReactNode,
} from "react";
import Viewer, { type ViewRequest } from "../viewer/Viewer";
import { keyboardViewCommand, type ViewCommand } from "./camera";
import {
  traitSummary,
  type AssetBundleView,
  type AssetVersionView,
  type ExportOutcomeView,
} from "./types";
import { ChevronDownIcon, CompressIcon, CubeIcon, ExpandIcon } from "../ui/icons";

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
  full: boolean;
  showHud: boolean;
  exportOutcome: ExportOutcomeView | null;
  onSelectVersion: (version: AssetVersionView) => void;
  onToggleFull: () => void;
  onExportSelected: () => void;
  onExportOriginal: () => void;
  onShowInFolder: () => void;
  onDismissExport: () => void;
  onTriangles: (n: number) => void;
  onFps: (n: number) => void;
}

/** A GLB that fails to load must not blank the whole app: the
 * podium shows a plain message and keeps its other controls. */
class ViewerBoundary extends Component<
  { resetKey: string; children: ReactNode; onFailed?: () => void },
  { failed: boolean }
> {
  state = { failed: false };
  static getDerivedStateFromError() {
    return { failed: true };
  }
  componentDidCatch() {
    // The parent stops its "opening" indicator: the model could not
    // be shown, and the message below says so instead.
    this.props.onFailed?.();
  }
  componentDidUpdate(prev: { resetKey: string }) {
    if (prev.resetKey !== this.props.resetKey && this.state.failed) {
      this.setState({ failed: false });
    }
  }
  render() {
    if (this.state.failed) {
      return (
        <div className="podium-empty">
          <div className="podium-empty-card">
            <p className="podium-empty-title">This model couldn’t be shown here</p>
            <p className="podium-empty-text">
              It is saved safely. Pick another version above, or export it below.
            </p>
          </div>
        </div>
      );
    }
    return this.props.children;
  }
}

/**
 * The podium (design Podium screen): the viewport fills the panel,
 * the asset name floats top-left, the version selector and full-view
 * toggle float top-right, and Export GLB floats
 * centred at the bottom. The design also shows rig and mesh
 * cleanup actions; those belong to later specs and are not built
 * here — the export row's layout leaves room for them.
 */
/** The podium panel. Memoized with stable handlers from the caller:
 *  streaming chat text must not re-render the three.js canvas. */
function Podium(props: PodiumProps) {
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
    full,
    showHud,
    exportOutcome,
    onSelectVersion,
    onToggleFull,
    onExportSelected,
    onExportOriginal,
    onShowInFolder,
    onDismissExport,
    onTriangles,
    onFps,
  } = props;

  const [menuOpen, setMenuOpen] = useState(false);
  const [fitNonce, setFitNonce] = useState(0);
  const [viewRequest, setViewRequest] = useState<ViewRequest | null>(null);
  const [command, setCommand] = useState<{ command: ViewCommand; nonce: number } | null>(null);
  // While a newly selected GLB is being read and parsed the stage
  // would otherwise just be empty: say the model is opening until
  // the viewer has measured it (or reports it cannot be shown).
  const [readyUrl, setReadyUrl] = useState<string | null>(null);
  const [failedUrl, setFailedUrl] = useState<string | null>(null);
  useEffect(() => {
    setReadyUrl(null);
    setFailedUrl(null);
  }, [viewerUrl]);
  const modelOpening =
    viewerUrl !== null && readyUrl !== viewerUrl && failedUrl !== viewerUrl;
  const handleTriangles = (n: number) => {
    setReadyUrl(viewerUrl);
    onTriangles(n);
  };

  const resetView = () => {
    setViewRequest(null);
    setFitNonce((n) => n + 1);
  };
  // Keyboard equivalents of the pointer gestures, while the 3D view
  // has focus (see `keyboardViewCommand`).
  const onViewerKey = (event: KeyboardEvent<HTMLDivElement>) => {
    if (!viewerUrl || event.altKey || event.ctrlKey || event.metaKey) return;
    const next = keyboardViewCommand(event.key, event.shiftKey);
    if (!next) return;
    event.preventDefault();
    if (next.kind === "reset") {
      resetView();
    } else if (next.kind === "view") {
      const view = next.view;
      setViewRequest((prev) => ({ view, nonce: (prev?.nonce ?? 0) + 1 }));
    } else {
      setCommand((prev) => ({ command: next, nonce: (prev?.nonce ?? 0) + 1 }));
    }
  };

  const selectedBundle =
    bundles.find((b) => b.asset.id === selectedVersion?.assetId) ?? null;
  const assetName = selectedBundle?.asset.name ?? null;
  // Only delivered versions are offered: rejected attempts and
  // candidates of runs that never delivered them stay hidden. If
  // nothing was ever delivered, the versions still show (a legacy
  // store with no delivery markers).
  const versions = selectedBundle
    ? (() => {
        const all = [...selectedBundle.versions].sort(
          (a, b) => a.versionNumber - b.versionNumber,
        );
        const delivered = all.filter((v) => v.delivered !== false);
        return delivered.length > 0 ? delivered : all;
      })()
    : [];
  const isOriginal =
    selectedVersion !== null &&
    versions.length > 0 &&
    selectedVersion.id === versions[0].id;

  return (
    <aside className={full ? "podium podium-full" : "podium"} aria-label="Podium">
      <div className="podium-stage">
        <ViewerBoundary
          resetKey={viewerUrl ?? ""}
          onFailed={() => setFailedUrl(viewerUrl)}
        >
          <div
            className="viewer-host"
            tabIndex={viewerUrl ? 0 : -1}
            role="group"
            aria-label="3D view"
            aria-describedby={viewerUrl ? "podium-view-keys" : undefined}
            onKeyDown={onViewerKey}
          >
            <span id="podium-view-keys" className="sr-only">
              Arrow keys turn the model. Shift and arrow keys move the view. Plus and minus
              zoom. F, B, L, R and T show the front, back, left, right and top. Home resets
              the view.
            </span>
            <Viewer
              url={viewerUrl}
              active
              fpsCap={fpsCap}
              viewRequest={viewRequest}
              fitNonce={fitNonce}
              command={command}
              onTriangles={handleTriangles}
              onFps={onFps}
            />
          </div>
        </ViewerBoundary>
        {modelOpening ? (
          <div className="podium-empty">
            <div className="podium-empty-card">
              <span className="thinking-mark" aria-hidden="true">
                <span className="thinking-dot" />
                <span className="thinking-dot" />
                <span className="thinking-dot" />
              </span>
              <p className="podium-empty-title" role="status">
                Opening your model…
              </p>
              <p className="podium-empty-text">
                A large model can take a moment to appear.
              </p>
            </div>
          </div>
        ) : null}
        {!viewerUrl ? (
          <div className="podium-empty">
            <div className="podium-empty-card">
              <span className="podium-empty-icon" aria-hidden="true">
                <CubeIcon size={48} />
              </span>
              <p className="podium-empty-title">Your finished asset will appear here</p>
              <p className="podium-empty-text">
                You can turn it around, zoom in, and download it once it is ready.
              </p>
            </div>
          </div>
        ) : null}

        <div className="podium-topbar">
          <div className="podium-title">
            {assetName ? (
              <>
                <span className="podium-name">{assetName}</span>
                {selectedVersion ? (
                  <span className="podium-meta mono">
                    Version {selectedVersion.versionNumber} ·{" "}
                    {selectedVersion.traits.triangleCount.toLocaleString()} triangles ·{" "}
                    {traitSummary(selectedVersion.traits)}
                  </span>
                ) : null}
              </>
            ) : (
              <span className="podium-name-pill">No asset yet</span>
            )}
          </div>
          <div className="podium-top-actions">
            {versions.length > 0 ? (
              <div className="version-picker">
                <button
                  type="button"
                  className="podium-float-btn podium-version-btn"
                  aria-haspopup="listbox"
                  aria-expanded={menuOpen}
                  aria-label={`Choose version, Version ${selectedVersion?.versionNumber ?? "—"} selected`}
                  onClick={() => setMenuOpen((v) => !v)}
                >
                  Version {selectedVersion?.versionNumber ?? "—"}
                  <ChevronDownIcon size={16} />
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
                          <span className="version-menu-meta mono">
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
              className="podium-float-btn"
              aria-label={full ? "Leave full view" : "Open podium in full view"}
              aria-pressed={full}
              onClick={onToggleFull}
            >
              {full ? <CompressIcon size={16} /> : <ExpandIcon size={16} />}
            </button>
          </div>
        </div>

        <div className="podium-controls">
          {exportOutcome ? (
            <div className="export-confirmation" role="status">
              <span>
                Saved as <strong>{exportOutcome.fileName}</strong> in your export folder.
              </span>
              <button type="button" className="btn" onClick={onShowInFolder}>
                Show in folder
              </button>
              <button type="button" className="btn btn-ghost" onClick={onDismissExport}>
                Done
              </button>
            </div>
          ) : null}
          {viewerUrl ? (
            <div className="podium-row podium-views">
              {/* No preset-view buttons: drag orbits all the way round,
                  Ctrl+drag (or right-drag) moves the view, and the
                  wheel zooms towards the pointer. One button brings
                  the whole model back into frame after moving away. */}
              <span className="podium-hint">
                Drag to turn · Ctrl+drag to move · Scroll to zoom
              </span>
              <button type="button" className="btn" onClick={resetView}>
                Reset view
              </button>
            </div>
          ) : null}
          {selectedVersion ? (
            <div className="podium-row podium-export-row">
              <button
                type="button"
                className="btn btn-primary podium-export"
                onClick={onExportSelected}
                disabled={busy}
              >
                Export GLB
              </button>
              {!isOriginal ? (
                <button
                  type="button"
                  className="btn podium-original"
                  onClick={onExportOriginal}
                  disabled={busy}
                  title="Download the untouched first version, exactly as it was generated"
                >
                  Download the exact original
                </button>
              ) : null}
              {/* Room is left in this row for the later rig and
                  mesh-cleanup actions; they are not built yet. */}
            </div>
          ) : null}
        </div>

        {showHud ? (
          <div className="hud mono" aria-hidden="true">
            <span>{triangles !== null ? `${triangles.toLocaleString()} triangles` : "0 triangles"}</span>
            <span>{fps !== null ? `${fps} fps` : "-- fps"}</span>
            {generationRunning ? <span>preview capped at 30 fps</span> : null}
          </div>
        ) : null}
      </div>
    </aside>
  );
}

export default memo(Podium);
