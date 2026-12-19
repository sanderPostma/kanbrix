import { useInfiniteQuery } from "@tanstack/react-query";
import { listPeople } from "../lib/importRuns";
import { reasonOf } from "../lib/importWaits";
import { ImportPeopleWarning } from "./ImportPeopleWarning";

const PEOPLE_PAGE = 200;

/**
 * The people that Kanbrix could not match, from the counts of the server, a page at a time. The check
 * says that it is running, that it failed, or what it found; the import can start in each case.
 */
export function ImportRunPeople({
  workspaceId,
  runId,
  again,
}: {
  workspaceId: string;
  runId: string;
  /** After a retry the server knows only the people of the issues that were read again. */
  again: boolean;
}) {
  const people = useInfiniteQuery({
    queryKey: ["import-run-people", workspaceId, runId],
    queryFn: ({ pageParam, signal }) => listPeople(workspaceId, runId, { after: pageParam, limit: PEOPLE_PAGE }, signal),
    initialPageParam: undefined as string | undefined,
    getNextPageParam: last => last.next ?? undefined,
    retry: false,
    // The people are those of this review: nothing of them is kept when it is left.
    gcTime: 0,
  });
  const pages = people.data?.pages ?? [];
  const last = pages[pages.length - 1];
  const failure = people.isError && !people.isFetching && (
    <p role="alert" className="max-w-prose text-sm text-destructive">
      {last ? "More people could not be loaded." : "The people could not be checked."} {reasonOf(people.error)}
      {!last && " You can start the import without this check."}{" "}
      <button
        type="button"
        className="underline"
        onClick={() => void (people.isFetchNextPageError ? people.fetchNextPage() : people.refetch())}
      >
        Try again
      </button>
    </p>
  );
  if (!last) {
    return (
      failure || <p role="status" className="text-sm text-muted-foreground">Checking which people from Jira are members of this workspace…</p>
    );
  }
  if (last.unmatched_count + last.by_name_count === 0) {
    return (
      failure || (
        <p className="text-sm text-muted-foreground">
          {again
            ? "Among the people of the issues that were read again, everybody is matched by email."
            : "Everybody the reading found is matched to a workspace member by email."}
        </p>
      )
    );
  }
  return (
    <div className="space-y-2">
      <ImportPeopleWarning
        people={pages.flatMap(page => page.people)}
        unmatchedCount={last.unmatched_count}
        byNameCount={last.by_name_count}
        hasMore={people.hasNextPage}
        loadingMore={people.isFetchingNextPage}
        onLoadMore={() => void people.fetchNextPage()}
        onCheckAgain={() => void people.refetch()}
      />
      {failure}
    </div>
  );
}
