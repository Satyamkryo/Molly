/**
 * Batches streamed chat tokens into one state update per short
 * interval. Providers can emit many small deltas per second; pushing
 * each one into React re-renders the whole screen (transcript,
 * sidebar, viewer) that often. The visible text is identical either
 * way — only the update rate changes. `flush` must be called when
 * the reply ends so no trailing words land after `reply_ended`.
 */
export interface TokenBatcher {
  add: (token: string) => void;
  /** Pushes anything buffered now and stops the pending timer. */
  flush: () => void;
  /** Drops anything buffered (the reply is being abandoned). */
  cancel: () => void;
}

export function createTokenBatcher(
  push: (text: string) => void,
  intervalMs = 40,
): TokenBatcher {
  let pending = "";
  let timer: ReturnType<typeof setTimeout> | null = null;

  const flush = () => {
    if (timer !== null) {
      clearTimeout(timer);
      timer = null;
    }
    if (!pending) return;
    const text = pending;
    pending = "";
    push(text);
  };

  return {
    add(token: string) {
      if (!token) return;
      pending += token;
      if (timer === null) timer = setTimeout(flush, intervalMs);
    },
    flush,
    cancel() {
      if (timer !== null) {
        clearTimeout(timer);
        timer = null;
      }
      pending = "";
    },
  };
}
