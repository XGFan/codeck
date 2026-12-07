import { QueryClient, QueryObserver } from "@tanstack/react-query";
import { expect, it, vi } from "vitest";
import type { IndexStatus } from "@/ipc/bindings";
import { createFollower, createSearchRefresh } from "./events";

it("a change reported while the first read is under way is read too, once that read is in", async () => {
  vi.useFakeTimers();
  const qc = new QueryClient();
  const reads: ((value: string) => void)[] = [];
  const observer = new QueryObserver(qc, {
    queryKey: ["transcript", "s"],
    queryFn: () => new Promise<string>((done) => reads.push(done)),
  });
  const stop = observer.subscribe(() => {});
  const follower = createFollower(qc);
  follower.follow("s");
  await vi.advanceTimersByTimeAsync(10);
  expect(reads).toHaveLength(1);
  reads[0]!("before the change");
  await vi.advanceTimersByTimeAsync(10);
  expect(reads).toHaveLength(2);
  reads[1]!("after it");
  await vi.advanceTimersByTimeAsync(10);
  expect(observer.getCurrentResult().data).toBe("after it");
  expect(reads).toHaveLength(2);
  stop();
  follower.dispose();
  vi.useRealTimers();
});

it("a change during a later read keeps that read and reads again after it", async () => {
  vi.useFakeTimers();
  try {
    const qc = new QueryClient();
    const reads: { done: (value: string) => void; signal: AbortSignal }[] = [];
    const observer = new QueryObserver(qc, {
      queryKey: ["transcript", "s"],
      queryFn: ({ signal }) => new Promise<string>((done) => reads.push({ done, signal })),
    });
    const stop = observer.subscribe(() => {});
    // Find in the Transcript is read again at the same pace, and is no quicker.
    const finds: { done: (value: string) => void; signal: AbortSignal }[] = [];
    const find = new QueryObserver(qc, {
      queryKey: ["find", "s"],
      queryFn: ({ signal }) => new Promise<string>((done) => finds.push({ done, signal })),
    });
    const stopFind = find.subscribe(() => {});
    const follower = createFollower(qc);
    reads[0]!.done("first");
    finds[0]!.done("first");
    await vi.advanceTimersByTimeAsync(10);
    follower.follow("s");
    await vi.advanceTimersByTimeAsync(10);
    expect(reads).toHaveLength(2);
    // On a slow link the read outlasts the throttle: the next change must not start it over.
    await vi.advanceTimersByTimeAsync(300);
    follower.follow("s");
    await vi.advanceTimersByTimeAsync(10);
    expect(reads).toHaveLength(2);
    expect(reads[1]!.signal.aborted).toBe(false);
    expect(finds).toHaveLength(2);
    expect(finds[1]!.signal.aborted).toBe(false);
    reads[1]!.done("second");
    finds[1]!.done("second");
    await vi.advanceTimersByTimeAsync(10);
    expect(reads).toHaveLength(3);
    expect(finds).toHaveLength(3);
    reads[2]!.done("third");
    await vi.advanceTimersByTimeAsync(10);
    expect(observer.getCurrentResult().data).toBe("third");
    stop();
    stopFind();
    follower.dispose();
  } finally {
    vi.useRealTimers();
  }
});

it("refreshes an open search after a commit even when the initial read is pending", async () => {
  vi.useFakeTimers();
  try {
    const qc = new QueryClient();
    const reads: ((value: string) => void)[] = [];
    const observer = new QueryObserver(qc, {
      queryKey: ["search", { query: "测试" }],
      queryFn: () => new Promise<string>((done) => reads.push(done)),
    });
    const stop = observer.subscribe(() => {});
    const refresh = createSearchRefresh(qc);
    const status: IndexStatus = {
      phase: "indexingText",
      filesTotal: 12,
      filesDone: 0,
      bytesTotal: 100,
      bytesDone: 0,
      sessionsTotal: 12,
      textReady: false,
      error: null,
    };
    refresh.status({ ...status, phase: "scanning", bytesDone: 50 });
    refresh.status(status);
    expect(reads).toHaveLength(1);
    refresh.status({ ...status, bytesDone: 60, filesDone: 8 });
    reads[0]!("empty");
    await vi.advanceTimersByTimeAsync(10);
    expect(reads).toHaveLength(2);
    reads[1]!("recent");
    await vi.advanceTimersByTimeAsync(10);
    expect(observer.getCurrentResult().data).toBe("recent");

    refresh.status({ ...status, phase: "idle", bytesDone: 100, filesDone: 12, textReady: true });
    await vi.advanceTimersByTimeAsync(500);
    expect(reads).toHaveLength(3);
    reads[2]!("complete");
    await vi.advanceTimersByTimeAsync(10);
    expect(observer.getCurrentResult().data).toBe("complete");
    stop();
    refresh.dispose();
    qc.clear();
  } finally {
    vi.useRealTimers();
  }
});
