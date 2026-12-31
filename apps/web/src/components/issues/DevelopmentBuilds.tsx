import type { DevelopmentBuild, MissingBuilds } from "../../lib/api/development";
import { cn, formatRelativeTime } from "../../lib/utils";
import {
  cell,
  Disclosure,
  Filtered,
  isGitHubAddress,
  linkStyle,
  RepositoryCell,
  Row,
  repositoryKey,
  results,
  type Shared,
  Table,
} from "./developmentTable";

const missingTexts: Record<MissingBuilds["reason"], (repository: string) => string> = {
  permission: repository => `Builds of ${repository} need read access to Actions.`,
  loading: repository => `Builds of ${repository} are still loading.`,
  failed: repository => `Builds of ${repository} could not be read.`,
  not_asked: repository => `Tick 'Workflow runs' in the webhook of ${repository} to see its builds.`,
};

/** "1 h 5 min", "3 min 20 s" or "45 s"; "-" when a time is missing or the end lies before the start. */
function span(from: string | null, to: string | null) {
  const seconds = Math.floor((Date.parse(to ?? "") - Date.parse(from ?? "")) / 1000);
  if (!(seconds >= 0)) return "-";
  const hours = Math.floor(seconds / 3600);
  const minutes = Math.floor(seconds / 60) % 60;
  const [large, small] = hours
    ? [`${hours} h`, minutes && `${minutes} min`]
    : minutes ? [`${minutes} min`, seconds % 60 && `${seconds % 60} s`] : [`${seconds} s`, 0];
  return small ? `${large} ${small}` : large;
}

function Duration({ build: { state, started_at, finished_at } }: { build: DevelopmentBuild }) {
  if (state === "running") {
    return started_at ? <>started <time dateTime={started_at}>{formatRelativeTime(started_at)}</time></> : "-";
  }
  // A build that waits has not run yet, whatever times it carries.
  return state === "queued" || state === "action_required" ? "-" : span(started_at, finished_at);
}

const startedBy: Record<string, string> = {
  push: "on push",
  pull_request: "on pull request",
  pull_request_target: "on pull request",
  workflow_dispatch: "by hand",
  schedule: "on a schedule",
};

/** What two builds must share to look alike in the list: their repository, workflow, item and side of the merge. */
const look = (build: DevelopmentBuild) => JSON.stringify([
  repositoryKey(build), build.workflow, build.pull_request ?? build.branch, build.pull_request === null, build.after_merge,
]);

/** The builds that look like another one, and so also say what started them. */
function lookingAlike(builds: DevelopmentBuild[]) {
  const first = new Map<string, DevelopmentBuild>();
  const alike = new Set<DevelopmentBuild>();
  for (const build of builds) {
    const other = first.get(look(build));
    if (other) alike.add(other).add(build);
    else first.set(look(build), build);
  }
  return alike;
}

function BuildTable({ builds, alike, shared }: {
  builds: DevelopmentBuild[];
  alike: Set<DevelopmentBuild>;
  shared: Shared;
}) {
  return (
    <Table actions={false}
      columns={[["Repository", "w-[24%]"], ["Build", ""], ["Result", "lg:w-36"], ["Duration", "w-[12%]"], ["Updated", "w-[13%]"]]}>
      {builds.map(build => {
        const item = build.pull_request !== null ? `pull request #${build.pull_request}`
          : build.branch !== null ? `branch ${build.branch}` : null;
        const started = alike.has(build) && (startedBy[build.event] ?? build.event.split("_").join(" "));
        const of = [item, build.after_merge && "after merge", started].filter(Boolean).join(", ");
        const updated = build.finished_at ?? build.started_at;
        const result = results[build.state];
        return (
          <Row key={`${repositoryKey(build)}:${build.id}`} shared={shared}>
            <RepositoryCell item={build} shared={shared} />
            <td className={cell}>
              {build.source === "github" && isGitHubAddress(build.url) ? (
                <a className={linkStyle} title={build.workflow} href={build.url} target="_blank" rel="noopener noreferrer">
                  {build.workflow}
                </a>
              ) : <span className="block truncate" title={build.workflow}>{build.workflow}</span>}
              <span className="block truncate text-xs text-muted-foreground" title={of || undefined}>
                <span className="font-mono">#{build.number}</span>{of && `, ${of}`}
              </span>
            </td>
            <td className={cn(cell, "text-xs")}>
              <span className={cn("whitespace-nowrap rounded-full px-2 text-[11px] font-semibold uppercase", result.style)}>{result.word}</span>
            </td>
            <td className={cn(cell, "text-xs text-muted-foreground")}>
              <span className="lg:hidden">Duration </span>
              <Duration build={build} />
            </td>
            <td className={cn(cell, "text-xs text-muted-foreground")}>
              <span className="lg:hidden">Updated </span>
              {updated ? <time dateTime={updated}>{formatRelativeTime(updated)}</time> : "-"}
            </td>
          </Row>
        );
      })}
    </Table>
  );
}

/** Failed and running builds first; else in the order sent, which is newest first. */
const urgency = (build: DevelopmentBuild) => (build.state === "failure" || build.state === "running" ? 0 : 1);

export function DevelopmentBuilds({ builds, missing = [], shared }: {
  builds: DevelopmentBuild[];
  missing?: MissingBuilds[];
  shared: Shared;
}) {
  const alike = lookingAlike(builds);
  return (
    <>
      {missing.map(({ repository, reason }) => (
        <p key={`${repository}:${reason}`} className="text-xs text-muted-foreground">{missingTexts[reason](repository)}</p>
      ))}
      <Filtered items={builds} empty="No builds for this issue.">
        {shown => {
          const ran = shown.filter(build => build.state !== "skipped").sort((a, b) => urgency(a) - urgency(b));
          const skipped = shown.filter(build => build.state === "skipped");
          return (
            <>
              {ran.length > 0 && <BuildTable builds={ran} alike={alike} shared={shared} />}
              {skipped.length > 0 && (
                <Disclosure label={`Skipped (${skipped.length})`}>
                  <BuildTable builds={skipped} alike={alike} shared={shared} />
                </Disclosure>
              )}
            </>
          );
        }}
      </Filtered>
    </>
  );
}
