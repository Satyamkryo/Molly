import type { ImageCardData } from "./reducer";

interface Props {
  card: ImageCardData;
  onOpen: (cardId: string) => void;
  onApprove: (versionId: string) => void;
}

/**
 * One reference-image card in the conversation (design-system
 * ImageCard). It appears the moment the picture starts, with a
 * pulsing silhouette and the real stage; delivery moves this same
 * card to the latest point and reveals the picture. Clicking the
 * picture or Comment opens the large view, where a region can be
 * marked and a revision requested; Approve is the separate,
 * explicit user action.
 */
export default function ImageCard({ card, onOpen, onApprove }: Props) {
  const approved = card.approvedVersionId !== null && card.approvedVersionId === card.versionId;
  const versionIndex = card.versionId ? card.versions.indexOf(card.versionId) + 1 : 0;
  const stageSentence = /[.!?]$/.test(card.stage) ? card.stage : `${card.stage}.`;

  return (
    <div className="reference-card" aria-label="Reference image">
      <button
        type="button"
        className="reference-thumb"
        onClick={() => onOpen(card.cardId)}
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
            : card.state === "creating" && card.percent !== null
              ? `${card.stage} · ${card.percent}%`
              : card.state === "ready" && approved
                ? `${stageSentence} The 3D model will use this version.`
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
      </div>
    </div>
  );
}

/**
 * The thumbnail button's name. A failed revision still shows (and
 * opens) the earlier picture, so it is named as that open action;
 * the failure itself is announced in the card's status region.
 */
export function thumbLabel(card: Pick<ImageCardData, "state" | "imageDataUrl">): string {
  if (card.state === "ready") return "Open the reference picture larger";
  if (card.state === "failed") {
    return card.imageDataUrl
      ? "Open the earlier reference picture larger"
      : "Reference picture could not be made";
  }
  return "Reference picture in progress";
}
