/**
 * Pure chat state reducer (Milestone 3).
 *
 * The Rust core owns delivery order: it only forwards job events
 * once they may be shown. This reducer applies what it is given
 * and guarantees the UI-side invariants:
 *
 * - the unsent draft is never touched by a job event (typing, caret
 *   and focus survive any background completion);
 * - a delivered `cardMoved` event moves the one image card — it is
 *   spliced out and re-inserted at the latest completed point,
 *   never copied;
 * - progress updates an existing job card in place (same position);
 * - the podium flag flips only when a `completed` event is actually
 *   delivered here, because the core held it until the reply ended.
 */

export interface Brief {
  title: string;
  intendedUse: string;
  mustHaves: string[];
  preferences: string[];
  style: string;
  materials: string[];
  polygonTarget: number | null;
}

export interface Region {
  x: number;
  y: number;
  width: number;
  height: number;
}

export type DeliveryKind =
  | { kind: "progress"; stage: string; percent?: number }
  | { kind: "jobStarted"; stage: string }
  | { kind: "completed"; versionId?: string; opensPodium: boolean; message?: string }
  | { kind: "error"; message: string }
  | { kind: "cardStarted"; stage: string; percent?: number }
  | { kind: "cardMoved"; versionId?: string }
  | { kind: "notice"; message: string };

export interface DeliveryEvent {
  conversationId: string;
  jobId?: string;
  cardId?: string;
  kind: DeliveryKind;
}

export interface ImageCardData {
  id: string;
  cardId: string;
  /** "cancelled": the user stopped a first picture, so there is
   *  nothing to show (a cancelled change goes back to "ready"). */
  state: "creating" | "ready" | "failed" | "cancelled";
  stage: string;
  percent: number | null;
  versionId: string | null;
  imageDataUrl: string | null;
  approvedVersionId: string | null;
  versions: string[];
  error: string | null;
}

export type ChatItem =
  | { type: "user"; id: string; text: string; at?: number }
  | { type: "assistant"; id: string; text: string; at?: number }
  | { type: "brief"; id: string; brief: Brief }
  | { type: "imageCard"; card: ImageCardData; at?: number }
  | {
      /** The question card for Molly's latest questions: one to four
       *  steps, each with suggested answers (one marked recommended).
       *  A typed answer goes through the composer. Cleared as soon as
       *  the user replies. */
      type: "choices";
      id: string;
      questions: {
        question: string | null;
        options: string[];
        recommended: number | null;
      }[];
    }
  | {
      type: "job";
      id: string;
      jobId: string;
      stage: string;
      percent: number | null;
      done: boolean;
      error: string | null;
      versionId: string | null;
      /** Plain final wording (what matched/mismatched), when done. */
      message: string | null;
      /** The user cancelled this job: shown neutrally, never as a
       *  failure. */
      cancelled?: boolean;
      /** The app closed while this job was running: nothing will
       *  resume it, and "Make it" can be pressed again. */
      interrupted?: boolean;
      /** Store time the job was created, for placing restored cards. */
      at?: number;
    }
  | { type: "notice"; id: string; text: string; settingsAction: boolean; title?: string };

export interface ChatState {
  items: ChatItem[];
  draft: string;
  replyStreaming: boolean;
  podiumOpen: boolean;
  brief: Brief | null;
  /** Jobs already finished here (completed or failed): a stale running
   * snapshot or late progress for one of these must never resurrect
   * it — either arrival order leaves the job finished. Mirrors the
   * podium state's finished-job protection. */
  finishedJobIds: string[];
  approvedImageVersionId: string | null;
  /** Id of the assistant item the current reply is appending to:
   * tokens always land there until `reply_ended`, even when other
   * items (cards, notices) were inserted after it meanwhile. */
  activeReplyId: string | null;
  /** Counts live picture-card events. A store re-read notes this
   * number when it starts, so a snapshot read before a newer live
   * event (a revision starting, a new version arriving) is
   * recognised as older and never replaces that newer state. */
  eventSeq: number;
  /** Per card: `eventSeq` at its latest live event. */
  cardEventSeq: Record<string, number>;
}

export const initialChatState: ChatState = {
  items: [],
  draft: "",
  replyStreaming: false,
  podiumOpen: false,
  brief: null,
  finishedJobIds: [],
  approvedImageVersionId: null,
  activeReplyId: null,
  eventSeq: 0,
  cardEventSeq: {},
};

export type ChatAction =
  | { type: "reset" }
  | { type: "draft_changed"; text: string }
  | { type: "user_sent"; id: string; text: string }
  | { type: "token"; text: string }
  | { type: "reply_ended" }
  /** An in-flight reply restored after returning to its chat: its
   *  words so far are shown and keep growing from the live stream. */
  | { type: "live_reply_restored"; text: string }
  /** Dismiss the question card (Skip on the last question). */
  | { type: "choices_cleared" }
  | { type: "brief_proposed"; brief: Brief }
  | {
      type: "choices_proposed";
      questions: {
        question: string | null;
        options: string[];
        recommended: number | null;
      }[];
    }
  | { type: "notice_added"; id: string; text: string; settingsAction?: boolean; title?: string }
  | {
      type: "cards_loaded";
      cards: {
        cardId: string;
        versionId: string | null;
        state: ImageCardData["state"];
        stage: string;
        percent: number | null;
        versions?: string[];
        approvedVersionId?: string | null;
        error?: string | null;
        /** Store time the card was created, so restored cards sit in
         *  the transcript where they were made. */
        createdAtMs?: number;
      }[];
    }
  | {
      /** Store truth for the open chat's picture cards, merged in
       * place: state, stage, versions and errors update; pixels are
       * kept when the version is unchanged; unseen cards are added. */
      type: "cards_synced";
      /** `eventSeq` when the store read began; cards with a live
       *  event after that keep their newer state. */
      readSeq?: number;
      cards: {
        cardId: string;
        versionId: string | null;
        state: ImageCardData["state"];
        stage: string;
        percent: number | null;
        versions: string[];
        approvedVersionId: string | null;
        error: string | null;
      }[];
    }
  | {
      type: "history_loaded";
      messages: { id: string; role: string; content: string; createdAtMs?: number }[];
    }
  | {
      type: "delivery";
      event: DeliveryEvent;
      imageDataUrl?: string | null;
    }
  | {
      type: "image_data_loaded";
      cardId: string;
      versionId: string;
      imageDataUrl: string;
      /** Legacy field, ignored: a thumbnail load updates pixels
       * only and must never change the selected approved
       * reference (approval is restored from persisted card data
       * and changed only by an explicit approval). */
      approved?: boolean;
    }
  | { type: "image_approved"; versionId: string }
  | {
      /** The card as the store settled it after the user cancelled. */
      type: "image_cancelled";
      card: { id: string; state: string; stage: string; versionId: string | null };
    }
  /** Store creation times for restored model cards, so each sits in
   *  the transcript where it happened. */
  | { type: "jobs_placed"; createdAt: Record<string, number> };

/** A stored picture-card state, as the chat shows it. */
export function imageCardState(state: string): ImageCardData["state"] {
  return state === "ready" || state === "failed" || state === "cancelled" ? state : "creating";
}

/** Whether a cancel really stopped the picture. One that finished
 *  just before the click comes back as a new version (or a failure)
 *  and is shown by its own delivery instead. */
export function pictureWasCancelled(
  settled: { state: string; versionId: string | null },
  shownVersionId: string | null,
): boolean {
  return (
    settled.state === "cancelled" ||
    (settled.state === "ready" && settled.versionId === shownVersionId)
  );
}

function upsertCard(
  items: ChatItem[],
  card: ImageCardData,
  moveToEnd: boolean,
  at?: number,
): ChatItem[] {
  const index = items.findIndex(
    (item) => item.type === "imageCard" && item.card.cardId === card.cardId,
  );
  if (index === -1) {
    return [...items, at !== undefined ? { type: "imageCard", card, at } : { type: "imageCard", card }];
  }
  const existing = items[index];
  const keptAt = existing && existing.type === "imageCard" ? existing.at : undefined;
  const next = [...items];
  next.splice(index, 1);
  const item: ChatItem =
    keptAt !== undefined
      ? { type: "imageCard", card, at: keptAt }
      : at !== undefined
        ? { type: "imageCard", card, at }
        : { type: "imageCard", card };
  if (moveToEnd) {
    next.push(item);
  } else {
    next.splice(index, 0, item);
  }
  return next;
}

function itemTime(item: ChatItem): number | undefined {
  return item.type === "user" ||
    item.type === "assistant" ||
    item.type === "imageCard" ||
    item.type === "job"
    ? item.at
    : undefined;
}

/** Sorts items that carry a store time into time order; items with
 *  no time keep their place, in their existing order. */
function sortByTime(items: ChatItem[]): ChatItem[] {
  const timed = items.filter((item) => itemTime(item) !== undefined);
  if (timed.length === 0) return items;
  const sorted = [...timed].sort((a, b) => (itemTime(a) ?? 0) - (itemTime(b) ?? 0));
  let i = 0;
  return items.map((item) => (itemTime(item) !== undefined ? sorted[i++] : item));
}

function existingCard(items: ChatItem[], cardId: string): ImageCardData | null {
  const found = items.find(
    (item) => item.type === "imageCard" && item.card.cardId === cardId,
  );
  return found && found.type === "imageCard" ? found.card : null;
}

function withFinishedJob(state: ChatState, jobId?: string): string[] {
  if (!jobId || state.finishedJobIds.includes(jobId)) return state.finishedJobIds;
  return [...state.finishedJobIds, jobId];
}

function isFinishedJob(state: ChatState, jobId?: string): boolean {
  return !!jobId && state.finishedJobIds.includes(jobId);
}

/** The core's plain wording for a job the user cancelled (or a job
 *  the store reports as cancelled). Shown neutrally, never as a
 *  failure. */
export function isCancelledMessage(message: string): boolean {
  return /^that generation was cancelled/i.test(message.trim());
}

/** The plain wording for a job the app closed while it was running. */
export function isInterruptedMessage(message: string): boolean {
  return /^that model was interrupted/i.test(message.trim());
}

export const INTERRUPTED_JOB_MESSAGE =
  "That model was interrupted when Molly closed, so nothing from it was saved. Press Make it again to retry.";

function applyDelivery(
  state: ChatState,
  event: DeliveryEvent,
  imageDataUrl: string | null | undefined,
): ChatState {
  const kind = event.kind;
  switch (kind.kind) {
    case "progress": {
      if (event.cardId) {
        const card = existingCard(state.items, event.cardId);
        // Late progress for a settled (or cancelled) picture changes
        // nothing: its final wording stays.
        if (!card || card.state !== "creating") return state;
        return {
          ...state,
          items: upsertCard(
            state.items,
            {
              ...card,
              stage: kind.stage,
              percent: kind.percent ?? card.percent,
            },
            false,
          ),
        };
      }
      if (event.jobId) {
        // Late progress for a finished job changes nothing: the job
        // already settled, and its card text must stay final.
        if (isFinishedJob(state, event.jobId)) return state;
        return {
          ...state,
          items: state.items.map((item) =>
            item.type === "job" && item.jobId === event.jobId
              ? { ...item, stage: kind.stage, percent: kind.percent ?? item.percent }
              : item,
          ),
        };
      }
      return state;
    }
    case "jobStarted": {
      if (!event.jobId) return state;
      // A stale running snapshot landing after completion must not
      // resurrect the finished job (either event order).
      if (isFinishedJob(state, event.jobId)) return state;
      const exists = state.items.some(
        (item) => item.type === "job" && item.jobId === event.jobId,
      );
      if (exists) {
        return {
          ...state,
          items: state.items.map((item) =>
            item.type === "job" && item.jobId === event.jobId
              ? { ...item, stage: kind.stage }
              : item,
          ),
        };
      }
      return {
        ...state,
        items: [
          ...state.items,
          {
            type: "job",
            id: event.jobId,
            jobId: event.jobId,
            stage: kind.stage,
            percent: null,
            done: false,
            error: null,
            versionId: null,
            message: null,
            at: Date.now(),
          },
        ],
      };
    }
    case "completed": {
      const items = state.items.map((item) =>
        item.type === "job" && item.jobId === event.jobId
          ? {
              ...item,
              done: true,
              stage: "Your model is ready",
              versionId: kind.versionId ?? item.versionId,
              message: kind.message ?? item.message,
            }
          : item,
      );
      return {
        ...state,
        items,
        finishedJobIds: withFinishedJob(state, event.jobId),
        podiumOpen: kind.opensPodium ? true : state.podiumOpen,
      };
    }
    case "error": {
      if (event.cardId) {
        const card = existingCard(state.items, event.cardId);
        if (!card) {
          return {
            ...state,
            items: [
              ...state.items,
              { type: "notice", id: `err-${event.cardId}`, text: kind.message, settingsAction: false },
            ],
          };
        }
        return {
          ...state,
          items: upsertCard(
            state.items,
            { ...card, state: "failed", stage: "That picture could not be made", error: kind.message },
            false,
          ),
        };
      }
      if (event.jobId) {
        // A second terminal event for an already finished job
        // changes nothing: the first outcome stands.
        if (isFinishedJob(state, event.jobId)) return state;
        const cancelled = isCancelledMessage(kind.message);
        const interrupted = isInterruptedMessage(kind.message);
        const exists = state.items.some(
          (item) => item.type === "job" && item.jobId === event.jobId,
        );
        if (exists) {
          return {
            ...state,
            items: state.items.map((item) =>
              item.type === "job" && item.jobId === event.jobId
                ? cancelled
                  ? {
                      ...item,
                      done: true,
                      cancelled: true,
                      stage: "Generation cancelled",
                      error: null,
                      message: kind.message,
                    }
                  : interrupted
                    ? {
                        ...item,
                        done: true,
                        interrupted: true,
                        stage: "Generation interrupted",
                        error: null,
                        message: kind.message,
                      }
                    : {
                        ...item,
                        done: true,
                        stage: "That model could not be made",
                        error: kind.message,
                      }
                : item,
            ),
            finishedJobIds: withFinishedJob(state, event.jobId),
          };
        }
        return {
          ...state,
          items: [
            ...state.items,
            {
              type: "notice",
              id: `err-${event.jobId ?? "job"}`,
              text: kind.message,
              settingsAction: false,
            },
          ],
          finishedJobIds: withFinishedJob(state, event.jobId),
        };
      }
      return {
        ...state,
        items: [
          ...state.items,
          {
            type: "notice",
            id: `err-${event.jobId ?? "job"}`,
            text: kind.message,
            settingsAction: false,
          },
        ],
      };
    }
    case "cardStarted": {
      if (!event.cardId) return state;
      const card = existingCard(state.items, event.cardId);
      const next: ImageCardData = card
        ? {
            ...card,
            state: "creating",
            stage: kind.stage,
            percent: kind.percent ?? null,
            error: null,
          }
        : {
            id: event.cardId,
            cardId: event.cardId,
            state: "creating",
            stage: kind.stage,
            percent: kind.percent ?? null,
            versionId: null,
            imageDataUrl: null,
            approvedVersionId: null,
            versions: [],
            error: null,
          };
      return { ...state, items: upsertCard(state.items, next, false) };
    }
    case "cardMoved": {
      if (!event.cardId) return state;
      const card = existingCard(state.items, event.cardId);
      const versions = card
        ? kind.versionId && !card.versions.includes(kind.versionId)
          ? [...card.versions, kind.versionId]
          : card.versions
        : kind.versionId
          ? [kind.versionId]
          : [];
      const nextVersionId = kind.versionId ?? card?.versionId ?? null;
      const next: ImageCardData = {
        id: event.cardId,
        cardId: event.cardId,
        state: "ready",
        stage: "Reference image ready",
        percent: card?.percent ?? null,
        versionId: nextVersionId,
        // Displayed pixels must belong to the card's current
        // version: keep the prior data URL only when the version
        // is unchanged (or a fresh one arrived with the move).
        imageDataUrl:
          imageDataUrl ??
          (nextVersionId !== null && nextVersionId === card?.versionId
            ? (card?.imageDataUrl ?? null)
            : null),
        // A fresh delivery is never the approved version: approval
        // is a separate, explicit user action.
        approvedVersionId:
          kind.versionId && card?.approvedVersionId === kind.versionId
            ? card.approvedVersionId
            : card?.approvedVersionId ?? null,
        versions,
        error: null,
      };
      // Moved, not copied: splice out + re-insert at the end.
      return { ...state, items: upsertCard(state.items, next, true) };
    }
    case "notice": {
      return {
        ...state,
        items: [
          ...state.items,
          {
            type: "notice",
            id: `notice-${state.items.length}`,
            text: kind.message,
            settingsAction: false,
          },
        ],
      };
    }
    default:
      return state;
  }
}

export function chatReducer(state: ChatState, action: ChatAction): ChatState {
  switch (action.type) {
    case "reset":
      return { ...initialChatState };
    case "draft_changed":
      return { ...state, draft: action.text };
    case "user_sent":
      return {
        ...state,
        draft: "",
        replyStreaming: true,
        activeReplyId: null,
        // Any question chips were for the message being answered.
        items: [
          ...state.items.filter((item) => item.type !== "choices"),
          { type: "user", id: action.id, text: action.text, at: Date.now() },
        ],
      };
    case "token": {
      const items = [...state.items];
      if (state.activeReplyId) {
        const index = items.findIndex(
          (item) => item.type === "assistant" && item.id === state.activeReplyId,
        );
        if (index !== -1) {
          const current = items[index];
          if (current && current.type === "assistant") {
            items[index] = { ...current, text: current.text + action.text };
            return { ...state, items };
          }
        }
      }
      // No live reply yet (or it vanished): start one and track it.
      // Items inserted meanwhile stay visible after it.
      const id = `a-${items.length}`;
      items.push({ type: "assistant", id, text: action.text, at: Date.now() });
      return { ...state, items, activeReplyId: id };
    }
    case "reply_ended":
      return { ...state, replyStreaming: false, activeReplyId: null };
    case "live_reply_restored": {
      // Returning to a chat whose reply is still streaming: show the
      // words so far as the active reply so later tokens keep
      // appending to it (never a second bubble). Before the first
      // word there is no bubble yet, just Molly thinking.
      if (action.text.length === 0) {
        return { ...state, replyStreaming: true, activeReplyId: null };
      }
      const id = `a-${state.items.length}`;
      return {
        ...state,
        replyStreaming: true,
        activeReplyId: id,
        items: [...state.items, { type: "assistant", id, text: action.text, at: Date.now() }],
      };
    }
    case "choices_cleared":
      return { ...state, items: state.items.filter((item) => item.type !== "choices") };
    case "brief_proposed": {
      const index = state.items.findIndex((item) => item.type === "brief");
      if (index === -1) {
        return {
          ...state,
          brief: action.brief,
          items: [...state.items, { type: "brief", id: "brief", brief: action.brief }],
        };
      }
      const items = [...state.items];
      items[index] = { type: "brief", id: "brief", brief: action.brief };
      return { ...state, brief: action.brief, items };
    }
    case "choices_proposed": {
      // Only the newest question's chips are ever shown: a new
      // proposal replaces them, and an empty one (no question asked)
      // clears them.
      const items = state.items.filter((item) => item.type !== "choices");
      if (action.questions.length === 0) return { ...state, items };
      return {
        ...state,
        items: [
          ...items,
          {
            type: "choices",
            id: "choices",
            questions: action.questions,
          },
        ],
      };
    }
    case "notice_added":
      return {
        ...state,
        items: [
          ...state.items,
          {
            type: "notice",
            id: action.id,
            text: action.text,
            settingsAction: action.settingsAction ?? false,
            title: action.title,
          },
        ],
      };
    case "history_loaded": {
      const loaded: ChatItem[] = action.messages
        .filter((m) => m.role === "user" || m.role === "assistant")
        .map((m) => ({
          type: m.role as "user" | "assistant",
          id: m.id,
          text: m.content,
          ...(m.createdAtMs !== undefined ? { at: m.createdAtMs } : {}),
        }));
      return { ...state, items: [...loaded, ...state.items] };
    }
    case "cards_loaded": {
      let items = state.items;
      for (const c of action.cards) {
        const card: ImageCardData = {
          id: c.cardId,
          cardId: c.cardId,
          state: c.state,
          stage: c.stage,
          percent: c.percent,
          versionId: c.versionId,
          imageDataUrl: null,
          // Restore the saved approval (may be an earlier version
          // than the card's current one: a fresh unapproved
          // revision does not erase it).
          approvedVersionId: c.approvedVersionId ?? null,
          versions:
            c.versions && c.versions.length > 0
              ? c.versionId && !c.versions.includes(c.versionId)
                ? [...c.versions, c.versionId]
                : c.versions
              : c.versionId
                ? [c.versionId]
                : [],
          // A failed card keeps its reason across reloads instead of
          // falling back to a generic sentence.
          error: c.state === "failed" ? (c.error ?? null) : null,
        };
        items = upsertCard(items, card, false, c.createdAtMs);
      }
      // Restored picture cards sit in the transcript where they were
      // made (by store time), never all stacked after the messages.
      items = sortByTime(items);
      // The generation reference is the last restored approval in
      // card order (cards arrive oldest first), independently of
      // any thumbnail loads that follow.
      const restoredApproved =
        [...action.cards].reverse().find((c) => c.approvedVersionId)
          ?.approvedVersionId ?? null;
      return {
        ...state,
        items,
        approvedImageVersionId: restoredApproved ?? state.approvedImageVersionId,
      };
    }
    case "cards_synced": {
      let items = state.items;
      for (const c of action.cards) {
        const current = existingCard(items, c.cardId);
        // A live event for this card arrived after the read began:
        // the snapshot is older than what is shown, so skip it.
        if (
          action.readSeq !== undefined &&
          (state.cardEventSeq[c.cardId] ?? 0) > action.readSeq
        ) {
          continue;
        }
        // A card still creating here may have been started by an
        // event the store has not caught up with yet: keep it.
        if (current && current.state === "creating" && c.state === "creating") continue;
        const versions =
          c.versionId && !c.versions.includes(c.versionId)
            ? [...c.versions, c.versionId]
            : c.versions;
        const card: ImageCardData = {
          id: c.cardId,
          cardId: c.cardId,
          state: c.state,
          stage: c.stage,
          percent: c.percent ?? current?.percent ?? null,
          versionId: c.versionId,
          imageDataUrl:
            current && current.versionId === c.versionId ? current.imageDataUrl : null,
          approvedVersionId: c.approvedVersionId ?? current?.approvedVersionId ?? null,
          versions: versions.length > 0 ? versions : (current?.versions ?? []),
          error: c.state === "failed" ? c.error : null,
        };
        items = upsertCard(items, card, false);
      }
      return { ...state, items };
    }
    case "delivery": {
      const next = applyDelivery(state, action.event, action.imageDataUrl);
      const cardId = action.event.cardId;
      if (!cardId) return next;
      const eventSeq = state.eventSeq + 1;
      return { ...next, eventSeq, cardEventSeq: { ...next.cardEventSeq, [cardId]: eventSeq } };
    }
    case "image_data_loaded": {
      const index = state.items.findIndex(
        (item) => item.type === "imageCard" && item.card.cardId === action.cardId,
      );
      if (index === -1) return state;
      const items = [...state.items];
      const current = items[index];
      if (current.type !== "imageCard") return state;
      // A fetch that resolves after the card moved to a newer
      // version must not overwrite the display (or the approved
      // marker) with the older version's pixels.
      if (action.versionId !== current.card.versionId) return state;
      const versions = current.card.versions.includes(action.versionId)
        ? current.card.versions
        : [...current.card.versions, action.versionId];
      // Pixels only: the approved selection (per-card and the
      // workspace generation reference) is restored from persisted
      // card data and changed only by `image_approved`, never by
      // whichever thumbnail happens to finish loading last.
      items[index] = {
        type: "imageCard",
        card: {
          ...current.card,
          imageDataUrl: action.imageDataUrl,
          versions,
        },
      };
      return { ...state, items };
    }
    case "image_cancelled": {
      const current = existingCard(state.items, action.card.id);
      if (!current || !pictureWasCancelled(action.card, current.versionId)) return state;
      // Counted like a live event, so a store read begun before the
      // cancel can never bring the picture back as in progress.
      const eventSeq = state.eventSeq + 1;
      return {
        ...state,
        eventSeq,
        cardEventSeq: { ...state.cardEventSeq, [action.card.id]: eventSeq },
        items: upsertCard(
          state.items,
          {
            ...current,
            state: imageCardState(action.card.state),
            stage: action.card.stage,
            percent: null,
            error: null,
          },
          false,
        ),
      };
    }
    case "jobs_placed":
      return {
        ...state,
        items: sortByTime(
          state.items.map((item) =>
            item.type === "job" && action.createdAt[item.jobId] !== undefined
              ? { ...item, at: action.createdAt[item.jobId] }
              : item,
          ),
        ),
      };
    case "image_approved": {
      return {
        ...state,
        approvedImageVersionId: action.versionId,
        // The owning card is the one whose history contains the
        // approved version — which may be an earlier version than
        // the card's current one (approving from the modal's
        // version list records it on that card either way).
        items: state.items.map((item) =>
          item.type === "imageCard" && item.card.versions.includes(action.versionId)
            ? { ...item, card: { ...item.card, approvedVersionId: action.versionId } }
            : item,
        ),
      };
    }
    default:
      return state;
  }
}

/** Display order for the transcript: everything in arrival order,
 * with the brief card pinned last so its "Make it" button is always
 * at the bottom of the chat instead of scrolling away where the
 * brief first appeared. */
export function orderForDisplay(items: ChatItem[]): ChatItem[] {
  const briefs = items.filter((item) => item.type === "brief");
  if (briefs.length === 0) return items;
  return [...items.filter((item) => item.type !== "brief"), ...briefs];
}

/** Jobs and picture cards the store has settled while this chat
 * still shows them running: the job events that would have settled
 * them never arrived here, so the store result is applied instead. */
export function settledJobEvents(
  state: ChatState,
  conversationId: string,
  jobs: { id: string; status: string; resultVersionId: string | null }[],
): DeliveryEvent[] {
  const events: DeliveryEvent[] = [];
  for (const job of jobs) {
    if (state.finishedJobIds.includes(job.id)) continue;
    const shown = state.items.some(
      (item) => item.type === "job" && item.jobId === job.id && !item.done,
    );
    if (!shown) continue;
    if (job.status === "succeeded") {
      events.push({
        conversationId,
        jobId: job.id,
        kind: {
          kind: "completed",
          versionId: job.resultVersionId ?? undefined,
          opensPodium: false,
        },
      });
    } else if (job.status === "failed" || job.status === "cancelled") {
      events.push({
        conversationId,
        jobId: job.id,
        kind: {
          kind: "error",
          // Stored job errors can be technical; the chat keeps to
          // plain words (the live event, when it arrives, carries
          // the specific plain message).
          message:
            job.status === "cancelled"
              ? "That generation was cancelled, so nothing from it will appear later."
              : "That model could not be made. Your brief is saved — you can try again.",
        },
      });
    }
  }
  return events;
}

/** Whether the newest model attempt failed, was cancelled or was
 *  interrupted: the brief is then open to be confirmed again. */
export function lastJobFellThrough(items: ChatItem[]): boolean {
  for (let i = items.length - 1; i >= 0; i -= 1) {
    const item = items[i];
    if (item.type === "job") {
      return Boolean(item.error || item.cancelled || item.interrupted);
    }
  }
  return false;
}

/** Whether a reply kept while its chat was off screen still has to be
 *  shown, or is already among the messages just read from the store. */
export function liveReplyNeedsRestoring(
  live: { text: string; streaming: boolean },
  messages: { role: string; content: string }[],
): boolean {
  if (!live.streaming && live.text.trim().length === 0) return false;
  const lastUser = messages.map((m) => m.role).lastIndexOf("user");
  const saved = messages.slice(lastUser + 1).find((m) => m.role === "assistant");
  if (!saved) return true;
  return live.streaming && saved.content.trim() !== live.text.trim();
}

/** True while a picture is being drawn or changed in this chat. */
export function pictureInProgress(items: ChatItem[]): boolean {
  return items.some((item) => item.type === "imageCard" && item.card.state === "creating");
}

/** True while something in this chat is still being made. */
export function hasWorkInFlight(state: ChatState): boolean {
  return (
    pictureInProgress(state.items) ||
    state.items.some((item) => item.type === "job" && !item.done)
  );
}
