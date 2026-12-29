import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { MemoryRouter } from "react-router-dom";
import { describe, expect, it, vi } from "vitest";
import { LoginPage } from "./LoginPage";
import { ApiError, api } from "../lib/api";

const loginMock = vi.fn();
const toastMock = vi.fn();

vi.mock("../context/AuthContext", () => ({
  useAuth: () => ({ login: loginMock }),
}));

vi.mock("../components/ui/Toast", () => ({
  useToast: () => ({ toast: toastMock }),
}));

vi.mock("../lib/api", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../lib/api")>();
  return {
    ...actual,
    api: {
      ...actual.api,
      auth: {
        ...actual.api.auth,
        oidcConfig: vi.fn().mockResolvedValue({ enabled: false }),
      },
    },
  };
});

describe("LoginPage MFA challenge", () => {
  it("reveals TOTP input on MFA_REQUIRED and resubmits with totp_code", async () => {
    loginMock
      .mockRejectedValueOnce(new ApiError(401, "MFA_REQUIRED", "MFA_REQUIRED"))
      .mockResolvedValueOnce(undefined);

    render(
      <MemoryRouter initialEntries={["/login"]}>
        <LoginPage />
      </MemoryRouter>,
    );

    fireEvent.change(screen.getByLabelText("Email"), { target: { value: "ada@example.com" } });
    fireEvent.change(screen.getByLabelText("Password"), { target: { value: "secret123" } });
    fireEvent.click(screen.getByRole("button", { name: "Sign In" }));

    const totpInput = await screen.findByLabelText("Authenticator or recovery code");
    expect(totpInput).toBeInTheDocument();

    fireEvent.change(totpInput, { target: { value: "654321" } });
    fireEvent.click(screen.getByRole("button", { name: "Sign In" }));

    await waitFor(() => {
      expect(loginMock).toHaveBeenLastCalledWith("ada@example.com", "secret123", undefined, "654321");
    });
  });
});

describe("LoginPage registration link", () => {
  const closed = { enabled: false, local_login_enabled: true, registration_enabled: false };

  it("hides the sign-up link when the instance closed registration", async () => {
    vi.mocked(api.auth.oidcConfig).mockResolvedValueOnce(closed);
    render(
      <MemoryRouter initialEntries={["/login"]}>
        <LoginPage />
      </MemoryRouter>,
    );
    await waitFor(() => expect(api.auth.oidcConfig).toHaveBeenCalled());
    await waitFor(() => expect(screen.queryByRole("link", { name: "Create an account" })).not.toBeInTheDocument());
  });

  it("keeps the sign-up link for people following an invitation", async () => {
    vi.mocked(api.auth.oidcConfig).mockResolvedValueOnce(closed);
    render(
      <MemoryRouter initialEntries={["/login#invite=abc123"]}>
        <LoginPage />
      </MemoryRouter>,
    );
    await waitFor(() => expect(api.auth.oidcConfig).toHaveBeenCalled());
    expect(await screen.findByRole("link", { name: "Create an account" })).toBeInTheDocument();
  });
});
