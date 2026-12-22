import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { TOKEN, fail, ok } from "../lib/importRunsFake";
import type { ImportRun } from "../lib/importRuns";
import { connect, continueRun, holdSteps, importingRun, openRuns, server, setUp, tearDown, threeHoursAgo } from "./jiraImportKit";
import { renderPage } from "./jiraImportPage";

vi.mock("../context/WorkspaceContext", async () => {
  const kit = await import("./jiraImportKit");
  return { useWorkspace: () => kit.workspace };
});
vi.mock("./ui/Toast", async () => {
  const kit = await import("./jiraImportKit");
  return { useToast: () => ({ toast: kit.toast }) };
});

beforeEach(() => setUp());
afterEach(tearDown);

// Two approved sites, each with a project of the key KEY.
const OTHER = "https://other.example.test";
const onOther = (over: Partial<ImportRun> = {}) =>
  importingRun({ source: { ...importingRun().source, base_url: OTHER }, finished_at: over.status ? threeHoursAgo() : null, ...over });

/** The token field says where the token goes, in words above it and to a screen reader. */
function expectSite(site: string, form: string | RegExp) {
  const field = within(screen.getByRole("group", { name: form })).getByLabelText("Jira API Token");
  expect(field).toHaveAccessibleDescription(`This token is sent to ${site}`);
  const line = document.getElementById(field.getAttribute("aria-describedby") ?? "") as HTMLElement;
  expect(line).toBeVisible();
  expect(line.compareDocumentPosition(field) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
}

describe("the site a token goes to", () => {
  it("is in the form that continues a run, for each of two runs with the same key", async () => {
    openRuns(importingRun({ id: "run-a" }), onOther());
    renderPage();
    const [first, second] = await screen.findAllByRole("button", { name: "Continue" });
    expect(first).toHaveAccessibleDescription(/^KEY \(example\.atlassian\.net\) into/);
    expect(second).toHaveAccessibleDescription(/^KEY \(other\.example\.test\) into/);
    fireEvent.click(first);
    expectSite("https://example.atlassian.net", /^Continue the import/);
    fireEvent.click(second);
    expectSite(OTHER, /^Continue the import/);
  });

  it("is on the result and in the retry form, before a retry that goes straight into reading", async () => {
    server.run = onOther({ status: "finished", issues: { pending: 0, created: 79_990, updated: 0, skipped: 0, failed: 10 } });
    const same = { ...server.run, id: "run-a", source: importingRun().source };
    server.on("list", () => ok({ runs: [same, server.run] }));
    server.on("retry", () => {
      server.run = { ...server.run, status: "scanning", finished_at: null };
      return ok(server.run);
    });
    holdSteps();
    renderPage();
    const shows = await screen.findAllByRole("button", { name: "Show result" });
    expect(shows[0]).toHaveAccessibleDescription(/^KEY \(example\.atlassian\.net\) into/);
    expect(shows[1]).toHaveAccessibleDescription(/^KEY \(other\.example\.test\) into/);
    fireEvent.click(shows[1]);
    await screen.findByRole("heading", { name: "Import finished" });
    expect(screen.getByText("From KEY on other.example.test")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Retry what failed" }));
    expectSite(OTHER, "Retry what failed");
    fireEvent.change(screen.getByLabelText("Jira API Token"), { target: { value: TOKEN } });
    fireEvent.click(screen.getByRole("button", { name: "Retry" }));
    expect(await screen.findByRole("heading", { name: "Reading Jira again" })).toBeInTheDocument();
    // No review comes between: the token is on its way to that site now.
    await waitFor(() => expect(server.calls("step").length).toBeGreaterThan(0));
  });

  it("is in the form for a new token after a refusal", async () => {
    openRuns(onOther());
    server.on("step", () => fail(400, "SOURCE_CREDENTIALS", "The source did not accept the credentials."));
    renderPage();
    await continueRun(server.run);
    await screen.findByRole("group", { name: "Enter a new token" });
    expectSite(OTHER, "Enter a new token");
  });

  it("is not in the form that connects, where a person types it", async () => {
    renderPage();
    expect(screen.queryByText(/This token is sent to/)).not.toBeInTheDocument();
    connect();
    await waitFor(() => expect(server.calls("create")).toHaveLength(1));
  });

  it("is on the result of a stopped run", async () => {
    server.run = onOther({ status: "cancelled" });
    server.on("list", () => ok({ runs: [server.run] }));
    renderPage();
    fireEvent.click(await screen.findByRole("button", { name: "Show result" }));
    const heading = await screen.findByRole("heading", { name: "Import stopped" });
    expect(within(heading.parentElement as HTMLElement).getByText("From KEY on other.example.test")).toBeInTheDocument();
  });
});
