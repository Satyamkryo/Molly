/**
 * Rules for Molly's background update after a reply (the brief, her
 * questions and any app action), kept apart from the screen code so
 * they can be tested: which chat is still waiting for one, whether
 * one belongs to an older message, and what an update for a chat that
 * is not on screen may do.
 */

/** Chats whose newest reply still has a background update coming:
 *  chat id to that reply's turn number. */
export type PendingTurns = Record<string, number>;

/** The reply for `turn` is out and an update for it will follow.
 *  `lastArrived` is the newest turn whose update already came: an
 *  update can beat its own turn's result here. */
export function turnAwaitingBrief(
  pending: PendingTurns,
  chatId: string,
  turn: number,
  lastArrived: number,
): PendingTurns {
  if (lastArrived >= turn) return pending;
  return { ...pending, [chatId]: turn };
}

/** The update for `turn` arrived. A newer turn keeps waiting. */
export function briefArrived(pending: PendingTurns, chatId: string, turn: number): PendingTurns {
  const waitingFor = pending[chatId];
  if (waitingFor === undefined || waitingFor > turn) return pending;
  const next = { ...pending };
  delete next[chatId];
  return next;
}

/** Whether an update belongs to a message the user has already moved
 *  on from: its questions must not come back, and it must not move
 *  the user to another screen. */
export function isOlderTurn(turn: number, newestTurn: number, newerReplyRunning: boolean): boolean {
  return newerReplyRunning || turn < newestTurn;
}

export type OffscreenPlan = "run" | "start_picture" | "reload_connections" | "skip";

/** What an app action does when it arrives for a chat that is not on
 *  screen. It is decided once, on arrival, and never again when the
 *  chat is opened: a picture must not start twice, and opening a chat
 *  must not throw the user to another screen. */
export function offscreenActionPlan(action: string): OffscreenPlan {
  switch (action) {
    case "create_reference_image":
      return "start_picture";
    case "add_connection":
      return "reload_connections";
    case "open_settings":
    case "open_gallery":
    case "new_chat":
      return "skip";
    default:
      return "run";
  }
}
