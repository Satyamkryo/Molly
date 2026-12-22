import { Channel, invoke } from "@tauri-apps/api/core";
import type { Brief, DeliveryEvent, Region } from "../chat/reducer";
import type { AssetBundleView } from "../podium/types";

/** One streamed token (or the final marker) from the Rust core. */
export interface ChatStreamEvent {
  token: string;
  /** Milliseconds from request start to this token; null until the first token. */
  firstTokenMs: number | null;
  elapsedMs: number;
  /** True on the one event that says the reply's words are finished. */
  done?: boolean;
}

export interface ChatStreamResult {
  firstTokenMs: number;
  totalMs: number;
  tokenCount: number;
}

/**
 * Ask the Rust core to stream a reply. Tokens arrive on `onEvent`
 * as they are produced; the promise resolves when the reply ends.
 */
export async function streamChat(
  prompt: string,
  onEvent: (event: ChatStreamEvent) => void,
): Promise<ChatStreamResult> {
  const channel = new Channel<ChatStreamEvent>();
  channel.onmessage = onEvent;
  return invoke<ChatStreamResult>("chat_stream", {
    prompt,
    onToken: channel,
  });
}

/**
 * One `send_message` turn through the conversation core (Milestone
 * 3). Tokens stream on `onToken`; released job events arrive
 * separately on the `molly-delivery` window event. Rejects with a
 * plain sentence (budget spent, no model connected, …).
 */
/** One consented app-control action Molly asked for in chat. */
export interface AppActionDto {
  action: string;
  value: string | null;
  profileId: string | null;
}

/**
 * What one `send_message` turn returns: as soon as the reply's words
 * are finished. The brief update and any app action come separately
 * on the `molly-brief` window event (see `BriefUpdateEvent`).
 */
export interface TurnResult {
  reply: string;
  /** 1-based turn number within this chat; matches the `turn` on
   *  the brief event for this turn. */
  turn: number;
  secretRemoved: boolean;
  stopped: boolean;
  tokens: number;
  /** True when a background brief/app-action proposal will follow;
   *  false for small talk, which is answered straight. */
  proposalPending: boolean;
}

/**
 * The background proposal for one turn, emitted on `molly-brief`
 * once the second Main Chat call finishes (after the reply's words
 * are already on screen). `turn` lets the UI tell a proposal for the
 * newest turn from one for an older turn.
 */
export interface QuestionChoices {
  /** The short question as asked, when supplied. */
  question: string | null;
  /** Two to four short answers, the recommended one first. */
  options: string[];
  /** 0-based index of the recommended answer, when one is marked. */
  recommended: number | null;
}

export interface BriefUpdateEvent {
  workspaceId: string;
  turn: number;
  brief: Brief | null;
  briefRejected: boolean;
  refusedToolRequest: string | null;
  appAction: AppActionDto | null;
  /** Plain-words explanation when a consented app action could not
   *  be done as asked, or the Settings path for a chat-model switch
   *  request. Shown as an in-conversation notice. */
  appActionNotice: string | null;
  /** The questions Molly just asked (each with suggested answers),
   *  when any. Answered on one card, one step per question. */
  choices: QuestionChoices[] | null;
}

export async function sendMessage(
  workspaceId: string,
  text: string,
  onToken: (token: string) => void,
  onReplyDone?: () => void,
): Promise<TurnResult> {
  const channel = new Channel<ChatStreamEvent>();
  channel.onmessage = (event) => {
    if (event.done) {
      // The words are finished; the turn may still be updating the
      // brief in the background. The composer unlocks now.
      onReplyDone?.();
      return;
    }
    if (event.token) onToken(event.token);
  };
  return invoke<TurnResult>("send_message", {
    workspaceId,
    text,
    onToken: channel,
  });
}

/**
 * A polished name for a new chat from its stored first message. The
 * core reads that message itself (never text from here), redacts it,
 * and asks the chat service only once Molly's reply to it was saved;
 * otherwise, or when no model can suggest one, it returns the plain
 * first-message title.
 */
export async function suggestChatTitle(workspaceId: string): Promise<string> {
  return invoke<string>("suggest_chat_title", { workspaceId });
}

export async function stopReply(workspaceId: string): Promise<void> {
  await invoke("stop_reply", { workspaceId });
}

export async function getBrief(workspaceId: string): Promise<Brief | null> {
  return invoke<Brief | null>("get_brief", { workspaceId });
}

export async function updateBrief(
  workspaceId: string,
  brief: Brief,
): Promise<Brief> {
  return invoke<Brief>("update_brief", { workspaceId, brief });
}

export interface ConfirmResult {
  outcome:
    | "started"
    | "missingService"
    | "missingBrief"
    | "needsReferenceImage"
    | "needsApproval"
    | "alreadyRunning";
  message: string | null;
  settingsAction: string | null;
  path: string | null;
}

/** The explicit confirmation action: the only path that starts a generation. */
export async function confirmGeneration(
  workspaceId: string,
  profileId: string | null,
  approvedImageVersionId: string | null,
): Promise<ConfirmResult> {
  return invoke<ConfirmResult>("confirm_generation", {
    workspaceId,
    profileId,
    approvedImageVersionId,
  });
}

export interface ImageCardRecord {
  id: string;
  workspaceId: string;
  assetId: string | null;
  versionId: string | null;
  approvedVersionId: string | null;
  state: string;
  stage: string;
  progressPercent: number | null;
  prompt: string;
  error: string | null;
  createdAtMs: number;
  updatedAtMs: number;
}

export async function startReferenceImage(
  workspaceId: string,
): Promise<ImageCardRecord> {
  return invoke<ImageCardRecord>("start_reference_image", { workspaceId });
}

export async function commentOnImage(
  workspaceId: string,
  cardId: string,
  parentVersionId: string,
  region: Region,
  comment: string,
): Promise<ImageCardRecord> {
  return invoke<ImageCardRecord>("comment_on_image", {
    workspaceId,
    cardId,
    parentVersionId,
    region,
    comment,
  });
}

/** Stops a picture (or a change to one) still being made. Returns the
 *  card as it now stands: cancelled, or back to its earlier picture. */
export async function cancelReferenceImage(
  workspaceId: string,
  cardId: string,
): Promise<ImageCardRecord> {
  return invoke<ImageCardRecord>("cancel_reference_image", { workspaceId, cardId });
}

export async function approveImage(
  workspaceId: string,
  versionId: string,
): Promise<void> {
  await invoke("approve_image", { workspaceId, versionId });
}

export async function getImageData(versionId: string): Promise<string> {
  return invoke<string>("get_image_data", { versionId });
}

export async function listImageCards(
  workspaceId: string,
): Promise<ImageCardRecord[]> {
  return invoke<ImageCardRecord[]>("list_image_cards", { workspaceId });
}

export interface StoredMessage {
  id: string;
  workspaceId: string;
  role: string;
  content: string;
  createdAtMs: number;
}

export async function listImageCardVersions(cardId: string): Promise<string[]> {
  return invoke<string[]>("list_image_card_versions", { cardId });
}

export async function listMessages(workspaceId: string): Promise<StoredMessage[]> {
  return invoke<StoredMessage[]>("list_messages", { workspaceId });
}

export async function setTokenBudget(budgetTokens: number): Promise<void> {
  await invoke("set_llm_token_budget", { budgetTokens });
}

export async function getTokenBudget(): Promise<number | null> {
  return invoke<number | null>("get_llm_token_budget");
}

/** Imports a picked picture as a ready reference-image card. */
export async function importReferenceImage(
  workspaceId: string,
  input: { path?: string; dataBase64?: string; fileName?: string },
): Promise<ImageCardRecord> {
  return invoke<ImageCardRecord>("import_reference_image", {
    workspaceId,
    path: input.path ?? null,
    dataBase64: input.dataBase64 ?? null,
    fileName: input.fileName ?? null,
  });
}

export interface JobSummary {
  id: string;
  workspaceId: string;
  toolId: string;
  status: string;
  attempt: number;
  resultVersionId: string | null;
  lastError: string | null;
  createdAtMs: number;
}

export async function listJobs(workspaceId: string): Promise<JobSummary[]> {
  return invoke<JobSummary[]>("list_jobs", { workspaceId });
}

/** A picture card as the store reports it: the card row plus the
 *  approved version (if any) resolved from the approval table. */
export interface SnapshotImageCard extends ImageCardRecord {
  approvedVersionId: string | null;
}

/** One consistent read of everything the open chat shows. */
export interface WorkspaceSnapshot {
  messages: StoredMessage[];
  brief: Brief | null;
  assets: AssetBundleView[];
  imageCards: SnapshotImageCard[];
  /** Version ids per card id, oldest first. */
  cardVersions: Record<string, string[]>;
  jobs: JobSummary[];
}

/** Reads the open chat's whole state in one IPC call. */
export async function workspaceSnapshot(workspaceId: string): Promise<WorkspaceSnapshot> {
  return invoke<WorkspaceSnapshot>("workspace_snapshot", { workspaceId });
}

export type { DeliveryEvent };
