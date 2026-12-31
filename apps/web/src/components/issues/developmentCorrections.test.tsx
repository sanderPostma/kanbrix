import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, renderHook, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { developmentApi, developmentQueryKey } from "../../lib/api/development";
import { useDevelopmentCorrections } from "./developmentCorrections";
import { development, pull } from "./developmentFixtures";

vi.mock("../ui/Toast", () => ({ useToast: () => ({ toast: vi.fn() }) }));
afterEach(() => vi.restoreAllMocks());

it("reads each issue again after its own last write, whatever another issue still sends", async () => {
  vi.spyOn(developmentApi, "remove").mockImplementation(issueId =>
    issueId === "slow" ? new Promise(() => {}) : Promise.resolve());
  const client = new QueryClient();
  const data = development({ pull_requests: [pull()] });
  client.setQueryData(developmentQueryKey("slow"), data);
  client.setQueryData(developmentQueryKey("quick"), data);
  const invalidate = vi.spyOn(client, "invalidateQueries");
  const { result } = renderHook(
    () => ({ slow: useDevelopmentCorrections("slow"), quick: useDevelopmentCorrections("quick") }),
    { wrapper: ({ children }) => <QueryClientProvider client={client}>{children}</QueryClientProvider> },
  );
  await act(async () => {
    void result.current.slow.remove(data.pull_requests[0]);
    await result.current.quick.remove(data.pull_requests[0]);
  });
  await waitFor(() => expect(invalidate).toHaveBeenCalledWith({ queryKey: developmentQueryKey("quick") }));
  expect(invalidate).not.toHaveBeenCalledWith({ queryKey: developmentQueryKey("slow") });
});

it("reads anew for an issue nobody watches when a read was under way during the last write", async () => {
  vi.spyOn(developmentApi, "remove").mockResolvedValue();
  const client = new QueryClient();
  const queryKey = developmentQueryKey("issue");
  const data = development({ pull_requests: [pull()] });
  client.setQueryData(queryKey, data);
  const { result } = renderHook(() => useDevelopmentCorrections("issue"),
    { wrapper: ({ children }) => <QueryClientProvider client={client}>{children}</QueryClientProvider> });
  let answer = () => {};
  const early = client.prefetchQuery({
    queryKey,
    queryFn: () => new Promise<typeof data>(resolve => { answer = () => resolve(data); }),
  });

  await act(() => result.current.remove(data.pull_requests[0]));
  answer();
  await early;

  const read = vi.fn(async () => development({}));
  await client.fetchQuery({ queryKey, queryFn: read, staleTime: 30_000 });
  expect(read).toHaveBeenCalled();
});
