import { describe, expect, it, vi } from "vitest";

import { createSerialPoll } from "./serialPoll";

const deferred = <T,>() => {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((r) => (resolve = r));
  return { promise, resolve };
};

describe("createSerialPoll", () => {
  it("skips a tick while the previous call is still in flight", async () => {
    const first = deferred<string>();
    const fetcher = vi.fn<() => Promise<string>>().mockReturnValueOnce(first.promise).mockResolvedValue("later");
    const seen: string[] = [];
    const poll = createSerialPoll(fetcher, (value) => seen.push(value));
    poll.tick();
    poll.tick();
    expect(fetcher).toHaveBeenCalledTimes(1);
    first.resolve("first");
    await first.promise;
    await Promise.resolve();
    poll.tick();
    expect(fetcher).toHaveBeenCalledTimes(2);
    await Promise.resolve();
    await Promise.resolve();
    expect(seen).toEqual(["first", "later"]);
  });
  it("drops a result that lands after stop (unmount)", async () => {
    const pending = deferred<string>();
    const seen: string[] = [];
    const poll = createSerialPoll(() => pending.promise, (value) => seen.push(value));
    poll.tick();
    poll.stop();
    pending.resolve("late");
    await pending.promise;
    await Promise.resolve();
    expect(seen).toEqual([]);
  });
  it("keeps polling after a failed call", async () => {
    const fetcher = vi.fn<() => Promise<string>>().mockRejectedValueOnce(new Error("x")).mockResolvedValue("ok");
    const seen: string[] = [];
    const poll = createSerialPoll(fetcher, (value) => seen.push(value));
    poll.tick();
    await new Promise((r) => setTimeout(r, 0));
    poll.tick();
    await new Promise((r) => setTimeout(r, 0));
    expect(seen).toEqual(["ok"]);
  });
});
