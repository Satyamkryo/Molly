import { useEffect, useRef, useState } from "react";
import type { ImageCardData, Region } from "./reducer";
import { containRect, fractionFromPoint, type RectSize } from "./imageRect";
import { MarkIcon, XIcon } from "../ui/icons";

interface Props {
  card: ImageCardData;
  onClose: () => void;
  onComment: (region: Region, comment: string, versionId: string) => void;
  onApprove: (versionId: string) => void;
  onFetchData: (versionId: string) => Promise<string>;
}

/**
 * Reference picture, enlarged (design ImageModal): the picture on
 * the left over the dark stage, the comment panel on the right.
 * Drag on the picture to mark the area; "Make a new version" hands the
 * exact version, region and comment on without approving the
 * result. Esc closes. Earlier versions stay reachable at the top.
 */
export default function ImageModal({ card, onClose, onComment, onApprove, onFetchData }: Props) {
  const [region, setRegion] = useState<Region | null>(null);
  const [comment, setComment] = useState("");
  const [marking, setMarking] = useState(true);
  const [viewingId, setViewingId] = useState<string | null>(card.versionId);
  const [loadedUrl, setLoadedUrl] = useState<string | null>(null);
  const [thumbs, setThumbs] = useState<Record<string, string>>({});
  const [frameSize, setFrameSize] = useState<RectSize>({ width: 0, height: 0 });
  const [imgNatural, setImgNatural] = useState<RectSize>({ width: 0, height: 0 });
  const frameRef = useRef<HTMLDivElement | null>(null);
  const imgRef = useRef<HTMLImageElement | null>(null);
  const dragStart = useRef<{ x: number; y: number } | null>(null);
  const closeRef = useRef<HTMLButtonElement | null>(null);

  useEffect(() => {
    closeRef.current?.focus();
  }, []);

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  // A delivered version arriving while nothing is being viewed
  // (viewingId null) becomes the viewed version; an explicit
  // historical selection is preserved.
  useEffect(() => {
    if (viewingId === null && card.versionId) {
      setViewingId(card.versionId);
    }
  }, [viewingId, card.versionId]);

  useEffect(() => {
    let cancelled = false;
    for (const versionId of card.versions) {
      void onFetchData(versionId)
        .then((url) => {
          if (!cancelled) setThumbs((prev) => ({ ...prev, [versionId]: url }));
        })
        .catch(() => {});
    }
    return () => {
      cancelled = true;
    };
    // Fetch once per version set; the card identity is stable here.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [card.versions.join(",")]);

  // Which version's bytes are actually on screen: a fetched thumb
  // for the viewed version, or the card's pixels only when they
  // belong to that same (current) version. Anything else is still
  // loading (or failed to load) and must not be acted on.
  const displayedVersionId = !viewingId
    ? null
    : thumbs[viewingId]
      ? viewingId
      : viewingId === card.versionId && card.imageDataUrl
        ? viewingId
        : null;
  const candidateUrl = displayedVersionId
    ? (thumbs[viewingId as string] ?? card.imageDataUrl ?? undefined)
    : undefined;
  const shownUrl = candidateUrl;

  // Readiness tracks the actual <img> load for the selected URL:
  // reset whenever the URL changes (or a load fails), set only by
  // that URL's onLoad. Marking/commenting/approval stay disabled
  // until then.
  useEffect(() => {
    setLoadedUrl(null);
  }, [shownUrl]);
  const pixelsLoaded = displayedVersionId !== null && shownUrl !== undefined && loadedUrl === shownUrl;

  // Track the frame size so the selection overlay can be placed
  // over the visible (letterbox-excluded) picture rectangle.
  useEffect(() => {
    const frame = frameRef.current;
    if (!frame) return;
    const measure = () => {
      const rect = frame.getBoundingClientRect();
      setFrameSize({ width: rect.width, height: rect.height });
    };
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(frame);
    return () => observer.disconnect();
  }, []);

  // Visible picture rect in client coordinates: the `contain`
  // rectangle of the loaded image inside the frame. Falls back to
  // the whole frame until the image reports its natural size.
  const visibleRect = (): { x: number; y: number; width: number; height: number } | null => {
    const rect = frameRef.current?.getBoundingClientRect();
    if (!rect || rect.width === 0 || rect.height === 0) return null;
    const img = imgRef.current;
    const natural =
      img && img.naturalWidth > 0
        ? { width: img.naturalWidth, height: img.naturalHeight }
        : imgNatural;
    const placed = containRect({ width: rect.width, height: rect.height }, natural);
    return {
      x: rect.left + placed.x,
      y: rect.top + placed.y,
      width: placed.width,
      height: placed.height,
    };
  };

  const fractionFromEvent = (event: React.PointerEvent) => {
    const rect = visibleRect();
    if (!rect) return null;
    return fractionFromPoint(event.clientX, event.clientY, rect.x, rect.y, rect);
  };

  const onPointerDown = (event: React.PointerEvent) => {
    if (!marking || !pixelsLoaded) return;
    const point = fractionFromEvent(event);
    if (!point) return;
    dragStart.current = point;
    setRegion({ x: point.x, y: point.y, width: 0, height: 0 });
    (event.target as HTMLElement).setPointerCapture?.(event.pointerId);
  };

  const onPointerMove = (event: React.PointerEvent) => {
    if (!dragStart.current) return;
    const point = fractionFromEvent(event);
    if (!point) return;
    const start = dragStart.current;
    setRegion({
      x: Math.min(start.x, point.x),
      y: Math.min(start.y, point.y),
      width: Math.abs(point.x - start.x),
      height: Math.abs(point.y - start.y),
    });
  };

  const onPointerUp = () => {
    dragStart.current = null;
    if (region && (region.width < 0.01 || region.height < 0.01)) {
      setRegion(null);
    }
  };

  const send = () => {
    const text = comment.trim();
    if (!text || !viewingId || !pixelsLoaded) return;
    onComment(region ?? { x: 0, y: 0, width: 1, height: 1 }, text, viewingId);
    setComment("");
    setRegion(null);
    onClose();
  };

  const viewingIndex = viewingId ? card.versions.indexOf(viewingId) + 1 : 0;
  // Overlay placement over the visible picture rectangle (frame
  // pixels), so the box aligns with the picture, not the letterbox.
  const placed = containRect(frameSize, imgNatural);
  const approved = viewingId !== null && card.approvedVersionId === viewingId;

  return (
    <div className="modal-overlay" role="dialog" aria-modal="true" aria-label="Reference picture">
      <div className="modal-panel">
        <div className="modal-left">
          <div className="modal-left-head">
            <div className="modal-left-title">
              <span className="modal-title">Reference image</span>
              {card.versions.length > 0 ? (
                <span className="badge">
                  Version {viewingIndex} of {card.versions.length}
                </span>
              ) : null}
            </div>
            <div className="modal-left-actions">
              <button
                type="button"
                className={marking ? "btn btn-primary modal-mark-btn" : "btn modal-mark-btn"}
                aria-pressed={marking}
                disabled={!pixelsLoaded}
                onClick={() => setMarking((v) => !v)}
              >
                <MarkIcon size={16} />
                Mark area
              </button>
              {card.versions
                .filter((id) => id !== viewingId)
                .map((id) => (
                  <button
                    key={id}
                    type="button"
                    className="btn modal-version-btn"
                    aria-label={`View version ${card.versions.indexOf(id) + 1}`}
                    onClick={() => {
                      // Readiness and dimensions are tied to the
                      // actual image URL (see the `shownUrl` effect
                      // below): switching versions with an unchanged
                      // URL keeps them, so the same picture does not
                      // get stuck not-ready when no reload fires.
                      // A different URL resets via that effect and
                      // its own onLoad.
                      setViewingId(id);
                      setRegion(null);
                    }}
                  >
                    Version {card.versions.indexOf(id) + 1}
                  </button>
                ))}
            </div>
          </div>
          <div className="modal-frame-wrap">
            <div
              className="modal-frame"
              ref={frameRef}
              onPointerDown={onPointerDown}
              onPointerMove={onPointerMove}
              onPointerUp={onPointerUp}
              role={marking ? "application" : undefined}
              aria-label={
                marking
                  ? "Reference picture. Drag to mark the area you want changed."
                  : "Reference picture"
              }
            >
              {shownUrl ? (
                <img
                  ref={imgRef}
                  src={shownUrl}
                  alt="Reference picture of your model"
                  draggable={false}
                  onLoad={(e) => {
                    setImgNatural({
                      width: e.currentTarget.naturalWidth,
                      height: e.currentTarget.naturalHeight,
                    });
                    setLoadedUrl(shownUrl ?? null);
                  }}
                  onError={() => setLoadedUrl(null)}
                />
              ) : (
                <span className="silhouette modal-silhouette" aria-hidden="true" />
              )}
              {region ? (
                <span
                  className="region-box"
                  style={
                    imgNatural.width > 0 && frameSize.width > 0
                      ? {
                          left: `${placed.x + region.x * placed.width}px`,
                          top: `${placed.y + region.y * placed.height}px`,
                          width: `${region.width * placed.width}px`,
                          height: `${region.height * placed.height}px`,
                        }
                      : {
                          left: `${region.x * 100}%`,
                          top: `${region.y * 100}%`,
                          width: `${region.width * 100}%`,
                          height: `${region.height * 100}%`,
                        }
                  }
                >
                  <span className="region-badge" aria-hidden="true">
                    1
                  </span>
                </span>
              ) : null}
            </div>
          </div>
          <p className="modal-hint">Drag on the image to mark the part you want changed.</p>
        </div>
        <div className="modal-right">
          <div className="modal-right-head">
            <span className="modal-comment-title">Comment</span>
            <button
              ref={closeRef}
              type="button"
              className="icon-btn modal-close"
              onClick={onClose}
              aria-label="Close"
            >
              <XIcon size={20} />
            </button>
          </div>
          <div className="modal-marked">
            <span className="marked-badge" aria-hidden="true">
              1
            </span>
            <span>
              {region
                ? "Marked area selected on the picture"
                : "No area marked — your comment applies to the whole picture"}
            </span>
          </div>
          <label className="modal-field" htmlFor="image-comment">
            What should change in this picture?
          </label>
          <textarea
            id="image-comment"
            className="modal-textarea"
            value={comment}
            disabled={!pixelsLoaded}
            onChange={(e) => setComment(e.target.value)}
            placeholder="Say what should change in this picture."
            rows={4}
            aria-label="What should change in this picture?"
          />
          <p className="modal-info">
            This asks for a new version based on your note. Some picture services edit this
            picture itself (with a marked area, only that part changes); others draw a fresh
            picture from its description and your note, so other details may change. This
            version stays available either way. For a different picture, close this and use
            "Create a reference picture first" on the brief instead.
          </p>
          <div className="modal-spacer" />
          <button
            type="button"
            className="btn btn-primary modal-send"
            onClick={send}
            disabled={!comment.trim() || !viewingId || !pixelsLoaded}
          >
            Make a new version
          </button>
          <button
            type="button"
            className="btn modal-approve"
            disabled={!viewingId || !pixelsLoaded || approved}
            onClick={() => viewingId && pixelsLoaded && onApprove(viewingId)}
          >
            {approved ? "Approved picture" : "Approve this picture"}
          </button>
          <button type="button" className="btn btn-ghost modal-cancel" onClick={onClose}>
            Cancel
          </button>
        </div>
      </div>
    </div>
  );
}
