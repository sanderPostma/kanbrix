import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { GitHubPanel } from "./GitHubPanel";
import { api, type GitHubConnection, type GitHubRepository } from "../lib/api";

const toast = vi.fn();
vi.mock("./ui/Toast", () => ({ useToast: () => ({ toast }) }));
vi.mock("../context/AuthContext", () => ({ useAuth: () => ({ user: { id: "user-1" } }) }));

const SECRET = "a".repeat(64);
const OTHER_SECRET = "b".repeat(64);
const URL_OF = (id: string) => `https://kanbrix.example.test/api/v1/integrations/github/${id}/events`;

function repository(fields: Partial<GitHubRepository> = {}): GitHubRepository {
  return {
    id: "repo-1", github_id: 1, full_name: "example/web", private: false, enabled: false,
    url: "https://github.com/example/web", default_branch: "main", ...fields,
  };
}

function connection(fields: Partial<GitHubConnection> = {}): GitHubConnection {
  return {
    id: "c-1", name: "Example", created_at: "2026-12-29T10:00:00Z",
    last_event_at: new Date(Date.now() - 2 * 60_000).toISOString(),
    secret_readable: true, repositories: [], ...fields,
  };
}

function serve(connections: GitHubConnection[], can_connect = true) {
  return vi.spyOn(api.github, "list").mockResolvedValue({ connections, can_connect });
}

function newClient() {
  return new QueryClient({ defaultOptions: { queries: { retry: false, refetchOnWindowFocus: false } } });
}

function renderPanel(client = newClient()) {
  return render(
    <QueryClientProvider client={client}>
      <GitHubPanel workspaceId="ws-1" />
    </QueryClientProvider>,
  );
}

const card = (name: string) => screen.findByRole("region", { name });
const dialog = () => screen.getByRole("dialog");
const press = (name: string | RegExp, scope = screen as Pick<typeof screen, "getByRole">) =>
  fireEvent.click(scope.getByRole("button", { name }));

async function connectNew(name = "Example organization") {
  fireEvent.change(await screen.findByLabelText("Name"), { target: { value: name } });
  press("Connect");
  return card(name);
}

function answerConnect(webhook_url = URL_OF("c-1")) {
  return vi.spyOn(api.github, "connect").mockImplementation(async (_ws, name) => ({
    connection: connection({ name, last_event_at: null }),
    webhook_url,
    secret: SECRET,
  }));
}

beforeEach(() => {
  vi.restoreAllMocks();
  toast.mockReset();
});
afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe("loading", () => {
  it("has a title and one sentence about what the connection does", async () => {
    serve([]);
    renderPanel();
    expect(screen.getByRole("heading", { name: "GitHub" })).toBeInTheDocument();
    expect(screen.getByText("Shows the branches and pull requests of an issue.")).toBeInTheDocument();
  });

  it("offers Retry when the connections cannot be loaded", async () => {
    const list = serve([connection()]).mockRejectedValueOnce(new Error("boom"));
    renderPanel();
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("Could not load the GitHub connections.");
    press("Retry", within(alert));
    expect(await card("Example")).toBeInTheDocument();
    expect(list).toHaveBeenCalledTimes(2);
  });

  it("calls the endpoints of the workspace", async () => {
    const fetch = vi.fn(async () => new Response("true", { headers: { "content-type": "application/json" } }));
    vi.stubGlobal("fetch", fetch);
    await api.github.list("ws-1");
    await api.github.connect("ws-1", "Example");
    await api.github.renewSecret("ws-1", "c-1");
    await api.github.disconnect("ws-1", "c-1");
    await api.github.chooseRepository("ws-1", "c-1", "repo-1", true);
    const base = "/api/v1/workspaces/ws-1/integrations/github";
    const calls = (fetch.mock.calls as unknown as [string, RequestInit][])
      .map(([url, init]) => [init.method ?? "GET", url, init.body ?? null]);
    expect(calls).toEqual([
      ["GET", base, null],
      ["POST", base, '{"name":"Example"}'],
      ["POST", `${base}/c-1/secret`, null],
      ["DELETE", `${base}/c-1`, null],
      ["PUT", `${base}/c-1/repositories/repo-1`, '{"enabled":true}'],
    ]);
  });
});

describe("connecting", () => {
  it("needs a name of 1 to 100 characters", async () => {
    serve([]);
    const connect = answerConnect();
    renderPanel();
    const name = await screen.findByLabelText("Name");
    expect(name).toHaveAttribute("placeholder", "Example organization");
    expect(name).toHaveAttribute("maxlength", "100");
    expect(screen.getByRole("button", { name: "Connect" })).toBeDisabled();
    fireEvent.change(name, { target: { value: "   " } });
    expect(screen.getByRole("button", { name: "Connect" })).toBeDisabled();
    fireEvent.change(name, { target: { value: "  Example  " } });
    fireEvent.submit(name.closest("form")!);
    await card("Example");
    expect(connect).toHaveBeenCalledWith("ws-1", "Example");
    expect(screen.getByLabelText("Name")).toHaveValue("");
  });

  it("shows the address, the secret and the steps on GitHub", async () => {
    serve([]);
    answerConnect();
    renderPanel();
    const added = await connectNew();
    const steps = within(added).getByRole("region", { name: "Add the webhook on GitHub" });
    expect(within(steps).getByLabelText("Payload URL")).toHaveValue(URL_OF("c-1"));
    expect(within(steps).getByLabelText("Payload URL")).toHaveAttribute("readonly");
    expect(within(steps).getByLabelText("Secret")).toHaveValue(SECRET);
    expect(steps).toHaveTextContent("The secret is not shown again.");
    expect(steps).toHaveTextContent("Settings, Webhooks, Add webhook");
    expect(steps).toHaveTextContent("repository or organization");
    expect(steps).toHaveTextContent("application/json");
    expect(steps).toHaveTextContent("Let me select individual events");
    expect(steps).toHaveTextContent("Active");
    const events = within(within(steps).getByRole("list", { name: "Events" })).getAllByRole("listitem");
    expect(events.map(event => event.textContent)).toEqual([
      "Pull requests", "Pull request reviews", "Pushes", "Branch or tag creation",
      "Branch or tag deletion", "Repositories",
    ]);
    expect(within(steps).getByRole("heading", { name: "Add the webhook on GitHub" })).toHaveFocus();
  });

  it("copies the address and the secret", async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.assign(navigator, { clipboard: { writeText } });
    serve([]);
    answerConnect();
    renderPanel();
    await connectNew();
    press("Copy address");
    await waitFor(() => expect(writeText).toHaveBeenCalledWith(URL_OF("c-1")));
    press("Copy secret");
    await waitFor(() => expect(writeText).toHaveBeenCalledWith(SECRET));
    await waitFor(() => expect(toast).toHaveBeenCalledWith("Secret copied", "success"));
  });

  it("forgets the secret when the person has saved it", async () => {
    serve([]);
    answerConnect();
    const client = newClient();
    renderPanel(client);
    await connectNew();
    press("I have saved the secret");
    expect(screen.queryByDisplayValue(SECRET)).not.toBeInTheDocument();
    expect(screen.queryByRole("region", { name: "Add the webhook on GitHub" })).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "New secret for Example organization" })).toHaveFocus();
    expect(JSON.stringify(client.getQueryCache().getAll().map(query => query.state))).not.toContain(SECRET);
    expect(client.getMutationCache().getAll()).toHaveLength(0);
  });

  it("forgets the secret when the panel closes and keeps it nowhere else", async () => {
    let stored: GitHubConnection[] = [];
    vi.spyOn(api.github, "list").mockImplementation(async () => ({ connections: stored, can_connect: true }));
    answerConnect();
    const client = newClient();
    const first = renderPanel(client);
    await connectNew();
    stored = [connection({ name: "Example organization" })];
    expect(screen.getByDisplayValue(SECRET)).toBeInTheDocument();
    expect(JSON.stringify(client.getQueryCache().getAll().map(query => query.state))).not.toContain(SECRET);
    expect(JSON.stringify([{ ...localStorage }, { ...sessionStorage }])).not.toContain(SECRET);
    first.unmount();
    renderPanel(client);
    await card("Example organization");
    expect(screen.queryByDisplayValue(SECRET)).not.toBeInTheDocument();
    expect(screen.queryByRole("region", { name: "Add the webhook on GitHub" })).not.toBeInTheDocument();
  });

  it("says why connecting failed and keeps the name", async () => {
    serve([]);
    vi.spyOn(api.github, "connect").mockRejectedValue(new Error("Name must not contain control characters"));
    renderPanel();
    fireEvent.change(await screen.findByLabelText("Name"), { target: { value: "Example" } });
    press("Connect");
    await waitFor(() => expect(toast).toHaveBeenCalledWith("Name must not contain control characters", "error"));
    expect(screen.getByLabelText("Name")).toHaveValue("Example");
    expect(screen.getByRole("button", { name: "Connect" })).toBeEnabled();
  });

  it("explains how to make the key instead of offering Connect", async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.assign(navigator, { clipboard: { writeText } });
    serve([connection({ secret_readable: false, repositories: [repository()] })], false);
    renderPanel();
    expect(await card("Example")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Connect" })).not.toBeInTheDocument();
    expect(screen.queryByLabelText("Name")).not.toBeInTheDocument();
    expect(screen.getByText("SECRETS_ENCRYPTION_KEY", { selector: "code" })).toBeInTheDocument();
    expect(screen.getByText("openssl rand -base64 32")).toBeInTheDocument();
    expect(screen.getByText(/restart Kanbrix/)).toBeInTheDocument();
    press("Copy command");
    await waitFor(() => expect(writeText).toHaveBeenCalledWith("openssl rand -base64 32"));
    // Without the key the server refuses a new secret.
    expect(screen.queryByRole("button", { name: /new secret/i })).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Disconnect Example" })).toBeInTheDocument();
  });

  const UNREACHABLE = "GitHub can only deliver to an address that it can reach from the internet.";
  const UNENCRYPTED =
    "This address is not encrypted: anyone on the way can read the messages. GitHub recommends https.";

  it.each([
    "https://localhost/x", "https://app.localhost/x", "https://127.0.0.1:8443/x",
    "https://10.1.2.3/x", "https://172.16.0.1/x", "https://172.31.255.1/x", "https://192.168.1.5/x",
    "https://169.254.0.1/x", "https://[::1]/x", "https://[fd12::1]/x", "https://[fe80::1]/x",
  ])("hints that GitHub cannot reach %s", async address => {
    serve([]);
    answerConnect(address);
    renderPanel();
    await connectNew();
    expect(screen.getByText(UNREACHABLE)).toBeInTheDocument();
    expect(screen.queryByText(UNENCRYPTED)).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Copy address" })).toBeEnabled();
  });

  it("hints that a plain http address is not encrypted", async () => {
    serve([]);
    answerConnect("http://kanbrix.example.test/x");
    renderPanel();
    await connectNew();
    expect(screen.getByText(UNENCRYPTED)).toBeInTheDocument();
    expect(screen.queryByText(UNREACHABLE)).not.toBeInTheDocument();
  });

  it("gives both hints for a local http address", async () => {
    serve([]);
    answerConnect("http://192.168.1.5/x");
    renderPanel();
    await connectNew();
    expect(screen.getByText(UNENCRYPTED)).toBeInTheDocument();
    expect(screen.getByText(UNREACHABLE)).toBeInTheDocument();
  });

  it.each([
    "https://kanbrix.example.test/x", "https://172.32.0.1/x", "https://11.0.0.1/x",
    "https://10.example.test/x", "https://fd.example.test/x",
  ])("gives no hint for %s", async address => {
    serve([]);
    answerConnect(address);
    renderPanel();
    await connectNew();
    expect(screen.getByDisplayValue(SECRET)).toBeInTheDocument();
    expect(screen.queryByText(UNREACHABLE)).not.toBeInTheDocument();
    expect(screen.queryByText(UNENCRYPTED)).not.toBeInTheDocument();
  });

  it("says that repositories start unticked", async () => {
    serve([]);
    answerConnect();
    renderPanel();
    await connectNew();
    expect(screen.getByRole("region", { name: "Add the webhook on GitHub" }))
      .toHaveTextContent("Repositories start unticked.");
  });

  it("makes one request when the form is submitted again while it runs", async () => {
    serve([]);
    const connect = vi.spyOn(api.github, "connect").mockReturnValue(new Promise(() => {}));
    renderPanel();
    const name = await screen.findByLabelText("Name");
    fireEvent.change(name, { target: { value: "Example" } });
    fireEvent.submit(name.closest("form")!);
    fireEvent.submit(name.closest("form")!);
    expect(connect).toHaveBeenCalledTimes(1);
  });

  it("shows a connection whose answer was lost, so it is not made twice", async () => {
    const list = serve([]);
    vi.spyOn(api.github, "connect").mockRejectedValue(new Error("Failed to fetch"));
    renderPanel();
    fireEvent.change(await screen.findByLabelText("Name"), { target: { value: "Example" } });
    list.mockResolvedValue({ connections: [connection({ last_event_at: null })], can_connect: true });
    press("Connect");
    expect(await card("Example")).toBeInTheDocument();
  });
});

describe("a connection", () => {
  it("shows when the last message came", async () => {
    serve([connection()]);
    renderPanel();
    expect(await card("Example")).toHaveTextContent("Last message 2 minutes ago");
  });

  it("shows that it waits for the first message", async () => {
    serve([connection({ last_event_at: null })]);
    renderPanel();
    expect(await card("Example")).toHaveTextContent("Waiting for the first message from GitHub");
  });

  const listed = [repository()];
  const served = (stored: GitHubConnection) => ({ connections: [stored], can_connect: true });

  it("keeps asking every 10 seconds until a repository appears", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const list = serve([connection({ last_event_at: null })]);
    renderPanel();
    await card("Example");
    expect(list).toHaveBeenCalledTimes(1);
    // The first message of an organization webhook names no repository.
    list.mockResolvedValue(served(connection()));
    await act(() => vi.advanceTimersByTimeAsync(10_500));
    expect(list).toHaveBeenCalledTimes(2);
    expect(await card("Example")).toHaveTextContent("Last message");
    list.mockResolvedValue(served(connection({ repositories: listed })));
    await act(() => vi.advanceTimersByTimeAsync(10_000));
    expect(await screen.findByRole("checkbox", { name: "example/web" })).toBeInTheDocument();
    await act(() => vi.advanceTimersByTimeAsync(30_000));
    expect(list).toHaveBeenCalledTimes(3);
  });

  it("keeps asking while the first message is missing", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const list = serve([connection({ last_event_at: null, repositories: listed })]);
    renderPanel();
    await card("Example");
    await act(() => vi.advanceTimersByTimeAsync(10_500));
    expect(list).toHaveBeenCalledTimes(2);
  });

  it("asks again when the person comes back to the page", async () => {
    const list = serve([connection()]);
    renderPanel();
    await card("Example");
    list.mockResolvedValue(served(connection({ repositories: listed })));
    fireEvent(window, new Event("visibilitychange"));
    expect(await screen.findByRole("checkbox", { name: "example/web" })).toBeInTheDocument();
  });

  it("asks again with Refresh while the list is empty", async () => {
    const list = serve([connection()]);
    renderPanel();
    await card("Example");
    list.mockResolvedValue(served(connection({ repositories: listed })));
    press("Refresh Example");
    expect(await screen.findByRole("checkbox", { name: "example/web" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Refresh Example" })).not.toBeInTheDocument();
  });

  it.each([["moves the focus to the list", true], ["leaves the focus alone", false]])(
    "%s when the repositories replace Refresh", async (_name, focused) => {
      serve([connection({ repositories: [repository()] })]).mockResolvedValueOnce(
        { connections: [connection()], can_connect: true });
      renderPanel();
      const refresh = await screen.findByRole("button", { name: "Refresh Example" });
      if (focused) refresh.focus();
      fireEvent.click(refresh);
      const list = await screen.findByRole("list", { name: "Repositories of Example" });
      expect(document.activeElement).toBe(focused ? list : document.body);
    });

  it("does not ask for news while the page is hidden", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const list = serve([connection({ last_event_at: null })]);
    renderPanel();
    await card("Example");
    vi.spyOn(document, "visibilityState", "get").mockReturnValue("hidden");
    await act(() => vi.advanceTimersByTimeAsync(30_000));
    expect(list).toHaveBeenCalledTimes(1);
  });

  it.each([
    ["has had a message and has repositories", connection({ repositories: [repository()] })],
    ["cannot read its secret", connection({ last_event_at: null, secret_readable: false })],
  ])("does not ask for news when it %s", async (_case, stored) => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const list = serve([stored]);
    renderPanel();
    await card("Example");
    await act(() => vi.advanceTimersByTimeAsync(30_000));
    expect(list).toHaveBeenCalledTimes(1);
  });

  it("warns that the secret cannot be read, in place of the status", async () => {
    serve([connection({ secret_readable: false })]);
    renderPanel();
    const shown = await card("Example");
    expect(within(shown).getByRole("alert")).toHaveTextContent(
      "Kanbrix cannot read this connection's secret: SECRETS_ENCRYPTION_KEY is missing or has changed. Messages from GitHub are refused.",
    );
    expect(shown).not.toHaveTextContent("Last message");
    expect(shown).not.toHaveTextContent("Waiting for the first message");
    expect(within(shown).getByRole("button", { name: "Make a new secret for Example" })).toBeInTheDocument();
    expect(within(shown).queryByRole("button", { name: "New secret for Example" })).not.toBeInTheDocument();
  });

  it("says where repositories come from while it has none", async () => {
    serve([connection()]);
    renderPanel();
    const shown = await card("Example");
    expect(shown).toHaveTextContent("Repositories appear here after their first message.");
    expect(shown).toHaveTextContent(
      "The first message of an organization webhook tells nothing about repositories: a repository then appears with its next change.",
    );
  });

  it("lists the repositories as delivered, with a Private label and the sentence above", async () => {
    serve([connection({
      repositories: [
        repository({ id: "repo-2", full_name: "example/zeta", private: true, enabled: true }),
        repository(),
      ],
    })]);
    renderPanel();
    const shown = await card("Example");
    const boxes = within(shown).getAllByRole("checkbox");
    expect(boxes[0]).toHaveAccessibleName("example/zeta Private");
    expect(boxes[0]).toBeChecked();
    expect(boxes[1]).toHaveAccessibleName("example/web");
    expect(boxes[1]).not.toBeChecked();
    const sentence = screen.getByText(
      "Everyone who can read an issue sees the names of its branches and pull requests, also of private repositories.",
    );
    expect(sentence.compareDocumentPosition(boxes[0]) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(shown).not.toHaveTextContent("Repositories appear here");
    const group = within(shown).getByRole("group", {
      name: "Tick the repositories whose branches and pull requests Kanbrix should show.",
    });
    expect(within(group).getAllByRole("checkbox")).toHaveLength(2);
  });
});

describe("another connection", () => {
  it("gets a heading and a line of its own below a connection", async () => {
    serve([connection()]);
    renderPanel();
    const form = await screen.findByRole("region", { name: "Add another connection" });
    expect(form).toHaveClass("border-t");
    expect(within(form).getByLabelText("Name")).toBeInTheDocument();
    expect(within(form).getByRole("button", { name: "Connect" })).toBeInTheDocument();
  });

  it("has neither without a connection", async () => {
    serve([]);
    renderPanel();
    const form = (await screen.findByLabelText("Name")).closest("form")!;
    expect(screen.queryByRole("heading", { name: "Add another connection" })).not.toBeInTheDocument();
    expect(form.closest(".border-t")).toBeNull();
  });
});

describe("choosing repositories", () => {
  const box = () => screen.findByRole("checkbox", { name: "example/web" });

  it("saves a tick at once, and keeps the focus on the busy checkbox", async () => {
    serve([connection({ repositories: [repository()] })]);
    let answer!: (saved: GitHubRepository) => void;
    const choose = vi.spyOn(api.github, "chooseRepository")
      .mockReturnValue(new Promise(resolve => { answer = resolve; }));
    renderPanel();
    const ticked = await box();
    ticked.focus();
    fireEvent.click(ticked);
    expect(choose).toHaveBeenCalledWith("ws-1", "c-1", "repo-1", true);
    expect(ticked).toBeChecked();
    expect(ticked).toHaveAttribute("aria-disabled", "true");
    expect(ticked).not.toHaveAttribute("disabled");
    expect(ticked).toHaveFocus();
    fireEvent.click(ticked);
    expect(ticked).toBeChecked();
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    expect(choose).toHaveBeenCalledTimes(1);
    await act(async () => answer(repository({ enabled: true })));
    await waitFor(() => expect(ticked).not.toHaveAttribute("aria-disabled"));
    expect(ticked).toBeChecked();
  });

  it("takes the tick back and says so when saving fails", async () => {
    serve([connection({ repositories: [repository()] })]);
    vi.spyOn(api.github, "chooseRepository").mockRejectedValue(new Error("GitHub repository not found"));
    renderPanel();
    fireEvent.click(await box());
    await waitFor(() => expect(toast).toHaveBeenCalledWith("GitHub repository not found", "error"));
    expect(await box()).not.toBeChecked();
    expect(await box()).not.toHaveAttribute("aria-disabled");
  });

  it("loads the list again when saving fails", async () => {
    const list = serve([connection({ repositories: [repository()] })]);
    vi.spyOn(api.github, "chooseRepository").mockRejectedValue(new Error("GitHub repository not found"));
    renderPanel();
    const ticked = await box();
    list.mockResolvedValue({ connections: [], can_connect: true });
    fireEvent.click(ticked);
    await waitFor(() => expect(screen.queryByRole("region", { name: "Example" })).not.toBeInTheDocument());
  });

  it("asks before removing a tick", async () => {
    serve([connection({ repositories: [repository({ enabled: true })] })]);
    const choose = vi.spyOn(api.github, "chooseRepository").mockResolvedValue(repository());
    renderPanel();
    fireEvent.click(await box());
    expect(dialog()).toHaveTextContent(
      "Kanbrix removes the branches and pull requests of example/web that it has stored.",
    );
    expect(choose).not.toHaveBeenCalled();
    press("Cancel", within(dialog()));
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    expect(await box()).toBeChecked();
    fireEvent.click(await box());
    press("Remove", within(dialog()));
    expect(choose).toHaveBeenCalledWith("ws-1", "c-1", "repo-1", false);
    await waitFor(async () => expect(await box()).not.toBeChecked());
  });
});

describe("a new secret", () => {
  it("is made only after asking, and shows the steps again", async () => {
    serve([connection()]);
    const renew = vi.spyOn(api.github, "renewSecret").mockResolvedValue({
      connection: connection({ last_event_at: null }), webhook_url: URL_OF("c-1"), secret: SECRET,
    });
    renderPanel();
    await card("Example");
    press("New secret for Example");
    expect(dialog()).toHaveTextContent("The old secret stops working at once.");
    expect(renew).not.toHaveBeenCalled();
    press("Make new secret", within(dialog()));
    expect(await screen.findByDisplayValue(SECRET)).toBeInTheDocument();
    expect(renew).toHaveBeenCalledWith("ws-1", "c-1");
    expect(screen.getByDisplayValue(URL_OF("c-1"))).toBeInTheDocument();
  });

  it("replaces an unreadable one", async () => {
    serve([connection({ secret_readable: false })]);
    vi.spyOn(api.github, "renewSecret").mockResolvedValue({
      connection: connection(), webhook_url: URL_OF("c-1"), secret: SECRET,
    });
    renderPanel();
    await card("Example");
    press("Make a new secret for Example");
    press("Make new secret", within(dialog()));
    await screen.findByDisplayValue(SECRET);
    expect(screen.queryByText(/Kanbrix cannot read/)).not.toBeInTheDocument();
  });

  it("says so when it cannot be made", async () => {
    serve([connection()]);
    vi.spyOn(api.github, "renewSecret").mockRejectedValue(new Error("GitHub connection not found"));
    renderPanel();
    await card("Example");
    press("New secret for Example");
    press("Make new secret", within(dialog()));
    await waitFor(() => expect(toast).toHaveBeenCalledWith("GitHub connection not found", "error"));
    expect(screen.queryByRole("region", { name: "Add the webhook on GitHub" })).not.toBeInTheDocument();
  });

  it("removes a connection that is gone when it cannot be made", async () => {
    const list = serve([connection()]);
    vi.spyOn(api.github, "renewSecret").mockRejectedValue(new Error("GitHub connection not found"));
    renderPanel();
    await card("Example");
    list.mockResolvedValue({ connections: [], can_connect: true });
    press("New secret for Example");
    press("Make new secret", within(dialog()));
    await waitFor(() => expect(screen.queryByRole("region", { name: "Example" })).not.toBeInTheDocument());
  });

  it("is shown only with its own connection", async () => {
    serve([connection(), connection({ id: "c-2", name: "Test account" })]);
    vi.spyOn(api.github, "renewSecret").mockImplementation(async (_ws, id) => ({
      connection: id === "c-1" ? connection() : connection({ id: "c-2", name: "Test account" }),
      webhook_url: URL_OF(id),
      secret: id === "c-1" ? SECRET : OTHER_SECRET,
    }));
    renderPanel();
    const first = await card("Example");
    const second = await card("Test account");
    press("New secret for Test account");
    press("Make new secret", within(dialog()));
    await within(second).findByDisplayValue(OTHER_SECRET);
    expect(within(first).queryByLabelText("Secret")).not.toBeInTheDocument();
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    press("New secret for Example");
    press("Make new secret", within(dialog()));
    await within(first).findByDisplayValue(SECRET);
    expect(within(first).queryByDisplayValue(OTHER_SECRET)).not.toBeInTheDocument();
    expect(within(second).queryByDisplayValue(SECRET)).not.toBeInTheDocument();
    expect(within(second).getByDisplayValue(OTHER_SECRET)).toBeInTheDocument();
  });
});

describe("disconnecting", () => {
  it("asks first, then removes the connection", async () => {
    serve([connection(), connection({ id: "c-2", name: "Test account" })]);
    const disconnect = vi.spyOn(api.github, "disconnect").mockResolvedValue(true);
    renderPanel();
    await card("Example");
    press("Disconnect Example");
    expect(dialog()).toHaveTextContent(
      "Kanbrix removes this connection and everything it has stored from it. The webhook itself has to be removed on GitHub.",
    );
    expect(disconnect).not.toHaveBeenCalled();
    press("Disconnect", within(dialog()));
    await waitFor(() => expect(screen.queryByRole("region", { name: "Example" })).not.toBeInTheDocument());
    expect(disconnect).toHaveBeenCalledWith("ws-1", "c-1");
    expect(screen.getByRole("region", { name: "Test account" })).toBeInTheDocument();
    expect(screen.getByRole("heading", { name: "GitHub" })).toHaveFocus();
  });

  it("removes a connection that another admin has removed", async () => {
    const list = serve([connection()]);
    vi.spyOn(api.github, "disconnect").mockRejectedValue(new Error("GitHub connection not found"));
    renderPanel();
    await card("Example");
    list.mockResolvedValue({ connections: [], can_connect: true });
    press("Disconnect Example");
    press("Disconnect", within(dialog()));
    await waitFor(() => expect(screen.queryByRole("region", { name: "Example" })).not.toBeInTheDocument());
  });

  it("keeps the connection and says so when it fails", async () => {
    serve([connection()]);
    vi.spyOn(api.github, "disconnect").mockRejectedValue(new Error("Forbidden"));
    renderPanel();
    await card("Example");
    press("Disconnect Example");
    press("Disconnect", within(dialog()));
    await waitFor(() => expect(toast).toHaveBeenCalledWith("Forbidden", "error"));
    expect(screen.getByRole("region", { name: "Example" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Disconnect Example" })).toBeEnabled();
  });
});
