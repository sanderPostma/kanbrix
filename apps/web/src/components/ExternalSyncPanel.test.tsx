import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { MemoryRouter } from "react-router-dom";
import { describe, expect, it, onTestFinished, vi } from "vitest";
import { ExternalSyncPanel } from "./ExternalSyncPanel";
import { issuesToCsv, parseImportFile } from "../lib/syncParsers";
import { ApiError, request } from "../lib/api";

vi.mock("../context/WorkspaceContext", () => ({
  useWorkspace: () => ({
    projects: [{ id: "p-1", name: "Existing App", project_key: "APP" }],
    currentProject: { id: "p-1", name: "Existing App", project_key: "APP" },
    refreshProjects: vi.fn().mockResolvedValue(undefined),
  }),
}));
const toast = vi.hoisted(() => vi.fn());
vi.mock("./ui/Toast", () => ({
  useToast: () => ({ toast }),
}));
vi.mock("../lib/api", async importOriginal => ({
  ...await importOriginal<typeof import("../lib/api")>(),
  request: vi.fn(),
  api: { issues: { list: vi.fn().mockResolvedValue([]) } },
}));

const nothingToRenumber = { project_key: "KEY", plan_id: "none", moves: [], conflicts: [] };

function readBlob(blob: Blob) {
  return new Promise<string>((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result));
    reader.onerror = () => reject(reader.error);
    reader.readAsText(blob);
  });
}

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

describe("ExternalSyncPanel", () => {
  it("maps Jira statuses to destination columns and refreshes a stale workflow before retrying", async () => {
    let revision = 7;
    let column = { id: "column-1", name: "Release verification" };
    vi.mocked(request).mockImplementation(async path => {
      if (path.endsWith("/renumber")) return nothingToRenumber;
      if (path.endsWith("/sync/preview")) return {
        provider: "jira",
        project_name: "Platform",
        project_key: "PLAT",
        statuses: ["QA Review"],
        issues: [
          {
            external_id: "PLAT-1",
            title: "Migrate auth tokens",
            description: null,
            issue_type: "feature",
            priority: "high",
            status: "QA Review",
            labels: ["security"],
          },
        ],
      };
      if (path === "/projects/p-1/workflow") return { revision, columns: [column] };
      if (revision === 7) {
        revision = 8;
        column = { id: "column-2", name: "Release testing" };
        throw new ApiError(409, "CONFLICT", "The destination workflow changed.");
      }
      return {
        project_id: "p-1",
        project_key: "PLAT",
        imported_count: 1, updated_count: 0, skipped_count: 0,
      };
    });

    render(
      <QueryClientProvider client={new QueryClient()}>
        <MemoryRouter>
          <ExternalSyncPanel workspaceId="ws-1" jiraOnly />
        </MemoryRouter>
      </QueryClientProvider>,
    );

    fireEvent.change(screen.getByLabelText("Jira Base URL"), {
      target: { value: "https://acme.atlassian.net" },
    });
    fireEvent.change(screen.getByLabelText("Jira API Token"), {
      target: { value: "secret-token" },
    });
    fireEvent.change(screen.getByLabelText("Jira Project Key"), {
      target: { value: "PLAT" },
    });
    fireEvent.click(screen.getByRole("button", { name: /Fetch & Preview Tickets/ }));

    await waitFor(() =>
      expect(screen.getByText("1 Jira ticket in preview")).toBeInTheDocument(),
    );
    const sync = screen.getByRole("button", { name: "Sync 1 Ticket to Kanbrix" });
    expect(sync).toBeDisabled();
    expect(screen.getByRole("link", { name: /Create a destination project/ })).toHaveAttribute("href", "/projects");
    fireEvent.change(screen.getByRole("combobox", { name: "Destination project" }), {
      target: { value: "p-1" },
    });
    const mapping = await screen.findByRole("combobox", { name: "Map status QA Review" });
    expect(mapping).toHaveValue("");
    expect(screen.getByText("1 Jira status needs a destination column.")).toBeInTheDocument();
    expect(sync).toBeDisabled();

    fireEvent.change(mapping, { target: { value: "column-1" } });
    expect(sync).toBeEnabled();
    fireEvent.click(sync);
    await screen.findByRole("option", { name: "Release testing" });
    expect(screen.getByText(/The destination workflow changed/)).toBeInTheDocument();
    expect(mapping).toHaveValue("");
    expect(sync).toBeDisabled();
    fireEvent.change(mapping, { target: { value: "column-2" } });
    fireEvent.click(sync);

    await waitFor(() =>
      expect(screen.getByRole("status")).toHaveTextContent("PLAT: 1 created, 0 updated, 0 skipped"),
    );
    const imports = vi.mocked(request).mock.calls.filter(([path]) => path.endsWith("/sync/import"));
    expect(imports.map(([, options]) => JSON.parse(String(options?.body)).status_mapping)).toEqual([
      { workflow_revision: 7, status_ids: { "QA Review": "column-1" } },
      { workflow_revision: 8, status_ids: { "QA Review": "column-2" } },
    ]);
  });

  async function importJiraIssue(extra: Record<string, unknown>, people: unknown[]) {
    vi.mocked(request).mockReset();
    vi.mocked(request).mockImplementation(async path => {
      if (path.endsWith("/renumber")) return nothingToRenumber;
      if (path.endsWith("/sync/preview")) return {
        provider: "jira",
        project_name: "Platform",
        project_key: "PLAT",
        statuses: ["Open"],
        issues: [{
          external_id: "PLAT-1", title: "Migrate auth tokens", description: null,
          issue_type: "feature", priority: "high", status: "Open", labels: [],
          ...extra,
        }],
        people,
      };
      if (path === "/projects/p-1/workflow") return { revision: 1, columns: [{ id: "column-1", name: "Todo" }] };
      return { project_id: "p-1", project_key: "PLAT", imported_count: 1, updated_count: 0, skipped_count: 0 };
    });

    render(
      <QueryClientProvider client={new QueryClient()}>
        <MemoryRouter>
          <ExternalSyncPanel workspaceId="ws-1" jiraOnly />
        </MemoryRouter>
      </QueryClientProvider>,
    );
    fireEvent.change(screen.getByLabelText("Jira Base URL"), { target: { value: "https://example.atlassian.net" } });
    fireEvent.change(screen.getByLabelText("Jira API Token"), { target: { value: "secret-token" } });
    fireEvent.change(screen.getByLabelText("Jira Project Key"), { target: { value: "PLAT" } });
    fireEvent.click(screen.getByRole("button", { name: /Fetch & Preview Tickets/ }));
  }

  async function syncFirstIssue() {
    fireEvent.change(await screen.findByRole("combobox", { name: "Destination project" }), { target: { value: "p-1" } });
    fireEvent.change(await screen.findByRole("combobox", { name: "Map status Open" }), { target: { value: "column-1" } });
    fireEvent.click(screen.getByRole("button", { name: "Sync 1 Ticket to Kanbrix" }));
    let sent: Record<string, unknown> = {};
    await waitFor(() => {
      const imports = vi.mocked(request).mock.calls.filter(([path]) => path.endsWith("/sync/import"));
      expect(imports).toHaveLength(1);
      [sent] = JSON.parse(String(imports[0][1]?.body)).issues;
    });
    return sent;
  }

  it("warns about unmatched Jira people and sends reporter and assignee back on import", async () => {
    const reporter = { account_id: "a-1", display_name: "Jane Doe", email: "jane@example.test" };
    await importJiraIssue(
      { reporter, assignee: reporter },
      [{ ...reporter, matched: "none", user_id: null, member_name: null }],
    );

    expect(await screen.findByText("1 person from Jira could not be matched to a workspace member")).toBeInTheDocument();
    expect(screen.getByRole("link", { name: "Invite people" })).toHaveAttribute("href", "/members");

    const issue = await syncFirstIssue();
    expect(issue.reporter).toEqual(reporter);
    expect(issue.assignee).toEqual(reporter);
  });

  it("sends an unassigned Jira issue back with assignee null and a missing one without the field", async () => {
    await importJiraIssue({ assignee: null }, []);
    const unassigned = await syncFirstIssue();
    expect(unassigned).toHaveProperty("assignee", null);
    cleanup();

    await importJiraIssue({}, []);
    const unknown = await syncFirstIssue();
    expect(unknown).not.toHaveProperty("assignee");
  });

  it("copies comments for every imported Jira issue after the import", async () => {
    const people = { account_id: "a-1", display_name: "Jane Doe", email: "jane@example.test" };
    const issue = (n: number) => ({
      external_id: `PLAT-${n}`, title: `Ticket ${n}`, description: null,
      issue_type: "task", priority: "medium", status: "Open", labels: [],
    });
    let release: () => void = () => {};
    const gate = new Promise<void>(resolve => { release = resolve; });
    const blobs: Blob[] = [];
    const originalUrl = { create: URL.createObjectURL, revoke: URL.revokeObjectURL };
    URL.createObjectURL = (blob: Blob) => { blobs.push(blob); return "blob:report"; };
    URL.revokeObjectURL = vi.fn();
    const click = vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(() => {});
    onTestFinished(() => {
      click.mockRestore();
      URL.createObjectURL = originalUrl.create;
      URL.revokeObjectURL = originalUrl.revoke;
    });
    vi.mocked(request).mockReset();
    vi.mocked(request).mockImplementation(async (path, options) => {
      if (path.endsWith("/renumber")) return nothingToRenumber;
      if (path.endsWith("/sync/preview")) return {
        provider: "jira", project_name: "Platform", project_key: "PLAT", statuses: ["Open"], content_copy: true,
        issues: [issue(1), issue(2), issue(3), issue(4)], people: [{ ...people, matched: "none", user_id: null, member_name: null }],
      };
      if (path === "/projects/p-1/workflow") return { revision: 1, columns: [{ id: "column-1", name: "Todo" }] };
      if (path.endsWith("/sync/import")) return {
        project_id: "p-1", project_key: "PLAT", imported_count: 3, updated_count: 1, skipped_count: 1,
        outcomes: [
          { row: 1, external_id: "PLAT-1", issue_id: "id-1", result: "created" },
          { row: 2, external_id: "PLAT-2", issue_id: "id-2", result: "updated" },
          { row: 3, external_id: "PLAT-3", issue_id: "id-3", result: "created" },
          { row: 4, external_id: "PLAT-4", result: "skipped", reason: "empty title" },
        ],
      };
      const body = JSON.parse(String(options?.body));
      if (body.issue_key === "PLAT-3") throw new ApiError(502, "BAD_REQUEST", "Jira refused");
      if (body.issue_key === "PLAT-2") await gate;
      return { imported: 1, updated: 0 };
    });

    render(
      <QueryClientProvider client={new QueryClient()}>
        <MemoryRouter>
          <ExternalSyncPanel workspaceId="ws-1" jiraOnly />
        </MemoryRouter>
      </QueryClientProvider>,
    );
    fireEvent.change(screen.getByLabelText("Jira Base URL"), { target: { value: "https://example.atlassian.net" } });
    fireEvent.change(screen.getByLabelText("Jira API Token"), { target: { value: "secret-token" } });
    fireEvent.change(screen.getByLabelText("Jira Project Key"), { target: { value: "PLAT" } });
    fireEvent.click(screen.getByRole("button", { name: /Fetch & Preview Tickets/ }));
    await screen.findByText("4 Jira tickets in preview");
    expect(screen.getByLabelText("Jira API Token")).toHaveValue("");
    expect(screen.getByText(/Imports title, description/)).not.toHaveTextContent("comments are excluded");
    fireEvent.change(screen.getByRole("combobox", { name: "Destination project" }), { target: { value: "p-1" } });
    fireEvent.change(await screen.findByRole("combobox", { name: "Map status Open" }), { target: { value: "column-1" } });
    fireEvent.click(screen.getByRole("button", { name: "Sync 4 Tickets to Kanbrix" }));

    await screen.findByText("Copying comments: 2 / 3 issues");
    expect(screen.getByText("Keep this tab open until copying finishes.")).toBeInTheDocument();
    release();
    await screen.findByText("Copying comments: 3 / 3 issues");
    await waitFor(() => expect(screen.getByRole("button", { name: "Download import report" })).toBeInTheDocument());

    // The copy itself is covered in jiraContentCopy.test.ts; here only that the
    // panel hands over the credentials from the preview and the imported issues.
    const calls = vi.mocked(request).mock.calls.filter(([path]) => path.endsWith("/sync/jira/comments"));
    expect(calls.map(([, options]) => JSON.parse(String(options?.body)).issue_id).sort()).toEqual(["id-1", "id-2", "id-3"]);
    for (const [, options] of calls) {
      expect(JSON.parse(String(options?.body))).toMatchObject({ base_url: "https://example.atlassian.net", token: "secret-token" });
    }

    expect(screen.getByText(/1 issue could not be fully copied/)).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Download import report" }));
    const report = JSON.parse(await readBlob(blobs[blobs.length - 1]));
    expect(report.content_failures).toEqual([{ issue_key: "PLAT-3", error: "Jira refused" }]);
    expect(report.excluded_fields).toEqual([]);
  });

  it("refreshes cached data after copying comments even when nothing failed", async () => {
    vi.mocked(request).mockReset();
    vi.mocked(request).mockImplementation(async path => {
      if (path.endsWith("/renumber")) return nothingToRenumber;
      if (path.endsWith("/sync/preview")) return {
        provider: "jira", project_name: "Platform", project_key: "PLAT", statuses: ["Open"], content_copy: true,
        issues: [{
          external_id: "PLAT-1", title: "Ticket 1", description: null,
          issue_type: "task", priority: "medium", status: "Open", labels: [],
        }],
      };
      if (path === "/projects/p-1/workflow") return { revision: 1, columns: [{ id: "column-1", name: "Todo" }] };
      if (path.endsWith("/sync/import")) return {
        project_id: "p-1", project_key: "PLAT", imported_count: 1, updated_count: 0, skipped_count: 0,
        outcomes: [{ row: 1, external_id: "PLAT-1", issue_id: "id-1", result: "created" }],
      };
      return { imported: 1, updated: 0 };
    });
    const queries = new QueryClient();
    const invalidate = vi.spyOn(queries, "invalidateQueries");
    render(
      <QueryClientProvider client={queries}>
        <MemoryRouter>
          <ExternalSyncPanel workspaceId="ws-1" jiraOnly />
        </MemoryRouter>
      </QueryClientProvider>,
    );
    fireEvent.change(screen.getByLabelText("Jira Base URL"), { target: { value: "https://example.atlassian.net" } });
    fireEvent.change(screen.getByLabelText("Jira API Token"), { target: { value: "secret-token" } });
    fireEvent.change(screen.getByLabelText("Jira Project Key"), { target: { value: "PLAT" } });
    fireEvent.click(screen.getByRole("button", { name: /Fetch & Preview Tickets/ }));
    await screen.findByText("1 Jira ticket in preview");
    fireEvent.change(screen.getByRole("combobox", { name: "Destination project" }), { target: { value: "p-1" } });
    fireEvent.change(await screen.findByRole("combobox", { name: "Map status Open" }), { target: { value: "column-1" } });
    invalidate.mockClear();
    fireEvent.click(screen.getByRole("button", { name: "Sync 1 Ticket to Kanbrix" }));
    await screen.findByText("Copying comments: 1 / 1 issues");
    await waitFor(() => expect(screen.getByRole("status")).toHaveTextContent("PLAT: 1 created"));
    expect(invalidate).toHaveBeenCalledTimes(2);
  });

  describe("attachments option", () => {
    const attachment = (n: number, size: number) => ({
      id: `att-${n}`, filename: `file-${n}.png`, size, mime_type: "image/png",
    });
    const issue = (n: number, attachments?: ReturnType<typeof attachment>[]) => ({
      external_id: `PLAT-${n}`, title: `Ticket ${n}`, description: null,
      issue_type: "task", priority: "medium", status: "Open", labels: [],
      ...(attachments ? { attachments } : {}),
    });

    async function previewAndSync(
      issues: ReturnType<typeof issue>[],
      respond: (path: string, body: Record<string, unknown>) => unknown = () => ({ imported: 1, updated: 0 }),
      { untick = false, flag = { content_copy: true } as Record<string, unknown> } = {},
    ) {
      vi.mocked(request).mockReset();
      vi.mocked(request).mockImplementation(async (path, options) => {
        if (path.endsWith("/sync/preview")) return {
          provider: "jira", project_name: "Platform", project_key: "PLAT", statuses: ["Open"], ...flag, issues,
        };
        if (path === "/projects/p-1/workflow") return { revision: 1, columns: [{ id: "column-1", name: "Todo" }] };
        if (path.endsWith("/sync/import")) return {
          project_id: "p-1", project_key: "PLAT", imported_count: issues.length, updated_count: 0, skipped_count: 0,
          outcomes: issues.map((it, i) => ({ row: i + 1, external_id: it.external_id, issue_id: `id-${i + 1}`, result: "created" })),
        };
        const result = respond(path, JSON.parse(String(options?.body)));
        if (result instanceof Error) throw result;
        return result;
      });
      render(
        <QueryClientProvider client={new QueryClient()}>
          <MemoryRouter>
            <ExternalSyncPanel workspaceId="ws-1" jiraOnly />
          </MemoryRouter>
        </QueryClientProvider>,
      );
      fireEvent.change(screen.getByLabelText("Jira Base URL"), { target: { value: "https://example.atlassian.net" } });
      fireEvent.change(screen.getByLabelText("Jira API Token"), { target: { value: "secret-token" } });
      fireEvent.change(screen.getByLabelText("Jira Project Key"), { target: { value: "PLAT" } });
      fireEvent.click(screen.getByRole("button", { name: /Fetch & Preview Tickets/ }));
      await screen.findByText(/Jira tickets? in preview/);
      if (untick) fireEvent.click(screen.getByRole("checkbox", { name: /Import attachments/ }));
      fireEvent.change(screen.getByRole("combobox", { name: "Destination project" }), { target: { value: "p-1" } });
      fireEvent.change(await screen.findByRole("combobox", { name: "Map status Open" }), { target: { value: "column-1" } });
      fireEvent.click(screen.getByRole("button", { name: /^Sync \d+ Tickets? to Kanbrix$/ }));
      await waitFor(() => expect(screen.getByRole("status")).toHaveTextContent("PLAT:"), { timeout: 4000 });
    }

    const attachmentCalls = () => vi.mocked(request).mock.calls
      .filter(([path]) => path.endsWith("/sync/jira/attachments"))
      .map(([path, options]) => ({ path, options, body: JSON.parse(String(options?.body)) }));

    async function downloadReport() {
      const blobs: Blob[] = [];
      const original = { create: URL.createObjectURL, revoke: URL.revokeObjectURL };
      URL.createObjectURL = (blob: Blob) => { blobs.push(blob); return "blob:report"; };
      URL.revokeObjectURL = vi.fn();
      const click = vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(() => {});
      onTestFinished(() => {
        click.mockRestore();
        URL.createObjectURL = original.create;
        URL.revokeObjectURL = original.revoke;
      });
      fireEvent.click(screen.getByRole("button", { name: "Download import report" }));
      return JSON.parse(await readBlob(blobs[blobs.length - 1]));
    }

    it("shows a checked checkbox with the file count and size when the preview has attachments", async () => {
      vi.mocked(request).mockReset();
      vi.mocked(request).mockImplementation(async path => {
        if (path.endsWith("/sync/preview")) return {
          provider: "jira", project_name: "Platform", project_key: "PLAT", statuses: ["Open"], content_copy: true,
          issues: [issue(1, [attachment(1, 500_000), attachment(2, 400_000)]), issue(2), issue(3, [attachment(3, 300_000)])],
        };
        return { revision: 1, columns: [] };
      });
      render(
        <QueryClientProvider client={new QueryClient()}>
          <MemoryRouter><ExternalSyncPanel workspaceId="ws-1" jiraOnly /></MemoryRouter>
        </QueryClientProvider>,
      );
      fireEvent.change(screen.getByLabelText("Jira Base URL"), { target: { value: "https://example.atlassian.net" } });
      fireEvent.change(screen.getByLabelText("Jira API Token"), { target: { value: "secret-token" } });
      fireEvent.change(screen.getByLabelText("Jira Project Key"), { target: { value: "PLAT" } });
      fireEvent.click(screen.getByRole("button", { name: /Fetch & Preview Tickets/ }));
      const box = await screen.findByRole("checkbox", { name: "Import attachments (3 files, 1.2 MB)" });
      expect(box).toBeChecked();
      expect(screen.getByText(/Imports title, description.*comments, attachments and source ID/)).toBeInTheDocument();
    });

    it.each([
      ["absent (a preview saved before it existed)", {}],
      ["false (Jira Server or Data Center)", { content_copy: false }],
    ])("offers no checkbox and makes no copy requests when content_copy is %s", async (_name, flag) => {
      await previewAndSync([issue(1, [attachment(1, 500_000)])], undefined, { flag });
      expect(screen.queryByRole("checkbox", { name: /Import attachments/ })).not.toBeInTheDocument();
      expect(screen.getByText(/Imports title, description/)).toHaveTextContent("Attachments and comments are excluded.");
      expect(vi.mocked(request).mock.calls.filter(([path]) => path.includes("/sync/jira/"))).toEqual([]);
    });

    it("says comments and attachments while files are copied", async () => {
      await previewAndSync([issue(1, [attachment(1, 1000)])]);
      expect(screen.getByText("Copying comments and attachments: 1 / 1 issues")).toBeInTheDocument();
    });

    it("says only comments when the box is unticked or no issue has files", async () => {
      await previewAndSync([issue(1, [attachment(1, 1000)])], undefined, { untick: true });
      expect(screen.getByText("Copying comments: 1 / 1 issues")).toBeInTheDocument();
      cleanup();
      await previewAndSync([issue(1)]);
      expect(screen.getByText("Copying comments: 1 / 1 issues")).toBeInTheDocument();
    });

    it("uses the singular for one file", async () => {
      await previewAndSync([issue(1, [attachment(1, 2_000_000)])]);
      expect(screen.getByRole("checkbox", { name: "Import attachments (1 file, 2.0 MB)" })).toBeInTheDocument();
    });

    it("omits the checkbox when no issue has attachments and makes no attachment calls", async () => {
      await previewAndSync([issue(1), issue(2)]);
      expect(screen.queryByRole("checkbox", { name: /Import attachments/ })).not.toBeInTheDocument();
      expect(attachmentCalls()).toHaveLength(0);
    });

    it("copies attachments after the comments call, only for issues that have them", async () => {
      const order: string[] = [];
      await previewAndSync(
        [issue(1, [attachment(1, 1000), attachment(2, 2000)]), issue(2), issue(3, [attachment(3, 3000)])],
        (path, body) => {
          order.push(`${path.split("/").pop()}:${body.issue_key ?? body.issue_id}`);
          return path.endsWith("/attachments") ? { imported: 1, skipped: 0, failed: [] } : { imported: 1, updated: 0 };
        },
      );
      const calls = attachmentCalls();
      expect(calls.map(c => c.body.issue_id).sort()).toEqual(["id-1", "id-1", "id-3"]);
      expect(calls.every(c => c.path === "/workspaces/ws-1/sync/jira/attachments" && c.options?.method === "POST")).toBe(true);
      const first = calls.filter(c => c.body.issue_id === "id-1").map(c => c.body);
      expect(first[0]).toMatchObject({ base_url: "https://example.atlassian.net", token: "secret-token", issue_id: "id-1" });
      // One request per file, in listed order, naming only the file: the server
      // reads name, size and type from Jira.
      expect(first.map(body => body.attachments)).toEqual([[{ id: "att-1" }], [{ id: "att-2" }]]);
      expect(first.every(body => !("all_attachments" in body))).toBe(true);
      expect(order.indexOf("comments:PLAT-1")).toBeLessThan(order.indexOf("attachments:id-1"));
      expect(order.indexOf("comments:PLAT-3")).toBeLessThan(order.indexOf("attachments:id-3"));
      expect(order.filter(entry => entry.startsWith("comments:"))).toHaveLength(3);
      const report = await downloadReport();
      expect(report.excluded_fields).toEqual([]);
      expect(report.content_failures).toEqual([]);
    });

    it("makes no attachment calls and reports attachments as excluded when unchecked", async () => {
      await previewAndSync([issue(1, [attachment(1, 1000)])], undefined, { untick: true });
      expect(attachmentCalls()).toHaveLength(0);
      const report = await downloadReport();
      expect(report.excluded_fields).toEqual(["attachments"]);
    });

    it("records per-file failures and thrown errors in the report and the failure count", async () => {
      await previewAndSync(
        [issue(1, [attachment(1, 1000), attachment(2, 1000)]), issue(2, [attachment(3, 1000)]), issue(3, [attachment(4, 1000)])],
        (path, body) => {
          if (path.endsWith("/comments")) return body.issue_key === "PLAT-3"
            ? new ApiError(502, "BAD_REQUEST", "Comments refused") : { imported: 1, updated: 0 };
          if (body.issue_id === "id-1") return (body.attachments as { id: string }[])[0].id === "att-2"
            ? { imported: 0, skipped: 0, failed: [{ filename: "file-2.png", reason: "too large" }] }
            : { imported: 1, skipped: 0, failed: [] };
          if (body.issue_id === "id-2") return new ApiError(502, "BAD_REQUEST", "Jira refused");
          return { imported: 1, skipped: 0, failed: [] };
        },
      );
      // comments failed for PLAT-3, so none of its files were copied
      expect(attachmentCalls().map(c => c.body.issue_id).sort()).toEqual(["id-1", "id-1", "id-2"]);
      expect(screen.getByRole("status")).toHaveTextContent(/3 issues could not be fully copied/);
      const report = await downloadReport();
      expect(report.content_failures).toEqual([
        { issue_key: "PLAT-1", error: "file-2.png: too large" },
        { issue_key: "PLAT-2", error: "file-3.png: Jira refused" },
        { issue_key: "PLAT-3", error: "Comments refused" },
        { issue_key: "PLAT-3", error: "Files were not copied because the comments or the attachment list could not be read. Run the import again." },
      ]);
    });

    it("counts distinct issues in the status line and orders the report by issue then filename", async () => {
      await previewAndSync(
        [issue(1, [attachment(1, 1000), attachment(2, 1000), attachment(3, 1000)]), issue(2, [attachment(4, 1000)])],
        (path, body) => {
          if (path.endsWith("/comments")) return { imported: 1, updated: 0 };
          const id = (body.attachments as { id: string }[])[0].id;
          const reasons: Record<string, [string, string]> = {
            "att-1": ["file-1.png", "too large"], "att-3": ["file-3.png", "gone"], "att-4": ["file-4.png", "gone"],
          };
          const [filename, reason] = reasons[id] ?? [];
          return { imported: filename ? 0 : 1, skipped: 0, failed: filename ? [{ filename, reason }] : [] };
        },
      );
      expect(screen.getByRole("status")).toHaveTextContent(/2 issues could not be fully copied/);
      const report = await downloadReport();
      expect(report.content_failures).toEqual([
        { issue_key: "PLAT-1", error: "file-1.png: too large" },
        { issue_key: "PLAT-1", error: "file-3.png: gone" },
        { issue_key: "PLAT-2", error: "file-4.png: gone" },
      ]);
    });

    it("says 1 issue when a single issue has several failures", async () => {
      await previewAndSync(
        [issue(1, [attachment(1, 1000), attachment(2, 1000)])],
        (path, body) => path.endsWith("/comments")
          ? { imported: 1, updated: 0 }
          : { imported: 0, skipped: 0, failed: [
            { filename: `file-${(body.attachments as { id: string }[])[0].id.slice(4)}.png`, reason: "too large" },
          ] },
      );
      const status = screen.getByRole("status");
      expect(status).toHaveTextContent(/1 issue could not be fully copied/);
      expect(status).not.toHaveTextContent(/2 issues/);
      const report = await downloadReport();
      expect(report.content_failures).toHaveLength(2);
    });
  });

  async function copyAndReadReport(
    preview: Record<string, unknown>,
    restricted: Record<string, number>,
    leftOut: Record<string, string[]> = {},
    others: Record<string, { removed?: number; empty?: number; removed_files?: string[] }> = {},
  ) {
    const blobs: Blob[] = [];
    const originalUrl = { create: URL.createObjectURL, revoke: URL.revokeObjectURL };
    URL.createObjectURL = (blob: Blob) => { blobs.push(blob); return "blob:report"; };
    URL.revokeObjectURL = vi.fn();
    const click = vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(() => {});
    onTestFinished(() => {
      click.mockRestore();
      URL.createObjectURL = originalUrl.create;
      URL.revokeObjectURL = originalUrl.revoke;
    });
    const issue = (n: number) => ({
      external_id: `PLAT-${n}`, title: `Ticket ${n}`, description: null,
      issue_type: "task", priority: "medium", status: "Open", labels: [],
    });
    const count = (preview.issues as unknown[] | undefined)?.length ?? 3;
    vi.mocked(request).mockReset();
    vi.mocked(request).mockImplementation(async (path, options) => {
      if (path.endsWith("/renumber")) return nothingToRenumber;
      if (path.endsWith("/sync/preview")) return {
        provider: "jira", project_name: "Platform", project_key: "PLAT", statuses: ["Open"],
        issues: [issue(1), issue(2), issue(3)], ...preview,
      };
      if (path === "/projects/p-1/workflow") return { revision: 1, columns: [{ id: "column-1", name: "Todo" }] };
      if (path.endsWith("/sync/import")) return {
        project_id: "p-1", project_key: "PLAT", imported_count: count, updated_count: 0, skipped_count: 0,
        outcomes: Array.from({ length: count }, (_, i) => i + 1).map(n => ({ row: n, external_id: `PLAT-${n}`, issue_id: `id-${n}`, result: "created" })),
      };
      const body = JSON.parse(String(options?.body));
      if (path.endsWith("/attachments")) {
        const id = body.attachments[0].id as string;
        return { imported: leftOut[id] ? 0 : 1, skipped: 0, failed: [], left_out: leftOut[id] ?? [] };
      }
      return { imported: 1, updated: 0, restricted: restricted[body.issue_key as string] ?? 0, ...others[body.issue_key as string] };
    });
    render(
      <QueryClientProvider client={new QueryClient()}>
        <MemoryRouter>
          <ExternalSyncPanel workspaceId="ws-1" jiraOnly />
        </MemoryRouter>
      </QueryClientProvider>,
    );
    fireEvent.change(screen.getByLabelText("Jira Base URL"), { target: { value: "https://example.atlassian.net" } });
    fireEvent.change(screen.getByLabelText("Jira API Token"), { target: { value: "secret-token" } });
    fireEvent.change(screen.getByLabelText("Jira Project Key"), { target: { value: "PLAT" } });
    fireEvent.click(screen.getByRole("button", { name: /Fetch & Preview Tickets/ }));
    await screen.findByText(`${count} Jira ${count === 1 ? "ticket" : "tickets"} in preview`);
    fireEvent.change(screen.getByRole("combobox", { name: "Destination project" }), { target: { value: "p-1" } });
    fireEvent.change(await screen.findByRole("combobox", { name: "Map status Open" }), { target: { value: "column-1" } });
    fireEvent.click(screen.getByRole("button", { name: `Sync ${count} ${count === 1 ? "Ticket" : "Tickets"} to Kanbrix` }));
    await screen.findByRole("button", { name: "Download import report" });
    fireEvent.click(screen.getByRole("button", { name: "Download import report" }));
    return JSON.parse(await readBlob(blobs[blobs.length - 1]));
  }

  it("says how many restricted comments were not copied and lists them in the report", async () => {
    const report = await copyAndReadReport({ content_copy: true }, { "PLAT-1": 2, "PLAT-3": 1 });
    expect(screen.getByRole("status")).toHaveTextContent("3 restricted comments were not copied");
    expect(report.restricted_comments).toEqual([
      { issue_key: "PLAT-1", count: 2 },
      { issue_key: "PLAT-3", count: 1 },
    ]);
    expect(report.content_failures).toEqual([]);
  });

  it("says how many files of restricted comments were left out and lists them in the report", async () => {
    const report = await copyAndReadReport(
      { content_copy: true, issues: [1, 2, 3].map(n => ({
        external_id: `PLAT-${n}`, title: `Ticket ${n}`, description: null, issue_type: "task",
        priority: "medium", status: "Open", labels: [],
        attachments: [{ id: `att-${n}`, filename: n === 2 ? "other.png" : "plan.pdf", size: 5, mime_type: null }],
      })) },
      { "PLAT-1": 1 },
      { "att-1": ["plan.pdf"], "att-3": ["plan.pdf"] },
    );
    expect(screen.getByRole("status")).toHaveTextContent("2 files of restricted comments were not copied.");
    expect(report.restricted_files).toEqual([
      { issue_key: "PLAT-1", files: ["plan.pdf"] },
      { issue_key: "PLAT-3", files: ["plan.pdf"] },
    ]);
  });

  it("uses the singular for one file of a restricted comment", async () => {
    const report = await copyAndReadReport(
      { content_copy: true, issues: [{
        external_id: "PLAT-1", title: "Ticket 1", description: null, issue_type: "task",
        priority: "medium", status: "Open", labels: [],
        attachments: [{ id: "att-1", filename: "plan.pdf", size: 5, mime_type: null }],
      }] },
      {},
      { "att-1": ["plan.pdf"] },
    );
    expect(screen.getByRole("status")).toHaveTextContent("1 file of a restricted comment was not copied.");
    expect(report.restricted_files).toEqual([{ issue_key: "PLAT-1", files: ["plan.pdf"] }]);
  });

  it("says how many comments Jira no longer returns were removed and lists removed and empty ones in the report", async () => {
    const report = await copyAndReadReport(
      { content_copy: true },
      {},
      {},
      { "PLAT-1": { removed: 2 }, "PLAT-2": { empty: 1 }, "PLAT-3": { removed: 1, empty: 4 } },
    );
    expect(screen.getByRole("status")).toHaveTextContent("3 comments that Jira no longer returns were removed.");
    expect(screen.getByRole("status")).not.toHaveTextContent("empty");
    expect(report.removed_comments).toEqual([{ issue_key: "PLAT-1", count: 2 }, { issue_key: "PLAT-3", count: 1 }]);
    expect(report.empty_comments).toEqual([{ issue_key: "PLAT-2", count: 1 }, { issue_key: "PLAT-3", count: 4 }]);
  });

  it("uses the singular for one removed comment and shows nothing when none was removed", async () => {
    const report = await copyAndReadReport({ content_copy: true }, {}, {}, { "PLAT-2": { removed: 1 } });
    expect(screen.getByRole("status")).toHaveTextContent("1 comment that Jira no longer returns was removed.");
    expect(report.removed_comments).toEqual([{ issue_key: "PLAT-2", count: 1 }]);
    expect(report.empty_comments).toEqual([]);
    cleanup();
    const none = await copyAndReadReport({ content_copy: true }, {});
    expect(screen.getByRole("status")).not.toHaveTextContent("removed");
    expect(none.removed_comments).toEqual([]);
    expect(none.empty_comments).toEqual([]);
  });

  it("says how many files copied earlier were removed and lists them in the report", async () => {
    const report = await copyAndReadReport(
      { content_copy: true },
      {},
      {},
      { "PLAT-1": { removed_files: ["plan.pdf"] }, "PLAT-3": { removed_files: ["shot.png"] } },
    );
    expect(screen.getByRole("status")).toHaveTextContent("2 files copied earlier were removed because they are now in restricted comments.");
    expect(report.removed_files).toEqual([
      { issue_key: "PLAT-1", files: ["plan.pdf"] },
      { issue_key: "PLAT-3", files: ["shot.png"] },
    ]);
  });

  it("uses the singular for one removed file", async () => {
    const report = await copyAndReadReport({ content_copy: true }, {}, {}, { "PLAT-2": { removed_files: ["plan.pdf"] } });
    expect(screen.getByRole("status")).toHaveTextContent("1 file copied earlier was removed because it is now in a restricted comment.");
    expect(report.removed_files).toEqual([{ issue_key: "PLAT-2", files: ["plan.pdf"] }]);
  });

  it("shows no removed-file line and an empty report list for a server that sends no removed files", async () => {
    const report = await copyAndReadReport({ content_copy: true }, {});
    expect(screen.getByRole("status")).not.toHaveTextContent("removed");
    expect(report.removed_files).toEqual([]);
  });

  it("uses the singular for one restricted comment", async () => {
    const report = await copyAndReadReport({ content_copy: true }, { "PLAT-2": 1 });
    expect(screen.getByRole("status")).toHaveTextContent("1 restricted comment was not copied");
    expect(screen.getByRole("status")).not.toHaveTextContent("comments were not copied");
    expect(report.restricted_comments).toEqual([{ issue_key: "PLAT-2", count: 1 }]);
  });

  it("shows no restricted line and an empty report list when nothing was restricted", async () => {
    const report = await copyAndReadReport({ content_copy: true }, {});
    expect(screen.getByRole("status")).not.toHaveTextContent("restricted");
    expect(report.restricted_comments).toEqual([]);
    expect(report.excluded_fields).toEqual([]);
  });

  it.each([
    ["a preview without content_copy (saved before it existed)", {}],
    ["a preview with content_copy false", { content_copy: false }],
  ])("makes no copy requests for %s", async (_name, preview) => {
    const report = await copyAndReadReport(preview, { "PLAT-1": 2 });
    expect(vi.mocked(request).mock.calls.filter(([path]) => path.includes("/sync/jira/"))).toEqual([]);
    expect(screen.queryByText(/Copying comments/)).not.toBeInTheDocument();
    expect(screen.getByText(/Imports title, description/)).toHaveTextContent("Attachments and comments are excluded.");
    expect(screen.getByRole("status")).not.toHaveTextContent("restricted");
    expect(report.excluded_fields).toEqual(["attachments", "comments"]);
    expect(report.content_failures).toEqual([]);
    expect(report.restricted_comments).toEqual([]);
  });

  async function previewJira(extra: object, result: object = {}) {
    vi.mocked(request).mockReset();
    vi.mocked(request).mockImplementation(async path => {
      if (path.endsWith("/renumber")) return nothingToRenumber;
      if (path.endsWith("/sync/preview")) return {
        provider: "jira", project_name: "Platform", project_key: "KEY", statuses: ["Todo"],
        issues: [{ external_id: "KEY-1", title: "First", issue_type: "task", priority: "high",
          status: "Todo", labels: [], sprint_ids: ["12"] }],
        ...extra,
      };
      if (path === "/projects/p-1/workflow") return { revision: 1, columns: [{ id: "c-1", name: "Todo" }] };
      return { project_id: "p-1", project_key: "KEY", imported_count: 1, updated_count: 0, skipped_count: 0, ...result };
    });
    render(
      <QueryClientProvider client={new QueryClient()}>
        <MemoryRouter><ExternalSyncPanel workspaceId="ws-1" jiraOnly /></MemoryRouter>
      </QueryClientProvider>,
    );
    fireEvent.change(screen.getByLabelText("Jira Base URL"), { target: { value: "https://example.atlassian.net" } });
    fireEvent.change(screen.getByLabelText("Jira API Token"), { target: { value: "secret-token" } });
    fireEvent.change(screen.getByLabelText("Jira Project Key"), { target: { value: "KEY" } });
    fireEvent.click(screen.getByRole("button", { name: /Fetch & Preview Tickets/ }));
    await screen.findByText("1 Jira ticket in preview");
  }

  async function runImport() {
    fireEvent.change(screen.getByRole("combobox", { name: "Destination project" }), { target: { value: "p-1" } });
    await screen.findByRole("combobox", { name: "Map status Todo" });
    fireEvent.click(screen.getByRole("button", { name: "Sync 1 Ticket to Kanbrix" }));
    return screen.findByText(/1 created/);
  }

  const sprints = [
    { external_id: "11", name: "Sprint 11", status: "completed" },
    { external_id: "12", name: "Sprint 12", status: "active" },
  ];

  it("shows the Jira sprints it found and imports them", async () => {
    await previewJira({ sprints }, { sprint_count: 2 });
    expect(screen.getByRole("checkbox", { name: "Import sprints (1 active, 0 planned, 1 completed)" })).toBeChecked();
    expect(await runImport()).toHaveTextContent("2 sprints imported.");
    const sent = vi.mocked(request).mock.calls.find(([path]) => path.endsWith("/sync/import"));
    const body = JSON.parse(String(sent?.[1]?.body));
    expect(body.sprints).toEqual(sprints);
    expect(body.issues[0].sprint_ids).toEqual(["12"]);
  });

  it("leaves the sprints out when the option is unticked, and ticks it again for the next preview", async () => {
    await previewJira({ sprints });
    fireEvent.click(screen.getByRole("checkbox", { name: /Import sprints/ }));
    expect(screen.getByText(/Sprints are excluded/)).toBeInTheDocument();
    expect(await runImport()).not.toHaveTextContent(/sprint/);
    const sent = vi.mocked(request).mock.calls.find(([path]) => path.endsWith("/sync/import"));
    expect(JSON.parse(String(sent?.[1]?.body))).not.toHaveProperty("sprints");

    fireEvent.change(screen.getByLabelText("Jira API Token"), { target: { value: "secret-token" } });
    fireEvent.click(screen.getByRole("button", { name: /Fetch & Preview Tickets/ }));
    await waitFor(() => expect(screen.getByRole("checkbox", { name: /Import sprints/ })).toBeChecked());
  });

  it("says so when the destination project has sprints turned off", async () => {
    await previewJira({ sprints }, { sprint_count: 0, sprints_skipped: "disabled" });
    expect(await runImport()).toHaveTextContent("Sprints are turned off for this project, so none were imported.");
  });

  it("says so when the user may not manage sprints", async () => {
    await previewJira({ sprints }, { sprint_count: 0, sprints_skipped: "forbidden" });
    expect(await runImport()).toHaveTextContent("You may not manage sprints in this workspace, so none were imported.");
  });

  it("warns before importing when Jira does not share its sprints", async () => {
    await previewJira({ sprints: null });
    expect(screen.getByText(/Jira did not share its sprint field/)).toBeInTheDocument();
  });

  it("stays quiet about sprints when the Jira project has none", async () => {
    await previewJira({ sprints: [] });
    expect(screen.queryByText(/sprint field/)).not.toBeInTheDocument();
    expect(screen.queryByRole("checkbox", { name: /Import sprints/ })).not.toBeInTheDocument();
  });

  describe("Keep Jira IDs", () => {
    async function previewAndMap(importResponse: Record<string, unknown> = {}) {
      vi.mocked(request).mockReset();
      vi.mocked(request).mockImplementation(async path => {
        if (path.endsWith("/renumber")) return nothingToRenumber;
        if (path.endsWith("/sync/preview")) return {
          provider: "jira",
          project_name: "Platform",
          project_key: "KEY",
          statuses: ["To Do"],
          issues: [{
            external_id: "KEY-340", title: "Migrate auth tokens", description: null,
            issue_type: "feature", priority: "high", status: "To Do", labels: [],
          }],
        };
        if (path === "/projects/p-1/workflow") return { revision: 1, columns: [{ id: "column-1", name: "To Do" }] };
        return {
          project_id: "p-1", project_key: "KEY",
          imported_count: 1, updated_count: 0, skipped_count: 0,
          outcomes: [],
          ...importResponse,
        };
      });
      render(
        <QueryClientProvider client={new QueryClient()}>
          <MemoryRouter>
            <ExternalSyncPanel workspaceId="ws-1" jiraOnly />
          </MemoryRouter>
        </QueryClientProvider>,
      );
      fireEvent.change(screen.getByLabelText("Jira Base URL"), { target: { value: "https://example.atlassian.net" } });
      fireEvent.change(screen.getByLabelText("Jira API Token"), { target: { value: "secret-token" } });
      fireEvent.change(screen.getByLabelText("Jira Project Key"), { target: { value: "KEY" } });
      fireEvent.click(screen.getByRole("button", { name: /Fetch & Preview Tickets/ }));
      await screen.findByText("1 Jira ticket in preview");
      fireEvent.change(screen.getByRole("combobox", { name: "Destination project" }), { target: { value: "p-1" } });
      await screen.findByRole("combobox", { name: "Map status To Do" });
      await waitFor(() => expect(screen.getByRole("button", { name: "Sync 1 Ticket to Kanbrix" })).toBeEnabled());
    }

    function importBodies() {
      return vi.mocked(request).mock.calls
        .filter(([path]) => path.endsWith("/sync/import"))
        .map(([, options]) => JSON.parse(String(options?.body)));
    }

    it("sends keep_source_ids true by default for Jira", async () => {
      await previewAndMap();
      const checkbox = screen.getByRole("checkbox", { name: "Keep Jira IDs" });
      expect(checkbox).toBeChecked();
      expect(screen.getByText("Imported issues get their Jira number when it is free. Existing issues never move; when a number is taken, the imported issue gets the next free one.")).toBeInTheDocument();
      fireEvent.click(screen.getByRole("button", { name: "Sync 1 Ticket to Kanbrix" }));
      await screen.findByRole("status");
      expect(importBodies()).toHaveLength(1);
      expect(importBodies()[0].keep_source_ids).toBe(true);
    });

    it("sends keep_source_ids false when unticked", async () => {
      await previewAndMap();
      fireEvent.click(screen.getByRole("checkbox", { name: "Keep Jira IDs" }));
      expect(screen.getByRole("checkbox", { name: "Keep Jira IDs" })).not.toBeChecked();
      fireEvent.click(screen.getByRole("button", { name: "Sync 1 Ticket to Kanbrix" }));
      await screen.findByRole("status");
      expect(importBodies()[0].keep_source_ids).toBe(false);
    });

    const collision = (row: number, requested: number, assigned: number) => ({
      row, external_id: `KEY-${requested}`, issue_id: `issue-${row}`,
      requested_number: requested, assigned_number: assigned,
    });

    async function importAndReadReport(importResponse: Record<string, unknown>) {
      const blobs: Blob[] = [];
      const originalUrl = { create: URL.createObjectURL, revoke: URL.revokeObjectURL };
      URL.createObjectURL = (blob: Blob) => { blobs.push(blob); return "blob:report"; };
      URL.revokeObjectURL = () => {};
      const click = vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(() => {});
      onTestFinished(() => {
        URL.createObjectURL = originalUrl.create;
        URL.revokeObjectURL = originalUrl.revoke;
        click.mockRestore();
      });
      await previewAndMap(importResponse);
      fireEvent.click(screen.getByRole("button", { name: "Sync 1 Ticket to Kanbrix" }));
      const status = await screen.findByRole("status");
      fireEvent.click(screen.getByRole("button", { name: "Download import report" }));
      return { status, report: JSON.parse(await readBlob(blobs[blobs.length - 1])) };
    }

    it("says that one issue got another number", async () => {
      const { status } = await importAndReadReport({ number_collisions: [collision(1, 340, 341)] });
      expect(status).toHaveTextContent("1 issue got another number because its own was already in use.");
    });

    it("says how many issues got another number", async () => {
      const { status } = await importAndReadReport({
        number_collisions: [collision(1, 340, 342), collision(2, 341, 343)],
      });
      expect(status).toHaveTextContent("2 issues got another number because theirs were already in use.");
    });

    it("lists the source key and the new key of each collision in the report", async () => {
      const { report } = await importAndReadReport({ number_collisions: [collision(1, 340, 341)] });
      expect(report.number_collisions).toEqual([
        { source_key: "KEY-340", issue_key: "KEY-341", ...collision(1, 340, 341) },
      ]);
    });

    it("adds nothing about a repair to the collision sentence", async () => {
      const { status } = await importAndReadReport({ number_collisions: [collision(1, 340, 341)] });
      expect(status).toHaveTextContent("1 issue got another number because its own was already in use.");
      expect(status).not.toHaveTextContent("repair");
    });

    it("says that an issue got another number for another provider, with nothing about a repair", async () => {
      vi.mocked(request).mockReset();
      vi.mocked(request).mockImplementation(async path => {
        if (path.endsWith("/sync/preview")) return {
          provider: "github",
          project_name: "Octo",
          project_key: "OCTO",
          statuses: ["Todo"],
          issues: [{
            external_id: "octo/repo#340", title: "Migrate auth tokens", description: null,
            issue_type: "feature", priority: "high", status: "Todo", labels: [],
          }],
        };
        return {
          project_id: "p-1", project_key: "OCTO",
          imported_count: 1, updated_count: 0, skipped_count: 0,
          outcomes: [], number_collisions: [collision(1, 340, 341)],
        };
      });
      render(
        <QueryClientProvider client={new QueryClient()}>
          <MemoryRouter>
            <ExternalSyncPanel workspaceId="ws-1" />
          </MemoryRouter>
        </QueryClientProvider>,
      );
      fireEvent.click(screen.getByRole("button", { name: "GitHub Issues" }));
      fireEvent.change(screen.getByLabelText("GitHub Personal Access Token"), { target: { value: "secret-token" } });
      fireEvent.change(screen.getByLabelText("Repository (owner/repo)"), { target: { value: "octo/repo" } });
      fireEvent.click(screen.getByRole("button", { name: /Fetch & Preview Tickets/ }));
      await screen.findByText("Preview: 1 tickets ready to sync");
      fireEvent.click(screen.getByRole("button", { name: "Sync 1 Ticket to Kanbrix" }));

      const status = await screen.findByRole("status");
      expect(status).toHaveTextContent("1 issue got another number because its own was already in use.");
      expect(status).not.toHaveTextContent("repair");
    });

    it.each([
      ["no collision", { number_collisions: [] }],
      ["a server that does not send the field", {}],
    ])("says nothing about numbers and reports an empty list for %s", async (_, response) => {
      const { status, report } = await importAndReadReport(response);
      expect(status).toHaveTextContent("1 created");
      expect(status).not.toHaveTextContent("another number");
      expect(report.number_collisions).toEqual([]);
    });
  });

  describe("Jira numbers", () => {
    const offNumber = {
      project_key: "KEY", plan_id: "abc123", conflicts: [],
      moves: [{ issue_id: "issue-1", title: "First", external_id: "KEY-1", from: 2, to: 1, reason: "jira_id" }],
    };
    const line = "1 issue does not have its Jira number.";

    function mockJira(provider: string, checks: unknown[], content: Promise<void> = Promise.resolve()) {
      let next = 0;
      vi.mocked(request).mockReset();
      vi.mocked(request).mockImplementation(async (path, options) => {
        if (path.endsWith("/renumber")) return options?.method ? offNumber : checks[Math.min(next++, checks.length - 1)];
        if (path.endsWith("/sync/preview")) return {
          provider, project_name: "Platform", project_key: "KEY", statuses: ["Todo"], content_copy: true,
          issues: [{ external_id: "KEY-1", title: "First", issue_type: "task", priority: "high", status: "Todo", labels: [] }],
        };
        if (path === "/projects/p-1/workflow") return { revision: 1, columns: [{ id: "c-1", name: "Todo" }] };
        if (path.endsWith("/sync/import")) return {
          project_id: "p-1", project_key: "KEY", imported_count: 1, updated_count: 0, skipped_count: 0,
          outcomes: [{ row: 1, external_id: "KEY-1", issue_id: "issue-1", result: "created" }],
        };
        await content;
        return { imported: 1, updated: 0 };
      });
    }

    const checks = () => vi.mocked(request).mock.calls.filter(([path]) => path.endsWith("/renumber"));

    async function preview(jiraOnly = true) {
      render(
        <QueryClientProvider client={new QueryClient()}>
          <MemoryRouter><ExternalSyncPanel workspaceId="ws-1" jiraOnly={jiraOnly} /></MemoryRouter>
        </QueryClientProvider>,
      );
      if (jiraOnly) return fetchJira();
      fireEvent.click(screen.getByRole("button", { name: "GitHub Issues" }));
      fireEvent.change(screen.getByLabelText("GitHub Personal Access Token"), { target: { value: "secret-token" } });
      fireEvent.change(screen.getByLabelText("Repository (owner/repo)"), { target: { value: "KEY" } });
      fireEvent.click(screen.getByRole("button", { name: /Fetch & Preview Tickets/ }));
      await screen.findByRole("combobox", { name: "Destination project" });
    }

    async function fetchJira() {
      fireEvent.change(screen.getByLabelText("Jira Base URL"), { target: { value: "https://example.atlassian.net" } });
      fireEvent.change(screen.getByLabelText("Jira API Token"), { target: { value: "secret-token" } });
      fireEvent.change(screen.getByLabelText("Jira Project Key"), { target: { value: "KEY" } });
      fireEvent.click(screen.getByRole("button", { name: /Fetch & Preview Tickets/ }));
      await screen.findByRole("combobox", { name: "Destination project" });
    }

    const chooseDestination = () => fireEvent.change(
      screen.getByRole("combobox", { name: "Destination project" }), { target: { value: "p-1" } });

    it("shows the issues that are off their Jira number for the destination, not before it is chosen", async () => {
      mockJira("jira", [offNumber]);
      await preview();
      expect(checks()).toHaveLength(0);

      chooseDestination();

      expect(await screen.findByText(line)).toBeInTheDocument();
      expect(checks().map(([path]) => path)).toEqual(["/workspaces/ws-1/projects/p-1/renumber"]);
    });

    it("does not check for another provider", async () => {
      mockJira("github", [offNumber]);
      await preview(false);

      chooseDestination();
      fireEvent.click(screen.getByRole("button", { name: "Sync 1 Ticket to Kanbrix" }));
      await screen.findByText(/1 created/);

      expect(checks()).toHaveLength(0);
      expect(screen.queryByText(line)).not.toBeInTheDocument();
    });

    it("keeps the result of a renumbering during an export", async () => {
      mockJira("jira", [offNumber]);
      const create = vi.fn(() => "blob:export");
      const originalUrl = { create: URL.createObjectURL, revoke: URL.revokeObjectURL };
      URL.createObjectURL = create;
      URL.revokeObjectURL = () => {};
      const click = vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(() => {});
      onTestFinished(() => {
        URL.createObjectURL = originalUrl.create;
        URL.revokeObjectURL = originalUrl.revoke;
        click.mockRestore();
      });
      // The panel with the export buttons, unlike the Jira-only one.
      render(
        <QueryClientProvider client={new QueryClient()}>
          <MemoryRouter><ExternalSyncPanel workspaceId="ws-1" /></MemoryRouter>
        </QueryClientProvider>,
      );
      await fetchJira();
      chooseDestination();
      fireEvent.click(await screen.findByRole("button", { name: "Show" }));
      fireEvent.click(screen.getByRole("button", { name: "Renumber 1 issue" }));
      await screen.findByText("1 issue was renumbered.");

      fireEvent.click(screen.getByRole("button", { name: "Export JSON" }));
      await waitFor(() => expect(create).toHaveBeenCalled());

      expect(screen.getByText("1 issue was renumbered.")).toBeInTheDocument();
      expect(screen.getByRole("button", { name: "Download list" })).toBeInTheDocument();
    });

    it("checks again once the import and the copying are done, without showing the old numbers", async () => {
      let release!: () => void;
      const content = new Promise<void>(resolve => { release = resolve; });
      mockJira("jira", [offNumber, new Promise(() => {})], content);
      await preview();
      chooseDestination();
      await screen.findByText(line);

      fireEvent.click(await screen.findByRole("button", { name: "Sync 1 Ticket to Kanbrix" }));
      await screen.findByText("Copying comments: 0 / 1 issues");
      expect(screen.queryByText(line)).not.toBeInTheDocument();
      expect(checks()).toHaveLength(1);

      release();

      await screen.findByText(/1 created/);
      await waitFor(() => expect(checks()).toHaveLength(2));
      expect(screen.queryByText(line)).not.toBeInTheDocument();
      const paths = vi.mocked(request).mock.calls.map(([path]) => path);
      expect(paths.lastIndexOf("/workspaces/ws-1/projects/p-1/renumber"))
        .toBeGreaterThan(paths.findIndex(path => path.endsWith("/sync/jira/comments")));
    });
  });

  it("stops copying when the panel is closed: no new requests, no toast, nothing reported", async () => {
    const issues = Array.from({ length: 6 }, (_, i) => ({
      external_id: `PLAT-${i + 1}`, title: `Ticket ${i + 1}`, description: null, issue_type: "task",
      priority: "medium", status: "Open", labels: [],
      attachments: [{ id: `att-${i + 1}`, filename: `f-${i + 1}.png`, size: 1, mime_type: null }],
    }));
    let release: () => void = () => {};
    const gate = new Promise<void>(resolve => { release = resolve; });
    const signals: (AbortSignal | null | undefined)[] = [];
    vi.mocked(request).mockReset();
    toast.mockClear();
    vi.mocked(request).mockImplementation(async (path, options) => {
      if (path.endsWith("/renumber")) return nothingToRenumber;
      if (path.endsWith("/sync/preview")) return {
        provider: "jira", project_name: "Platform", project_key: "PLAT", statuses: ["Open"], content_copy: true, issues,
      };
      if (path === "/projects/p-1/workflow") return { revision: 1, columns: [{ id: "column-1", name: "Todo" }] };
      if (path.endsWith("/sync/import")) return {
        project_id: "p-1", project_key: "PLAT", imported_count: 6, updated_count: 0, skipped_count: 0,
        outcomes: issues.map((it, i) => ({ row: i + 1, external_id: it.external_id, issue_id: `id-${i + 1}`, result: "created" })),
      };
      if (path.endsWith("/comments")) {
        signals.push(options?.signal);
        await gate;
        return { imported: 1, updated: 0, restricted: 0 };
      }
      return { imported: 1, skipped: 0, failed: [] };
    });
    const { unmount } = render(
      <QueryClientProvider client={new QueryClient()}>
        <MemoryRouter>
          <ExternalSyncPanel workspaceId="ws-1" jiraOnly />
        </MemoryRouter>
      </QueryClientProvider>,
    );
    fireEvent.change(screen.getByLabelText("Jira Base URL"), { target: { value: "https://example.atlassian.net" } });
    fireEvent.change(screen.getByLabelText("Jira API Token"), { target: { value: "secret-token" } });
    fireEvent.change(screen.getByLabelText("Jira Project Key"), { target: { value: "PLAT" } });
    fireEvent.click(screen.getByRole("button", { name: /Fetch & Preview Tickets/ }));
    await screen.findByText("6 Jira tickets in preview");
    toast.mockClear();
    fireEvent.change(screen.getByRole("combobox", { name: "Destination project" }), { target: { value: "p-1" } });
    fireEvent.change(await screen.findByRole("combobox", { name: "Map status Open" }), { target: { value: "column-1" } });
    fireEvent.click(screen.getByRole("button", { name: "Sync 6 Tickets to Kanbrix" }));
    // Four comment requests are in flight, two issues wait for a free slot.
    await waitFor(() => expect(signals).toHaveLength(4));
    const before = vi.mocked(request).mock.calls.length;

    unmount();
    expect(signals.every(signal => signal?.aborted)).toBe(true);
    release();
    await new Promise(resolve => setTimeout(resolve, 50));
    expect(vi.mocked(request).mock.calls.length).toBe(before);
    expect(toast).not.toHaveBeenCalled();
    expect(vi.mocked(request).mock.calls.filter(([path]) => path.endsWith("/attachments"))).toEqual([]);
  });
});

describe("ExternalSyncPanel when the page is left", () => {
  const issue = {
    external_id: "PLAT-1", title: "Ticket 1", description: null, issue_type: "task",
    priority: "medium", status: "Open", labels: [],
  };
  const deferred = () => {
    let release: () => void = () => {};
    let fail: (error: Error) => void = () => {};
    const promise = new Promise<void>((resolve, reject) => { release = resolve; fail = reject; });
    return { promise, release, fail };
  };
  const flush = () => new Promise(resolve => setTimeout(resolve, 20));

  function mount(client = new QueryClient()) {
    const view = render(
      <QueryClientProvider client={client}>
        <MemoryRouter>
          <ExternalSyncPanel workspaceId="ws-1" jiraOnly />
        </MemoryRouter>
      </QueryClientProvider>,
    );
    fireEvent.change(screen.getByLabelText("Jira Base URL"), { target: { value: "https://example.atlassian.net" } });
    fireEvent.change(screen.getByLabelText("Jira API Token"), { target: { value: "secret-token" } });
    fireEvent.change(screen.getByLabelText("Jira Project Key"), { target: { value: "PLAT" } });
    return view;
  }

  async function startImport() {
    await screen.findByText("1 Jira ticket in preview");
    toast.mockClear();
    fireEvent.change(screen.getByRole("combobox", { name: "Destination project" }), { target: { value: "p-1" } });
    fireEvent.change(await screen.findByRole("combobox", { name: "Map status Open" }), { target: { value: "column-1" } });
    fireEvent.click(screen.getByRole("button", { name: "Sync 1 Ticket to Kanbrix" }));
  }

  const previewData = { provider: "jira", project_name: "Platform", project_key: "PLAT", statuses: ["Open"], content_copy: true, issues: [issue] };
  const imported = {
    project_id: "p-1", project_key: "PLAT", imported_count: 1, updated_count: 0, skipped_count: 0,
    outcomes: [{ row: 1, external_id: "PLAT-1", issue_id: "id-1", result: "created" }],
  };

  it("shows nothing and keeps nothing for a preview that arrives after leaving", async () => {
    const gate = deferred();
    const signals: (AbortSignal | null | undefined)[] = [];
    vi.mocked(request).mockReset();
    toast.mockClear();
    vi.mocked(request).mockImplementation(async (path, options) => {
      if (path.endsWith("/renumber")) return nothingToRenumber;
      if (path.endsWith("/sync/preview")) {
        signals.push(options?.signal);
        await gate.promise;
        return previewData;
      }
      return {};
    });
    const { unmount } = mount();
    fireEvent.click(screen.getByRole("button", { name: /Fetch & Preview Tickets/ }));
    await waitFor(() => expect(signals).toHaveLength(1));
    unmount();
    expect(signals[0]?.aborted).toBe(true);
    gate.release();
    await flush();
    expect(toast).not.toHaveBeenCalled();
  });

  it("shows nothing for a preview that fails after leaving", async () => {
    const gate = deferred();
    vi.mocked(request).mockReset();
    toast.mockClear();
    vi.mocked(request).mockImplementation(async path => {
      if (path.endsWith("/renumber")) return nothingToRenumber;
      if (path.endsWith("/sync/preview")) {
        await gate.promise;
      }
      return {};
    });
    const { unmount } = mount();
    fireEvent.click(screen.getByRole("button", { name: /Fetch & Preview Tickets/ }));
    await waitFor(() => expect(vi.mocked(request)).toHaveBeenCalled());
    unmount();
    gate.fail(new Error("late failure"));
    await flush();
    expect(toast).not.toHaveBeenCalled();
  });

  it("shows no result and no toast when the page is left during the final refresh", async () => {
    const refresh = deferred();
    const client = new QueryClient();
    let refreshes = 0;
    client.invalidateQueries = vi.fn(async () => {
      refreshes += 1;
      if (refreshes === 2) await refresh.promise;
    }) as unknown as QueryClient["invalidateQueries"];
    vi.mocked(request).mockReset();
    vi.mocked(request).mockImplementation(async path => {
      if (path.endsWith("/renumber")) return nothingToRenumber;
      if (path.endsWith("/sync/preview")) return previewData;
      if (path === "/projects/p-1/workflow") return { revision: 1, columns: [{ id: "column-1", name: "Todo" }] };
      if (path.endsWith("/sync/import")) return imported;
      return { imported: 1, updated: 0, restricted: 0 };
    });
    const { unmount } = mount(client);
    fireEvent.click(screen.getByRole("button", { name: /Fetch & Preview Tickets/ }));
    await startImport();
    // The copying is done; only the last refresh is pending.
    await waitFor(() => expect(refreshes).toBe(2));
    unmount();
    refresh.release();
    await flush();
    expect(toast).not.toHaveBeenCalled();
  });

  it("shows no error toast for an import that fails after leaving", async () => {
    const gate = deferred();
    vi.mocked(request).mockReset();
    vi.mocked(request).mockImplementation(async path => {
      if (path.endsWith("/renumber")) return nothingToRenumber;
      if (path.endsWith("/sync/preview")) return previewData;
      if (path === "/projects/p-1/workflow") return { revision: 1, columns: [{ id: "column-1", name: "Todo" }] };
      if (path.endsWith("/sync/import")) {
        await gate.promise;
        return imported;
      }
      return { imported: 1, updated: 0, restricted: 0 };
    });
    const { unmount } = mount();
    fireEvent.click(screen.getByRole("button", { name: /Fetch & Preview Tickets/ }));
    await startImport();
    await waitFor(() => expect(vi.mocked(request).mock.calls.some(([path]) => path.endsWith("/sync/import"))).toBe(true));
    unmount();
    gate.fail(new ApiError(500, "INTERNAL", "Boom"));
    await flush();
    expect(toast).not.toHaveBeenCalled();
    expect(vi.mocked(request).mock.calls.filter(([path]) => path.includes("/sync/jira/"))).toEqual([]);
  });
});
