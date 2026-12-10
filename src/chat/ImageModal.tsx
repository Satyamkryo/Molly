import { useEffect, useRef, useState } from "react";
import type { ImageCardData, Region } from "./reducer";

interface Props {
  card: ImageCardData;
  onClose: () => void;
  onComment: (region: Region, comment: string) => void;
  onApprove: (versionId: string) => void;
  onFetchData: (versionId: string) => Promise<string>;
}

/**
 * Larger view of a reference picture. Drag on the picture to mark
 * the region the comment is about (a rectangle is enough), type the
 * instruction, and send it to Molly — who hands the exact image
 * version, region and comment on without approving the result.
 */
export default function ImageModal({ card, onClose, onComment, onApprove, onFetchData }: Props) {
  const [region, setRegion] = useState<Region | null>(null);
  const [comment, setComment] = useState("");
  const [thumbs, setThumbs] = useState<Record<string, string>>({});
  const frameRef = useRef<HTMLDivElement | null>(null);
  const dragStart = useRef<{ x: number; y: number } | null>(null);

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

  const fractionFromEvent = (event: React.PointerEvent) => {
    const rect = frameRef.current?.getBoundingClientRect();
    if (!rect || rect.width === 0 || rect.height === 0) return null;
    return {
      x: Math.min(1, Math.max(0, (event.clientX - rect.left) / rect.width)),
      y: Math.min(1, Math.max(0, (event.clientY - rect.top) / rect.height)),
    };
  };

  const onPointerDown = (event: React.PointerEvent) => {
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
    if (!text || !card.versionId) return;
    onComment(region ?? { x: 0, y: 0, width: 1, height: 1 }, text);
    setComment("");
    setRegion(null);
  };

  const shownUrl = card.imageDataUrl ?? (card.versionId ? thumbs[card.versionId] : undefined);

  return (
    <div className="modal-overlay" role="dialog" aria-modal="true" aria-label="Reference picture">
      <div className="modal-panel">
        <div className="modal-head">
          <span className="who">Reference picture</span>
          <button type="button" onClick={onClose}>
            Close
          </button>
        </div>
        <div
          className="modal-frame"
          ref={frameRef}
          onPointerDown={onPointerDown}
          onPointerMove={onPointerMove}
          onPointerUp={onPointerUp}
        >
          {shownUrl ? (
            <img src={shownUrl} alt="Reference picture of your model" draggable={false} />
          ) : (
            <div className="silhouette silhouette-large" aria-hidden="true" />
          )}
          {region ? (
            <div
              className="region-box"
              style={{
                left: `${region.x * 100}%`,
                top: `${region.y * 100}%`,
                width: `${region.width * 100}%`,
                height: `${region.height * 100}%`,
              }}
            />
          ) : null}
        </div>
        <p className="subtitle">
          Drag on the picture to mark the area, then write what should change there.
        </p>
        {card.versions.length > 1 ? (
          <div className="thumb-row" aria-label="Earlier versions">
            {card.versions.map((versionId) => (
              <div key={versionId} className="thumb" aria-label={`Version ${versionId}`}>
                {thumbs[versionId] ? (
                  <img src={thumbs[versionId]} alt="" />
                ) : (
                  <span className="silhouette thumb-silhouette" />
                )}
                <span>{versionId === card.versionId ? "current" : "earlier"}</span>
              </div>
            ))}
          </div>
        ) : null}
        <label className="modal-comment">
          Comment
          <textarea
            value={comment}
            onChange={(e) => setComment(e.target.value)}
            placeholder="Change this buckle to brass; leave the strap brown."
            rows={3}
            aria-label="Comment on this picture"
          />
        </label>
        <div className="brief-actions">
          <button type="button" onClick={send} disabled={!comment.trim() || !card.versionId}>
            Send comment
          </button>
          <button
            type="button"
            className="primary"
            onClick={() => card.versionId && onApprove(card.versionId)}
            disabled={!card.versionId}
          >
            {card.approvedVersionId && card.approvedVersionId === card.versionId
              ? "Approved picture"
              : "Approve this picture"}
          </button>
        </div>
      </div>
    </div>
  );
}
