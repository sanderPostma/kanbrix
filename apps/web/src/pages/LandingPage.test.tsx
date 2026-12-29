import { fireEvent, render, screen, within } from "@testing-library/react";
import { MemoryRouter } from "react-router-dom";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { api } from "../lib/api";
import { LandingPage } from "./LandingPage";

vi.mock("../lib/api", () => ({ api: { auth: { oidcConfig: vi.fn() } } }));

beforeEach(() => {
  vi.mocked(api.auth.oidcConfig).mockReset().mockResolvedValue({ enabled: false, registration_enabled: true });
});

it("completes and reopens the release from the landing page controls", () => {
  render(<MemoryRouter><LandingPage marketingOnly /></MemoryRouter>);
  const stages = within(screen.getByRole("group", { name: "Release workflow stages" }));
  fireEvent.click(stages.getByRole("button", { name: "In progress" }));
  fireEvent.click(screen.getByRole("button", { name: "Write release notes: complete work" }));
  expect(stages.getByRole("button", { name: "Done" })).toHaveAttribute("aria-pressed", "true");
  fireEvent.click(screen.getByRole("button", { name: "Write release notes: reopen issue" }));
  expect(stages.getByRole("button", { name: "To do" })).toHaveAttribute("aria-pressed", "true");
});

it("keeps the hero workflow and board in sync when either moves the issue", () => {
  render(<MemoryRouter><LandingPage/></MemoryRouter>);
  fireEvent.click(screen.getByRole("button", { name: "Write release notes: start work" }));
  const board = within(screen.getByRole("region", { name: "Interactive sample board" }));
  const advance = board.getByRole("button", { name: "Write release notes: advance to Done" });
  advance.focus();
  fireEvent.click(advance);
  expect(screen.getByRole("button", { name: "Write release notes: reopen issue" })).toBeInTheDocument();
  expect(board.getByRole("button", { name: "Write release notes: reopen" })).toHaveFocus();
  expect(board.getByRole("progressbar")).toHaveAttribute("value", "2");

  const stages = within(screen.getByRole("group", { name: "Release workflow stages" }));
  fireEvent.click(stages.getByRole("button", { name: "To do" }));
  expect(stages.getByRole("button", { name: "To do" })).toHaveAttribute("aria-pressed", "true");
  expect(board.getByRole("button", { name: "Write release notes: advance to In progress" })).toBeInTheDocument();
});

describe("sign-up button", () => {
  const signUp = { name: "Create an account" };
  const hero = () => within(screen.getByRole("heading", { level: 1 }).parentElement as HTMLElement);

  it("invites visitors to create an account when registration is open", async () => {
    render(<MemoryRouter><LandingPage/></MemoryRouter>);
    expect(await hero().findByRole("link", signUp)).toHaveAttribute("href", "/register");
  });

  it("offers sign-in instead when registration is closed", async () => {
    vi.mocked(api.auth.oidcConfig).mockResolvedValue({ enabled: false, registration_enabled: false });
    render(<MemoryRouter><LandingPage/></MemoryRouter>);
    expect(await hero().findByRole("link", { name: "Sign in" })).toHaveAttribute("href", "/login");
    expect(screen.queryByRole("link", signUp)).not.toBeInTheDocument();
  });

  it("does not show the button before the setting is known", async () => {
    vi.mocked(api.auth.oidcConfig).mockReturnValue(new Promise(() => undefined));
    render(<MemoryRouter><LandingPage/></MemoryRouter>);
    expect(hero().queryByRole("link", signUp)).not.toBeInTheDocument();
  });

  it("falls back to the sign-up button when the setting cannot be read", async () => {
    vi.mocked(api.auth.oidcConfig).mockRejectedValue(new Error("offline"));
    render(<MemoryRouter><LandingPage/></MemoryRouter>);
    expect(await hero().findByRole("link", signUp)).toBeInTheDocument();
  });

  it("does not call the API on the marketing site", () => {
    render(<MemoryRouter><LandingPage marketingOnly/></MemoryRouter>);
    expect(api.auth.oidcConfig).not.toHaveBeenCalled();
    expect(screen.queryByRole("link", signUp)).not.toBeInTheDocument();
  });
});
