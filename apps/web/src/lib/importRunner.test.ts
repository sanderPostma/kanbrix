import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ApiError } from "./api";
import {
  EMAIL,
  FakeServer,
  RUN,
  TOKEN,
  WS,
  credentials,
  fail,
  makeRun,
  networkError,
  ok,
  step,
  type Handler,
} from "./importRunsFake";
import type { ImportRun, RunStatus } from "./importRuns";
import { driveRun, startRun, type RunnerStop, type RunnerWait } from "./importRunner";

beforeEach(() => {
  vi.useFakeTimers();
  vi.setSystemTime(0);
});
afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

/** Moves the fake clock until the promise settles. */
async function settle<T>(promise: Promise<T>, limitMs = 3_600_000): Promise<T> {
  let state: { value: T } | { error: unknown } | undefined;
  promise.then(
    value => {
      state = { value };
    },
    error => {
      state = { error };
    },
  );
  for (let elapsed = 0; !state && elapsed < limitMs; elapsed += 100) await vi.advanceTimersByTimeAsync(100);
  if (!state) throw new Error("did not settle");
  if ("error" in state) throw state.error;
  return state.value;
}

type Events = { runs: ImportRun[]; waits: RunnerWait[]; log: unknown[] };

function start(over: { lanes?: number; signal?: AbortSignal } = {}) {
  const events: Events = { runs: [], waits: [], log: [] };
  const controller = new AbortController();
  const promise = driveRun({
    workspaceId: WS,
    runId: RUN,
    credentials,
    lanes: over.lanes,
    signal: over.signal ?? controller.signal,
    onRun: run => events.runs.push(run),
    onWait: wait => events.waits.push(wait),
  });
  return { promise, events, controller };
}

const times = (server: FakeServer) => server.calls("step").map(call => call.at);
const gaps = (list: number[]) => list.slice(1).map((at, i) => at - list[i]);

/** A server with `total` units of work, each step doing one in `ms`. */
function working(server: FakeServer, total: number, ms = 500, answer: Partial<{ phase: string }> = {}) {
  let left = total;
  const handler: Handler = async (_call, _i, ctx) => {
    if (left === 0) return step({ status: "finished", units: 0 });
    left -= 1;
    await ctx.delay(ms);
    if (left === 0) server.run = { ...server.run, status: "finished" };
    return step({ status: left === 0 ? "finished" : "importing", units: 1, ...answer });
  };
  return server.on("step", handler);
}

describe("driveRun", () => {
  it("runs four lanes until done", async () => {
    const server = working(new FakeServer(), 20).install();
    const { promise, events } = start();
    const stop = await settle(promise);
    expect(stop.kind).toBe("done");
    expect(stop.kind === "done" && stop.run.status).toBe("finished");
    expect(server.peak.step).toBe(4);
    expect(server.calls("step")[0].body).toEqual({ email: EMAIL, token: TOKEN });
    expect(events.runs[events.runs.length - 1]).toBe(stop.kind === "done" ? stop.run : undefined);
    expect(vi.getTimerCount()).toBe(0);
  });

  it("uses as many lanes as asked", async () => {
    const server = working(new FakeServer(), 12).install();
    await settle(start({ lanes: 2 }).promise);
    expect(server.peak.step).toBe(2);
  });

  it("uses one lane while the run is listing", async () => {
    const server = new FakeServer(makeRun({ status: "listing" }));
    let listed = 0;
    let scanned = 8;
    const listingPeak = { value: 0 };
    server.on("step", async (_call, _i, ctx) => {
      if (server.run.status === "listing") {
        listingPeak.value = Math.max(listingPeak.value, server.inFlight.step);
        await ctx.delay(500);
        listed += 1;
        if (listed === 3) server.run = { ...server.run, status: "scanning" };
        return step({ status: server.run.status, phase: "listing" });
      }
      scanned -= 1;
      await ctx.delay(500);
      if (scanned <= 0) server.run = { ...server.run, status: "ready" };
      return step({ status: scanned <= 0 ? "ready" : "scanning", phase: "scanning" });
    });
    server.install();
    const stop = await settle(start().promise);
    expect(stop.kind).toBe("done");
    expect(listingPeak.value).toBe(1);
    expect(server.peak.step).toBe(4);
    expect(listed).toBe(3);
  });

  it("waits as long as the server asks, in every lane, and says so", async () => {
    const server = new FakeServer();
    let left = 8;
    server.on("step", async (_call, index) => {
      if (index < 4) return step({ units: 0, wait_seconds: 7, wait_reason: "rate_limited" });
      left -= 1;
      if (left <= 0) server.run = { ...server.run, status: "finished" };
      return step({ status: left <= 0 ? "finished" : "importing" });
    });
    server.install();
    const { promise, events } = start();
    await settle(promise);
    const at = times(server);
    expect(at.slice(0, 4)).toEqual([0, 0, 0, 0]);
    expect(at.slice(4, 8)).toEqual([7000, 7000, 7000, 7000]);
    expect(events.waits.some(wait => wait.reason === "rate_limited" && wait.seconds === 7 && wait.until === 7000)).toBe(true);
  });

  it("makes only the lane wait that is told the work is busy", async () => {
    const server = new FakeServer();
    let left = 1000;
    server.on("step", async (_call, index, ctx) => {
      if (index === 0) return step({ units: 0, wait_seconds: 5, wait_reason: "busy" });
      await ctx.delay(1000);
      left -= 1;
      return step({ status: left <= 0 ? "finished" : "importing" });
    });
    server.install();
    const { promise, controller, events } = start();
    await vi.advanceTimersByTimeAsync(4999);
    expect(times(server).filter(at => at < 5000)).toHaveLength(16);
    await vi.advanceTimersByTimeAsync(1);
    expect(times(server).filter(at => at === 5000)).toHaveLength(4);
    expect(events.waits).toContainEqual({ reason: "busy", seconds: 5, until: 5000 });
    controller.abort();
    await settle(promise);
  });

  it("doubles the wait when the server gives no Retry-After and repeats itself", async () => {
    const server = new FakeServer();
    server.on("step", () => step({ units: 0, wait_seconds: 2, wait_reason: "rate_limited" })).install();
    const { promise, controller } = start({ lanes: 1 });
    await vi.advanceTimersByTimeAsync(300_000);
    controller.abort();
    await settle(promise);
    expect(gaps(times(server)).slice(0, 8)).toEqual([2000, 4000, 8000, 16000, 32000, 60000, 60000, 60000]);
  });

  it("keeps a longer wait the server asks for", async () => {
    const server = new FakeServer();
    server.on("step", () => step({ units: 0, wait_seconds: 30, wait_reason: "rate_limited" })).install();
    const { promise, controller } = start({ lanes: 1 });
    await vi.advanceTimersByTimeAsync(100_000);
    controller.abort();
    await settle(promise);
    expect(gaps(times(server)).slice(0, 3)).toEqual([30000, 30000, 30000]);
  });

  it("starts the doubling again after a step that did units", async () => {
    const server = new FakeServer();
    const script = [
      step({ units: 0, wait_seconds: 2, wait_reason: "rate_limited" }),
      step({ units: 0, wait_seconds: 2, wait_reason: "rate_limited" }),
      step({ units: 1 }),
      step({ units: 0, wait_seconds: 2, wait_reason: "rate_limited" }),
      step({ status: "finished", units: 1 }),
    ];
    server.on("step", (_call, index) => script[index]).install();
    const stop = await settle(start({ lanes: 1 }).promise);
    expect(stop.kind).toBe("done");
    expect(gaps(times(server))).toEqual([2000, 4000, 0, 2000]);
  });

  it("counts four lanes that are limited together as one rate limit", async () => {
    const server = new FakeServer();
    server.on("step", () => step({ units: 0, wait_seconds: 2, wait_reason: "rate_limited" })).install();
    const { promise, controller } = start();
    await vi.advanceTimersByTimeAsync(7000);
    controller.abort();
    await settle(promise);
    expect([...new Set(times(server))]).toEqual([0, 2000, 6000]);
  });

  it("waits two seconds when an importing run gives no work and no wait", async () => {
    const server = new FakeServer();
    server.on("step", () => step({ units: 0 })).install();
    const { promise, controller } = start({ lanes: 1 });
    await vi.advanceTimersByTimeAsync(10_000);
    controller.abort();
    await settle(promise);
    expect(gaps(times(server)).slice(0, 4)).toEqual([2000, 2000, 2000, 2000]);
  });

  it.each<[RunStatus]>([["ready"], ["finished"], ["cancelled"]])("is done when a step says %s", async status => {
    const server = new FakeServer();
    server.on("step", () => step({ status, units: 0 })).install();
    const stop = await settle(start().promise);
    expect(stop.kind).toBe("done");
  });

  it("is done when the poll finds the run cancelled", async () => {
    const server = new FakeServer();
    server.on("step", (_call, _i, ctx) => ctx.delay(10_000).then(() => step({ units: 1 })));
    server.on("get", call => ok(call.at >= 3000 ? makeRun({ status: "cancelled" }) : makeRun()));
    server.install();
    const stop = await settle(start().promise);
    expect(stop.kind === "done" && stop.run.status).toBe("cancelled");
  });

  it("lets a lane that hears busy again and again wait 1, 2, 4 and then 5 seconds", async () => {
    const server = new FakeServer();
    const busy = step({ units: 0, wait_seconds: 1, wait_reason: "busy" });
    const script = [busy, busy, busy, busy, busy, step({ units: 1 }), busy, busy, step({ status: "finished" })];
    server.on("step", (_call, index) => script[index]).install();
    await settle(start({ lanes: 1 }).promise);
    expect(gaps(times(server))).toEqual([1000, 2000, 4000, 5000, 5000, 0, 1000, 2000]);
  });

  it("starts the waits of a busy lane again when another lane worked", async () => {
    const server = new FakeServer();
    const lane: Record<string, number[]> = { busy: [] };
    let working = false;
    server.on("step", async (call, _index, ctx) => {
      // One lane works once, after 20 seconds; the other one only hears busy.
      if (!working) {
        working = true;
        await ctx.delay(20_500);
        return step({ units: 1, wait_seconds: 600, wait_reason: "busy" });
      }
      lane.busy.push(call.at);
      return step({ units: 0, wait_seconds: 1, wait_reason: "busy" });
    });
    server.install();
    const { promise, controller } = start({ lanes: 2 });
    await vi.advanceTimersByTimeAsync(30_000);
    controller.abort();
    await settle(promise);
    expect(gaps(lane.busy)).toEqual([1000, 2000, 4000, 5000, 5000, 5000, 1000, 2000, 4000]);
  });

  it("does not spin when it is told to wait no time at all", async () => {
    const server = new FakeServer();
    server.on("step", () => fail(429, "AUTH_BUSY", "Please retry shortly", { "retry-after": "0" })).install();
    const { promise, controller } = start({ lanes: 1 });
    await vi.advanceTimersByTimeAsync(10_000);
    controller.abort();
    await settle(promise);
    expect(gaps(times(server))).toEqual([2000, 4000]);
  });

  it("waits also when the wait is longer than a timer of the browser can be", async () => {
    const server = new FakeServer();
    server.on("step", () => step({ units: 0, wait_seconds: 3_000_000, wait_reason: "rate_limited" })).install();
    const { promise, controller } = start({ lanes: 1 });
    await vi.advanceTimersByTimeAsync(10_000);
    controller.abort();
    await settle(promise);
    expect(server.calls("step")).toHaveLength(1);
  });

  describe("the last read", () => {
    it("works on when the run is at work after all, with every lane", async () => {
      const server = new FakeServer();
      let left = 12;
      server.on("step", async (_call, index, ctx) => {
        if (index < 4) return step({ status: "ready", units: 0 });
        await ctx.delay(500);
        left -= 1;
        return step({ status: left <= 0 ? "finished" : "importing" });
      });
      server.on("get", () => ok(makeRun({ status: left <= 0 ? "finished" : "importing" })));
      server.install();
      const { promise, events } = start();
      const stop = await settle(promise, 60_000);
      expect(stop.kind === "done" && stop.run.status).toBe("finished");
      expect(server.peak.step).toBe(4);
      expect(events.runs.some(run => run.status === "importing")).toBe(true);
    });

    it("brings the other lanes in when only one was reading the list", async () => {
      const server = new FakeServer(makeRun({ status: "listing" }));
      let left = 12;
      server.on("step", async (_call, index, ctx) => {
        if (index === 0) {
          server.on("get", () => ok(makeRun({ status: left <= 0 ? "finished" : "importing" })));
          return step({ status: "ready", phase: "listing" });
        }
        await ctx.delay(500);
        left -= 1;
        return step({ status: left <= 0 ? "finished" : "importing" });
      });
      server.install();
      const stop = await settle(start().promise, 60_000);
      expect(stop.kind === "done" && stop.run.status).toBe("finished");
      expect(server.peak.step).toBe(4);
    });

    it("does not let a step that fails meanwhile stop the run", async () => {
      const server = new FakeServer();
      server.on("step", async (_call, index, ctx) => {
        if (index === 0) return step({ status: "finished" });
        await ctx.delay(50);
        return fail(409, "IMPORT_STOPPED", "This run is not at work.");
      });
      server.on("get", async (_call, index, ctx) => {
        if (index === 0) return ok(makeRun());
        await ctx.delay(200);
        return ok(makeRun({ status: "finished" }));
      });
      server.install();
      const stop = await settle(start().promise);
      expect(stop.kind === "done" && stop.run.status).toBe("finished");
    });
  });

  describe("errors of a step", () => {
    it("waits a time from the list when a failure comes late, after others have worked again", async () => {
      const server = new FakeServer();
      server.on("step", async (_call, index, ctx) => {
        if (index === 0) {
          await ctx.delay(5000);
          return fail(500, "INTERNAL_ERROR", "Boom");
        }
        if (index === 1) return fail(500, "INTERNAL_ERROR", "Boom");
        await ctx.delay(1000);
        return step({ status: index > 12 ? "finished" : "importing" });
      });
      server.install();
      const { promise, events } = start({ lanes: 2 });
      await settle(promise);
      expect(events.waits.map(wait => wait.seconds)).toEqual([2, 2]);
      expect(events.waits.every(wait => Number.isFinite(wait.until))).toBe(true);
    });

    it("gives a step up that never ends, after a minute, and counts it as a failure", async () => {
      const server = new FakeServer();
      server.on("step", (_call, index) => (index === 0 ? new Promise<never>(() => undefined) : step({ status: "finished" }))).install();
      const { promise, events } = start({ lanes: 1 });
      const stop = await settle(promise);
      expect(stop.kind).toBe("done");
      expect(times(server)).toEqual([0, 62_000]);
      expect(events.waits).toEqual([{ reason: "unavailable", seconds: 2, until: 62_000 }]);
    });

    it("stops every lane on bad credentials, kind credentials, and cuts the other requests", async () => {
      const server = new FakeServer();
      server.on("step", async (_call, index, ctx) => {
        if (index === 0) {
          await ctx.delay(500);
          return fail(400, "SOURCE_CREDENTIALS", "The source did not accept the credentials.");
        }
        await ctx.delay(30_000);
        return step();
      });
      server.install();
      const stop = await settle(start().promise);
      expect(stop).toEqual({ kind: "credentials", message: "The source did not accept the credentials." });
      expect(Date.now()).toBeLessThan(30_000);
      expect(server.calls("step")).toHaveLength(4);
      expect(server.calls("step").slice(1).every(call => call.signal?.aborted)).toBe(true);
      expect(vi.getTimerCount()).toBe(0);
    });

    it("backs off 2, 4, 8, 16 and 30 seconds for all lanes and gives up on the sixth failure in a row", async () => {
      const server = new FakeServer();
      const failures = [
        fail(400, "SOURCE_UNAVAILABLE", "The source could not be reached."),
        fail(500, "INTERNAL_ERROR", "Boom"),
        fail(503, "UNAVAILABLE", "Down"),
        fail(502, "BAD_GATEWAY", "Gateway"),
        fail(400, "SOURCE_UNAVAILABLE", "The source could not be reached."),
        fail(500, "INTERNAL_ERROR", "Boom"),
      ];
      server.on("step", (_call, index) => failures[index]).install();
      const stop = await settle(start({ lanes: 1 }).promise);
      expect(stop.kind).toBe("unavailable");
      expect(gaps(times(server))).toEqual([2000, 4000, 8000, 16000, 30000]);
      expect(server.calls("step")).toHaveLength(6);
    });

    it("does not say a number in the message of a stop for failures in a row", async () => {
      const server = new FakeServer();
      server.on("step", () => fail(500, "INTERNAL_ERROR", "Boom")).install();
      const stop = await settle(start({ lanes: 1 }).promise);
      expect(stop.kind).toBe("unavailable");
      expect(stop.kind !== "done" && stop.message).not.toMatch(/\d|\b(five|six|5|6)\b/i);
    });

    it("counts a network error as a failure", async () => {
      const server = new FakeServer();
      server.on("step", () => {
        throw networkError();
      }).install();
      const events: Events = { runs: [], waits: [], log: [] };
      const stop = await settle(
        driveRun({ workspaceId: WS, runId: RUN, credentials, lanes: 1, signal: new AbortController().signal, onRun: run => events.runs.push(run), onWait: wait => events.waits.push(wait) }),
      );
      expect(stop.kind).toBe("unavailable");
      expect(server.calls("step")).toHaveLength(6);
      expect(events.waits.map(wait => [wait.reason, wait.seconds])).toEqual([
        ["unavailable", 2],
        ["unavailable", 4],
        ["unavailable", 8],
        ["unavailable", 16],
        ["unavailable", 30],
      ]);
    });

    it("counts lanes that fail together as one failure", async () => {
      const server = new FakeServer();
      server.on("step", () => fail(500, "INTERNAL_ERROR", "Boom")).install();
      const stop = await settle(start().promise);
      expect(stop.kind).toBe("unavailable");
      expect(server.calls("step")).toHaveLength(24);
      expect([...new Set(times(server))]).toEqual([0, 2000, 6000, 14000, 30000, 60000]);
    });

    it("starts the count again after a step that did units", async () => {
      const server = new FakeServer();
      const down = fail(500, "INTERNAL_ERROR", "Boom");
      const script = [down, down, down, down, down, step({ units: 1 }), down, down, down, down, down, step({ status: "finished", units: 1 })];
      server.on("step", (_call, index) => script[index]).install();
      const stop = await settle(start({ lanes: 1 }).promise);
      expect(stop.kind).toBe("done");
      expect(gaps(times(server))).toEqual([2000, 4000, 8000, 16000, 30000, 0, 2000, 4000, 8000, 16000, 30000]);
    });

    it("does not reset the count on a step that did no units", async () => {
      const server = new FakeServer();
      const down = fail(500, "INTERNAL_ERROR", "Boom");
      const idle = step({ units: 0, wait_seconds: 1, wait_reason: "busy" });
      const script = [down, down, idle, down, down, down, down];
      server.on("step", (_call, index) => script[index]).install();
      const stop = await settle(start({ lanes: 1 }).promise);
      expect(stop.kind).toBe("unavailable");
      expect(server.calls("step")).toHaveLength(7);
    });

    it("stops with kind conflict, the message and the code of the server on 409", async () => {
      const server = new FakeServer();
      server.on("step", () => fail(409, "CONFLICT", "The destination changed.")).install();
      const stop = await settle(start().promise);
      expect(stop).toEqual({ kind: "conflict", code: "CONFLICT", message: "The destination changed." });
      expect(server.calls("step")).toHaveLength(4);
    });

    it.each(["IMPORT_COLUMN_MISSING", "IMPORT_PROJECT_ARCHIVED"])("hands the code %s on, so a page need not read the message", async code => {
      const server = new FakeServer();
      server.on("step", () => fail(409, code, "Say it in words.")).install();
      const stop = await settle(start().promise);
      expect(stop).toEqual({ kind: "conflict", code, message: "Say it in words." });
    });

    it.each([[401], [403], [404]])("stops with kind forbidden on %i of Kanbrix itself", async code => {
      const server = new FakeServer();
      server.on("step", () => fail(code, "FORBIDDEN", "No access")).install();
      const stop = await settle(start().promise);
      expect(stop).toEqual({ kind: "forbidden", message: "No access" });
    });

    it("waits as Kanbrix says on its own 429, in every lane", async () => {
      const server = new FakeServer();
      let left = 8;
      server.on("step", (_call, index) => {
        if (index < 4) return fail(429, "AUTH_BUSY", "Please retry shortly", { "retry-after": "9" });
        left -= 1;
        return step({ status: left <= 0 ? "finished" : "importing" });
      });
      server.install();
      const { promise, events } = start();
      await settle(promise);
      expect(times(server).slice(4, 8)).toEqual([9000, 9000, 9000, 9000]);
      expect(events.waits.some(wait => wait.reason === "kanbrix_busy" && wait.seconds === 9)).toBe(true);
    });

    it("waits 2, 4 seconds on repeated 429 without Retry-After", async () => {
      const server = new FakeServer();
      server.on("step", () => fail(429, "AUTH_BUSY", "Please retry shortly")).install();
      const { promise, controller } = start({ lanes: 1 });
      await vi.advanceTimersByTimeAsync(20_000);
      controller.abort();
      await settle(promise);
      expect(gaps(times(server)).slice(0, 3)).toEqual([2000, 4000, 8000]);
    });

    it("stops with kind failed and the message of the server on any other error, and never rejects", async () => {
      const server = new FakeServer();
      server.on("step", () => fail(400, "BAD_REQUEST", "An API token is required")).install();
      const stop = await settle(start().promise);
      expect(stop).toEqual({ kind: "failed", message: "An API token is required" });
      expect(vi.getTimerCount()).toBe(0);
    });

    it("stops with kind failed on a 422 as well", async () => {
      const server = new FakeServer();
      server.on("step", () => fail(422, "VALIDATION_ERROR", "Not valid")).install();
      const stop = await settle(start().promise);
      expect(stop).toEqual({ kind: "failed", message: "Not valid" });
    });
  });

  describe("polling", () => {
    it("gives a fresh run every 3 seconds while lanes work, and once at the end", async () => {
      const server = new FakeServer();
      let polls = 0;
      server.on("get", () => {
        polls += 1;
        return ok({ ...server.run, total: polls });
      });
      let left = 20;
      server.on("step", async (_call, _i, ctx) => {
        await ctx.delay(2500);
        left -= 1;
        return step({ status: left <= 0 ? "finished" : "importing" });
      });
      server.install();
      const { promise, events } = start({ lanes: 1 });
      const stop = await settle(promise);
      const at = server.calls("get").map(call => call.at);
      expect(at.slice(0, 5)).toEqual([0, 3000, 6000, 9000, 12000]);
      expect(events.runs.length).toBe(at.length);
      expect(stop.kind === "done" && stop.run).toBe(events.runs[events.runs.length - 1]);
    });

    it("never starts a poll while the last one is still running", async () => {
      const server = new FakeServer();
      server.on("get", async (_call, _i, ctx) => {
        await ctx.delay(5000);
        return ok(server.run);
      });
      let left = 30;
      server.on("step", async (_call, _i, ctx) => {
        await ctx.delay(1000);
        left -= 1;
        return step({ status: left <= 0 ? "finished" : "importing" });
      });
      server.install();
      await settle(start({ lanes: 1 }).promise);
      expect(server.peak.get).toBe(1);
      expect(server.calls("get").length).toBeGreaterThan(2);
    });

    it("ignores a poll that fails, unless it says 401, 403 or 404", async () => {
      const server = new FakeServer();
      server.on("get", (_call, index) => (index < 3 ? fail(500, "INTERNAL_ERROR", "Boom") : ok(server.run)));
      working(server, 10, 1000).install();
      const stop = await settle(start({ lanes: 1 }).promise);
      expect(stop.kind).toBe("done");
    });

    it.each([[401], [403], [404]])("stops with kind forbidden when a poll says %i", async code => {
      const server = new FakeServer();
      server.on("get", () => fail(code, "NOT_FOUND", "Import run not found"));
      server.on("step", (_call, _i, ctx) => ctx.delay(20_000).then(() => step()));
      server.install();
      const stop = await settle(start().promise);
      expect(stop).toEqual({ kind: "forbidden", message: "Import run not found" });
      expect(vi.getTimerCount()).toBe(0);
    });
  });

  describe("abort", () => {
    it("ends a pending wait at once", async () => {
      const server = new FakeServer();
      server.on("step", () => step({ units: 0, wait_seconds: 30, wait_reason: "rate_limited" })).install();
      const { promise, controller } = start();
      await vi.advanceTimersByTimeAsync(5000);
      const before = server.seen.length;
      controller.abort();
      const stop = await promise;
      expect(stop.kind).toBe("aborted");
      expect(Date.now()).toBe(5000);
      await vi.advanceTimersByTimeAsync(120_000);
      expect(server.seen.length).toBe(before);
      expect(vi.getTimerCount()).toBe(0);
    });

    it("gives the signal to requests that are running and sends no request afterwards", async () => {
      const server = new FakeServer();
      server.on("step", (_call, _i, ctx) => ctx.delay(20_000).then(() => step())).install();
      const { promise, controller } = start();
      await vi.advanceTimersByTimeAsync(1000);
      controller.abort();
      const stop = await promise;
      expect(stop.kind).toBe("aborted");
      expect(server.calls("step").every(call => call.signal?.aborted)).toBe(true);
      const before = server.seen.length;
      await vi.advanceTimersByTimeAsync(120_000);
      expect(server.seen.length).toBe(before);
      expect(vi.getTimerCount()).toBe(0);
    });

    it("sends nothing when the signal is aborted already", async () => {
      const server = new FakeServer().install();
      const controller = new AbortController();
      controller.abort();
      const stop = await settle(start({ signal: controller.signal }).promise);
      expect(stop.kind).toBe("aborted");
      expect(server.seen).toEqual([]);
    });

    it("ends the wait between two failures", async () => {
      const server = new FakeServer();
      server.on("step", () => fail(500, "INTERNAL_ERROR", "Boom")).install();
      const { promise, controller } = start({ lanes: 1 });
      await vi.advanceTimersByTimeAsync(1000);
      controller.abort();
      expect((await promise).kind).toBe("aborted");
      expect(vi.getTimerCount()).toBe(0);
    });
  });

  describe("secrecy and cleanliness", () => {
    it("keeps the credentials out of what the callbacks and the result get, the logs and the storage", async () => {
      const logs: unknown[][] = [];
      for (const method of ["log", "info", "warn", "error", "debug"] as const) {
        vi.spyOn(console, method).mockImplementation((...args: unknown[]) => {
          logs.push(args);
        });
      }
      const server = new FakeServer();
      server.on("step", (_call, index) => {
        if (index === 0) return fail(500, "INTERNAL_ERROR", "Boom");
        if (index === 1) return step({ units: 0, wait_seconds: 3, wait_reason: "rate_limited" });
        if (index === 8) return fail(400, "SOURCE_CREDENTIALS", "The source did not accept the credentials.");
        return step();
      });
      server.install();
      const { promise, events } = start();
      const stop: RunnerStop = await settle(promise);
      expect(stop.kind).toBe("credentials");
      expect(server.calls("step").every(call => JSON.stringify(call.body).includes(TOKEN))).toBe(true);
      const seen = JSON.stringify([events, stop, logs, { ...localStorage }, { ...sessionStorage }]);
      expect(seen).not.toContain(TOKEN);
      expect(seen).not.toContain(EMAIL);
      expect(JSON.stringify(server.calls("get").map(call => call.body))).not.toContain(TOKEN);
    });

    it("leaves no timer after it is done", async () => {
      working(new FakeServer(), 6).install();
      await settle(start().promise);
      expect(vi.getTimerCount()).toBe(0);
    });
  });
});

describe("startRun", () => {
  const body = {
    target_project_id: "project-1",
    status_mapping: { workflow_revision: 4, status_ids: { "In Progress": "status-1" } },
    keep_source_ids: true,
    import_attachments: true,
    import_sprints: true,
  };
  const run = (signal: AbortSignal) => startRun({ workspaceId: WS, runId: RUN, body, signal });

  it("repeats the call every 3 seconds while the server says 202", async () => {
    const server = new FakeServer();
    server.on("start", (_call, index) => (index < 2 ? ok({ status: "preparing" }, 202) : ok(makeRun())));
    server.install();
    const started = await settle(run(new AbortController().signal));
    expect(started.status).toBe("importing");
    expect(server.calls("start").map(call => call.at)).toEqual([0, 3000, 6000]);
    expect(server.calls("start")[0].body).toEqual(body);
    expect(vi.getTimerCount()).toBe(0);
  });

  it("gives the error of the server and stops", async () => {
    const server = new FakeServer();
    server.on("start", (_call, index) => (index === 0 ? ok({ status: "preparing" }, 202) : fail(409, "CONFLICT", "Another run is importing into KEY")));
    server.install();
    const failure = await settle(run(new AbortController().signal)).catch((error: unknown) => error);
    expect(failure).toBeInstanceOf(ApiError);
    expect((failure as ApiError).status).toBe(409);
    expect(server.calls("start")).toHaveLength(2);
    expect(vi.getTimerCount()).toBe(0);
  });

  it("can be aborted during the wait between two calls", async () => {
    const server = new FakeServer();
    server.on("start", () => ok({ status: "preparing" }, 202)).install();
    const controller = new AbortController();
    const result = run(controller.signal).catch((error: unknown) => error);
    await vi.advanceTimersByTimeAsync(1000);
    controller.abort();
    const failure = await result;
    expect(failure).toBeInstanceOf(DOMException);
    expect((failure as DOMException).name).toBe("AbortError");
    await vi.advanceTimersByTimeAsync(60_000);
    expect(server.calls("start")).toHaveLength(1);
    expect(vi.getTimerCount()).toBe(0);
  });

  it("can be aborted during a call", async () => {
    const server = new FakeServer();
    server.on("start", (_call, _i, ctx) => ctx.delay(20_000).then(() => ok(makeRun()))).install();
    const controller = new AbortController();
    const result = run(controller.signal).catch((error: unknown) => error);
    await vi.advanceTimersByTimeAsync(1000);
    controller.abort();
    expect(((await result) as DOMException).name).toBe("AbortError");
    expect(server.calls("start")[0].signal?.aborted).toBe(true);
    expect(vi.getTimerCount()).toBe(0);
  });

  it("sends nothing when the signal is aborted already", async () => {
    const server = new FakeServer().install();
    const controller = new AbortController();
    controller.abort();
    const failure = await run(controller.signal).catch((error: unknown) => error);
    expect((failure as DOMException).name).toBe("AbortError");
    expect(server.seen).toEqual([]);
  });
});
