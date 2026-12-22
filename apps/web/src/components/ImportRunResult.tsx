import { useState, type MutableRefObject } from "react";
import { useWorkspace } from "../context/WorkspaceContext";
import type { Credentials, ImportRun } from "../lib/importRuns";
import { contentFailed, countOf, formatCount, outcomeOf, siteOf, stoppedSummary } from "../lib/importText";
import { useReportDownload } from "../lib/useReportDownload";
import { Button } from "./ui/Button";
import { ImportCredentialsForm } from "./ImportCredentialsForm";
import { ImportPhaseHeading } from "./ImportPhaseHeading";
import { JiraNumbers } from "./JiraNumbers";

function Facts({ run }: { run: ImportRun }) {
  const { comments, files, sprints } = run;
  const facts: string[] = [];
  if (comments.failed_issues > 0) {
    facts.push(
      comments.failed_issues === 1
        ? "1 issue could not get all its comments. See the import report for details."
        : `${formatCount(comments.failed_issues)} issues could not get all their comments. See the import report for details.`,
    );
  }
  if (files.failed > 0) {
    facts.push(`${countOf(files.failed, "file", "files")} in ${countOf(files.failed_issues, "issue", "issues")} could not be copied. See the import report for details.`);
  }
  if (files.left_out > 0) {
    facts.push(
      files.left_out === 1
        ? "1 file of a restricted comment was not copied."
        : `${formatCount(files.left_out)} files of restricted comments were not copied.`,
    );
  }
  if (files.removed > 0) {
    facts.push(
      files.removed === 1
        ? "1 file copied earlier was removed because it is now in a restricted comment."
        : `${formatCount(files.removed)} files copied earlier were removed because they are now in restricted comments.`,
    );
  }
  if (comments.restricted > 0) {
    facts.push(
      comments.restricted === 1
        ? "1 restricted comment was not copied."
        : `${formatCount(comments.restricted)} restricted comments were not copied.`,
    );
  }
  if (comments.removed > 0) {
    facts.push(
      comments.removed === 1
        ? "1 comment that Jira no longer returns was removed."
        : `${formatCount(comments.removed)} comments that Jira no longer returns were removed.`,
    );
  }
  if (sprints.imported > 0) facts.push(`${countOf(sprints.imported, "sprint", "sprints")} imported.`);
  if (sprints.state !== "done" && sprints.reason) facts.push(sprints.reason);
  if (run.number_collision_count > 0) {
    facts.push(
      run.number_collision_count === 1
        ? "1 issue got another number because its own was already in use."
        : `${formatCount(run.number_collision_count)} issues got another number because theirs were already in use.`,
    );
  }
  if (run.unknown_source_count > 0) {
    facts.push(
      run.unknown_source_count === 1
        ? "1 matched an existing issue with an unknown source. See the import report for details."
        : `${formatCount(run.unknown_source_count)} matched existing issues with an unknown source. See the import report for details.`,
    );
  }
  if (!run.content_copy) facts.push("Comments and attachments are not imported from Jira Server and Data Center.");
  if (facts.length === 0) return null;
  return (
    <ul className="list-disc space-y-1 ps-5 text-sm text-foreground">
      {facts.map(fact => <li key={fact}>{fact}</li>)}
    </ul>
  );
}

const Source = ({ run }: { run: ImportRun }) => {
  const site = siteOf(run);
  return site && <p className="text-sm text-muted-foreground">{`From ${run.source.project_key} on ${site}`}</p>;
};

type Report = ReturnType<typeof useReportDownload>;

const ReportButton = ({ report, disabled }: { report: Report; disabled?: boolean }) => (
  <Button type="button" size="sm" variant="outline" isLoading={report.downloading} disabled={disabled} onClick={() => void report.download()}>
    Download import report
  </Button>
);

const Problem = ({ text }: { text: string }) => (text ? <p role="alert" className="text-sm text-destructive">{text}</p> : null);

/** The end of a run: what happened to the issues, a way to retry what failed, and the report. */
export function ImportRunResult({
  run,
  workspaceId,
  email,
  onEmailChange,
  busy,
  problem,
  userCaused,
  onRetry,
  onAnother,
}: {
  run: ImportRun;
  workspaceId: string;
  email: string;
  onEmailChange: (email: string) => void;
  /** A retry is on its way. */
  busy: boolean;
  /** Why the retry did not work. */
  problem: string;
  userCaused: MutableRefObject<boolean>;
  onRetry: (credentials: Credentials) => void;
  onAnother: () => void;
}) {
  const [retrying, setRetrying] = useState(false);
  const { projects } = useWorkspace();
  // An archived or deleted project is not listed, and its numbers cannot be checked.
  const destination = projects.find(project => project.id === run.destination?.project_id);
  const report = useReportDownload(workspaceId, run);
  const { failed } = run.issues;
  const somethingFailed = failed > 0 || contentFailed(run);

  return (
    <div className="space-y-4 rounded-xl border border-border bg-secondary/20 p-4">
      <ImportPhaseHeading userCaused={userCaused}>Import finished</ImportPhaseHeading>
      <Source run={run} />
      <p className={failed > 0 ? "text-sm font-medium text-foreground" : "text-sm font-medium text-emerald-600 dark:text-emerald-400"}>
        {run.destination?.project_key ?? run.source.project_key}: {outcomeOf(run)}.
      </p>
      <Facts run={run} />
      <p className="text-sm text-muted-foreground">
        Issues that were created or changed in Jira after the reading began may come with the next import.
      </p>
      <div className="flex flex-wrap items-center gap-3">
        {somethingFailed && (
          <Button type="button" size="sm" aria-expanded={retrying} onClick={() => setRetrying(!retrying)}>
            Retry what failed
          </Button>
        )}
        <ReportButton report={report} disabled={busy} />
        <Button type="button" size="sm" variant="outline" onClick={onAnother}>
          Start another import
        </Button>
      </div>
      <Problem text={report.problem} />
      {somethingFailed && retrying && (
        <ImportCredentialsForm
          legend="Retry what failed"
          site={run.source.base_url}
          intro={
            <p className="text-sm text-muted-foreground">
              This page has no token any more. Enter it again to read from Jira what failed.
            </p>
          }
          email={email}
          onEmailChange={onEmailChange}
          submitLabel="Retry"
          busy={busy}
          disabled={report.downloading}
          onSubmit={onRetry}
        />
      )}
      <Problem text={problem} />
      {destination && <JiraNumbers key={destination.id} workspaceId={workspaceId} projectId={destination.id} paused={false} />}
    </div>
  );
}

/** The run was stopped for good, here or by someone else. */
export function ImportRunCancelled({
  run,
  workspaceId,
  userCaused,
  onAnother,
}: {
  run: ImportRun;
  workspaceId: string;
  userCaused: MutableRefObject<boolean>;
  onAnother: () => void;
}) {
  const report = useReportDownload(workspaceId, run);
  return (
    <div className="space-y-4 rounded-xl border border-border bg-secondary/20 p-4">
      <ImportPhaseHeading userCaused={userCaused}>Import stopped</ImportPhaseHeading>
      <Source run={run} />
      <p className="text-sm font-medium text-foreground">{stoppedSummary(run)}</p>
      <p className="text-sm text-muted-foreground">This import cannot be continued.</p>
      <div className="flex flex-wrap items-center gap-3">
        <ReportButton report={report} />
        <Button type="button" size="sm" variant="outline" onClick={onAnother}>Start another import</Button>
      </div>
      <Problem text={report.problem} />
    </div>
  );
}
