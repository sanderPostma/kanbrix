import type { MfaConfirmResult, MfaSetup, MfaStatus, User } from "../../types";
import { request } from "./client";

export const authApi = {
  me: () => request<User>("/auth/me"),
  register: (body: { name: string; email: string; password: string; invitation_token?: string }) =>
    request<{ user: User; joined_workspace_id?: string }>("/auth/register", {
      method: "POST",
      body: JSON.stringify(body),
    }),
  login: (body: { email: string; password: string; invitation_token?: string; totp_code?: string }) =>
    request<{ user: User; joined_workspace_id?: string }>("/auth/login", {
      method: "POST",
      body: JSON.stringify(body),
    }),
  mfa: {
    status: () => request<MfaStatus>("/auth/mfa/status"),
    setup: () => request<MfaSetup>("/auth/mfa/setup", { method: "POST" }),
    confirm: (code: string) =>
      request<MfaConfirmResult>("/auth/mfa/confirm", {
        method: "POST",
        body: JSON.stringify({ code }),
      }),
    disable: (body: { password: string; code: string }) =>
      request<void>("/auth/mfa/disable", {
        method: "POST",
        body: JSON.stringify(body),
      }),
  },
  logout: () =>
    request<{ redirect_url?: string } | undefined>("/auth/logout", { method: "POST" }),
  oidcConfig: () =>
    request<{
      enabled: boolean;
      provider_name?: string;
      local_login_enabled?: boolean;
      registration_enabled?: boolean;
    }>(
      "/auth/oidc/config",
    ),
  requestPasswordReset: (email: string) =>
    request<{ ok: boolean }>("/auth/password-reset", {
      method: "POST",
      body: JSON.stringify({ email }),
    }),
  confirmPasswordReset: (body: { token: string; password: string }) =>
    request<void>("/auth/password-reset/confirm", {
      method: "POST",
      body: JSON.stringify(body),
    }),
  uploadAvatar: (file: File) => {
    const body = new FormData();
    body.append("file", file);
    return request<User>("/auth/avatar", { method: "POST", body });
  },
  removeAvatar: () => request<User>("/auth/avatar", { method: "DELETE" }),
  listSessions: () =>
    request<
      Array<{
        id: string;
        created_at: string;
        expires_at: string;
        user_agent: string | null;
        ip_address: string | null;
        current: boolean;
      }>
    >("/auth/sessions"),
  revokeSession: (sessionId: string) =>
    request<void>(`/auth/sessions/${sessionId}`, { method: "DELETE" }),
  revokeOtherSessions: () => request<void>("/auth/sessions", { method: "DELETE" }),
  listTokens: () =>
    request<
      Array<{
        id: string;
        name: string;
        token_prefix: string;
        created_at: string;
        last_used_at: string | null;
        expires_at: string | null;
        scopes: string[];
      }>
    >("/auth/tokens"),
  createToken: (body: { name: string; expires_in_days?: number; scopes?: string[] }) =>
    request<{
      id: string;
      name: string;
      token: string;
      token_prefix: string;
      created_at: string;
      expires_at: string | null;
      scopes: string[];
    }>("/auth/tokens", {
      method: "POST",
      body: JSON.stringify(body),
    }),
  revokeToken: (tokenId: string) =>
    request<void>(`/auth/tokens/${tokenId}`, { method: "DELETE" }),
  listConnectedOAuthApps: () =>
    request<
      Array<{
        client_id: string;
        client_name: string;
        client_uri: string | null;
        scopes: string[];
        created_at: string;
        last_used_at: string | null;
      }>
    >("/auth/oauth/apps"),
  revokeConnectedOAuthApp: (clientId: string) =>
    request<void>(`/auth/oauth/apps/${encodeURIComponent(clientId)}`, { method: "DELETE" }),
};

export const oauthApi = {
  authorizeInfo: (search: string) =>
    request<{
      client_id: string;
      client_name: string;
      client_uri: string | null;
      redirect_uri: string;
      scopes: string[];
      resource: string | null;
      state: string | null;
    }>(`/oauth/authorize/info${search.startsWith("?") ? search : `?${search}`}`),
  authorizeApprove: (body: {
    client_id: string;
    redirect_uri: string;
    response_type: string;
    scope?: string;
    state?: string;
    code_challenge: string;
    code_challenge_method: string;
    resource?: string;
    approved: boolean;
  }) =>
    request<{ redirect_to: string }>("/oauth/authorize/approve", {
      method: "POST",
      body: JSON.stringify(body),
    }),
};
