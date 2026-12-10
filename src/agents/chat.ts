import { Channel, invoke } from "@tauri-apps/api/core";

/** One streamed token (or the final marker) from the Rust core. */
export interface ChatStreamEvent {
  token: string;
  /** Milliseconds from request start to this token; null until the first token. */
  firstTokenMs: number | null;
  elapsedMs: number;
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
