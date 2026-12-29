import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { api, type GitHubConnection } from "../../lib/api";
import { formatDate } from "../../lib/utils";
import {
  cached, card, connection, dialog, inDays, newClient, press, renderPanel, repository, SECRET, serve, sync, token, TOKEN,
  tokenOnly, URL_OF,
} from "./testSupport";

const toast = vi.fn();
vi.mock("../ui/Toast", () => ({ useToast: () => ({ toast }) }));
vi.mock("../../context/AuthContext", () => ({ useAuth: () => ({ user: { id: "user-1" } }) }));

beforeEach(() => {
  vi.restoreAllMocks();
  toast.mockReset();
});

const button = (name: string) => screen.queryByRole("button", { name: `${name} for Example` });

async function show(stored: GitHubConnection, canConnect = true) {
  serve([stored], canConnect);
  const view = renderPanel();
  await card();
  return view;
}

describe("what a connection with a token says", () => {
  it("names the account and until when the token is valid", async () => {
    const expires_at = inDays(300);
    await show(tokenOnly({ token: token({ expires_at }) }));
    expect(await card()).toHaveTextContent(`connected as jane-doe, token valid until ${formatDate(expires_at)}`);
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("names only the account when the expiry is unknown", async () => {
    await show(tokenOnly());
    expect(await card()).toHaveTextContent("connected as jane-doe");
    expect(await card()).not.toHaveTextContent("valid until");
  });

  it("warns from 14 days before the token expires", async () => {
    const expires_at = inDays(13);
    await show(tokenOnly({ token: token({ expires_at }) }));
    expect(await card()).toHaveTextContent(`The token expires on ${formatDate(expires_at)}. Replace it before then.`);
  });

  it("does not warn 15 days before", async () => {
    await show(tokenOnly({ token: token({ expires_at: inDays(15) }) }));
    expect(await card()).not.toHaveTextContent("The token expires on");
  });

  it.each([
    ["has expired", token({ expires_at: inDays(-1) }), "The token has expired. Replace it."],
    ["is refused", token({ error: "refused" }), "GitHub refuses the token: it has expired or was revoked. Replace it."],
    ["cannot be read", token({ readable: false }),
      "Kanbrix cannot read this connection's token: SECRETS_ENCRYPTION_KEY is missing or has changed. Replace the token."],
  ])("asks for a new token when it %s", async (_case, stored, text) => {
    await show(tokenOnly({ token: stored, repositories: [repository()] }));
    expect(screen.getByRole("alert")).toHaveTextContent(text);
    expect(screen.getByRole("alert")).toHaveTextContent("What is stored stays.");
    expect(button("Replace token")).toBeInTheDocument();
    // Nothing can be asked of GitHub with it.
    expect(button("Refresh list")).not.toBeInTheDocument();
    expect(button("Load history again")).not.toBeInTheDocument();
  });

  it("says nothing about a webhook that it does not have", async () => {
    await show(tokenOnly());
    expect(await card()).not.toHaveTextContent("message from GitHub");
    expect(await card()).not.toHaveTextContent("secret");
    expect(button("New secret")).not.toBeInTheDocument();
    expect(button("Make a new secret")).not.toBeInTheDocument();
  });

  it("names the repositories that another connection has", async () => {
    await show(tokenOnly({ elsewhere: ["example/x", "example/y"] }));
    expect(await card()).toHaveTextContent("Already connected elsewhere: example/x, example/y");
  });

  it("has no such line when there are none", async () => {
    await show(tokenOnly());
    expect(await card()).not.toHaveTextContent("Already connected elsewhere");
  });
});

describe("which actions a connection offers", () => {
  it("with a token alone: add a webhook, but not remove the token", async () => {
    await show(tokenOnly());
    for (const name of ["Refresh list", "Load history again", "Replace token", "Add webhook"]) {
      expect(button(name)).toBeInTheDocument();
    }
    for (const name of ["Remove token", "Remove webhook", "New secret", "Add access token"]) {
      expect(button(name)).not.toBeInTheDocument();
    }
  });

  it("with a webhook alone: add a token, but not remove the webhook", async () => {
    await show(connection());
    expect(button("Add access token")).toBeInTheDocument();
    expect(button("New secret")).toBeInTheDocument();
    for (const name of ["Refresh list", "Load history again", "Replace token", "Remove token", "Remove webhook", "Add webhook"]) {
      expect(button(name)).not.toBeInTheDocument();
    }
  });

  it("with both: remove either", async () => {
    await show(connection({ token: token() }));
    expect(button("Remove token")).toBeInTheDocument();
    expect(button("Remove webhook")).toBeInTheDocument();
    expect(button("Add webhook")).not.toBeInTheDocument();
  });

  it("without the key: nothing that would store a token or secret", async () => {
    await show(tokenOnly(), false);
    expect(button("Replace token")).not.toBeInTheDocument();
    expect(button("Add webhook")).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Disconnect Example" })).toBeInTheDocument();
  });

  it("keeps working when the answer of an older server lacks the new fields", async () => {
    const stored = connection({ repositories: [repository({ enabled: true })] }) as unknown as Record<string, unknown>;
    for (const key of ["webhook", "history_months", "elsewhere", "token"]) delete stored[key];
    delete (stored.repositories as Record<string, unknown>[])[0].sync;
    await show(stored as unknown as GitHubConnection);
    expect(await card()).toHaveTextContent("Last message 2 minutes ago");
    expect(screen.getByRole("checkbox", { name: "example/web" })).toBeChecked();
    expect(button("New secret")).toBeInTheDocument();
    expect(button("Remove webhook")).not.toBeInTheDocument();
    expect(await card()).not.toHaveTextContent("connected as");
  });
});

describe("adding and replacing a token", () => {
  it.each([
    ["Replace token", tokenOnly()],
    ["Add access token", connection()],
  ])("%s shows the steps, saves and returns the focus", async (name, stored) => {
    const set = vi.spyOn(api.github, "setToken").mockResolvedValue(connection({ token: token({ login: "john-doe" }) }));
    serve([stored]);
    const client = newClient();
    renderPanel(client);
    const shown = await card();
    press(`${name} for Example`);
    const form = within(shown).getByRole("region", { name });
    expect(within(form).getByRole("heading", { name })).toHaveFocus();
    expect(within(form).getByRole("link", { name: "Make a token on GitHub" })).toBeInTheDocument();
    const field = within(form).getByLabelText("Token");
    expect(field).toHaveAttribute("type", "password");
    expect(field).toHaveAttribute("autocomplete", "new-password");
    expect(within(form).getByRole("button", { name: "Save token" })).toBeDisabled();
    fireEvent.change(field, { target: { value: ` ${TOKEN} ` } });
    press("Save token", within(form));
    await waitFor(() => expect(screen.queryByLabelText("Token", { selector: "input[value^=github]" })).toBeNull());
    await waitFor(() => expect(within(shown).queryByRole("region", { name })).not.toBeInTheDocument());
    expect(set).toHaveBeenCalledWith("ws-1", "c-1", TOKEN);
    expect(shown).toHaveTextContent("connected as john-doe");
    expect(screen.getByRole("button", { name: "Replace token for Example" })).toHaveFocus();
    expect(cached(client)).not.toContain(TOKEN);
    expect(JSON.stringify(toast.mock.calls)).not.toContain(TOKEN);
    expect(screen.queryByDisplayValue(TOKEN)).not.toBeInTheDocument();
  });

  it("forgets the token on Cancel and returns the focus", async () => {
    await show(tokenOnly());
    press("Replace token for Example");
    fireEvent.change(within(screen.getByRole("region", { name: "Replace token" })).getByLabelText("Token"),
      { target: { value: TOKEN } });
    press("Cancel");
    expect(screen.queryByDisplayValue(TOKEN)).not.toBeInTheDocument();
    expect(button("Replace token")).toHaveFocus();
    press("Replace token for Example");
    expect(within(screen.getByRole("region", { name: "Replace token" })).getByLabelText("Token")).toHaveValue("");
  });

  it("says why saving failed, keeps the field and loads the list again", async () => {
    vi.spyOn(api.github, "setToken").mockRejectedValue(new Error("GitHub refused this token"));
    const list = serve([tokenOnly()]);
    renderPanel();
    await card();
    press("Replace token for Example");
    const form = screen.getByRole("region", { name: "Replace token" });
    fireEvent.change(within(form).getByLabelText("Token"), { target: { value: TOKEN } });
    press("Save token", within(form));
    await waitFor(() => expect(toast).toHaveBeenCalledWith("GitHub refused this token", "error"));
    expect(within(form).getByLabelText("Token")).toHaveValue(TOKEN);
    await waitFor(() => expect(list).toHaveBeenCalledTimes(2));
  });
});

describe("the webhook of a connection with a token", () => {
  it("is added with the address for a new secret, without asking, and shows the steps", async () => {
    const renew = vi.spyOn(api.github, "renewSecret").mockResolvedValue({
      connection: connection({ token: token(), last_event_at: null }), webhook_url: URL_OF("c-1"), secret: SECRET,
    });
    await show(tokenOnly());
    press("Add webhook for Example");
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    expect(await screen.findByDisplayValue(SECRET)).toBeInTheDocument();
    expect(renew).toHaveBeenCalledWith("ws-1", "c-1");
    expect(screen.getByRole("heading", { name: "Add the webhook on GitHub" })).toHaveFocus();
  });

  it("shows no steps when the answer has no secret", async () => {
    vi.spyOn(api.github, "renewSecret").mockResolvedValue({
      connection: tokenOnly(), webhook_url: null, secret: null,
    });
    await show(tokenOnly());
    press("Add webhook for Example");
    await act(async () => {});
    expect(screen.queryByRole("region", { name: "Add the webhook on GitHub" })).not.toBeInTheDocument();
  });

  it.each([
    ["Remove webhook", "removeWebhook", tokenOnly(), "Add webhook"],
    ["Remove token", "removeToken", connection(), "Add access token"],
  ] as const)("%s asks first, then removes it and keeps the focus on the card", async (name, call, after, next) => {
    const remove = vi.spyOn(api.github, call).mockResolvedValue(after);
    await show(connection({ token: token() }));
    press(`${name} for Example`);
    expect(dialog()).toHaveTextContent("What is stored stays.");
    press("Cancel", within(dialog()));
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    expect(remove).not.toHaveBeenCalled();
    press(`${name} for Example`);
    press(name, within(dialog()));
    await waitFor(() => expect(button(next)).toBeInTheDocument());
    expect(remove).toHaveBeenCalledWith("ws-1", "c-1");
    expect(button(name)).not.toBeInTheDocument();
    expect(screen.getByRole("heading", { name: "Example" })).toHaveFocus();
  });

  it.each([
    ["Remove webhook", "removeWebhook"],
    ["Remove token", "removeToken"],
  ] as const)("%s says so when it fails and loads the list again", async (name, call) => {
    vi.spyOn(api.github, call).mockRejectedValue(new Error("Disconnect instead"));
    const list = serve([connection({ token: token() })]);
    renderPanel();
    await card();
    press(`${name} for Example`);
    press(name, within(dialog()));
    await waitFor(() => expect(toast).toHaveBeenCalledWith("Disconnect instead", "error"));
    await waitFor(() => expect(list).toHaveBeenCalledTimes(2));
    expect(button(name)).toBeEnabled();
  });

  it("forgets the shown secret when the webhook is removed", async () => {
    vi.spyOn(api.github, "renewSecret").mockResolvedValue({
      connection: connection({ token: token() }), webhook_url: URL_OF("c-1"), secret: SECRET,
    });
    vi.spyOn(api.github, "removeWebhook").mockResolvedValue(tokenOnly());
    await show(tokenOnly());
    press("Add webhook for Example");
    await screen.findByDisplayValue(SECRET);
    press("Remove webhook for Example");
    press("Remove webhook", within(dialog()));
    await waitFor(() => expect(screen.queryByDisplayValue(SECRET)).not.toBeInTheDocument());
  });
});

describe("disconnecting", () => {
  it("does not speak of a webhook for a token alone", async () => {
    await show(tokenOnly());
    press("Disconnect Example");
    expect(dialog()).not.toHaveTextContent("webhook itself");
    expect(dialog()).toHaveTextContent("The token stays valid on GitHub: delete it there.");
  });
});

describe("loading history again", () => {
  const open = () => press("Load history again for Example");

  it("asks for the period first and says what stays", async () => {
    const load = vi.spyOn(api.github, "loadHistory").mockResolvedValue(tokenOnly({ history_months: null }));
    await show(tokenOnly({ history_months: 3 }));
    open();
    expect(dialog()).toHaveTextContent("Nothing that is stored is lost, and no issue moves.");
    const period = within(dialog()).getByLabelText("History");
    expect(period).toHaveValue("3");
    expect(within(period).getAllByRole("option").map(option => option.textContent))
      .toEqual(["3 months", "12 months", "Everything"]);
    expect(load).not.toHaveBeenCalled();
    fireEvent.change(period, { target: { value: "all" } });
    press("Load history", within(dialog()));
    await waitFor(() => expect(load).toHaveBeenCalledWith("ws-1", "c-1", null));
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
  });

  it("leaves its button able to hold the focus while the request runs", async () => {
    const load = vi.spyOn(api.github, "loadHistory").mockReturnValue(new Promise(() => {}));
    await show(tokenOnly());
    open();
    press("Load history", within(dialog()));
    const opener = button("Load history again")!;
    await waitFor(() => expect(opener).toHaveAttribute("aria-disabled", "true"));
    // A disabled button could not take back the focus that the dialog returns to it.
    expect(opener).not.toHaveAttribute("disabled");
    open();
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    expect(load).toHaveBeenCalledTimes(1);
  });

  it("does nothing on Cancel", async () => {
    const load = vi.spyOn(api.github, "loadHistory");
    await show(tokenOnly({ history_months: null }));
    open();
    expect(within(dialog()).getByLabelText("History")).toHaveValue("all");
    press("Cancel", within(dialog()));
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    expect(load).not.toHaveBeenCalled();
  });

  it("says so when it fails and loads the list again", async () => {
    vi.spyOn(api.github, "loadHistory").mockRejectedValue(new Error("GitHub connection not found"));
    const list = serve([tokenOnly()]);
    renderPanel();
    await card();
    open();
    press("Load history", within(dialog()));
    await waitFor(() => expect(toast).toHaveBeenCalledWith("GitHub connection not found", "error"));
    await waitFor(() => expect(list).toHaveBeenCalledTimes(2));
  });
});

const replaceForm = () => screen.getByRole("region", { name: "Replace token" });

function paste() {
  press("Replace token for Example");
  fireEvent.change(within(replaceForm()).getByLabelText("Token"), { target: { value: TOKEN } });
}

describe("while a token is being saved", () => {
  it("does nothing else with the connection, and Cancel waits", async () => {
    let answer!: (saved: GitHubConnection) => void;
    vi.spyOn(api.github, "setToken").mockReturnValue(new Promise(resolve => { answer = resolve; }));
    const refresh = vi.spyOn(api.github, "refreshRepositories");
    await show(connection({ token: token() }));
    paste();
    press("Save token", within(replaceForm()));
    for (const name of ["Load history again", "Replace token", "Remove token", "Remove webhook", "New secret"]) {
      expect(button(name)).toHaveAttribute("aria-disabled", "true");
      press(`${name} for Example`);
      expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    }
    press("Disconnect Example");
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    press("Refresh list for Example");
    expect(refresh).not.toHaveBeenCalled();
    const cancel = within(replaceForm()).getByRole("button", { name: "Cancel" });
    expect(cancel).toHaveAttribute("aria-disabled", "true");
    fireEvent.click(cancel);
    expect(replaceForm()).toBeInTheDocument();
    await act(async () => answer(connection({ token: token() })));
    expect(screen.queryByRole("region", { name: "Replace token" })).not.toBeInTheDocument();
    expect(button("Remove token")).not.toHaveAttribute("aria-disabled");
  });

  it("does not add a webhook", async () => {
    vi.spyOn(api.github, "setToken").mockReturnValue(new Promise(() => {}));
    const renew = vi.spyOn(api.github, "renewSecret");
    await show(tokenOnly());
    paste();
    press("Save token", within(replaceForm()));
    expect(button("Add webhook")).toHaveAttribute("aria-disabled", "true");
    press("Add webhook for Example");
    await act(async () => {});
    expect(renew).not.toHaveBeenCalled();
  });
});

describe("a token that cannot be saved", () => {
  it("is explained beside the field, which takes the focus", async () => {
    vi.spyOn(api.github, "setToken").mockRejectedValue(new Error("GitHub refused this token"));
    await show(tokenOnly());
    paste();
    press("Save token", within(replaceForm()));
    expect(await within(replaceForm()).findByRole("alert")).toHaveTextContent("GitHub refused this token");
    expect(within(replaceForm()).getByLabelText("Token")).toHaveFocus();
    expect(within(replaceForm()).getByLabelText("Token")).toHaveAttribute("aria-invalid", "true");
  });
});

describe("a token problem without the key", () => {
  const FORMER = "Set the former SECRETS_ENCRYPTION_KEY on the server, or set a new one and then replace the token.";
  const FIRST = "Set SECRETS_ENCRYPTION_KEY on the server first, then replace the token.";

  it.each([
    ["cannot be read", token({ readable: false }), FORMER],
    ["has expired", token({ expires_at: inDays(-1) }), FIRST],
    ["is refused", token({ error: "refused" }), FIRST],
    ["expires soon", token({ expires_at: inDays(3) }), FIRST],
  ])("says what the server needs when the token %s", async (_case, stored, advice) => {
    await show(tokenOnly({ token: stored }), false);
    expect(await card()).toHaveTextContent(advice);
    expect(await card()).not.toHaveTextContent("Replace it");
    expect(button("Replace token")).not.toBeInTheDocument();
  });
});

describe("a token that no longer works", () => {
  it.each([
    ["expired", token({ expires_at: inDays(-1) })],
    ["refused", token({ error: "refused", expires_at: inDays(100) })],
  ])("is not called valid until a date when %s", async (_case, stored) => {
    await show(tokenOnly({ token: stored }));
    expect(await card()).toHaveTextContent("connected as jane-doe");
    expect(await card()).not.toHaveTextContent("valid until");
  });
});

describe("adding a webhook that another admin has added", () => {
  it("asks before making a new secret", async () => {
    const renew = vi.spyOn(api.github, "renewSecret").mockResolvedValue({
      connection: connection({ token: token() }), webhook_url: URL_OF("c-1"), secret: SECRET,
    });
    const list = serve([tokenOnly()]);
    renderPanel();
    await card();
    list.mockResolvedValue({ connections: [connection({ token: token() })], can_connect: true });
    press("Add webhook for Example");
    await waitFor(() => expect(dialog()).toHaveTextContent("Make a new secret for Example?"));
    expect(renew).not.toHaveBeenCalled();
    press("Cancel", within(dialog()));
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    expect(button("New secret")).toHaveFocus();
    expect(renew).not.toHaveBeenCalled();
    press("New secret for Example");
    press("Make new secret", within(dialog()));
    expect(await screen.findByDisplayValue(SECRET)).toBeInTheDocument();
  });

  it("says so when the list cannot be loaded, and makes no secret", async () => {
    const renew = vi.spyOn(api.github, "renewSecret");
    const list = serve([tokenOnly()]);
    renderPanel();
    await card();
    list.mockRejectedValue(new Error("Failed to fetch"));
    press("Add webhook for Example");
    await waitFor(() => expect(toast).toHaveBeenCalledWith("Failed to fetch", "error"));
    expect(renew).not.toHaveBeenCalled();
  });
});

describe("a failed save while the person is elsewhere", () => {
  it("leaves the focus where it is", async () => {
    let fail!: (error: Error) => void;
    vi.spyOn(api.github, "setToken").mockReturnValue(new Promise((_resolve, reject) => { fail = reject; }));
    await show(tokenOnly());
    paste();
    press("Save token", within(replaceForm()));
    const elsewhere = screen.getByLabelText("Name");
    elsewhere.focus();
    await act(async () => fail(new Error("GitHub refused this token")));
    expect(within(replaceForm()).getByRole("alert")).toHaveTextContent("GitHub refused this token");
    expect(elsewhere).toHaveFocus();
  });
});

describe("saving a token while another action runs", () => {
  it("waits, and says so on the button", async () => {
    vi.spyOn(api.github, "loadHistory").mockReturnValue(new Promise(() => {}));
    const set = vi.spyOn(api.github, "setToken");
    await show(tokenOnly());
    paste();
    const save = within(replaceForm()).getByRole("button", { name: "Save token" });
    expect(save).not.toHaveAttribute("aria-disabled");
    press("Load history again for Example");
    press("Load history", within(dialog()));
    await waitFor(() => expect(save).toHaveAttribute("aria-disabled", "true"));
    expect(save).not.toHaveAttribute("disabled");
    expect(save).toHaveClass("aria-disabled:opacity-50");
    fireEvent.click(save);
    expect(set).not.toHaveBeenCalled();
  });
});

describe("a connection with a classic token", () => {
  const NOTICE = "This connection uses a classic token, which can also change code on GitHub. Kanbrix only reads.";
  const REPLACE = "Replace it with a fine-grained token when you can.";

  it("says so, and what to do", async () => {
    await show(tokenOnly({ token: token({ kind: "classic" }) }));
    expect(screen.getByText(`${NOTICE} ${REPLACE}`)).toBeInTheDocument();
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("does not ask to replace it without the key", async () => {
    await show(tokenOnly({ token: token({ kind: "classic" }) }), false);
    expect(screen.getByText(NOTICE)).toBeInTheDocument();
    expect(await card()).not.toHaveTextContent(REPLACE);
  });

  it.each([
    ["a fine-grained token", token()],
    ["a token that cannot be opened", token({ kind: null, readable: false })],
  ])("has no such notice for %s", async (_case, stored) => {
    await show(tokenOnly({ token: stored }));
    expect(await card()).not.toHaveTextContent("classic token");
  });

  it("has none when an older server does not tell the kind", async () => {
    const stored = token();
    delete (stored as unknown as Record<string, unknown>).kind;
    await show(tokenOnly({ token: stored }));
    expect(await card()).toHaveTextContent("connected as jane-doe");
    expect(await card()).not.toHaveTextContent("classic token");
  });
});

describe("a pause that GitHub asked for", () => {
  const NOON = new Date(2026, 11, 30, 14, 0);
  const at = (day: number, hour: number, minute: number) => new Date(2026, 11, day, hour, minute);
  const TEXT = "GitHub asked Kanbrix to wait. It goes on at ";
  const time = (date: Date) => date.toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit" });
  const paused = (until: Date) => tokenOnly({
    token: token({ paused_until: until.toISOString() }),
    repositories: [repository({ enabled: true, sync: sync({ state: "loading", loaded: 5 }) })],
  });
  const clock = () => vi.useFakeTimers({ shouldAdvanceTime: true, now: NOON });
  afterEach(() => {
    vi.useRealTimers();
  });

  it("says when Kanbrix goes on, and the rows keep their text", async () => {
    clock();
    await show(paused(at(30, 14, 30)));
    expect(await card()).toHaveTextContent(`${TEXT}${time(at(30, 14, 30))}.`);
    expect(await card()).toHaveTextContent("Loading history: 5 pull requests so far");
  });

  it("names the day when it is not today", async () => {
    clock();
    const until = at(31, 9, 5);
    await show(paused(until));
    const day = until.toLocaleString(undefined, { day: "numeric", month: "short", hour: "2-digit", minute: "2-digit" });
    expect(await card()).toHaveTextContent(`${TEXT}${day}.`);
  });

  it.each([
    ["is over", at(30, 13, 0).toISOString()],
    ["is null", null],
  ])("says nothing when it %s", async (_case, paused_until) => {
    clock();
    await show(tokenOnly({ token: token({ paused_until }) }));
    expect(await card()).not.toHaveTextContent("asked Kanbrix to wait");
  });

  it("says nothing when an older server does not tell of pauses", async () => {
    const stored = token();
    delete (stored as unknown as Record<string, unknown>).paused_until;
    await show(tokenOnly({ token: stored }));
    expect(await card()).not.toHaveTextContent("asked Kanbrix to wait");
  });

  it("does not ask every 5 s while it runs, and looks again when it is over", async () => {
    clock();
    const list = serve([paused(at(30, 14, 1))]);
    renderPanel();
    await card();
    await act(() => vi.advanceTimersByTimeAsync(50_000));
    expect(list).toHaveBeenCalledTimes(1);
    await act(() => vi.advanceTimersByTimeAsync(12_000));
    expect(list).toHaveBeenCalledTimes(2);
    // The answer is the same as before; the pause is over all the same.
    expect(await card()).not.toHaveTextContent("asked Kanbrix to wait");
    await act(() => vi.advanceTimersByTimeAsync(5_500));
    expect(list).toHaveBeenCalledTimes(3);
  });
});
