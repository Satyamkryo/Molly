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

  return (
    <div className="reference-card" aria-label="Reference image">
      <button
        type="button"
        className="reference-thumb"
        onClick={() => onOpen(card.cardId)}
        aria-label={
          card.state === "ready"
            ? "Open the reference picture larger"
            : "Reference picture in progress"
        }
      >
        {card.state === "ready" && card.imageDataUrl ? (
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
        {card.state === "failed" ? (
          <p className="reference-note reference-error">
            {card.error ?? "That picture could not be made."}
          </p>
        ) : (
          <p className="reference-note">
            {card.stage}
            {card.state === "creating" && card.percent !== null ? ` · ${card.percent}%` : ""}
            {card.state === "ready" && approved
              ? " The 3D model will use this version."
              : card.state === "ready"
                ? " Comment on it, or approve this version for the 3D model."
                : ""}
          </p>
        )}
        {card.state === "ready" ? (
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
