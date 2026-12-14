import { useEffect, useLayoutEffect, useRef, useState } from "react";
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
  /** True while Molly is preparing a reply and no words have arrived yet. */
  thinking?: boolean;
}

/** Labels the thinking indicator cycles through while Molly prepares a reply. */
export const THINKING_LABELS = ["Thinking", "Curating", "Shaping a reply"] as const;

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

/** Molly's "thinking" row: a breathing mark and a softly cycling label. */
function ThinkingIndicator() {
  const [index, setIndex] = useState(0);
  useEffect(() => {
    const timer = window.setInterval(
      () => setIndex((i) => (i + 1) % THINKING_LABELS.length),
      2200,
    );
    return () => window.clearInterval(timer);
  }, []);
  return (
    <div className="thinking-row" role="status" aria-live="polite" aria-label="Molly is thinking">
      <span className="thinking-mark" aria-hidden="true">
        <span className="thinking-dot" />
        <span className="thinking-dot" />
        <span className="thinking-dot" />
      </span>
      <span key={index} className="thinking-label" aria-hidden="true">
        {THINKING_LABELS[index]}…
      </span>
    </div>
  );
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

  const ordered = orderForDisplay(items);
  const pinnedBriefs = ordered.filter((item) => item.type === "brief");

  return (
    <div className="transcript" aria-label="Conversation" ref={scrollRef} onScroll={onScroll}>
      <div className="transcript-column">
        {ordered.filter((item) => item.type !== "brief").map(renderItem)}
        {thinking ? <ThinkingIndicator /> : null}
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
    default:
      return `${item.type}-${item.id}`;
  }
}
