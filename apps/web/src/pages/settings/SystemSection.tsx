import { useQuery } from "@tanstack/react-query";
import { Activity, Database, HardDrive, Radio, RefreshCw, Server } from "lucide-react";
import { version as appVersion } from "../../../package.json";
import { BackupSettings } from "../../components/system/BackupSettings";
import { Button } from "../../components/ui/Button";
import { useAuth } from "../../context/AuthContext";
import { systemStatusApi } from "../../lib/api/systemStatus";
import { cn } from "../../lib/utils";
import { SettingsPanel } from "./SettingsPanel";

type IndicatorTone = "ok" | "warn" | "error" | "muted";

function formatUptime(seconds: number): string {
  const s = Math.max(0, Math.floor(seconds));
  const days = Math.floor(s / 86400);
  const hours = Math.floor((s % 86400) / 3600);
  const minutes = Math.floor((s % 3600) / 60);
  if (days > 0) return `${days}d ${hours}h`;
  if (hours > 0) return `${hours}h ${minutes}m`;
  if (minutes > 0) return `${minutes}m ${s % 60}s`;
  return `${s}s`;
}

function StatusDot({ tone }: { tone: IndicatorTone }) {
  return (
    <span
      aria-hidden="true"
      className={cn(
        "inline-block h-2 w-2 shrink-0 rounded-full",
        tone === "ok" && "bg-emerald-500",
        tone === "warn" && "bg-amber-500",
        tone === "error" && "bg-destructive",
        tone === "muted" && "bg-muted-foreground/50",
      )}
    />
  );
}

/** System status, system information, and (for instance admins) backup controls. */
export function SystemSection({ active }: { active: boolean }) {
  const { user } = useAuth();
  const statusQuery = useQuery({
    queryKey: ["system-status"],
    queryFn: () => systemStatusApi.get(),
    enabled: active,
    refetchInterval: active ? 30_000 : false,
    retry: 0,
  });

  const data = statusQuery.data;
  const overallTone: IndicatorTone = statusQuery.isError
    ? "error"
    : !data
      ? "muted"
      : data.status === "operational"
        ? "ok"
        : "warn";

  const overallLabel = statusQuery.isError
    ? "API unreachable"
    : !data
      ? "Checking status…"
      : data.status === "operational"
        ? "All systems operational"
        : "Degraded performance";

  const dbTone: IndicatorTone = !data
    ? "muted"
    : data.database.status === "connected"
      ? "ok"
      : "error";

  const cacheTone: IndicatorTone = !data
    ? "muted"
    : data.cache.status === "connected"
      ? "ok"
      : data.cache.status === "disabled"
        ? "muted"
        : "warn";

  return (
    <>
      <SettingsPanel
        title="System status"
        description="Live health checks for the API server, database backend, in-memory/Redis cache, and realtime broker."
        action={
          <Button
            type="button"
            variant="outline"
            size="sm"
            onClick={() => void statusQuery.refetch()}
            disabled={statusQuery.isFetching}
          >
            <RefreshCw
              className={cn("h-3.5 w-3.5", statusQuery.isFetching && "animate-spin")}
              aria-hidden="true"
            />
            Refresh
          </Button>
        }
      >
        <div className="space-y-3">
          <div
            role="status"
            aria-live="polite"
            className={cn(
              "flex flex-wrap items-center justify-between gap-2 rounded-lg border px-3 py-2.5 text-sm",
              overallTone === "ok" &&
                "border-emerald-500/30 bg-emerald-500/10 text-emerald-700 dark:text-emerald-300",
              overallTone === "warn" &&
                "border-amber-500/30 bg-amber-500/10 text-amber-700 dark:text-amber-300",
              overallTone === "error" &&
                "border-destructive/30 bg-destructive/10 text-destructive",
              overallTone === "muted" && "border-border/60 bg-secondary/20 text-muted-foreground",
            )}
          >
            <span className="inline-flex items-center gap-2 font-medium">
              <StatusDot tone={overallTone} />
              {overallLabel}
            </span>
            {data?.checked_at ? (
              <span className="text-xs opacity-80">
                Checked {new Date(data.checked_at).toLocaleTimeString()}
              </span>
            ) : null}
          </div>

          <div className="grid gap-2.5 text-sm sm:grid-cols-2">
            <div className="rounded-lg border border-border/60 bg-secondary/20 px-3 py-2.5">
              <div className="flex items-center justify-between gap-2">
                <span className="inline-flex items-center gap-1.5 text-xs font-medium text-muted-foreground">
                  <Server className="h-3.5 w-3.5" aria-hidden="true" />
                  API Server
                </span>
                <span className="inline-flex items-center gap-1.5 text-xs font-medium capitalize">
                  <StatusDot tone={statusQuery.isError ? "error" : data ? "ok" : "muted"} />
                  {statusQuery.isError ? "unreachable" : data ? "online" : "checking"}
                </span>
              </div>
              <p className="mt-1 text-xs text-muted-foreground">
                {data
                  ? `v${data.api_version} · ${data.environment} · up ${formatUptime(data.uptime_seconds)}`
                  : statusQuery.isError
                    ? "Could not reach /api/v1/system/status"
                    : "Waiting for response…"}
              </p>
            </div>

            <div className="rounded-lg border border-border/60 bg-secondary/20 px-3 py-2.5">
              <div className="flex items-center justify-between gap-2">
                <span className="inline-flex items-center gap-1.5 text-xs font-medium text-muted-foreground">
                  <Database className="h-3.5 w-3.5" aria-hidden="true" />
                  {data?.database.backend === "mariadb-bridge" ? "MariaDB (Bridge)" : "PostgreSQL"}
                </span>
                <span className="inline-flex items-center gap-1.5 text-xs font-medium capitalize">
                  <StatusDot tone={dbTone} />
                  {data ? data.database.status : "checking"}
                </span>
              </div>
              <p className="mt-1 text-xs text-muted-foreground">
                {data
                  ? `${data.database.latency_ms} ms · ${data.database.pool_size} conns (${data.database.idle_connections} idle)`
                  : "Waiting for response…"}
              </p>
            </div>

            <div className="rounded-lg border border-border/60 bg-secondary/20 px-3 py-2.5">
              <div className="flex items-center justify-between gap-2">
                <span className="inline-flex items-center gap-1.5 text-xs font-medium text-muted-foreground">
                  <Activity className="h-3.5 w-3.5" aria-hidden="true" />
                  {data?.cache.backend === "memory"
                    ? "In-Memory Cache"
                    : data?.cache.backend === "tiered"
                      ? "Cache (L1 Memory + L2 Redis)"
                      : "Redis Cache"}
                </span>
                <span className="inline-flex items-center gap-1.5 text-xs font-medium capitalize">
                  <StatusDot tone={cacheTone} />
                  {data ? data.cache.status : "checking"}
                </span>
              </div>
              <p className="mt-1 text-xs text-muted-foreground">
                {!data
                  ? "Waiting for response…"
                  : data.cache.status === "connected"
                    ? data.cache.memory_entries !== undefined
                      ? `${data.cache.memory_entries} entries · ${data.cache.file_entries ?? 0} files · ${data.cache.hits ?? 0} hits / ${data.cache.misses ?? 0} misses`
                      : "Metadata cache active"
                    : data.cache.status === "disabled"
                      ? "Not configured (optional)"
                      : "Configured but unreachable"}
              </p>
            </div>

            <div className="rounded-lg border border-border/60 bg-secondary/20 px-3 py-2.5">
              <div className="flex items-center justify-between gap-2">
                <span className="inline-flex items-center gap-1.5 text-xs font-medium text-muted-foreground">
                  <HardDrive className="h-3.5 w-3.5" aria-hidden="true" />
                  Storage & Realtime
                </span>
                <span className="inline-flex items-center gap-1.5 text-xs font-medium uppercase">
                  <Radio className="h-3 w-3 text-muted-foreground" aria-hidden="true" />
                  {data ? data.storage_backend : "—"}
                </span>
              </div>
              <p className="mt-1 text-xs text-muted-foreground">
                {data
                  ? `${data.realtime_subscribers} active live board subscriber${data.realtime_subscribers === 1 ? "" : "s"}`
                  : "Waiting for response…"}
              </p>
            </div>
          </div>
        </div>
      </SettingsPanel>

      <SettingsPanel title="System information">
        <dl className="grid gap-2 text-sm sm:grid-cols-2">
          {[
            ["Application version", appVersion],
            ["Backend runtime", "Rust (Axum + Tokio + SQLx)"],
            ["Frontend stack", "React 18 + Vite + Tailwind CSS"],
            ["License", "GNU AGPL-3.0 (Open Source)"],
          ].map(([label, value]) => (
            <div
              key={label}
              className="rounded-lg border border-border/60 bg-secondary/20 px-3 py-2"
            >
              <dt className="text-xs text-muted-foreground">{label}</dt>
              <dd className="mt-0.5 font-medium">{value}</dd>
            </div>
          ))}
        </dl>
      </SettingsPanel>
      {active && user?.can_manage_instance_backups ? (
        <SettingsPanel>
          <BackupSettings userId={user.id} />
        </SettingsPanel>
      ) : null}
    </>
  );
}
