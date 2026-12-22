import { memo, useEffect, useLayoutEffect, useRef, useState } from "react";
import { orderForDisplay, pictureInProgress, type Brief, type ChatItem } from "./reducer";
import BriefCard from "./BriefCard";
import ImageCard from "./ImageCard";
import ConnectionBanner from "../ui/ConnectionBanner";

interface Props {
  items: ChatItem[];
  briefConfirmed: boolean;
  confirmPending?: boolean;
  /** A reference picture is being requested (one at a time). */
  referencePending?: boolean;
  /** The reply's words are done; the brief update is still running. */
  briefPending?: boolean;
  /** A model is being made in this chat: "Make it" stays disabled. */
  jobRunning?: boolean;
  /** The active 3D connection uses an approved picture (false when
   *  it makes models from text only). */
  referencePictureUsed?: boolean;
  /** Stops the picture (or change) being made on one card. */
  onCancelImage?: (cardId: string) => Promise<void> | void;
  /** Starts a fresh reference picture after one failed or was cancelled. */
  onRetryImage?: () => void;
  /** Tries the saved brief again after a failed or interrupted model. */
  onRetryJob?: () => void;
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
  /** True while Molly is preparing a reply and no words have arrived yet. */
  thinking?: boolean;
}

/** Labels the thinking indicator cycles through while Molly prepares a reply. */
export const THINKING_LABELS = ["Thinking", "Curating", "Shaping a reply"] as const;

/** Labels shown after a reply's words finish while Molly works out the
 *  brief and the next step in the background (before a card takes over
 *  with its own stages like "Curating the prompt"). Kept short and
 *  honest: prompt work is only named on the card that does it. */
export const WORKING_LABELS = ["Thinking", "Curating", "Working on it"] as const;

/** Distance from the bottom, in pixels, that still counts as "at the latest message". */
const STICK_THRESHOLD = 96;

/** Whether a scroll box is close enough to its end to keep following new content. */
export function isNearBottom(
  scrollHeight: number,
  scrollTop: number,
  clientHeight: number,
  threshold = STICK_THRESHOLD,
): boolean {
  return scrollHeight - scrollTop - clientHeight <= threshold;
}

/**
 * Where to scroll so the conversation follows the latest words. With
 * no pinned brief below them that is simply the bottom. With one, the
 * latest reply (`anchorBottom`, its bottom edge in scroll
 * coordinates) must stay in view even when the brief is taller than
 * the window: its end sits about two thirds of the way down and the
 * brief's top shows beneath it; a short brief fits and the bottom is
 * used.
 */
export function followScrollTarget(
  scrollHeight: number,
  clientHeight: number,
  anchorBottom: number | null,
): number {
  const bottom = Math.max(0, scrollHeight - clientHeight);
  if (anchorBottom === null) return bottom;
  const keepReplyInView = Math.max(0, Math.round(anchorBottom - clientHeight * 0.65));
  return Math.min(bottom, keepReplyInView);
}

/**
 * Whether the reader is still following after a scroll. With no tall
 * brief the follow point is the bottom, and anywhere near it counts.
 * With one, the follow point sits above the bottom, and only being
 * near it counts — in either direction — so scrolling up to earlier
 * messages *or down into the brief* stops the view from jumping back.
 */
export function isFollowing(
  scrollHeight: number,
  scrollTop: number,
  clientHeight: number,
  target: number,
  threshold = STICK_THRESHOLD,
): boolean {
  const bottom = Math.max(0, scrollHeight - clientHeight);
  if (target >= bottom) return isNearBottom(scrollHeight, scrollTop, clientHeight, threshold);
  return Math.abs(scrollTop - target) <= threshold;
}

/** Molly's activity row: a breathing mark and a softly cycling label
 *  ("Thinking", "Curating", ...). Used while a reply is being prepared
 *  and while the brief and prompt are worked out in the background. */
function ActivityIndicator({
  labels,
  ariaLabel,
  className = "",
}: {
  labels: readonly string[];
  ariaLabel: string;
  className?: string;
}) {
  const [index, setIndex] = useState(0);
  useEffect(() => {
    const timer = window.setInterval(
      () => setIndex((i) => (i + 1) % labels.length),
      2200,
    );
    return () => window.clearInterval(timer);
  }, [labels]);
  return (
    <div
      className={className ? `thinking-row ${className}` : "thinking-row"}
      role="status"
      aria-live="polite"
      aria-label={ariaLabel}
    >
      <span className="thinking-mark" aria-hidden="true">
        <span className="thinking-dot" />
        <span className="thinking-dot" />
        <span className="thinking-dot" />
      </span>
      <span key={index} className="thinking-label" aria-hidden="true">
        {labels[index]}…
      </span>
    </div>
  );
}

function ThinkingIndicator() {
  return <ActivityIndicator labels={THINKING_LABELS} ariaLabel="Molly is thinking" />;
}

function WorkingIndicator() {
  return (
    <ActivityIndicator
      labels={WORKING_LABELS}
      ariaLabel="Molly is working"
      className="working-row"
    />
  );
}

function needsSettings(text: string): boolean {
  return /connect|settings|service address|no model/i.test(text);
}

/** Plain message rows are memoized: while a reply streams, only the
 *  growing bubble re-renders, not every earlier message. */
const MessageRow = memo(function MessageRow({
  kind,
  text,
}: {
  kind: "user" | "assistant";
  text: string;
}) {
  return (
    <div className={kind === "user" ? "message user-message" : "message assistant-message"}>
      {text}
    </div>
  );
});

/** Conversation transcript: user bubbles right, Molly's words plain,
 * brief and reference cards and background job cards in place. Job
 * progress never moves the draft; failures show as plain banners
 * with the next action. */
export default function Conversation(props: Props) {
  const {
    items,
    briefConfirmed,
    confirmPending = false,
    referencePending = false,
    briefPending = false,
    jobRunning = false,
    referencePictureUsed = true,
    onCancelImage,
    onRetryImage,
    onRetryJob,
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
    thinking = false,
  } = props;

  // Follow the conversation: a new message from the user always
  // brings the latest into view; Molly's streamed words and new cards
  // keep it there unless the user has scrolled up to read earlier
  // messages, in which case their place is left alone.
  const scrollRef = useRef<HTMLDivElement>(null);
  const briefRef = useRef<HTMLDivElement>(null);
  const stickRef = useRef(true);
  const targetRef = useRef(0);
  const userCountRef = useRef(0);
  const firstIdRef = useRef<string | null>(null);
  const userCount = items.reduce((n, item) => (item.type === "user" ? n + 1 : n), 0);
  const firstId = items.length > 0 ? itemKey(items[0]) : null;
  useLayoutEffect(() => {
    const el = scrollRef.current;
    if (!el) return;
    if (userCount > userCountRef.current || firstId !== firstIdRef.current) {
      stickRef.current = true;
    }
    userCountRef.current = userCount;
    firstIdRef.current = firstId;
    // The latest words sit just above the pinned brief, if any. The
    // follow point is kept current even while the reader has scrolled
    // away, so returning to it resumes following.
    const anchor = briefRef.current?.previousElementSibling ?? null;
    const anchorBottom = anchor
      ? anchor.getBoundingClientRect().bottom - el.getBoundingClientRect().top + el.scrollTop
      : null;
    const target = followScrollTarget(el.scrollHeight, el.clientHeight, anchorBottom);
    targetRef.current = target;
    if (!stickRef.current) return;
    el.scrollTop = target;
  }, [items, thinking, userCount, firstId]);
  const onScroll = () => {
    const el = scrollRef.current;
    if (!el) return;
    stickRef.current = isFollowing(
      el.scrollHeight,
      el.scrollTop,
      el.clientHeight,
      targetRef.current,
    );
  };

  const renderItem = (item: ChatItem) => {
    switch (item.type) {
      case "user":
      case "assistant":
        return <MessageRow key={item.id} kind={item.type} text={item.text} />;
      case "brief":
        return (
          <BriefCard
            key={`brief-${JSON.stringify(item.brief)}`}
            brief={item.brief}
            confirmed={briefConfirmed}
            confirmPending={confirmPending}
            referencePending={referencePending}
            pictureRunning={pictureInProgress(items)}
            jobRunning={jobRunning}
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
            referencePictureUsed={referencePictureUsed}
            onCancel={onCancelImage}
            onRetry={onRetryImage}
            retryPending={referencePending || pictureInProgress(items)}
          />
        );

      case "job":
        return (
          <div key={item.id} className="job-card" aria-label="Background generation">
            {item.cancelled ? (
              // The user's own cancel: a neutral note, never a red
              // failure, with no retry button.
              <div className="job-cancelled" role="status">
                <span className="job-title">Generation cancelled</span>
                <span className="job-stage">
                  {item.message ?? "Nothing from it will appear later."}
                </span>
              </div>
            ) : item.interrupted ? (
              <ConnectionBanner
                tone="warning"
                title="That model was interrupted"
                message={
                  item.message ??
                  "Molly closed while this model was being made, so nothing from it was saved."
                }
                actionLabel={onRetryJob ? "Try again" : undefined}
                onAction={onRetryJob}
              />
            ) : item.error ? (
              <ConnectionBanner
                tone="danger"
                title="That model could not be made"
                message={item.error}
                actionLabel={
                  needsSettings(item.error) ? "Open Settings → Models" : onRetryJob ? "Try again" : undefined
                }
                onAction={
                  needsSettings(item.error) ? onOpenSettings : onRetryJob
                }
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

  const ordered = orderForDisplay(items);
  const pinnedBriefs = ordered.filter((item) => item.type === "brief");

  return (
    <div className="transcript" aria-label="Conversation" ref={scrollRef} onScroll={onScroll}>
      <div className="transcript-column">
        {/* The question card is docked to the composer (see App), never
            part of the scrolling transcript. */}
        {ordered
          .filter((item) => item.type !== "brief" && item.type !== "choices")
          .map(renderItem)}
        {thinking ? <ThinkingIndicator /> : null}
        {briefPending ? <WorkingIndicator /> : null}
        {pinnedBriefs.length > 0 ? (
          <div ref={briefRef} className="pinned-brief">
            {pinnedBriefs.map(renderItem)}
          </div>
        ) : null}
      </div>
    </div>
  );
}

/** A stable identity for an item, used to notice a switch to another chat. */
function itemKey(item: ChatItem): string {
  switch (item.type) {
    case "brief":
      return "brief";
    case "imageCard":
      return `card-${item.card.cardId}`;
    case "choices":
      return "choices";
    default:
      return `${item.type}-${item.id}`;
  }
}
