import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { api } from "../../lib/api";
import {
  cached, card, connection, newClient, press, renderPanel, SECRET, serve, TOKEN, tokenOnly, URL_OF,
} from "./testSupport";

const toast = vi.fn();
vi.mock("../ui/Toast", () => ({ useToast: () => ({ toast }) }));
vi.mock("../../context/AuthContext", () => ({ useAuth: () => ({ user: { id: "user-1" } }) }));

beforeEach(() => {
  vi.restoreAllMocks();
  toast.mockReset();
});

const NEITHER = "Tick Access token, Webhook or both.";
const tokenBox = () => screen.getByRole("checkbox", { name: "Access token" });
const webhookBox = () => screen.getByRole("checkbox", { name: "Webhook" });
const connectButton = () => screen.getByRole("button", { name: "Connect" });
const field = () => screen.getByLabelText("Token");

async function form() {
  fireEvent.change(await screen.findByLabelText("Name"), { target: { value: "Example" } });
}

const answerWithToken = (webhook: boolean) =>
  vi.spyOn(api.github, "connect").mockResolvedValue({
    connection: webhook ? connection({ last_event_at: null }) : tokenOnly(),
    webhook_url: webhook ? URL_OF("c-1") : null,
    secret: webhook ? SECRET : null,
  });

describe("the form for a new connection", () => {
  it("has the token ticked and the webhook not, each with a sentence", async () => {
    serve([]);
    renderPanel();
    await form();
    expect(tokenBox()).toBeChecked();
    expect(webhookBox()).not.toBeChecked();
    expect(tokenBox()).toHaveAccessibleDescription("Loads history. Kanbrix asks for changes every 5 minutes.");
    expect(webhookBox()).toHaveAccessibleDescription("GitHub sends changes at once. Must be able to reach Kanbrix.");
  });

  it("shows the steps for a token with a link to GitHub", async () => {
    serve([]);
    renderPanel();
    await form();
    const link = screen.getByRole("link", { name: "Make a token on GitHub" });
    const url = new URL(link.getAttribute("href")!);
    expect(url.origin + url.pathname).toBe("https://github.com/settings/personal-access-tokens/new");
    expect(url.searchParams.get("name")).toBe("Kanbrix");
    expect(url.searchParams.get("description")).toBeTruthy();
    expect(url.searchParams.get("contents")).toBe("read");
    expect(url.searchParams.get("pull_requests")).toBe("read");
    expect(url.searchParams.get("actions")).toBe("read");
    expect(link).toHaveAttribute("target", "_blank");
    expect(link).toHaveAttribute("rel", "noreferrer");
    const steps = screen.getByRole("list", { name: "Steps for an access token" });
    expect(within(steps).getAllByRole("listitem")).toHaveLength(3);
    expect(steps).toHaveTextContent("Choose the resource owner and the repositories");
    expect(steps).toHaveTextContent("Contents, Pull requests and Actions, all Read-only");
    expect(steps).toHaveTextContent("Kanbrix only reads");
    expect(steps).toHaveTextContent("organization may have to approve");
  });

  it("hides the token fields without the token and forgets what was typed", async () => {
    serve([]);
    renderPanel();
    await form();
    fireEvent.change(field(), { target: { value: TOKEN } });
    fireEvent.click(tokenBox());
    expect(screen.queryByLabelText("Token")).not.toBeInTheDocument();
    expect(screen.queryByLabelText("History")).not.toBeInTheDocument();
    fireEvent.click(tokenBox());
    expect(field()).toHaveValue("");
  });

  it("keeps the token in a password field that is not filled in by the browser", async () => {
    serve([]);
    renderPanel();
    await form();
    expect(field()).toHaveAttribute("type", "password");
    expect(field()).toHaveAttribute("autocomplete", "new-password");
    expect(field()).toHaveAttribute("placeholder", "github_pat_...");
  });

  it("disables Connect without either way and says why", async () => {
    serve([]);
    renderPanel();
    await form();
    fireEvent.click(tokenBox());
    expect(connectButton()).toBeDisabled();
    expect(connectButton()).toHaveAccessibleDescription(NEITHER);
    expect(screen.getByText(NEITHER)).toBeInTheDocument();
    fireEvent.click(webhookBox());
    expect(connectButton()).toBeEnabled();
    expect(screen.queryByText(NEITHER)).not.toBeInTheDocument();
  });

  it("needs the token while the token is ticked", async () => {
    serve([]);
    renderPanel();
    await form();
    expect(connectButton()).toBeDisabled();
    expect(connectButton()).toHaveAccessibleDescription("Paste the token to connect.");
    fireEvent.change(field(), { target: { value: `  ${TOKEN}  ` } });
    expect(connectButton()).toBeEnabled();
  });

  it("connects with a token alone: no webhook steps, focus on the new card", async () => {
    serve([]);
    const connect = answerWithToken(false);
    const client = newClient();
    renderPanel(client);
    await form();
    fireEvent.change(field(), { target: { value: `  ${TOKEN}  ` } });
    press("Connect");
    const added = await card();
    expect(connect).toHaveBeenCalledWith("ws-1", "Example", { webhook: false, token: TOKEN, history_months: 12 });
    expect(screen.queryByRole("region", { name: "Add the webhook on GitHub" })).not.toBeInTheDocument();
    await waitFor(() => expect(within(added).getByRole("heading", { name: "Example" })).toHaveFocus());
    expect(field()).toHaveValue("");
    expect(screen.getByLabelText("Name")).toHaveValue("");
    expect(cached(client)).not.toContain(TOKEN);
    expect(client.getMutationCache().getAll()).toHaveLength(0);
    expect(JSON.stringify([{ ...localStorage }, { ...sessionStorage }])).not.toContain(TOKEN);
    expect(JSON.stringify(toast.mock.calls)).not.toContain(TOKEN);
  });

  it.each([["3 months", "3", 3], ["everything", "all", null]])(
    "sends the history of %s, with a webhook beside the token", async (_name, value, months) => {
      serve([]);
      const connect = answerWithToken(true);
      renderPanel();
      await form();
      fireEvent.change(field(), { target: { value: TOKEN } });
      fireEvent.change(screen.getByLabelText("History"), { target: { value } });
      fireEvent.click(webhookBox());
      press("Connect");
      await card();
      expect(connect).toHaveBeenCalledWith("ws-1", "Example", { webhook: true, token: TOKEN, history_months: months });
      expect(screen.getByRole("heading", { name: "Add the webhook on GitHub" })).toHaveFocus();
    });

  it("keeps the token when the attempt fails", async () => {
    serve([]);
    vi.spyOn(api.github, "connect").mockRejectedValue(new Error("GitHub refused this token"));
    renderPanel();
    await form();
    fireEvent.change(field(), { target: { value: TOKEN } });
    press("Connect");
    await waitFor(() => expect(toast).toHaveBeenCalledWith("GitHub refused this token", "error"));
    expect(field()).toHaveValue(TOKEN);
    expect(connectButton()).toBeEnabled();
  });
});

describe("the calls for a token", () => {
  it("use the addresses of the workspace", async () => {
    const fetch = vi.fn(async () => new Response("true", { headers: { "content-type": "application/json" } }));
    vi.stubGlobal("fetch", fetch);
    await api.github.connect("ws-1", "Example", { webhook: false, token: "t", history_months: null });
    await api.github.setToken("ws-1", "c-1", "t");
    await api.github.removeToken("ws-1", "c-1");
    await api.github.removeWebhook("ws-1", "c-1");
    await api.github.refreshRepositories("ws-1", "c-1");
    await api.github.loadHistory("ws-1", "c-1", 3);
    vi.unstubAllGlobals();
    const base = "/api/v1/workspaces/ws-1/integrations/github";
    const calls = (fetch.mock.calls as unknown as [string, RequestInit][])
      .map(([url, init]) => [init.method ?? "GET", url, init.body ?? null]);
    expect(calls).toEqual([
      ["POST", base, '{"name":"Example","webhook":false,"token":"t","history_months":null}'],
      ["PUT", `${base}/c-1/token`, '{"token":"t"}'],
      ["DELETE", `${base}/c-1/token`, null],
      ["DELETE", `${base}/c-1/webhook`, null],
      ["POST", `${base}/c-1/repositories`, null],
      ["POST", `${base}/c-1/load`, '{"history_months":3}'],
    ]);
  });
});

describe("why Connect is disabled", () => {
  it("says that the name is missing", async () => {
    serve([]);
    renderPanel();
    await screen.findByLabelText("Name");
    expect(connectButton()).toBeDisabled();
    expect(connectButton()).toHaveAccessibleDescription("Enter a name to connect.");
    await form();
    expect(screen.queryByText("Enter a name to connect.")).not.toBeInTheDocument();
  });
});

describe("a failed connect", () => {
  it("shows the error beside the token field and moves the focus there", async () => {
    serve([]);
    vi.spyOn(api.github, "connect").mockRejectedValue(new Error("GitHub refused this token"));
    renderPanel();
    await form();
    fireEvent.change(field(), { target: { value: TOKEN } });
    press("Connect");
    expect(await screen.findByRole("alert")).toHaveTextContent("GitHub refused this token");
    expect(field()).toHaveFocus();
    expect(field()).toHaveAttribute("aria-invalid", "true");
    expect(field()).toHaveAccessibleDescription("GitHub refused this token");
    fireEvent.change(field(), { target: { value: `${TOKEN}y` } });
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });
});

describe("a failed connect while the person is elsewhere", () => {
  it("leaves the focus where it is", async () => {
    serve([]);
    let fail!: (error: Error) => void;
    vi.spyOn(api.github, "connect").mockReturnValue(new Promise((_resolve, reject) => { fail = reject; }));
    renderPanel();
    await form();
    fireEvent.change(field(), { target: { value: TOKEN } });
    press("Connect");
    const elsewhere = document.body.appendChild(document.createElement("input"));
    elsewhere.focus();
    await act(async () => fail(new Error("GitHub refused this token")));
    expect(screen.getByRole("alert")).toHaveTextContent("GitHub refused this token");
    expect(elsewhere).toHaveFocus();
    elsewhere.remove();
  });
});

describe("a classic token", () => {
  const WARNING = "This is a classic token. It can also change code on GitHub. Kanbrix only reads.";

  it("is named in the steps as the less safe way", async () => {
    serve([]);
    renderPanel();
    await form();
    expect(screen.getByText(
      "A classic token (ghp_) with the scope repo works too, but it can also change code on GitHub, so a fine-grained one is safer.",
    )).toBeInTheDocument();
    expect(screen.getByRole("link", { name: "Make a token on GitHub" }).getAttribute("href"))
      .toContain("/personal-access-tokens/new");
  });

  it("is warned about at the field, without blocking", async () => {
    serve([]);
    renderPanel();
    await form();
    expect(screen.queryByText(WARNING)).not.toBeInTheDocument();
    fireEvent.change(field(), { target: { value: "  ghp_abc" } });
    expect(screen.getByText(WARNING).closest('[role="status"]')).toBeInTheDocument();
    expect(connectButton()).toBeEnabled();
    fireEvent.change(field(), { target: { value: TOKEN } });
    expect(screen.queryByText(WARNING)).not.toBeInTheDocument();
  });
});

describe("the token field after a connect", () => {
  it("starts hidden again", async () => {
    serve([]);
    answerWithToken(false);
    renderPanel();
    await form();
    fireEvent.change(field(), { target: { value: TOKEN } });
    press("Show token");
    expect(field()).toHaveAttribute("type", "text");
    press("Connect");
    await card();
    await waitFor(() => expect(field()).toHaveValue(""));
    expect(field()).toHaveAttribute("type", "password");
    expect(screen.getByRole("button", { name: "Show token" })).toBeInTheDocument();
  });
});

describe("who sees the names of the repositories", () => {
  it("is said at the token", async () => {
    serve([]);
    renderPanel();
    await form();
    expect(screen.getByText("Admins of this workspace will see the names of all repositories that the token can read."))
      .toBeInTheDocument();
  });
});
