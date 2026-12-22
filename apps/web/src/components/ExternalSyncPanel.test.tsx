import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { MemoryRouter } from "react-router-dom";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ExternalSyncPanel } from "./ExternalSyncPanel";
import { issuesToCsv, parseImportFile } from "../lib/syncParsers";
import { WS, fail, makeRun, ok } from "../lib/importRunsFake";
import { captureDownloads, connect, createdAs, holdSteps, readBlob, server, setUp, tearDown, toast } from "./jiraImportKit";

vi.mock("../context/WorkspaceContext", async () => {
  const kit = await import("./jiraImportKit");
  return { useWorkspace: () => kit.workspace };
});
vi.mock("./ui/Toast", async () => {
  const kit = await import("./jiraImportKit");
  return { useToast: () => ({ toast: kit.toast }) };
});
describe("syncParsers", () => {
  it("parses CSV exports and normalizes types, priorities, and labels", () => {
    const csv = [
      "Key,Summary,Issue Type,Priority,Status,Labels",
      'ENG-12,"Fix, login redirect",Bug,Highest,In Progress,"auth;urgent"',
    ].join("\n");

    const parsed = parseImportFile("jira-export.csv", csv);
    expect(parsed.project_key).toBe("JIRAEXPO");
    expect(parsed.statuses).toEqual(["In Progress"]);
    expect(parsed.issues).toEqual([
      {
        external_id: "ENG-12",
        title: "Fix, login redirect",
        description: null,
        issue_type: "bug",
        priority: "critical",
        status: "In Progress",
        labels: ["auth", "urgent"],
      },
    ]);
  });

  it("serializes issues to escaped CSV", () => {
    const csv = issuesToCsv([
      {
        identifier: "APP-1",
        title: 'Quote "test"',
        description: "Body",
        type: "task",
        priority: "medium",
        status_name: "Todo",
        labels: [{ name: "backend" }],
      },
    ]);
    expect(csv).toContain('"Quote ""test"""');
    expect(csv).toContain('"backend"');
  });
});

const PREVIEW = `api/v1/workspaces/${WS}/sync/preview`;
const IMPORT = `api/v1/workspaces/${WS}/sync/import`;

const githubPreview = {
  provider: "github",
  source_id: "github:octocat/hello-world",
  project_name: "Hello World",
  project_key: "HELLO",
  description: null,
  statuses: ["open", "closed"],
  issues: [
    { external_id: "HELLO-1", title: "First", description: null, issue_type: "task", priority: "medium", status: "open", labels: [] },
    { external_id: "HELLO-2", title: "Second", description: null, issue_type: "bug", priority: "high", status: "closed", labels: [] },
  ],
};

beforeEach(() => setUp());
afterEach(tearDown);

function renderPanel(props: { jiraOnly?: boolean } = {}) {
  return render(
    <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
      <MemoryRouter>
        <ExternalSyncPanel workspaceId={WS} {...props} />
      </MemoryRouter>
    </QueryClientProvider>,
  );
}

describe("ExternalSyncPanel", () => {
  it("imports from Jira in steps: a run is created and read, with no preview and no single import", async () => {
    holdSteps();
    server.on("create", () => createdAs(makeRun({ status: "scanning" })));
    renderPanel({ jiraOnly: true });
    expect(screen.getByRole("heading", { name: "Import from Jira" })).toBeInTheDocument();
    connect();
    expect(await screen.findByRole("progressbar")).toBeInTheDocument();
    expect(server.calls("create")).toHaveLength(1);
    expect(server.calls(PREVIEW)).toHaveLength(0);
    expect(server.calls(IMPORT)).toHaveLength(0);
  });

  it("starts at Jira and keeps the other sources on their tabs", () => {
    renderPanel();
    expect(screen.getByLabelText("Jira Base URL")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Jira" })).toHaveAttribute("aria-pressed", "true");
    fireEvent.click(screen.getByRole("button", { name: "GitHub Issues" }));
    expect(screen.getByLabelText("GitHub Personal Access Token")).toBeInTheDocument();
    expect(screen.queryByLabelText("Jira Base URL")).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Linear" }));
    expect(screen.getByLabelText("Linear API Key")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "CSV / JSON File" }));
    expect(screen.getByText("Choose CSV or JSON file")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Jira" }));
    expect(screen.getByLabelText("Jira Base URL")).toBeInTheDocument();
  });

  it("previews a GitHub repository, maps its statuses and imports it as before", async () => {
    server.on(PREVIEW, () => ok(githubPreview));
    server.on(IMPORT, () =>
      ok({
        project_id: "p-9", project_key: "HELLO", imported_count: 2, updated_count: 0, skipped_count: 0,
        outcomes: [{ row: 1, external_id: "HELLO-1", issue_id: "i-1", result: "created" }],
      }),
    );
    renderPanel();
    fireEvent.click(screen.getByRole("button", { name: "GitHub Issues" }));
    fireEvent.change(screen.getByLabelText("GitHub Personal Access Token"), { target: { value: "gh-secret" } });
    fireEvent.change(screen.getByLabelText("Repository (owner/repo)"), { target: { value: "octocat/hello-world" } });
    fireEvent.click(screen.getByRole("button", { name: /Fetch & Preview Tickets/ }));
    expect(await screen.findByText("Preview: 2 tickets ready to sync")).toBeInTheDocument();
    expect(screen.getByText(/Attachments, comments and assignees are excluded\./)).toBeInTheDocument();
    expect(screen.getByRole("combobox", { name: "Map status closed" })).toHaveValue("Done");
    expect(screen.getByRole("combobox", { name: "Map status open" })).toHaveValue("Todo");
    fireEvent.change(screen.getByRole("combobox", { name: "Map status open" }), { target: { value: "In Progress" } });
    fireEvent.click(screen.getByRole("button", { name: "Sync 2 Tickets to Kanbrix" }));
    expect(await screen.findByRole("status")).toHaveTextContent("HELLO: 2 created, 0 updated, 0 skipped.");
    expect(server.calls(PREVIEW)[0].body).toEqual({ provider: "github", token: "gh-secret", target: "octocat/hello-world" });
    const sent = server.calls(IMPORT)[0].body as Record<string, unknown>;
    expect(sent.status_map).toEqual({ open: "In Progress", closed: "Done" });
    expect(sent.source_id).toBe("github:octocat/hello-world");
    expect(sent).not.toHaveProperty("status_mapping");
    expect(sent).not.toHaveProperty("keep_source_ids");
    expect(server.calls("create")).toHaveLength(0);
    // No check of Jira numbers for another source.
    expect(server.seen.filter(call => call.route.endsWith("/renumber"))).toEqual([]);
  });

  it("offers the report of a GitHub import with the same names as before", async () => {
    server.on(PREVIEW, () => ok(githubPreview));
    server.on(IMPORT, () =>
      ok({ project_id: "p-9", project_key: "HELLO", imported_count: 2, updated_count: 0, skipped_count: 0, outcomes: [] }),
    );
    const { blobs } = captureDownloads();
    renderPanel();
    fireEvent.click(screen.getByRole("button", { name: "GitHub Issues" }));
    fireEvent.change(screen.getByLabelText("GitHub Personal Access Token"), { target: { value: "gh-secret" } });
    fireEvent.change(screen.getByLabelText("Repository (owner/repo)"), { target: { value: "octocat/hello-world" } });
    fireEvent.click(screen.getByRole("button", { name: /Fetch & Preview Tickets/ }));
    fireEvent.click(await screen.findByRole("button", { name: "Sync 2 Tickets to Kanbrix" }));
    fireEvent.click(await screen.findByRole("button", { name: "Download import report" }));
    expect(JSON.parse(await readBlob(blobs[0]))).toEqual({
      project: "HELLO", source: "github", created: 2, updated: 0, skipped: 0, sprints: 0,
      excluded_fields: ["attachments", "comments", "assignees"], outcomes: [], number_collisions: [],
    });
  });

  it.each([
    [1, "1 issue got another number because its own was already in use."],
    [2, "2 issues got another number because theirs were already in use."],
  ])("says how many issues of a GitHub import got another number (%s) and lists them in the report", async (count, sentence) => {
    const collisions = Array.from({ length: count }, (_, index) => ({
      row: index + 1, external_id: ` HELLO-${index + 1} `, issue_id: `i-${index + 1}`,
      requested_number: index + 1, assigned_number: index + 8,
    }));
    server.on(PREVIEW, () => ok(githubPreview));
    server.on(IMPORT, () =>
      ok({
        project_id: "p-9", project_key: "HELLO", imported_count: 2, updated_count: 0, skipped_count: 0,
        outcomes: [], number_collisions: collisions,
      }),
    );
    const { blobs } = captureDownloads();
    renderPanel();
    fireEvent.click(screen.getByRole("button", { name: "GitHub Issues" }));
    fireEvent.change(screen.getByLabelText("GitHub Personal Access Token"), { target: { value: "gh-secret" } });
    fireEvent.change(screen.getByLabelText("Repository (owner/repo)"), { target: { value: "octocat/hello-world" } });
    fireEvent.click(screen.getByRole("button", { name: /Fetch & Preview Tickets/ }));
    fireEvent.click(await screen.findByRole("button", { name: "Sync 2 Tickets to Kanbrix" }));
    const status = await screen.findByRole("status");
    expect(status).toHaveTextContent(sentence);
    expect(status).not.toHaveTextContent("repair");
    fireEvent.click(screen.getByRole("button", { name: "Download import report" }));
    expect(JSON.parse(await readBlob(blobs[0])).number_collisions).toEqual(
      collisions.map((collision, index) => ({
        source_key: `HELLO-${index + 1}`, issue_key: `HELLO-${index + 8}`, ...collision,
      })),
    );
  });

  it("keeps the tabs still while a Jira import is working", async () => {
    holdSteps();
    server.on("create", () => createdAs(makeRun({ status: "scanning" })));
    renderPanel();
    expect(screen.getByRole("button", { name: "GitHub Issues" })).toBeEnabled();
    connect();
    await screen.findByRole("progressbar");
    await waitFor(() => expect(screen.getByRole("button", { name: "GitHub Issues" })).toBeDisabled());
    expect(screen.getByRole("button", { name: "Jira" })).toBeDisabled();
  });

  it("shows nothing for a preview that arrives after leaving", async () => {
    let release: () => void = () => undefined;
    const gate = new Promise<void>(resolve => {
      release = resolve;
    });
    server.on(PREVIEW, async () => {
      await gate;
      return ok(githubPreview);
    });
    const { unmount } = renderPanel();
    fireEvent.click(screen.getByRole("button", { name: "GitHub Issues" }));
    fireEvent.change(screen.getByLabelText("GitHub Personal Access Token"), { target: { value: "gh-secret" } });
    fireEvent.change(screen.getByLabelText("Repository (owner/repo)"), { target: { value: "octocat/hello-world" } });
    fireEvent.click(screen.getByRole("button", { name: /Fetch & Preview Tickets/ }));
    await waitFor(() => expect(server.calls(PREVIEW)).toHaveLength(1));
    unmount();
    expect(server.calls(PREVIEW)[0].signal?.aborted).toBe(true);
    release();
    await new Promise(resolve => setTimeout(resolve, 20));
    expect(toast).not.toHaveBeenCalled();
  });

  const held = () => {
    let release: () => void = () => undefined;
    const promise = new Promise<void>(resolve => {
      release = resolve;
    });
    return { promise, release };
  };
  const later = () => new Promise(resolve => setTimeout(resolve, 20));
  const imported = { project_id: "p-9", project_key: "HELLO", imported_count: 2, updated_count: 0, skipped_count: 0, outcomes: [] };

  function fetchGithub() {
    fireEvent.click(screen.getByRole("button", { name: "GitHub Issues" }));
    fireEvent.change(screen.getByLabelText("GitHub Personal Access Token"), { target: { value: "gh-secret" } });
    fireEvent.change(screen.getByLabelText("Repository (owner/repo)"), { target: { value: "octocat/hello-world" } });
    fireEvent.click(screen.getByRole("button", { name: /Fetch & Preview Tickets/ }));
  }

  it("shows nothing for a preview that fails after leaving", async () => {
    const gate = held();
    server.on(PREVIEW, async () => {
      await gate.promise;
      return fail(500, "INTERNAL", "late failure");
    });
    const { unmount } = renderPanel();
    fetchGithub();
    await waitFor(() => expect(server.calls(PREVIEW)).toHaveLength(1));
    unmount();
    gate.release();
    await later();
    expect(toast).not.toHaveBeenCalled();
  });

  it("shows no toast when the page is left during the refresh after an import", async () => {
    const refresh = held();
    const client = new QueryClient();
    const invalidate = vi.fn(() => refresh.promise);
    client.invalidateQueries = invalidate as unknown as QueryClient["invalidateQueries"];
    server.on(PREVIEW, () => ok(githubPreview));
    server.on(IMPORT, () => ok(imported));
    const { unmount } = render(
      <QueryClientProvider client={client}>
        <MemoryRouter>
          <ExternalSyncPanel workspaceId={WS} />
        </MemoryRouter>
      </QueryClientProvider>,
    );
    fetchGithub();
    const sync = await screen.findByRole("button", { name: "Sync 2 Tickets to Kanbrix" });
    toast.mockClear();
    fireEvent.click(sync);
    await waitFor(() => expect(invalidate).toHaveBeenCalled());
    unmount();
    refresh.release();
    await later();
    expect(toast).not.toHaveBeenCalled();
  });

  it("shows no error toast for an import that fails after leaving", async () => {
    const gate = held();
    server.on(PREVIEW, () => ok(githubPreview));
    server.on(IMPORT, async () => {
      await gate.promise;
      return fail(500, "INTERNAL", "Boom");
    });
    const { unmount } = renderPanel();
    fetchGithub();
    const sync = await screen.findByRole("button", { name: "Sync 2 Tickets to Kanbrix" });
    toast.mockClear();
    fireEvent.click(sync);
    await waitFor(() => expect(server.calls(IMPORT)).toHaveLength(1));
    unmount();
    gate.release();
    await later();
    expect(toast).not.toHaveBeenCalled();
  });
});
