import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { fireEvent, render, screen } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { systemStatusApi } from "../../lib/api/systemStatus";
import { SystemSection } from "./SystemSection";

vi.mock("../../context/AuthContext", () => ({
  useAuth: () => ({ user: { id: "u1", can_manage_instance_backups: false } }),
}));

function renderSection() {
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  return render(
    <QueryClientProvider client={client}>
      <SystemSection active />
    </QueryClientProvider>,
  );
}

describe("SystemSection", () => {
  it("renders live operational system status and refreshes on click", async () => {
    const spy = vi.spyOn(systemStatusApi, "get").mockResolvedValue({
      status: "operational",
      checked_at: "2026-12-08T20:00:00Z",
      uptime_seconds: 90060,
      api_version: "1.4.0",
      environment: "production",
      storage_backend: "s3",
      realtime_subscribers: 3,
      database: {
        status: "connected",
        backend: "postgresql",
        latency_ms: 4,
        pool_size: 8,
        idle_connections: 6,
      },
      cache: {
        status: "connected",
        backend: "tiered",
        memory_entries: 12,
        file_entries: 3,
        hits: 42,
        misses: 5,
        estimated_memory_bytes: 8192,
      },
    });

    renderSection();

    expect(await screen.findByText("All systems operational")).toBeInTheDocument();
    expect(screen.getByText("v1.4.0 · production · up 1d 1h")).toBeInTheDocument();
    expect(screen.getByText("4 ms · 8 conns (6 idle)")).toBeInTheDocument();
    expect(screen.getByText("12 entries · 3 files · 42 hits / 5 misses")).toBeInTheDocument();
    expect(screen.getByText("3 active live board subscribers")).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: /refresh/i }));
    expect(spy).toHaveBeenCalledTimes(2);
    spy.mockRestore();
  });

  it("shows unreachable state when status check fails", async () => {
    const spy = vi.spyOn(systemStatusApi, "get").mockRejectedValue(new Error("offline"));

    renderSection();

    expect(await screen.findByText("API unreachable")).toBeInTheDocument();
    spy.mockRestore();
  });
});
