import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { MemoryRouter } from "react-router-dom";
import { describe, expect, it, vi } from "vitest";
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
vi.mock("./ui/Toast", () => ({
  useToast: () => ({ toast: vi.fn() }),
}));
vi.mock("../lib/api", async importOriginal => ({
  ...await importOriginal<typeof import("../lib/api")>(),
  request: vi.fn(),
  api: { issues: { list: vi.fn().mockResolvedValue([]) } },
}));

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
});
