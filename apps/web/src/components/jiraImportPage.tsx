// The Jira import page as the app shows it, with the query defaults of the app, for the tests. A test
// file that uses it mocks the workspace context and the toasts with what `jiraImportKit` has.
import { act, fireEvent, render, screen } from "@testing-library/react";
import { QueryClientProvider } from "@tanstack/react-query";
import { MemoryRouter } from "react-router-dom";
import { vi } from "vitest";
import { createQueryClient } from "../lib/queryClient";
import { WS } from "../lib/importRunsFake";
import type { ImportRun } from "../lib/importRuns";
import { JiraImport } from "./JiraImport";
import { connect, readyAtOnce } from "./jiraImportKit";

export function renderPage(client = createQueryClient()) {
  const view = render(
    <QueryClientProvider client={client}>
      <MemoryRouter>
        <JiraImport workspaceId={WS} />
      </MemoryRouter>
    </QueryClientProvider>,
  );
  return { client, ...view };
}

/** The page at the review of a run. */
export async function review(over: Partial<ImportRun> = {}, total = 250) {
  readyAtOnce(over, total);
  const view = renderPage();
  connect();
  await screen.findByRole("heading", { name: /in preview|left to import/ });
  return view;
}

/** Chooses the destination, when there is a choice, and waits until the import can be started. */
export async function chooseDestination() {
  const select = screen.queryByRole("combobox", { name: "Destination project" });
  if (select) fireEvent.change(select, { target: { value: "p-1" } });
  await screen.findByRole("combobox", { name: "Map status Open" });
}

export const pressStart = () => fireEvent.click(screen.getByRole("button", { name: /^(Sync|Import) \d|^Try again$/ }));

export const pass = (ms: number) =>
  act(async () => {
    await vi.advanceTimersByTimeAsync(ms);
  });

/** A promise that a test settles itself, for an answer that it holds back. */
export function held<T>() {
  let release: (value: T) => void = () => undefined;
  const promise = new Promise<T>(resolve => {
    release = resolve;
  });
  return { promise, release };
}
