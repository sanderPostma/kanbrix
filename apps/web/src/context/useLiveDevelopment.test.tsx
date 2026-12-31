// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { renderHook } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { useLiveDevelopment } from "./useLiveDevelopment";

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

it("refreshes only this issue's development on refresh, and stops after leaving", () => {
  vi.useFakeTimers();
  const sockets: FakeSocket[] = [];
  class FakeSocket {
    static OPEN = 1;
    readyState = 1;
    onmessage?: () => void;
    onclose?: () => void;
    close = vi.fn();
    constructor(readonly url: URL) { sockets.push(this); }
  }
  vi.stubGlobal("WebSocket", FakeSocket);
  const client = new QueryClient();
  const invalidate = vi.spyOn(client, "invalidateQueries");
  const { unmount } = renderHook(() => useLiveDevelopment("issue-1", "viewer"), {
    wrapper: ({ children }) => <QueryClientProvider client={client}>{children}</QueryClientProvider>,
  });
  vi.advanceTimersByTime(0);
  expect(sockets[0]?.url.pathname).toBe("/api/v1/issues/issue-1/development/live");
  sockets[0].onmessage?.();
  vi.advanceTimersByTime(80);
  expect(invalidate.mock.calls).toEqual([[{ queryKey: ["issue-development", "issue-1"] }]]);
  unmount();
  expect(sockets[0].close).toHaveBeenCalled();
});

it.each([
  ["skips the greeting of a connection when the answer has just arrived", 1_000, 1],
  ["reads on the greeting when the answer is older", 6_000, 2],
])("%s", (_name, age, reads) => {
  vi.useFakeTimers();
  const sockets: { onmessage?: () => void }[] = [];
  class FakeSocket {
    static OPEN = 1;
    readyState = 1;
    onmessage?: () => void;
    close = vi.fn();
    constructor() { sockets.push(this); }
  }
  vi.stubGlobal("WebSocket", FakeSocket);
  const client = new QueryClient();
  const invalidate = vi.spyOn(client, "invalidateQueries");
  client.setQueryData(["issue-development", "issue-1"], {}, { updatedAt: Date.now() - age });
  const { unmount } = renderHook(() => useLiveDevelopment("issue-1", "viewer"), {
    wrapper: ({ children }) => <QueryClientProvider client={client}>{children}</QueryClientProvider>,
  });
  vi.advanceTimersByTime(0);
  const message = () => {
    sockets[0].onmessage?.();
    vi.advanceTimersByTime(80);
  };
  message();
  // Every later one reads, however new the answer is.
  client.setQueryData(["issue-development", "issue-1"], {});
  message();
  expect(invalidate).toHaveBeenCalledTimes(reads);
  unmount();
});
