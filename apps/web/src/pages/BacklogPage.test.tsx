import { render, screen, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { beforeEach, expect, it, vi } from "vitest";
import { BacklogPage } from "./BacklogPage";
import { api } from "../lib/api";
import type { Issue } from "../types";

const project = { id: "proj-1", name: "Kanbrix", project_key: "KEY" };
vi.mock("../context/WorkspaceContext", () => ({
  useWorkspace: () => ({ currentProject: project }),
}));
vi.mock("../components/sprints/SprintPlanning", () => ({
  SprintPlanning: ({ issues }: { issues: Issue[] }) => <p>{issues.length} issues loaded</p>,
}));

let issues: Issue[] = [];
/** Changes what the server returns for a page, as when issues move while loading. */
let change: (page: Issue[], offset: number) => Issue[] = page => page;
const requests: URLSearchParams[] = [];

beforeEach(() => {
  requests.length = 0;
  change = page => page;
  vi.spyOn(api.sprints, "list").mockResolvedValue([]);
  vi.stubGlobal("fetch", vi.fn(async (url: string, options?: RequestInit) => {
    options?.signal?.throwIfAborted();
    const params = new URL(url, "http://localhost").searchParams;
    requests.push(params);
    await new Promise(resolve => setTimeout(resolve, 5));
    // The API returns 500 issues without a limit and at most 101 with one.
    const limit = params.has("limit") ? Math.min(Number(params.get("limit")), 101) : 500;
    const offset = Number(params.get("offset") ?? 0);
    return new Response(JSON.stringify(change(issues.slice(offset, offset + limit), offset)), {
      headers: { "Content-Type": "application/json" },
    });
  }));
});

const everyIssue = (count: number) =>
  Array.from({ length: count }, (_, index) => ({ id: `issue-${index}` }) as Issue);

function renderBacklog() {
  return render(
    <QueryClientProvider client={new QueryClient()}>
      <BacklogPage onIssueClick={vi.fn()} onOpenNewIssue={vi.fn()} />
    </QueryClientProvider>,
  );
}

it("loads every issue that is not in a completed sprint", async () => {
  issues = everyIssue(1203);
  renderBacklog();
  expect(await screen.findByText("1203 issues loaded")).toBeInTheDocument();
  expect(requests.every(params => params.get("exclude_completed_sprints") === "true")).toBe(true);
});

it("counts an issue once when it moves to the next page while loading", async () => {
  issues = everyIssue(501);
  change = (page, offset) => offset ? [issues[499], ...page] : page;
  renderBacklog();
  expect(await screen.findByText("501 issues loaded")).toBeInTheDocument();
});

it("stops loading when the page is left", async () => {
  issues = everyIssue(5000);
  const { unmount } = renderBacklog();
  await waitFor(() => expect(requests.length).toBeGreaterThan(0));
  unmount();
  const sent = requests.length;
  await new Promise(resolve => setTimeout(resolve, 100));
  expect(requests.length).toBeLessThanOrEqual(sent + 1);
});
