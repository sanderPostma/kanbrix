import { useQueryClient } from "@tanstack/react-query";
import { useRef } from "react";
import { developmentQueryKey } from "../lib/api/development";
import { useLiveRefresh } from "../lib/useWebSocket";

/** How old an answer may be for the greeting of the live connection not to ask for it again. */
const JUST_READ_MS = 5_000;

export function useLiveDevelopment(issueId: string, user: string | undefined) {
  const client = useQueryClient();
  const greetedFor = useRef<string | undefined>(undefined);
  useLiveRefresh(`/api/v1/issues/${issueId}/development/live`, user, () => {
    const queryKey = developmentQueryKey(issueId);
    // A connection greets with `refresh`, and the first one opens as the issue is read.
    const greeting = greetedFor.current !== issueId;
    greetedFor.current = issueId;
    if (greeting && Date.now() - (client.getQueryState(queryKey)?.dataUpdatedAt ?? 0) < JUST_READ_MS) return;
    void client.invalidateQueries({ queryKey });
  });
}
