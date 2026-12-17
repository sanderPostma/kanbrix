import { render, screen } from "@testing-library/react";
import { MemoryRouter, Route, Routes } from "react-router-dom";
import { describe, expect, it, vi } from "vitest";
import { RegisterPage } from "./RegisterPage";
import { api } from "../lib/api";

vi.mock("../context/AuthContext", () => ({
  useAuth: () => ({ register: vi.fn() }),
}));

vi.mock("../components/ui/Toast", () => ({
  useToast: () => ({ toast: vi.fn() }),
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

function renderAt(path: string) {
  render(
    <MemoryRouter initialEntries={[path]}>
      <Routes>
        <Route path="/register" element={<RegisterPage />} />
        <Route path="/login" element={<p>Login page</p>} />
      </Routes>
    </MemoryRouter>,
  );
}

const closed = { enabled: false, local_login_enabled: true, registration_enabled: false };

describe("RegisterPage", () => {
  it("shows the sign-up form while registration is open", async () => {
    renderAt("/register");
    expect(await screen.findByRole("heading", { name: "Create your account" })).toBeInTheDocument();
  });

  it("sends visitors to the login page when registration is closed", async () => {
    vi.mocked(api.auth.oidcConfig).mockResolvedValueOnce(closed);
    renderAt("/register");
    expect(await screen.findByText("Login page")).toBeInTheDocument();
  });

  it("keeps the form for invited people when registration is closed", async () => {
    vi.mocked(api.auth.oidcConfig).mockResolvedValueOnce(closed);
    renderAt("/register#invite=abc123");
    expect(await screen.findByText("Use the email address that received the invitation.")).toBeInTheDocument();
    expect(screen.queryByText("Login page")).not.toBeInTheDocument();
  });
});
