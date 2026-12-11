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
  state: "creating" | "ready" | "failed";
  stage: string;
  percent: number | null;
  versionId: string | null;
  imageDataUrl: string | null;
  approvedVersionId: string | null;
  versions: string[];
  error: string | null;
}

export type ChatItem =
  | { type: "user"; id: string; text: string }
  | { type: "assistant"; id: string; text: string }
  | { type: "brief"; id: string; brief: Brief }
  | { type: "imageCard"; card: ImageCardData }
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
    }
  | { type: "notice"; id: string; text: string; settingsAction: boolean };

export interface ChatState {
  items: ChatItem[];
  draft: string;
  replyStreaming: boolean;
  podiumOpen: boolean;
  brief: Brief | null;
  approvedImageVersionId: string | null;
}

export const initialChatState: ChatState = {
  items: [],
  draft: "",
  replyStreaming: false,
  podiumOpen: false,
  brief: null,
  approvedImageVersionId: null,
};

export type ChatAction =
  | { type: "reset" }
  | { type: "draft_changed"; text: string }
  | { type: "user_sent"; id: string; text: string }
  | { type: "token"; text: string }
  | { type: "reply_ended" }
  | { type: "brief_proposed"; brief: Brief }
  | { type: "notice_added"; id: string; text: string; settingsAction?: boolean }
  | {
      type: "cards_loaded";
      cards: {
        cardId: string;
        versionId: string | null;
        state: ImageCardData["state"];
        stage: string;
        percent: number | null;
        versions?: string[];
      }[];
    }
  | { type: "history_loaded"; messages: { id: string; role: string; content: string }[] }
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
      approved: boolean;
    }
  | { type: "image_approved"; versionId: string };

function upsertCard(
  items: ChatItem[],
  card: ImageCardData,
  moveToEnd: boolean,
): ChatItem[] {
  const index = items.findIndex(
    (item) => item.type === "imageCard" && item.card.cardId === card.cardId,
  );
  if (index === -1) {
    return [...items, { type: "imageCard", card }];
  }
  const next = [...items];
  next.splice(index, 1);
  const item: ChatItem = { type: "imageCard", card };
  if (moveToEnd) {
    next.push(item);
  } else {
    next.splice(index, 0, item);
  }
  return next;
}

function existingCard(items: ChatItem[], cardId: string): ImageCardData | null {
  const found = items.find(
    (item) => item.type === "imageCard" && item.card.cardId === cardId,
  );
  return found && found.type === "imageCard" ? found.card : null;
}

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
        if (!card) return state;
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
        const exists = state.items.some(
          (item) => item.type === "job" && item.jobId === event.jobId,
        );
        if (exists) {
          return {
            ...state,
            items: state.items.map((item) =>
              item.type === "job" && item.jobId === event.jobId
                ? { ...item, done: true, stage: "That model could not be made", error: kind.message }
                : item,
            ),
          };
        }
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
      const next: ImageCardData = {
        id: event.cardId,
        cardId: event.cardId,
        state: "ready",
        stage: "Reference image ready",
        percent: card?.percent ?? null,
        versionId: kind.versionId ?? card?.versionId ?? null,
        imageDataUrl: imageDataUrl ?? card?.imageDataUrl ?? null,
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
        items: [...state.items, { type: "user", id: action.id, text: action.text }],
      };
    case "token": {
      const items = [...state.items];
      const last = items[items.length - 1];
      if (last && last.type === "assistant") {
        items[items.length - 1] = { ...last, text: last.text + action.text };
        return { ...state, items };
      }
      items.push({ type: "assistant", id: `a-${items.length}`, text: action.text });
      return { ...state, items };
    }
    case "reply_ended":
      return { ...state, replyStreaming: false };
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
    case "notice_added":
      return {
        ...state,
        items: [
          ...state.items,
          { type: "notice", id: action.id, text: action.text, settingsAction: action.settingsAction ?? false },
        ],
      };
    case "history_loaded": {
      const loaded: ChatItem[] = action.messages
        .filter((m) => m.role === "user" || m.role === "assistant")
        .map((m) => ({
          type: m.role as "user" | "assistant",
          id: m.id,
          text: m.content,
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
          approvedVersionId: null,
          versions:
            c.versions && c.versions.length > 0
              ? c.versionId && !c.versions.includes(c.versionId)
                ? [...c.versions, c.versionId]
                : c.versions
              : c.versionId
                ? [c.versionId]
                : [],
          error: null,
        };
        items = upsertCard(items, card, false);
      }
      return { ...state, items };
    }
    case "delivery":
      return applyDelivery(state, action.event, action.imageDataUrl);
    case "image_data_loaded": {
      const index = state.items.findIndex(
        (item) => item.type === "imageCard" && item.card.cardId === action.cardId,
      );
      if (index === -1) return state;
      const items = [...state.items];
      const current = items[index];
      if (current.type !== "imageCard") return state;
      const versions = current.card.versions.includes(action.versionId)
        ? current.card.versions
        : [...current.card.versions, action.versionId];
      items[index] = {
        type: "imageCard",
        card: {
          ...current.card,
          imageDataUrl: action.imageDataUrl,
          versions,
          approvedVersionId: action.approved
            ? action.versionId
            : current.card.approvedVersionId,
        },
      };
      return {
        ...state,
        items,
        approvedImageVersionId: action.approved
          ? action.versionId
          : state.approvedImageVersionId,
      };
    }
    case "image_approved": {
      return {
        ...state,
        approvedImageVersionId: action.versionId,
        items: state.items.map((item) =>
          item.type === "imageCard" && item.card.versionId === action.versionId
            ? { ...item, card: { ...item.card, approvedVersionId: action.versionId } }
            : item,
        ),
      };
    }
    default:
      return state;
  }
}
