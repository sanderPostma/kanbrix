// @vitest-environment jsdom
import { act, renderHook } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, describe, expect, it, vi } from "vitest";
import { useLiveRefresh } from "../lib/useWebSocket";
import { useLiveBoard } from "./useLiveBoard";

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

it("keeps polling while repeated socket failures back off to one attempt per minute", () => {
  vi.useFakeTimers();
  const sockets: FailedSocket[] = [];
  class FailedSocket {
    static OPEN = 1;
    readyState = 3;
    onclose?: () => void;
    close() { this.onclose?.(); }
    constructor() { sockets.push(this); }
  }
  vi.stubGlobal("WebSocket", FailedSocket);
  const refresh = vi.fn();
  const { unmount } = renderHook(() => useLiveRefresh("/api/v1/notifications/live", "viewer", refresh));

  vi.advanceTimersByTime(0);
  for (const delay of [500, 1000, 2000, 4000, 8000, 16000, 32000]) {
    sockets[sockets.length - 1].close();
    vi.advanceTimersByTime(delay);
  }
  expect(sockets).toHaveLength(8);
  sockets[sockets.length - 1].close();

  const polls = refresh.mock.calls.length;
  vi.advanceTimersByTime(59_999);
  expect(sockets).toHaveLength(8);
  expect(refresh.mock.calls.length).toBeGreaterThan(polls);
  vi.advanceTimersByTime(1);
  expect(sockets).toHaveLength(9);
  unmount();
});

it("coalesces board changes, reconnects, and stops listening after leaving", async () => {
  vi.useFakeTimers();
  const sockets: FakeSocket[] = [];
  class FakeSocket {
    static OPEN = 1;
    readyState = 0;
    onmessage?: () => void;
    onclose?: () => void;
    close = vi.fn(() => this.onclose?.());
    constructor(readonly url: URL) { sockets.push(this); }
  }
  vi.stubGlobal("WebSocket", FakeSocket);
  const client = new QueryClient();
  const invalidate = vi.spyOn(client, "invalidateQueries");
  const { unmount } = renderHook(() => useLiveBoard("alpha", "viewer"), {
    wrapper: ({ children }) => <QueryClientProvider client={client}>{children}</QueryClientProvider>,
  });
  await vi.advanceTimersByTimeAsync(0);
  expect(sockets[0].url.pathname).toBe("/api/v1/projects/alpha/live");
  sockets[0].onmessage?.();
  sockets[0].onmessage?.();
  await vi.advanceTimersByTimeAsync(80);
  expect(invalidate).toHaveBeenCalledTimes(2);
  expect(invalidate).toHaveBeenCalledWith({ queryKey: ["board-issues", "viewer", "alpha"] });
  sockets[0].close();
  await vi.advanceTimersByTimeAsync(500);
  expect(sockets).toHaveLength(2);
  await vi.advanceTimersByTimeAsync(10_000);
  expect(invalidate).toHaveBeenCalledTimes(4);
  sockets[1].onmessage?.();
  unmount();
  await vi.advanceTimersByTimeAsync(2000);
  expect(sockets[1].close).toHaveBeenCalledOnce();
  expect(sockets).toHaveLength(2);
  expect(invalidate).toHaveBeenCalledTimes(4);
});

it("parses presence JSON frames without triggering board refresh", () => {
  vi.useFakeTimers();
  const sockets: FakePresenceSocket[] = [];
  class FakePresenceSocket {
    static OPEN = 1;
    readyState = 1;
    onmessage?: (event?: MessageEvent) => void;
    onclose?: () => void;
    close = vi.fn();
    constructor(readonly url: URL) { sockets.push(this); }
  }
  vi.stubGlobal("WebSocket", FakePresenceSocket);
  const client = new QueryClient();
  const invalidate = vi.spyOn(client, "invalidateQueries");
  const { result, unmount } = renderHook(() => useLiveBoard("alpha", "viewer"), {
    wrapper: ({ children }) => <QueryClientProvider client={client}>{children}</QueryClientProvider>,
  });
  act(() => {
    vi.advanceTimersByTime(0);
    sockets[0].onmessage?.({
      data: JSON.stringify({
        type: "presence",
        users: [{ id: "u1", name: "Ada Lovelace", avatar_url: null }],
      }),
    } as MessageEvent);
    vi.advanceTimersByTime(100);
  });

  expect(invalidate).not.toHaveBeenCalled();
  expect(result.current).toEqual([{ id: "u1", name: "Ada Lovelace", avatar_url: null }]);
  unmount();
});

describe("reloads of an open board", () => {
  class OpenSocket {
    static OPEN = 1;
    static all: OpenSocket[] = [];
    readyState = 1;
    onmessage?: () => void;
    onclose?: () => void;
    close = vi.fn();
    constructor(readonly url: URL) { OpenSocket.all.push(this); }
  }

  function open(invalidateImpl?: (filter?: { queryKey?: readonly unknown[] }) => Promise<void>) {
    vi.useFakeTimers();
    vi.setSystemTime(0);
    OpenSocket.all = [];
    vi.stubGlobal("WebSocket", OpenSocket);
    const client = new QueryClient();
    const invalidate = vi.spyOn(client, "invalidateQueries");
    if (invalidateImpl) invalidate.mockImplementation(filter => invalidateImpl(filter));
    const view = renderHook(() => useLiveBoard("alpha", "viewer"), {
      wrapper: ({ children }) => <QueryClientProvider client={client}>{children}</QueryClientProvider>,
    });
    vi.advanceTimersByTime(0);
    const reloads = () => invalidate.mock.calls.filter(([filter]) => filter?.queryKey?.[0] === "board-issues").length;
    const event = () => OpenSocket.all[0].onmessage?.();
    return { ...view, reloads, event };
  }

  it("reloads at once on a single event", async () => {
    const { reloads, event, unmount } = open();
    event();
    await vi.advanceTimersByTimeAsync(80);
    expect(reloads()).toBe(1);
    await vi.advanceTimersByTimeAsync(60_000);
    expect(reloads()).toBe(1);
    unmount();
  });

  it("gives a burst two reloads: the first at once, one at the end of the next 5 seconds", async () => {
    const { reloads, event, unmount } = open();
    event();
    await vi.advanceTimersByTimeAsync(80);
    expect(reloads()).toBe(1);
    for (let second = 1; second <= 4; second += 1) {
      await vi.advanceTimersByTimeAsync(1000);
      event();
    }
    // 4,080 ms: the last event is on its way.
    await vi.advanceTimersByTimeAsync(80 + 919);
    expect(reloads()).toBe(1);
    await vi.advanceTimersByTimeAsync(1);
    expect(reloads()).toBe(2);
    await vi.advanceTimersByTimeAsync(60_000);
    expect(reloads()).toBe(2);
    unmount();
  });

  it("never loses the last event, and nobody waits more than 5 seconds for it", async () => {
    const { reloads, event, unmount } = open();
    event();
    await vi.advanceTimersByTimeAsync(80);
    await vi.advanceTimersByTimeAsync(4900);
    event();
    await vi.advanceTimersByTimeAsync(80);
    expect(reloads()).toBe(1);
    await vi.advanceTimersByTimeAsync(20);
    expect(reloads()).toBe(2);
    await vi.advanceTimersByTimeAsync(2000);
    event();
    await vi.advanceTimersByTimeAsync(80);
    expect(reloads()).toBe(2);
    await vi.advanceTimersByTimeAsync(5000);
    expect(reloads()).toBe(3);
    unmount();
  });

  it("reloads at once again after a quiet time", async () => {
    const { reloads, event, unmount } = open();
    event();
    await vi.advanceTimersByTimeAsync(80);
    await vi.advanceTimersByTimeAsync(20_000);
    event();
    await vi.advanceTimersByTimeAsync(80);
    expect(reloads()).toBe(2);
    unmount();
  });

  it("clears its timer when the board is left", async () => {
    const { reloads, event, unmount } = open();
    event();
    await vi.advanceTimersByTimeAsync(80);
    await vi.advanceTimersByTimeAsync(1000);
    event();
    await vi.advanceTimersByTimeAsync(80);
    unmount();
    expect(vi.getTimerCount()).toBe(0);
    await vi.advanceTimersByTimeAsync(60_000);
    expect(reloads()).toBe(1);
  });

  it("never starts a reload while the last one is still running", async () => {
    const running: (() => void)[] = [];
    let active = 0;
    let peak = 0;
    const { reloads, event, unmount } = open(filter => {
      if (filter?.queryKey?.[0] !== "board-issues") return Promise.resolve();
      active += 1;
      peak = Math.max(peak, active);
      return new Promise<void>(resolve => {
        running.push(() => {
          active -= 1;
          resolve();
        });
      });
    });
    event();
    await vi.advanceTimersByTimeAsync(80);
    expect(reloads()).toBe(1);
    // The reload takes 12 seconds, while events keep coming.
    for (let second = 1; second <= 11; second += 1) {
      await vi.advanceTimersByTimeAsync(1000);
      event();
    }
    await vi.advanceTimersByTimeAsync(100);
    expect(reloads()).toBe(1);
    running.splice(0).forEach(done => { done(); });
    await vi.advanceTimersByTimeAsync(0);
    expect(reloads()).toBe(2);
    running.splice(0).forEach(done => { done(); });
    await vi.advanceTimersByTimeAsync(60_000);
    expect(reloads()).toBe(2);
    expect(peak).toBe(1);
    unmount();
  });
});
