/**
 * Which saved chat connection Molly will chat through — the one
 * piece of state the home banner depends on. Pure so the rule is
 * testable without rendering: the banner shows only when this
 * returns null. Picture and 3D services never count here.
 */

export interface ChatProfileLike {
  id: string;
  kind: string;
  modelId: string | null;
  activeChat?: boolean;
}

export interface SelectedChat {
  profileId: string;
  modelId: string;
}

function usable(p: ChatProfileLike): boolean {
  return p.kind === "chat" && (p.modelId?.trim().length ?? 0) > 0;
}

/**
 * The chat profile in use: the user's explicit in-app selection
 * wins when it still names a saved model, then the persisted
 * active choice, then the first saved chat connection naming a
 * model. Null when no vision chat model is connected/selected.
 */
export function selectChatProfile<T extends ChatProfileLike>(
  profiles: T[],
  selected: SelectedChat | null,
): T | null {
  if (selected) {
    const found = profiles.find(
      (p) => p.id === selected.profileId && p.modelId === selected.modelId,
    );
    if (found && usable(found)) return found;
  }
  return (
    profiles.find((p) => usable(p) && p.activeChat) ??
    profiles.find(usable) ??
    null
  );
}

/**
 * The plain fallback name for a chat, from the user's own first
 * message (the redacted text the core saved): trimmed, whitespace
 * collapsed to single spaces, capped at 60 characters. Empty when
 * the message was blank. Normally the core's polished title
 * (`suggestChatTitle`) is used; this is the fallback when that call
 * cannot be made.
 */
export function chatTitleFromUserText(text: string): string {
  return text.trim().replace(/\s+/g, " ").slice(0, 60);
}

/** True the moment a chat model is connected and selected. */
export function hasConnectedChatModel(
  profiles: ChatProfileLike[],
  selected: SelectedChat | null,
): boolean {
  return selectChatProfile(profiles, selected) !== null;
}

/**
 * The chat to open when the app starts. The app always starts on
 * the home screen, so this is null in normal use. Only the
 * dev-only screenshot seed (`?screen=…` under `tauri:dev`) opens
 * the most recent started chat, because its captures need one.
 */
export function startupChatId(
  workspaces: readonly { id: string; messageCount?: number | null }[],
  devSeed: string | null,
): string | null {
  if (devSeed === null) return null;
  return workspaces.find((w) => (w.messageCount ?? 0) > 0)?.id ?? null;
}
