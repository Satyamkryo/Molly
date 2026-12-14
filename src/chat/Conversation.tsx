import { orderForDisplay, type Brief, type ChatItem } from "./reducer";
import BriefCard from "./BriefCard";
import ImageCard from "./ImageCard";
import ConnectionBanner from "../ui/ConnectionBanner";

interface Props {
  items: ChatItem[];
  briefConfirmed: boolean;
  confirmPending?: boolean;
  onSaveBrief: (brief: Brief) => Promise<void> | void;
  onConfirmBrief: (brief: Brief) => void;
  onReferenceBrief: (brief: Brief) => void;
  onOpenImageCard: (cardId: string) => void;
  onApproveImage: (versionId: string) => void;
  onCancelJob: (jobId: string) => void;
  onViewVersion: (versionId: string) => void;
  /** Exports a finished model; only ever called from a click. */
  onExportVersion?: (versionId: string) => void;
  exportPending?: boolean;
  onOpenSettings: () => void;
}

function needsSettings(text: string): boolean {
  return /connect|settings|service address|no model/i.test(text);
}

/** Conversation transcript: user bubbles right, Molly's words plain,
 * brief and reference cards and background job cards in place. Job
 * progress never moves the draft; failures show as plain banners
 * with the next action. */
export default function Conversation(props: Props) {
  const {
    items,
    briefConfirmed,
    confirmPending = false,
    onSaveBrief,
    onConfirmBrief,
    onReferenceBrief,
    onOpenImageCard,
    onApproveImage,
    onCancelJob,
    onViewVersion,
    onExportVersion,
    exportPending = false,
    onOpenSettings,
  } = props;

  const renderItem = (item: ChatItem) => {
    switch (item.type) {
      case "user":
        return (
          <div key={item.id} className="message user-message">
            {item.text}
          </div>
        );
      case "assistant":
        return (
          <div key={item.id} className="message assistant-message">
            {item.text}
          </div>
        );
      case "brief":
        return (
          <BriefCard
            key={`brief-${JSON.stringify(item.brief)}`}
            brief={item.brief}
            confirmed={briefConfirmed}
            confirmPending={confirmPending}
            onSave={onSaveBrief}
            onConfirm={onConfirmBrief}
            onReference={onReferenceBrief}
          />
        );
      case "imageCard":
        return (
          <ImageCard
            key={item.card.cardId}
            card={item.card}
            onOpen={onOpenImageCard}
            onApprove={onApproveImage}
          />
        );
      case "job":
        return (
          <div key={item.id} className="job-card" aria-label="Background generation">
            {item.error ? (
              <ConnectionBanner
                tone="danger"
                title="That model could not be made"
                message={item.error}
                actionLabel={needsSettings(item.error) ? "Open Settings → Models" : undefined}
                onAction={needsSettings(item.error) ? onOpenSettings : undefined}
              />
            ) : (
              <>
                <span className="job-dots" aria-hidden="true">
                  <span className="job-dot" />
                  <span className="job-dot" />
                  <span className="job-dot" />
                </span>
                <div className="job-body">
                  <span className="job-title">
                    {item.done ? (item.message ?? "Your model is ready") : "3D generation running in background"}
                  </span>
                  {!item.done && item.stage !== "3D generation running in background" ? (
                    <span className="job-stage" role="status" aria-live="polite">
                      {item.stage}
                      {item.percent !== null ? ` · ${item.percent}%` : ""}
                    </span>
                  ) : item.percent !== null ? (
                    <span className="job-stage" role="status" aria-live="polite">
                      {item.percent}%
                    </span>
                  ) : null}
                  {!item.done ? (
                    <span
                      className="job-bar"
                      role="progressbar"
                      aria-label="Generating"
                      aria-valuemin={0}
                      aria-valuemax={100}
                      aria-valuenow={item.percent ?? undefined}
                    >
                      {item.percent !== null ? (
                        <span className="job-bar-fill" style={{ width: `${item.percent}%` }} />
                      ) : (
                        <span className="job-bar-slide" />
                      )}
                    </span>
                  ) : null}
                </div>
                {!item.done ? (
                  <button
                    type="button"
                    className="btn btn-danger-ghost"
                    onClick={() => onCancelJob(item.jobId)}
                  >
                    Cancel job
                  </button>
                ) : item.versionId ? (
                  <>
                    <button
                      type="button"
                      className="btn btn-primary"
                      onClick={() => onViewVersion(item.versionId as string)}
                    >
                      View model
                    </button>
                    {onExportVersion ? (
                      <button
                        type="button"
                        className="btn"
                        disabled={exportPending}
                        onClick={() => onExportVersion(item.versionId as string)}
                      >
                        Export GLB
                      </button>
                    ) : null}
                  </>
                ) : null}
              </>
            )}
          </div>
        );
      case "notice":
        return item.settingsAction ? (
          <ConnectionBanner
            key={item.id}
            tone="warning"
            title={item.title ?? "Molly needs a connection"}
            message={item.text}
            actionLabel="Open Settings → Models"
            onAction={onOpenSettings}
          />
        ) : (
          <div key={item.id} className="message assistant-message notice-message">
            {item.text}
          </div>
        );
      default:
        return null;
    }
  };

  return (
    <div className="transcript" aria-label="Conversation">
      <div className="transcript-column">{orderForDisplay(items).map(renderItem)}</div>
    </div>
  );
}
