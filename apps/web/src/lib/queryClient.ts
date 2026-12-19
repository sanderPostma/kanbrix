import { QueryClient } from "@tanstack/react-query";
import { ApiError } from "./api";

/** The query client of the app, with its defaults. */
export function createQueryClient() {
  return new QueryClient({
    defaultOptions: {
      queries: {
        staleTime: 1000 * 30, // 30 seconds
        gcTime: 1000 * 60 * 5, // 5 minutes
        refetchOnWindowFocus: false,
        retry: (failures, error) => {
          if (failures >= 1) return false;
          if (error instanceof ApiError && (error.status === 401 || error.status === 403 || error.status === 404)) {
            return false;
          }
          const status =
            typeof error === "object" && error !== null && "status" in error
              ? (error as { status?: unknown }).status
              : undefined;
          return status !== 401 && status !== 403 && status !== 404;
        },
      },
    },
  });
}
