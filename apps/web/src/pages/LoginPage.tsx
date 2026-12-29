import type React from "react";
import { useEffect, useState } from "react";
import { Link, useLocation, useNavigate } from "react-router-dom";
import { Input } from "../components/ui/Input";
import { Button } from "../components/ui/Button";
import { useAuth } from "../context/AuthContext";
import { useToast } from "../components/ui/Toast";
import { useDocumentMeta } from "../lib/useDocumentMeta";
import { issueReturnPath } from "../lib/issueLinks";
import { api } from "../lib/api";

const SSO_ERRORS: Record<string, string> = {
  email_not_verified: "Your identity provider has not verified your email address.",
  email_required: "Your identity provider did not share an email address.",
  account_conflict: "This account is already linked to a different SSO identity.",
  provider_denied: "Sign-in was cancelled or denied by the identity provider.",
  provider_unavailable: "The identity provider is unavailable. Try again later.",
};

export function LoginPage() {
  useDocumentMeta({
    title: "Sign in | Kanbrix",
    description: "Sign in to your Kanbrix workspace to manage issues, Kanban boards, and sprints.",
  });
    const [email, setEmail] = useState("");
  const [password, setPassword] = useState("");
  const [mfaRequired, setMfaRequired] = useState(false);
  const [totpCode, setTotpCode] = useState("");
  const [isLoading, setIsLoading] = useState(false);
  const { login } = useAuth();
  const navigate = useNavigate();
  const { hash, search, state } = useLocation();
  const invitationToken = new URLSearchParams(hash.slice(1)).get("invite") ?? undefined;
  const { toast } = useToast();
  const [sso, setSso] = useState<{
    enabled: boolean;
    provider_name?: string;
    local_login_enabled?: boolean;
    registration_enabled?: boolean;
  }>({ enabled: false, local_login_enabled: true });
  const localLoginEnabled = !sso.enabled || sso.local_login_enabled !== false;
  // Closed registration still accepts people who follow an invitation link.
  const canRegister = localLoginEnabled && (sso.registration_enabled !== false || Boolean(invitationToken));
  const ssoError = new URLSearchParams(search).get("sso_error");

  useEffect(() => {
    let active = true;
    api.auth.oidcConfig().then((config) => active && setSso(config)).catch(() => undefined);
    return () => {
      active = false;
    };
  }, []);

  useEffect(() => {
    if (ssoError) toast(SSO_ERRORS[ssoError] ?? "SSO sign-in failed. Please try again.", "error");
  }, [ssoError, toast]);

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!email || !password) return;
    if (mfaRequired && !totpCode.trim()) return;

    try {
      setIsLoading(true);
      await login(email, password, invitationToken, mfaRequired ? totpCode.trim() : undefined);
      toast(invitationToken ? "Open Notifications to respond to the invitation." : "Welcome back!", "success");
      navigate(issueReturnPath(state, search), { replace: true });
    } catch (err: any) {
      if (err?.message === "MFA_REQUIRED" || err?.code === "MFA_REQUIRED") {
        setMfaRequired(true);
        toast("Two-factor authentication code required.", "info");
      } else {
        toast(err.message || "Invalid email or password", "error");
      }
    } finally {
      setIsLoading(false);
    }
  };

  return (
    <div className="min-h-dvh bg-gradient-to-b from-primary/[0.05] via-background to-background flex flex-col items-center justify-center p-4">
      <div className="auth-layout rounded-2xl border border-border/75 bg-card p-6 sm:p-8 shadow-[var(--shadow-lg)]">
        <div className="space-y-3">
          <Link to="/" className="inline-flex items-center gap-2 font-bold tracking-tight text-foreground">
            <img src="/kanbrix.svg" alt="" width="32" height="32" />
            <span className="text-lg">
              Kanbrix
            </span>
          </Link>
          <h1 className="page-heading">{"Sign in to your account"}</h1>
          <p className="text-xs text-muted-foreground">{invitationToken
            ? "Sign in with the email address that received the invitation."
            : "Enter your credentials below to access your workspaces"}</p>
        </div>

        <div className="border-t border-border pt-6 space-y-4 md:border-t-0 md:border-l md:pl-10 md:pt-0">
          {localLoginEnabled && (
            <form onSubmit={handleSubmit} className="space-y-4">
              <Input
                type="email"
                label={"Email"}
                placeholder="alex@example.com"
                value={email}
                onChange={(e) => setEmail(e.target.value)}
                required
              />

              <Input
                type="password"
                autoComplete="current-password"
                label={"Password"}
                placeholder="••••••••"
                value={password}
                onChange={(e) => setPassword(e.target.value)}
                required
              />

              {mfaRequired && (
                <Input
                  type="text"
                  inputMode="numeric"
                  autoComplete="one-time-code"
                  label="Authenticator or recovery code"
                  placeholder="123456"
                  value={totpCode}
                  onChange={(e) => setTotpCode(e.target.value)}
                  required
                  autoFocus
                />
              )}

              <div className="flex justify-end">
                <Link to="/forgot-password" className="text-xs font-medium text-primary hover:underline">
                  Forgot password?
                </Link>
              </div>

              <Button type="submit" className="w-full" isLoading={isLoading}>
                {"Sign In"}
              </Button>
            </form>
          )}

          {sso.enabled && (
            <a
              href="/api/v1/auth/oidc/start"
              className="ui-button inline-flex h-[var(--control-height)] w-full items-center justify-center rounded-[var(--button-radius)] border border-border bg-card px-4 text-sm font-semibold text-foreground shadow-sm transition-all duration-150 hover:bg-accent"
            >
              {sso.provider_name ? `Continue with ${sso.provider_name}` : "Continue with SSO"}
            </a>
          )}

          {canRegister && (
            <div className="pt-2 text-center text-xs text-muted-foreground">
              Don't have an account?{" "}
              <Link to={{ pathname: "/register", hash }} state={state} className="font-semibold text-primary hover:underline">
                Create an account
              </Link>
            </div>
          )}
        </div>
      </div>
    </div>
  );
}
