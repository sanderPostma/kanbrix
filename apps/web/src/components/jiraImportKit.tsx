// What the tests of the Jira import page share: the fake server with a whole Jira project, a few runs,
// and the steps of filling in the form. No component is imported here, because the tests mock the
// workspace context with a factory that imports this file.
import { cleanup, fireEvent, screen, within } from "@testing-library/react";
import { vi } from "vitest";
import {
  EMAIL,
  FakeServer,
  TOKEN,
  makeRun,
  ok,
  step,
} from "../lib/importRunsFake";
import { readyRun, simulate, type Simulation } from "../lib/importRunsSimulation";
import type { ImportRun } from "../lib/importRuns";

export const workspace = {
  projects: [
    { id: "p-1", name: "Example project", project_key: "KEY" },
    { id: "p-2", name: "Another project", project_key: "OTH" },
  ],
  projectStatus: "ready",
  currentProject: { id: "p-1", name: "Example project", project_key: "KEY" },
  refreshProjects: vi.fn(),
};
export const toast = vi.fn();

export let server: FakeServer;
export let sim: Simulation;

export function setUp(options: Parameters<typeof simulate>[1] = {}) {
  workspace.refreshProjects.mockReset().mockResolvedValue(undefined);
  toast.mockReset();
  server = new FakeServer().install();
  sim = simulate(server, options);
}

export function tearDown() {
  cleanup();
  for (const undo of restore.splice(0)) undo();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  localStorage.clear();
  sessionStorage.clear();
}

export function resimulate(options: Parameters<typeof simulate>[1]) {
  sim = simulate(server, options);
}

export function fillConnection(token = TOKEN) {
  fireEvent.change(screen.getByLabelText("Jira Base URL"), { target: { value: "https://example.atlassian.net" } });
  fireEvent.change(screen.getByLabelText(/Atlassian Email/), { target: { value: EMAIL } });
  fireEvent.change(screen.getByLabelText("Jira API Token"), { target: { value: token } });
  fireEvent.change(screen.getByLabelText("Jira Project Key"), { target: { value: "KEY" } });
}

export function connect(token = TOKEN) {
  fillConnection(token);
  fireEvent.click(screen.getByRole("button", { name: /Fetch & Preview Tickets/ }));
}

/** What the server answers when the run is created, with this run. */
export function createdAs(run: ImportRun) {
  server.run = run;
  return ok(run, 201);
}

/** What the server answers when it is asked for a run, with this run. */
export function answerWith(run: ImportRun) {
  server.run = run;
  return ok(run);
}

/** The run is ready as soon as it is created, so a test can start at the review. */
export function readyAtOnce(over: Partial<ImportRun> = {}, total = 250) {
  server.on("create", () => createdAs(readyRun(over, total)));
}

/** Keeps every step waiting, so a page stays where it is. */
export function holdSteps() {
  server.on("step", async (_call, _index, ctx) => {
    await ctx.delay(3_600_000);
    return step();
  });
}

export const importingRun = (over: Partial<ImportRun> = {}) =>
  makeRun({
    status: "importing",
    total: 80000,
    scanned: 80000,
    issues: { pending: 67700, created: 12000, updated: 300, skipped: 0, failed: 0 },
    statuses: [{ name: "In Progress", count: 80000 }],
    destination: { project_id: "p-1", project_key: "KEY" },
    mapping: { "In Progress": "column-1" },
    ...over,
  });

export const threeHoursAgo = () => new Date(Date.now() - 3 * 3600_000).toISOString();

/** The runs that the page finds unfinished when it opens; call it before the page is rendered. */
export function openRuns(...runs: ImportRun[]) {
  server.on("list", () => ok({ runs }));
  server.run = runs[0];
}

/** Chooses Continue for the one unfinished run on the list and gives the token. */
export async function continueRun(_run: ImportRun, token = TOKEN) {
  fireEvent.click(await screen.findByRole("button", { name: "Continue" }));
  const form = screen.getByRole("group", { name: /Continue the import of KEY/ });
  fireEvent.change(within(form).getByLabelText(/Atlassian Email/), { target: { value: EMAIL } });
  fireEvent.change(within(form).getByLabelText("Jira API Token"), { target: { value: token } });
  fireEvent.click(within(form).getByRole("button", { name: "Continue import" }));
}

export function readBlob(blob: Blob) {
  return new Promise<string>((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result));
    reader.onerror = () => reject(reader.error);
    reader.readAsText(blob);
  });
}

/** Catches the files the page offers for download; the originals come back in `tearDown`. */
export function captureDownloads() {
  const blobs: Blob[] = [];
  const original = { create: URL.createObjectURL, revoke: URL.revokeObjectURL };
  URL.createObjectURL = (blob: Blob) => {
    blobs.push(blob);
    return "blob:report";
  };
  URL.revokeObjectURL = vi.fn();
  restore.push(() => {
    URL.createObjectURL = original.create;
    URL.revokeObjectURL = original.revoke;
  });
  const click = vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(() => undefined);
  return { blobs, click };
}

const restore: (() => void)[] = [];

export const announcer = () => screen.getByTestId("import-announcer");

/** The elements that show `content`, not counting the live region that says it aloud. */
export function shown(content: string | RegExp) {
  return screen.queryAllByText(content).filter(element => !element.closest("[data-testid=import-announcer]"));
}
