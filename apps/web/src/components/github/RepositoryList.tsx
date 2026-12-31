import { useId, useLayoutEffect, useRef, useState } from "react";
import { api, type GitHubConnection, type GitHubRepository, type GitHubSync } from "../../lib/api";
import { formatDate, formatRelativeTime } from "../../lib/utils";
import { useToast } from "../ui/Toast";
import { Button } from "../ui/Button";
import { Input } from "../ui/Input";
import { ConfirmAction } from "../ui/ActionDialogs";
import { canAsk, type Change, errorMessage } from "./shared";

const FILTER_FROM = 10;

function syncText({ state, error, loaded, synced_at, history_from }: GitHubSync, classic: boolean) {
  if (state === "waiting") return "Waiting to be loaded";
  if (state === "loading") return `Loading history: ${loaded} pull requests so far`;
  if (state === "ready") {
    const checked = synced_at ? `Checked ${formatRelativeTime(synced_at)}` : "Checked";
    return history_from ? `${checked}, history back to ${formatDate(history_from)}` : `${checked}, all history`;
  }
  if (error === "pull_requests" || error === "contents") {
    if (classic) return "The token needs the scope repo.";
    const permission = error === "contents" ? "contents" : "pull requests";
    return `The token may not read ${permission}. Give it that permission on GitHub.`;
  }
  if (error === "gone") {
    return "Not found on GitHub: it was deleted, or the token may not read it any more. "
      + "Give the token access to it on GitHub, or untick it.";
  }
  return "Asking GitHub failed. Kanbrix tries again.";
}

/** Ticked repositories first, then by name. */
const inOrder = (repositories: GitHubRepository[]) =>
  [...repositories].sort((a, b) => Number(b.enabled) - Number(a.enabled) || a.full_name.localeCompare(b.full_name));

export function RepositoryList({ workspaceId, connection, busy, change, reload }: {
  workspaceId: string;
  connection: GitHubConnection;
  /** Set while another action of the connection runs. */
  busy: boolean;
  change: Change;
  reload: () => void;
}) {
  const { toast } = useToast();
  const [unticking, setUnticking] = useState<GitHubRepository | null>(null);
  // The ticks that are being saved, by repository.
  const [saving, setSaving] = useState<Record<string, boolean>>({});
  const [filter, setFilter] = useState("");
  const [refreshing, setRefreshing] = useState(false);
  // The order while the focus is in the list: a tick must not move the row away under the person.
  const [held, setHeld] = useState<string[] | null>(null);
  const repositoryList = useRef<HTMLUListElement>(null);
  // The dialog that asks about unticking takes the focus out of the list.
  const askingToUntick = useRef(false);
  // A list that is asked for while a tick is saved may tell the state of before the tick, also when it arrives last.
  const requests = useRef({ ticks: 0, refreshing: false, overlapped: false });
  const refreshHadFocus = useRef(false);
  const statusId = useId();
  const { id, name, repositories, token, elsewhere, webhook } = connection;
  const asks = canAsk(connection);
  const classic = token?.kind === "classic";
  /** What to say about a repository. Nothing is loaded while GitHub cannot be asked. */
  function status({ enabled, sync }: GitHubRepository) {
    if (sync) return asks || (sync.state !== "waiting" && sync.state !== "loading") ? syncText(sync, classic) : null;
    // Without a sync, the token does not read a ticked repository.
    if (!enabled || !asks) return null;
    return webhook
      ? "The token does not read it. Only the webhook tells of changes."
      : "The token does not read it any more. Give the token access to it on GitHub, then refresh the list, or untick it.";
  }

  useLayoutEffect(() => {
    if (!refreshHadFocus.current) return;
    refreshHadFocus.current = false;
    repositoryList.current?.focus();
  });

  /** Asks once more for everything, when both kinds of request have ended and have overlapped. */
  function settle() {
    const running = requests.current;
    if (!running.overlapped || running.refreshing || running.ticks > 0) return;
    running.overlapped = false;
    reload();
  }

  async function choose(repository: GitHubRepository, enabled: boolean) {
    setSaving(ticks => ({ ...ticks, [repository.id]: enabled }));
    requests.current.ticks += 1;
    if (requests.current.refreshing) requests.current.overlapped = true;
    try {
      const saved = await api.github.chooseRepository(workspaceId, id, repository.id, enabled);
      await change(connections => connections.map(c => c.id === id
        ? { ...c, repositories: c.repositories.map(r => (r.id === saved.id ? saved : r)) }
        : c));
    } catch (error) {
      toast(errorMessage(error, "Could not save the repository"), "error");
      reload();
    } finally {
      setSaving(({ [repository.id]: _, ...others }) => others);
      requests.current.ticks -= 1;
      settle();
    }
  }

  async function refreshList() {
    if (refreshing || busy) return;
    setRefreshing(true);
    requests.current.refreshing = true;
    if (requests.current.ticks > 0) requests.current.overlapped = true;
    try {
      const updated = await api.github.refreshRepositories(workspaceId, id);
      // An overlapped answer is left out: `settle` asks again.
      if (!requests.current.overlapped) {
        await change(connections => connections.map(c => (c.id === id ? updated : c)));
      }
      toast("Repository list updated", "success");
    } catch (error) {
      toast(errorMessage(error, "Could not refresh the list"), "error");
      reload();
    } finally {
      setRefreshing(false);
      requests.current.refreshing = false;
      settle();
    }
  }

  const ordered = inOrder(repositories);
  if (held) {
    const places = new Map(held.map((repository, at) => [repository, at]));
    ordered.sort((a, b) => (places.get(a.id) ?? held.length) - (places.get(b.id) ?? held.length));
  }
  const hold = () => setHeld(order => order ?? ordered.map(r => r.id));
  function answer() {
    askingToUntick.current = false;
    setUnticking(null);
  }
  const filterable = repositories.length >= FILTER_FROM;
  const wanted = filterable ? filter.trim().toLowerCase() : "";
  const shown = wanted ? ordered.filter(r => r.full_name.toLowerCase().includes(wanted)) : ordered;
  const ticked = repositories.filter(r => r.enabled).length;

  return (
    <div className="space-y-2">
      {unticking && (
        <ConfirmAction
          title={`Untick ${unticking.full_name}?`}
          description={`Kanbrix removes the branches, pull requests and builds of ${unticking.full_name} that it has stored.`}
          action="Remove"
          onCancel={answer}
          onConfirm={() => {
            answer();
            void choose(unticking, false);
          }}
        />
      )}
      <div className="flex flex-wrap items-center justify-between gap-2">
        {repositories.length > 0 && (
          <h4 className="text-xs font-semibold">Repositories ({ticked} of {repositories.length})</h4>
        )}
        {asks && (
          <Button
            type="button"
            size="xs"
            variant="outline"
            aria-label={`Refresh list for ${name}`}
            // Not `disabled`, which would take the focus away.
            aria-disabled={refreshing || busy || undefined}
            aria-busy={refreshing || undefined}
            className="ms-auto aria-disabled:opacity-50"
            onClick={() => void refreshList()}
          >
            Refresh list
          </Button>
        )}
      </div>
      {filterable && (
        <Input
          type="search"
          aria-label={`Filter repositories of ${name}`}
          placeholder="Filter"
          value={filter}
          onChange={event => setFilter(event.target.value)}
        />
      )}
      {repositories.length === 0 ? (
        token ? (
          elsewhere.length === 0 && <p className="text-xs text-muted-foreground">The token reads no repositories.</p>
        ) : (
          <div className="space-y-1 text-xs text-muted-foreground">
            <p>Repositories appear here after their first message.</p>
            <p>
              The first message of an organization webhook tells nothing about repositories: a repository then appears
              with its next change.
            </p>
            <RefreshButton name={name} onClick={reload} onGoneWithFocus={() => { refreshHadFocus.current = true; }} />
          </div>
        )
      ) : (
        <fieldset className="min-w-0">
          <legend className="mb-1.5 text-xs text-muted-foreground">
            Tick the repositories whose branches, pull requests and builds Kanbrix should show.
          </legend>
          <ul
            ref={repositoryList}
            tabIndex={-1}
            aria-label={`Repositories of ${name}`}
            // The padding keeps the focus ring inside the part that scrolls.
            className="max-h-80 space-y-1.5 overflow-y-auto p-1"
            onFocus={hold}
            onBlur={event => {
              if (!askingToUntick.current && !event.currentTarget.contains(event.relatedTarget)) setHeld(null);
            }}
          >
            {shown.map(repository => (
              <li key={repository.id}>
                <label className="flex items-center gap-2 text-sm">
                  <input
                    type="checkbox"
                    className="aria-disabled:opacity-50"
                    checked={saving[repository.id] ?? repository.enabled}
                    // Not `disabled`, which would take the focus away.
                    aria-disabled={repository.id in saving || undefined}
                    aria-describedby={status(repository) ? `${statusId}-${repository.id}` : undefined}
                    onChange={event => {
                      if (repository.id in saving) return;
                      if (event.target.checked) {
                        void choose(repository, true);
                        return;
                      }
                      askingToUntick.current = true;
                      hold();
                      setUnticking(repository);
                    }}
                  />
                  <span className="min-w-0 break-all">{repository.full_name}</span>{" "}
                  {repository.private && (
                    <span className="rounded border border-border/70 px-1.5 text-[11px] text-muted-foreground">
                      Private
                    </span>
                  )}
                </label>
                {status(repository) && (
                  <p id={`${statusId}-${repository.id}`} className="ps-6 text-xs text-muted-foreground">
                    {status(repository)}
                  </p>
                )}
              </li>
            ))}
          </ul>
        </fieldset>
      )}
      {wanted !== "" && shown.length === 0 && (
        <p role="status" className="text-xs text-muted-foreground">No repository matches.</p>
      )}
      {asks && (
        <p className="text-xs text-muted-foreground">
          Do you miss a repository?{" "}
          {classic
            ? "The organization may not allow classic tokens, or the token has to be authorized for its single sign-on first."
            : "The owner of the organization may have to approve the token first."}{" "}
          Then refresh the list.
        </p>
      )}
    </div>
  );
}

function RefreshButton({ name, onClick, onGoneWithFocus }: {
  name: string;
  onClick: () => void;
  onGoneWithFocus: () => void;
}) {
  const button = useRef<HTMLButtonElement>(null);

  // A layout effect is cleaned up while the button is still in the page and can tell whether it has the focus.
  // biome-ignore lint/correctness/useExhaustiveDependencies: only when the button goes away
  useLayoutEffect(() => {
    const element = button.current;
    return () => {
      if (document.activeElement === element) onGoneWithFocus();
    };
  }, []);

  return (
    <Button ref={button} type="button" size="xs" variant="outline" aria-label={`Refresh ${name}`} onClick={onClick}>
      Refresh
    </Button>
  );
}
