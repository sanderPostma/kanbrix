import type React from "react";
import { useEffect, useState } from "react";
import { Link, Navigate, useLocation, useNavigate } from "react-router-dom";
import { Input } from "../components/ui/Input";
import { Button } from "../components/ui/Button";
import { useAuth } from "../context/AuthContext";
import { useToast } from "../components/ui/Toast";
import { useDocumentMeta } from "../lib/useDocumentMeta";
import { issueReturnPath } from "../lib/issueLinks";
import { api } from "../lib/api";

export function RegisterPage() {
  useDocumentMeta({
    title: "Create an account | Kanbrix",
    description: "Create a Kanbrix account to start tracking issues, Kanban boards, and sprints.",
  });
  const [name, setName] = useState("");
  const [email, setEmail] = useState("");
  const [password, setPassword] = useState("");
  const [isLoading, setIsLoading] = useState(false);
  const { register } = useAuth();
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
  const registrationClosed = localLoginEnabled && sso.registration_enabled === false && !invitationToken;

  useEffect(() => {
    let active = true;
    api.auth.oidcConfig().then((config) => active && setSso(config)).catch(() => undefined);
    return () => {
      active = false;
    };
  }, []);

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!name || !email || !password) return;
    if (password.length < 8) {
      toast("Password must be at least 8 characters", "error");
      return;
    }

    try {
      setIsLoading(true);
      await register(name, email, password, invitationToken);
      toast(invitationToken ? "Account created. Open Notifications to respond to the invitation." : "Account created successfully!", "success");
      navigate(issueReturnPath(state, search), { replace: true });
    } catch (err: any) {
      toast(err.message || "Registration failed", "error");
    } finally {
      setIsLoading(false);
    }
  };

  if (registrationClosed) {
    return <Navigate to={{ pathname: "/login", hash, search }} state={state} replace />;
  }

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
          <h1 className="page-heading">Create your account</h1>
          <p className="text-xs text-muted-foreground">{invitationToken
            ? "Use the email address that received the invitation."
            : "Start tracking projects with blazing fast Rust performance"}</p>
        </div>

        <div className="border-t border-border pt-6 space-y-4 md:border-t-0 md:border-l md:pl-10 md:pt-0">
          {localLoginEnabled && (
            <form onSubmit={handleSubmit} className="space-y-4">
              <Input
                type="text"
                label="Full Name"
                placeholder="Alex Mercer"
                value={name}
                onChange={(e) => setName(e.target.value)}
                required
              />

              <Input
                type="email"
                label="Email"
                placeholder="alex@example.com"
                value={email}
                onChange={(e) => setEmail(e.target.value)}
                required
              />

              <Input
                type="password"
                autoComplete="new-password"
                label="Password (min. 8 characters)"
                placeholder="••••••••"
                value={password}
                onChange={(e) => setPassword(e.target.value)}
                required
              />

              <Button type="submit" className="w-full" isLoading={isLoading}>
                Create Account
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

          <div className="pt-2 text-center text-xs text-muted-foreground">
            Already have an account?{" "}
            <Link to={{ pathname: "/login", hash }} state={state} className="font-semibold text-primary hover:underline">
              Sign In
            </Link>
          </div>
        </div>
      </div>
    </div>
  );
}
