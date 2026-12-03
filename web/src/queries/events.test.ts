import { QueryClient, QueryObserver } from "@tanstack/react-query";
import { expect, it, vi } from "vitest";
import { createFollower } from "./events";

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
