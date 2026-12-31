import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { fireEvent, render, screen } from "@testing-library/react";
import { MemoryRouter } from "react-router-dom";
import { beforeEach, expect, it, vi } from "vitest";
import { IntegrationSettings } from "./IntegrationSettings";
import { api } from "../lib/api";

const workspace = { id: "ws-1", role: "Admin" };

vi.mock("../components/AiBotSettingsPanel", () => ({ AiBotSettingsPanel: () => null }));
vi.mock("../components/EmailSettingsPanel", () => ({ EmailSettingsPanel: () => null }));
vi.mock("../components/ExternalSyncPanel", () => ({ ExternalSyncPanel: () => <h2>External sync</h2> }));
vi.mock("../components/WebhookAutomationPanel", () => ({ WebhookAutomationPanel: () => null }));
vi.mock("../context/useWorkflow", () => ({ useWorkflow: () => ({ data: undefined }) }));
vi.mock("../context/WorkspaceContext", () => ({
  useWorkspace: () => ({ currentWorkspace: { ...workspace }, currentProject: { id: "p-1", statuses: [] } }),
}));
vi.mock("../context/AuthContext", () => ({ useAuth: () => ({ user: { id: "user-1" } }) }));
vi.mock("../components/ui/Toast", () => ({ useToast: () => ({ toast: vi.fn() }) }));
vi.mock("../lib/api", async importOriginal => ({
  ...(await importOriginal<typeof import("../lib/api")>()),
  request: vi.fn(async (path: string) =>
    path.endsWith("/git-transitions")
      ? { opened: null, merged: null }
      : { settings: { events: [], destination: "", notify_assignee: false, credential: false, jira_allowed_origins: [] }, destinations: [], history: [] },
  ),
}));

beforeEach(() => {
  workspace.id = "ws-1";
  vi.spyOn(api.github, "list").mockResolvedValue({ connections: [], can_connect: true });
});

function page() {
  const client = new QueryClient();
  const tree = () => (
    <MemoryRouter>
      <QueryClientProvider client={client}>
        <IntegrationSettings />
      </QueryClientProvider>
    </MemoryRouter>
  );
  const view = render(tree());
  return (id: string) => {
    workspace.id = id;
    view.rerender(tree());
  };
}

it("shows GitHub directly under the pull request transitions", async () => {
  page();
  await screen.findByRole("heading", { name: "Project pull request transitions" });
  const headings = screen.getAllByRole("heading").map(heading => heading.textContent);
  const transitions = headings.indexOf("Project pull request transitions");
  expect(headings.slice(transitions, transitions + 3)).toEqual([
    "Project pull request transitions", "GitHub", "External sync",
  ]);
});

it("forgets the secret when the workspace changes", async () => {
  const secret = "a".repeat(64);
  const connection = {
    id: "c-1", name: "Example", created_at: "2026-12-29T10:00:00Z", last_event_at: null,
    secret_readable: true, repositories: [], webhook: true, history_months: 12 as const, elsewhere: [], token: null,
  };
  vi.spyOn(api.github, "connect").mockResolvedValue({
    connection, webhook_url: "https://kanbrix.example.test/events", secret,
  });
  const switchTo = page();
  // Both workspaces are loaded beforehand, so that switching keeps the page on the screen.
  await screen.findByLabelText("Name");
  switchTo("ws-2");
  await screen.findByLabelText("Name");
  switchTo("ws-1");
  fireEvent.change(screen.getByLabelText("Name"), { target: { value: "Example" } });
  fireEvent.click(screen.getByRole("checkbox", { name: "Access token" }));
  fireEvent.click(screen.getByRole("checkbox", { name: "Webhook" }));
  fireEvent.click(screen.getByRole("button", { name: "Connect" }));
  await screen.findByDisplayValue(secret);
  switchTo("ws-2");
  expect(screen.queryByDisplayValue(secret)).not.toBeInTheDocument();
  switchTo("ws-1");
  expect(screen.getByRole("region", { name: "Example" })).toBeInTheDocument();
  expect(screen.queryByDisplayValue(secret)).not.toBeInTheDocument();
});
