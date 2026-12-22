import { memo, useState } from "react";
import type { ImageCardData } from "./reducer";

interface Props {
  card: ImageCardData;
  onOpen: (cardId: string) => void;
  onApprove: (versionId: string) => void;
  /** Whether the active 3D connection actually uses an approved
   *  picture (a text-only service cannot). */
  referencePictureUsed?: boolean;
  /** Stops the picture (or the change) being made on this card. */
  onCancel?: (cardId: string) => Promise<void> | void;
  /** Starts a fresh picture after one failed or was cancelled. */
  onRetry?: () => void;
  retryPending?: boolean;
}

/**
 * One reference-image card in the conversation (design-system
 * ImageCard). It appears the moment the picture starts, with a
 * pulsing silhouette and the real stage; delivery moves this same
 * card to the latest point and reveals the picture. Clicking the
 * picture or Comment opens the large view, where a region can be
 * marked and a revision requested; Approve is the separate,
 * explicit user action. Memoized: a streaming reply re-renders only
 * the growing bubble, not every picture already in the transcript.
 */
function ImageCard({
  card,
  onOpen,
  onApprove,
  referencePictureUsed = true,
  onCancel,
  onRetry,
  retryPending = false,
}: Props) {
  const [cancelling, setCancelling] = useState(false);
  const cancel = async () => {
    if (!onCancel || cancelling) return;
    setCancelling(true);
    try {
      await onCancel(card.cardId);
    } finally {
      setCancelling(false);
    }
  };
  const approved = card.approvedVersionId !== null && card.approvedVersionId === card.versionId;
  const versionIndex = card.versionId ? card.versions.indexOf(card.versionId) + 1 : 0;
  const stageSentence = /[.!?]$/.test(card.stage) ? card.stage : `${card.stage}.`;

  return (
    <div className="reference-card" aria-label="Reference image">
      <button
        type="button"
        className="reference-thumb"
        onClick={() => onOpen(card.cardId)}
        // A cancelled first picture has nothing to open.
        disabled={card.state === "cancelled"}
        aria-label={thumbLabel(card)}
      >
        {/* A failed revision keeps showing the earlier picture it
            would have replaced; that version is still there. */}
        {card.state !== "creating" && card.imageDataUrl ? (
          <img src={card.imageDataUrl} alt="Reference picture of your model" />
        ) : (
          <span
            className={card.state === "creating" ? "silhouette reference-silhouette" : "silhouette reference-silhouette silhouette-static"}
            aria-hidden="true"
          >
            {card.percent !== null ? `${card.percent}%` : ""}
          </span>
        )}
      </button>
      <div className="reference-body">
        <div className="reference-head">
          <span className="reference-title">Reference image</span>
          {card.state === "ready" && versionIndex > 0 ? (
            <span className="badge badge-success">
              Version {versionIndex}
              {approved ? " · Approved" : ""}
            </span>
          ) : null}
        </div>
        {/* One status region stays mounted across stage and
            failure updates, politely announcing changes while
            focus remains on the composer. */}
        <p
          className={
            card.state === "failed"
              ? "reference-note reference-error"
              : "reference-note"
          }
          role="status"
          aria-live="polite"
        >
          {card.state === "failed"
            ? (card.error ?? "That picture could not be made.")
            : card.state === "cancelled"
              ? `${stageSentence} Nothing from it will appear later.`
            : card.state === "creating" && card.percent !== null
              ? `${card.stage} · ${card.percent}%`
              : card.state === "ready" && approved
                ? referencePictureUsed
                  ? `${stageSentence} Your 3D service will use this version if it can work from a picture.`
                  : `${stageSentence} Your 3D connection makes models from the description, so it won't use this picture directly.`
                : card.state === "ready"
                  ? `${stageSentence} Comment on it, or approve this version for the 3D model.`
                  : stageSentence}
        </p>
        {card.state === "ready" || (card.state === "failed" && card.versionId) ? (
          <div className="reference-actions">
            <button type="button" className="btn" onClick={() => onOpen(card.cardId)}>
              Comment on image
            </button>
            <button
              type="button"
              className={approved ? "btn btn-ghost" : "btn btn-primary"}
              disabled={!card.versionId || approved}
              aria-label={approved ? "This version is approved" : "Approve this version"}
              onClick={() => card.versionId && onApprove(card.versionId)}
            >
              {approved ? "Approved picture" : "Approve this picture"}
            </button>
            {card.versions.length > 1 ? (
              <span className="reference-versions">{card.versions.length} versions</span>
            ) : null}
          </div>
        ) : null}
        {card.state === "creating" && onCancel ? (
          <div className="reference-actions">
            <button
              type="button"
              className="btn btn-danger-ghost"
              disabled={cancelling}
              onClick={() => void cancel()}
            >
              {cancelling ? "Cancelling…" : card.versionId ? "Cancel change" : "Cancel picture"}
            </button>
          </div>
        ) : null}
        {(card.state === "failed" || card.state === "cancelled") && !card.versionId && onRetry ? (
          // A failed or cancelled first picture has nothing to comment
          // on or approve: offer a new try instead of a dead end.
          <div className="reference-actions">
            <button type="button" className="btn" disabled={retryPending} onClick={onRetry}>
              {retryPending ? "Creating picture…" : "Try again"}
            </button>
          </div>
        ) : null}
      </div>
    </div>
  );
}

/**
 * The thumbnail button's name. A failed revision still shows (and
 * opens) the earlier picture, so it is named as that open action;
 * the failure itself is announced in the card's status region.
 */
export default memo(ImageCard);

export function thumbLabel(card: Pick<ImageCardData, "state" | "imageDataUrl">): string {
  if (card.state === "ready") return "Open the reference picture larger";
  if (card.state === "failed") {
    return card.imageDataUrl
      ? "Open the earlier reference picture larger"
      : "Reference picture could not be made";
  }
  if (card.state === "cancelled") return "Reference picture cancelled";
  return "Reference picture in progress";
}
