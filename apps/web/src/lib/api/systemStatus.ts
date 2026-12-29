import { request } from "./client";

export interface SystemStatusResponse {
  status: "operational" | "degraded";
  checked_at: string;
  uptime_seconds: number;
  api_version: string;
  environment: string;
  storage_backend: string;
  realtime_subscribers: number;
  database: {
    status: "connected" | "unavailable";
    backend?: "postgresql" | "mariadb-bridge" | string;
    latency_ms: number;
    pool_size: number;
    idle_connections: number;
  };
  cache: {
    status: "connected" | "degraded" | "disabled";
    backend?: "memory" | "redis" | "tiered" | "disabled" | string;
    memory_entries?: number;
    file_entries?: number;
    hits?: number;
    misses?: number;
    estimated_memory_bytes?: number;
  };
}

export const systemStatusApi = {
  get: () => request<SystemStatusResponse>("/system/status"),
};
