import { type QueryClient, useQueryClient } from "@tanstack/react-query";
import {
  type DevelopmentBranch,
  type DevelopmentCorrection,
  type DevelopmentPullRequest,
  developmentApi,
  developmentQueryKey,
  type IssueDevelopmentData,
  type RemovedDevelopment,
} from "../../lib/api/development";
import { useToast } from "../ui/Toast";

const lists = ["branches", "pull_requests", "mentioned"] as const;
type List = (typeof lists)[number];
type Item = DevelopmentBranch | DevelopmentPullRequest;
type Taken = { list: List; index: number; item: Item }[];
/** What the last change asked for one entry: hidden, or shown again with the rows taken from the lists. */
type Intent = { hidden: true; entry: RemovedDevelopment } | { hidden: false; taken: Taken };

function correctionOf(item: Item): DevelopmentCorrection {
  const { source, repository_ref } = item;
  return "number" in item
    ? { source, repository_ref, kind: "pull_request", item: String(item.number) }
    : { source, repository_ref, kind: "branch", item: item.name };
}

const keyOf = ({ source, repository_ref, kind, item }: DevelopmentCorrection) =>
  JSON.stringify([source, repository_ref, kind, item]);

export function correctionLabel({ kind, item }: DevelopmentCorrection) {
  return kind === "pull_request" ? `pull request #${item}` : `branch ${item}`;
}

function applyIntent(data: IssueDevelopmentData, key: string, intent: Intent): IssueDevelopmentData {
  if (intent.hidden) {
    const next = { ...data };
    for (const list of lists) {
      const items: Item[] = data[list];
      Object.assign(next, { [list]: items.filter(item => keyOf(correctionOf(item)) !== key) });
    }
    if (!data.removed.some(entry => keyOf(entry) === key)) next.removed = [intent.entry, ...data.removed];
    return next;
  }
  const next = { ...data, removed: data.removed.filter(entry => keyOf(entry) !== key) };
  for (const { list, index, item } of intent.taken) {
    const items: Item[] = [...next[list]];
    if (items.some(other => keyOf(correctionOf(other)) === key)) continue;
    items.splice(index, 0, item);
    Object.assign(next, { [list]: items });
  }
  return next;
}

/** The writes of one issue that are still on their way, and what they ask for. */
interface Pending {
  writes: number;
  /** The last write of each entry, so that two for one entry reach the server in the order they were made. */
  last: Map<string, Promise<void>>;
  intents: Map<string, Intent>;
}
const pendingByClient = new WeakMap<QueryClient, Map<string, Pending>>();

function pendingOf(client: QueryClient, issueId: string): Pending {
  const issues = pendingByClient.get(client) ?? new Map<string, Pending>();
  pendingByClient.set(client, issues);
  const pending = issues.get(issueId) ?? { writes: 0, last: new Map(), intents: new Map() };
  issues.set(issueId, pending);
  return pending;
}

/** Reads the development of an issue; what is still being sent counts over any answer. */
export async function readDevelopment(client: QueryClient, issueId: string) {
  let data = await developmentApi.get(issueId);
  for (const [key, intent] of pendingOf(client, issueId).intents) data = applyIntent(data, key, intent);
  return data;
}

export function useDevelopmentCorrections(issueId: string) {
  const client = useQueryClient();
  const { toast } = useToast();
  const queryKey = developmentQueryKey(issueId);

  function change(update: (data: IssueDevelopmentData) => IssueDevelopmentData) {
    client.setQueryData<IssueDevelopmentData>(queryKey, data => data && update(data));
  }

  /** Shows what is asked at once and sends it; `takeBack` undoes it here when sending fails. */
  async function write(
    correction: DevelopmentCorrection,
    intent: Intent,
    send: () => Promise<void>,
    takeBack: (data: IssueDevelopmentData) => IssueDevelopmentData,
  ) {
    const pending = pendingOf(client, issueId);
    const key = keyOf(correction);
    pending.intents.set(key, intent);
    pending.writes += 1;
    change(data => applyIntent(data, key, intent));
    // After a write that failed there is nothing to take back.
    const next = pending.last.get(key)?.then(send, () => {}) ?? send();
    pending.last.set(key, next);
    try {
      await next;
    } catch (error) {
      // A later change of the same entry counts, not the one that failed.
      if (pending.intents.get(key) === intent) {
        pending.intents.delete(key);
        change(takeBack);
      }
      throw error;
    } finally {
      if (pending.last.get(key) === next) pending.last.delete(key);
      pending.writes -= 1;
      // Until the last write is through, an answer may be older than one of them.
      if (pending.writes === 0) {
        pending.intents.clear();
        // Unwatched, nothing reads again: a read still under way would leave its older answer as current.
        client.removeQueries({ queryKey, type: "inactive" });
        void client.invalidateQueries({ queryKey });
      }
    }
  }

  async function remove(item: Item) {
    const correction = correctionOf(item);
    const key = keyOf(correction);
    const label = correctionLabel(correction);
    const current = client.getQueryData<IssueDevelopmentData>(queryKey);
    const taken: Taken = [];
    for (const list of lists) {
      const items: Item[] = current?.[list] ?? [];
      items.forEach((other, index) => {
        if (keyOf(correctionOf(other)) === key) taken.push({ list, index, item: other });
      });
    }
    const hidden: Intent = {
      hidden: true,
      entry: { ...correction, repository: item.repository, title: "title" in item ? item.title : null },
    };
    const shown: Intent = { hidden: false, taken };

    const sent = write(correction, hidden, () => developmentApi.remove(issueId, correction),
      data => applyIntent(data, key, shown));
    toast(`Removed ${label} from this issue`, "success", {
      actionLabel: "Undo",
      onAction: () => {
        write(correction, shown, () => developmentApi.restore(issueId, correction),
          data => applyIntent(data, key, hidden))
          .catch(() => toast(`Could not undo the removal of ${label}`, "error"));
      },
    });
    try {
      await sent;
    } catch {
      toast(`Could not remove ${label} from this issue`, "error");
    }
  }

  async function showAgain(entry: RemovedDevelopment) {
    const { source, repository_ref, kind, item } = entry;
    const correction = { source, repository_ref, kind, item };
    const removed = client.getQueryData<IssueDevelopmentData>(queryKey)?.removed ?? [];
    const index = Math.max(0, removed.findIndex(other => keyOf(other) === keyOf(entry)));
    try {
      await write(correction, { hidden: false, taken: [] }, () => developmentApi.restore(issueId, correction), data => {
        const others = data.removed.filter(other => keyOf(other) !== keyOf(entry));
        return { ...data, removed: [...others.slice(0, index), entry, ...others.slice(index)] };
      });
    } catch {
      toast(`Could not show ${correctionLabel(correction)} again`, "error");
    }
  }

  return { remove, showAgain };
}
