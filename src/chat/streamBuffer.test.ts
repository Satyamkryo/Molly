import { describe, expect, it, vi } from "vitest";
import { createTokenBatcher } from "./streamBuffer";

describe("createTokenBatcher", () => {
  it("joins tokens arriving inside one interval into a single push", () => {
    vi.useFakeTimers();
    const pushes: string[] = [];
    const batcher = createTokenBatcher((text) => pushes.push(text), 40);
    batcher.add("Hello");
    batcher.add(", ");
    batcher.add("world");
    expect(pushes).toEqual([]);
    vi.advanceTimersByTime(40);
    expect(pushes).toEqual(["Hello, world"]);
    vi.useRealTimers();
  });

  it("keeps batching across intervals without dropping or reordering text", () => {
    vi.useFakeTimers();
    const pushes: string[] = [];
    const batcher = createTokenBatcher((text) => pushes.push(text), 40);
    batcher.add("a");
    vi.advanceTimersByTime(40);
    batcher.add("b");
    batcher.add("c");
    vi.advanceTimersByTime(40);
    expect(pushes).toEqual(["a", "bc"]);
    expect(pushes.join("")).toBe("abc");
    vi.useRealTimers();
  });

  it("flush pushes immediately and leaves no trailing timer update", () => {
    vi.useFakeTimers();
    const pushes: string[] = [];
    const batcher = createTokenBatcher((text) => pushes.push(text), 40);
    batcher.add("last words");
    batcher.flush();
    expect(pushes).toEqual(["last words"]);
    vi.advanceTimersByTime(200);
    expect(pushes).toEqual(["last words"]);
    vi.useRealTimers();
  });

  it("flushing with nothing buffered pushes nothing", () => {
    const pushes: string[] = [];
    const batcher = createTokenBatcher((text) => pushes.push(text));
    batcher.flush();
    batcher.add("");
    batcher.flush();
    expect(pushes).toEqual([]);
  });

  it("cancel drops buffered text and stops the timer", () => {
    vi.useFakeTimers();
    const pushes: string[] = [];
    const batcher = createTokenBatcher((text) => pushes.push(text), 40);
    batcher.add("abandoned");
    batcher.cancel();
    vi.advanceTimersByTime(200);
    expect(pushes).toEqual([]);
    vi.useRealTimers();
  });
});
