import { fireEvent, render, screen, waitFor } from "@testing-library/react";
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

  async function previewJira(extra: object, result: object = {}) {
    vi.mocked(request).mockReset();
    vi.mocked(request).mockImplementation(async path => {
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
    expect(screen.getByText(/Attachments, comments, assignees and sprints are excluded/)).toBeInTheDocument();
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
});
