import { describe, expect, it } from "vitest";
import { ApiError } from "./api";
import { retryRateLimited, runPool } from "./importPool";

const tick = () => new Promise<void>(resolve => setTimeout(resolve, 0));

describe("runPool", () => {
  it("never runs more than limit workers at once", async () => {
    let active = 0;
    let peak = 0;
    const items = Array.from({ length: 12 }, (_, i) => i);
    const failures = await runPool(items, 4, async () => {
      active += 1;
      peak = Math.max(peak, active);
      await tick();
      active -= 1;
    }, () => {});
    expect(failures).toEqual([]);
    expect(peak).toBe(4);
  });

  it("does not retry a worker itself and collects a 429 like any other error", async () => {
    let calls = 0;
    const failures = await runPool(["a", "b"], 1, async item => {
      if (item === "a") {
        calls += 1;
        throw new ApiError(429, "RATE_LIMITED", "Slow down");
      }
    }, () => {});
    expect(calls).toBe(1);
    expect(failures.map(f => [f.item, f.error.message])).toEqual([["a", "Slow down"]]);
  });

  it("collects other failures and continues", async () => {
    const seen: string[] = [];
    const failures = await runPool(["a", "b", "c"], 2, async item => {
      seen.push(item);
      if (item === "b") throw new ApiError(500, "INTERNAL", "Boom");
      if (item === "c") throw "not an error object";
    }, () => {});
    expect(seen.sort()).toEqual(["a", "b", "c"]);
    expect(failures.map(f => [f.item, f.error.message])).toEqual([
      ["b", "Boom"],
      ["c", "not an error object"],
    ]);
    expect(failures.every(f => f.error instanceof Error)).toBe(true);
  });

  it("reports progress for every item", async () => {
    const progress: [number, number][] = [];
    await runPool(["a", "b", "c"], 2, async item => {
      if (item === "b") throw new Error("fail");
    }, (done, total) => progress.push([done, total]));
    expect(progress).toEqual([[0, 3], [1, 3], [2, 3], [3, 3]]);
  });

  it("starts no new item once the signal is aborted", async () => {
    const controller = new AbortController();
    const started: string[] = [];
    const failures = await runPool(["a", "b", "c", "d"], 1, async item => {
      started.push(item);
      if (item === "b") controller.abort();
    }, () => {}, controller.signal);
    expect(started).toEqual(["a", "b"]);
    expect(failures).toEqual([]);
  });

  it("starts nothing when the signal is already aborted", async () => {
    const controller = new AbortController();
    controller.abort();
    const started: string[] = [];
    await runPool(["a", "b"], 2, async item => { started.push(item); }, () => {}, controller.signal);
    expect(started).toEqual([]);
  });

  it("handles an empty list", async () => {
    const progress: [number, number][] = [];
    expect(await runPool([], 4, async () => {}, (d, t) => progress.push([d, t]))).toEqual([]);
    expect(progress).toEqual([[0, 0]]);
  });
});

describe("retryRateLimited", () => {
  const limited = (retryAfterSeconds?: number) => {
    const err = new ApiError(429, "RATE_LIMITED", "Slow down");
    err.retryAfterSeconds = retryAfterSeconds;
    return err;
  };

  it("returns the value of a request that succeeds first time", async () => {
    const waits: number[] = [];
    const value = await retryRateLimited(async () => "done", { sleep: async ms => { waits.push(ms); } });
    expect(value).toBe("done");
    expect(waits).toEqual([]);
  });

  it("retries 429 using Retry-After", async () => {
    const waits: number[] = [];
    let calls = 0;
    const value = await retryRateLimited(async () => {
      calls += 1;
      if (calls === 1) throw limited(7);
      return calls;
    }, { sleep: async ms => { waits.push(ms); } });
    expect(value).toBe(2);
    expect(waits).toEqual([7000]);
  });

  it("defaults to 2 seconds, doubles per retry and caps a server wait at 60 seconds", async () => {
    const waits: number[] = [];
    let calls = 0;
    await retryRateLimited(async () => {
      calls += 1;
      if (calls <= 3) throw limited();
      if (calls === 4) throw limited(3600);
    }, { sleep: async ms => { waits.push(ms); } });
    expect(waits).toEqual([2000, 4000, 8000, 60000]);
  });

  it("waits at least one second when the server says Retry-After 0", async () => {
    const waits: number[] = [];
    let calls = 0;
    await retryRateLimited(async () => {
      calls += 1;
      if (calls === 1) throw limited(0);
    }, { sleep: async ms => { waits.push(ms); } });
    expect(waits).toEqual([1000]);
  });

  it("throws the 429 after the last retry", async () => {
    const waits: number[] = [];
    let calls = 0;
    await expect(retryRateLimited(async () => {
      calls += 1;
      throw limited();
    }, { sleep: async ms => { waits.push(ms); } })).rejects.toMatchObject({ status: 429, message: "Slow down" });
    expect(calls).toBe(6);
    expect(waits).toEqual([2000, 4000, 8000, 16000, 32000]);
  });

  it("honours maxRetries", async () => {
    let calls = 0;
    await expect(retryRateLimited(async () => {
      calls += 1;
      throw limited();
    }, { sleep: async () => {}, maxRetries: 1 })).rejects.toBeInstanceOf(ApiError);
    expect(calls).toBe(2);
  });

  it("does not retry other errors", async () => {
    let calls = 0;
    await expect(retryRateLimited(async () => {
      calls += 1;
      throw new ApiError(500, "INTERNAL", "Boom");
    }, { sleep: async () => {} })).rejects.toMatchObject({ status: 500 });
    await expect(retryRateLimited(async () => { throw new Error("plain"); })).rejects.toThrow("plain");
    expect(calls).toBe(1);
  });

  describe("with an AbortSignal", () => {
    it("makes no request when already aborted", async () => {
      const controller = new AbortController();
      controller.abort();
      let calls = 0;
      await expect(retryRateLimited(async () => { calls += 1; }, { signal: controller.signal }))
        .rejects.toMatchObject({ name: "AbortError" });
      expect(calls).toBe(0);
    });

    it("ends a retry wait at once and does not retry", async () => {
      const controller = new AbortController();
      let calls = 0;
      let waiting: () => void = () => {};
      const sleep = () => new Promise<void>(resolve => { waiting = resolve; });
      const run = retryRateLimited(async () => {
        calls += 1;
        throw limited(30);
      }, { sleep, signal: controller.signal });
      await new Promise(resolve => setTimeout(resolve, 0));
      controller.abort();
      await expect(run).rejects.toMatchObject({ name: "AbortError" });
      waiting();
      await new Promise(resolve => setTimeout(resolve, 0));
      expect(calls).toBe(1);
    });

    it("does not retry a request that failed because it was aborted", async () => {
      const controller = new AbortController();
      let calls = 0;
      await expect(retryRateLimited(async () => {
        calls += 1;
        controller.abort();
        throw limited(1);
      }, { sleep: async () => {}, signal: controller.signal })).rejects.toMatchObject({ name: "AbortError" });
      expect(calls).toBe(1);
    });
  });
});
