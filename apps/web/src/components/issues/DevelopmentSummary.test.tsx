import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { MemoryRouter } from "react-router-dom";
import { afterEach, describe, expect, it, vi } from "vitest";
import { developmentApi, type IssueDevelopmentData } from "../../lib/api/development";
import { useLiveDevelopment } from "../../context/useLiveDevelopment";
import type { Issue } from "../../types";
import { ToastProvider } from "../ui/Toast";
import { DevelopmentSummary } from "./DevelopmentSummary";
import { branch, development, kanbrixRepository, pull, removed } from "./developmentFixtures";
import { IssueDevelopment } from "./IssueTools";

vi.mock("../../context/AuthContext", () => ({ useAuth: () => ({ user: { id: "viewer" } }) }));
vi.mock("../../context/useLiveDevelopment", () => ({ useLiveDevelopment: vi.fn() }));

afterEach(() => vi.restoreAllMocks());

function view(issueId: string, canEditIssues = true) {
  return <DevelopmentSummary key={issueId} issueId={issueId} issueKey="KEY-393" canEditIssues={canEditIssues} />;
}

function renderSummary(data: IssueDevelopmentData, canEditIssues = true) {
  const get = vi.spyOn(developmentApi, "get").mockResolvedValue(data);
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const wrap = (node: React.ReactNode) => (
    <MemoryRouter>
      <ToastProvider>
        <QueryClientProvider client={client}>{node}</QueryClientProvider>
      </ToastProvider>
    </MemoryRouter>
  );
  const result = render(wrap(view("issue-1", canEditIssues)));
  return { get, container: result.container, switchTo: (issueId: string) => result.rerender(wrap(view(issueId))) };
}

describe("development summary", () => {
  it("loads with the issue, listens for changes and counts branches and pull requests", async () => {
    const { get } = renderSummary(development({
      branches: [branch(), branch({ name: "feature/KEY-12-login", pull_request: 217 })],
      pull_requests: [pull(), pull({ number: 186, state: "merged" })],
    }));
    expect(await screen.findByText("2 branches")).toBeInTheDocument();
    expect(screen.getByText("2 pull requests")).toBeInTheDocument();
    expect(screen.getByText("1 open, 1 merged")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Show all" })).toBeInTheDocument();
    expect(get).toHaveBeenCalledWith("issue-1");
    expect(useLiveDevelopment).toHaveBeenCalledWith("issue-1", "viewer");
  });

  it("counts drafts as open, names closed ones apart and uses the singular", async () => {
    renderSummary(development({
      branches: [branch()],
      pull_requests: [pull({ state: "draft" }), pull({ number: 2, state: "closed" })],
    }));
    expect(await screen.findByText("1 branch")).toBeInTheDocument();
    expect(screen.getByText("1 open, 1 closed")).toBeInTheDocument();
  });

  it("says which branches could not be read, also without anything else", async () => {
    renderSummary(development({ unread: ["tools"] }));
    expect(await screen.findByText("Could not read the branches of tools.")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Show all" })).toBeInTheDocument();
  });

  it("takes an answer that does not tell the unread repositories as one without any", async () => {
    const { unread: _unread, ...answer } = development({ pull_requests: [pull()] });
    renderSummary(answer as IssueDevelopmentData);
    fireEvent.click(await screen.findByRole("button", { name: "Show all" }));
    expect(screen.getByRole("dialog")).toHaveTextContent("Not finished: the pull request is open");
    expect(screen.queryByText(/Could not read/)).not.toBeInTheDocument();
  });

  it("shows nothing without any development", async () => {
    const { get, container } = renderSummary(development());
    await waitFor(() => expect(container).toBeEmptyDOMElement());
    expect(get).toHaveBeenCalled();
  });

  it.each([
    ["only mentioned", development({ mentioned: [pull({ place: "description" })] })],
    ["only removed", development({ removed: [removed()] })],
  ])("offers Show all with %s", async (_name, data) => {
    renderSummary(data);
    expect(await screen.findByRole("button", { name: "Show all" })).toBeInTheDocument();
    expect(screen.getByText("0 pull requests")).toBeInTheDocument();
  });

  it("keeps the summary's room while loading, and shows one line with Retry after an error", async () => {
    let fail: (error: Error) => void = () => {};
    const get = vi.spyOn(developmentApi, "get").mockReturnValueOnce(new Promise((_, reject) => { fail = reject; }))
      .mockResolvedValue(development({ branches: [branch()] }));
    const { container } = render(
      <MemoryRouter>
        <ToastProvider>
          <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
            {view("issue-1")}
          </QueryClientProvider>
        </ToastProvider>
      </MemoryRouter>,
    );
    expect(container.firstElementChild).toHaveAttribute("aria-hidden", "true");
    expect(container.textContent?.trim()).toBe("");
    expect(screen.queryByRole("button")).not.toBeInTheDocument();
    await act(async () => fail(new Error("down")));
    expect(await screen.findByRole("alert")).toHaveTextContent("Could not load branches and pull requests.");
    fireEvent.click(screen.getByRole("button", { name: "Retry" }));
    expect(await screen.findByText("1 branch")).toBeInTheDocument();
    expect(get).toHaveBeenCalledTimes(2);
  });

  it("opens the window, closes it with Escape and returns focus to Show all", async () => {
    renderSummary(development({ branches: [branch()] }));
    const showAll = await screen.findByRole("button", { name: "Show all" });
    fireEvent.click(showAll);
    const dialog = screen.getByRole("dialog", { name: "Development KEY-393" });
    fireEvent(dialog, new Event("cancel", { cancelable: true }));
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    expect(showAll).toHaveFocus();
  });

  it("closes the window when the issue is switched", async () => {
    const { get, switchTo } = renderSummary(development({ branches: [branch()] }));
    fireEvent.click(await screen.findByRole("button", { name: "Show all" }));
    get.mockResolvedValue(development({ pull_requests: [pull(kanbrixRepository)] }));
    switchTo("issue-2");
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    expect(await screen.findByText("1 pull request")).toBeInTheDocument();
    expect(screen.queryByText("1 branch")).not.toBeInTheDocument();
    expect(get).toHaveBeenLastCalledWith("issue-2");
  });
});

function renderPanel(data: IssueDevelopmentData) {
  const get = vi.spyOn(developmentApi, "get").mockResolvedValue(data);
  const issue = { id: "issue-1", identifier: "KEY-12", title: "Login" } as Issue;
  const { container } = render(
    <MemoryRouter>
      <ToastProvider>
        <QueryClientProvider client={new QueryClient()}>
          <IssueDevelopment issue={issue} canManageIntegrations={false} canEditIssues />
        </QueryClientProvider>
      </ToastProvider>
    </MemoryRouter>,
  );
  return { get, header: container.querySelector("summary")!, panel: container.querySelector("details")! };
}

describe("development panel header", () => {
  const two = [pull({ state: "merged" }), pull({ number: 2, state: "draft" })];

  it.each([
    ["Pull requests: 1 open, 1 merged", development({ branches: [branch()], pull_requests: two })],
    ["Pull requests: 1 closed", development({ pull_requests: [pull({ state: "closed" })] })],
    ["2 branches", development({ branches: [branch(), branch({ name: "b" })] })],
    ["1 branch", development({ branches: [branch()] })],
  ])("reads %s while the panel is closed", async (text, data) => {
    const { header, panel } = renderPanel(data);
    await waitFor(() => expect(header.textContent).toBe(`Development${text}`));
    expect(panel).not.toHaveAttribute("open");
  });

  it("gives the context to screen readers only", async () => {
    const { header } = renderPanel(development({ pull_requests: two }));
    await waitFor(() => expect(header).toHaveTextContent("1 open, 1 merged"));
    expect(within(header).getByText("Pull requests:", { exact: false, selector: ".sr-only" })).toBeInTheDocument();
  });

  it.each([
    ["no data", development()],
    ["only mentioned and removed entries", development({ mentioned: [pull()], removed: [removed()] })],
  ])("says nothing with %s", async (_name, data) => {
    const { header, get } = renderPanel(data);
    await waitFor(() => expect(get).toHaveBeenCalled());
    await act(async () => {});
    expect(header.textContent).toBe("Development");
  });

  it("says Could not load while closed after an error", async () => {
    vi.spyOn(developmentApi, "get").mockRejectedValue(new Error("down"));
    const issue = { id: "issue-1", identifier: "KEY-12", title: "Login" } as Issue;
    const { container } = render(
      <MemoryRouter>
        <ToastProvider>
          <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
            <IssueDevelopment issue={issue} canManageIntegrations={false} canEditIssues />
          </QueryClientProvider>
        </ToastProvider>
      </MemoryRouter>,
    );
    await waitFor(() => expect(container.querySelector("summary")!.textContent).toBe("DevelopmentCould not load"));
  });

  it("shortens a long summary instead of the title, on one line", async () => {
    const { header } = renderPanel(development({ pull_requests: two }));
    await waitFor(() => expect(header).toHaveTextContent("1 open"));
    expect(within(header).getByText("Development")).toHaveClass("shrink-0");
    expect(within(header).getByText("1 open, 1 merged", { exact: false }).closest(".truncate")).toHaveClass("min-w-0");
  });
});

describe("development panel", () => {
  it("shows the summary above the buttons it always had", async () => {
    vi.spyOn(developmentApi, "get").mockResolvedValue(development({ branches: [branch()] }));
    const issue = { id: "issue-1", identifier: "KEY-12", title: "Login" } as Issue;
    render(
      <MemoryRouter>
        <ToastProvider>
          <QueryClientProvider client={new QueryClient()}>
            <IssueDevelopment issue={issue} canManageIntegrations={false} canEditIssues />
          </QueryClientProvider>
        </ToastProvider>
      </MemoryRouter>,
    );
    const showAll = await screen.findByRole("button", { name: "Show all", hidden: true });
    const create = screen.getByText("Create branch");
    expect(showAll.compareDocumentPosition(create) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    fireEvent.click(create);
    expect(within(create.closest("details")!).getByText("git switch -c feature/KEY-12-login")).toBeInTheDocument();
  });
});
