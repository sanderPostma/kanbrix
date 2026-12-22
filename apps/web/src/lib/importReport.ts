import { REPORT_PAGE_SIZE, getReportPage, getRun, hasEnded, type ImportRun, type ReportSection } from "./importRuns";
import { PlainError, askAgain } from "./importWaits";

const indent = (text: string, by: string) => text.replace(/^/gm, by);

/** The sections of the file, in the order of the file the page offers after a single import. */
const REPORT_SECTIONS: ReportSection[] = [
  "outcomes",
  "number_collisions",
  "content_failures",
  "restricted_comments",
  "restricted_files",
  "removed_files",
  "removed_comments",
  "empty_comments",
];

type Row = Record<string, unknown>;

/** A row as the report of a single import writes it, where the server's row of a run differs. */
function asInSingleImport(section: ReportSection, row: Row, projectKey: string): Row {
  if (section === "number_collisions") {
    return { source_key: String(row.external_id).trim(), issue_key: `${projectKey}-${row.assigned_number}`, ...row };
  }
  return row;
}

/** What the report is about: when it changes while the pages are read, they do not belong together. */
const stateOf = (run: ImportRun) =>
  JSON.stringify([run.status, run.issues, run.comments, run.files, run.sprints, run.number_collision_count, run.unknown_source_count]);

/**
 * The report of a run that has ended as the JSON file the page offers after a single import (same
 * names, same layout), read in pages of 1,000 rows. Each page is written to a part of the Blob at
 * once, so the whole report never exists as one object or one string. A request that fails is made
 * again like a step. Rejects when the run changed meanwhile: then the pages are of two states.
 */
export async function downloadReport(workspaceId: string, runId: string, signal = new AbortController().signal): Promise<Blob> {
  const read = () => askAgain(() => getRun(workspaceId, runId, signal), signal);
  const run = await read();
  if (!hasEnded(run)) {
    throw new PlainError("This import is at work again, so its report is not complete. Download it when the import has ended.");
  }
  const { sprints } = run;
  const sprintsConcern = !sprints.known || sprints.active + sprints.planned + sprints.completed + sprints.empty_issues > 0;
  const excluded = [
    ...(run.content_copy ? (run.options?.import_attachments === false ? ["attachments"] : []) : ["attachments", "comments"]),
    ...(sprintsConcern && run.options?.import_sprints === false ? ["sprints"] : []),
  ];
  const top = (name: string, value: unknown) => `  ${JSON.stringify(name)}: ${JSON.stringify(value, null, 2).replace(/\n/g, "\n  ")}`;
  const projectKey = run.destination?.project_key ?? run.source.project_key;
  const parts: BlobPart[] = [
    `{\n${[
      top("project", projectKey),
      top("source", run.provider),
      top("created", run.issues.created),
      top("updated", run.issues.updated),
      top("skipped", run.issues.skipped),
      top("sprints", sprints.imported),
      top("sprints_state", sprints.state),
      top("sprints_reason", sprints.reason),
      top("sprints_unknown_issues", sprints.unknown_issues),
      top("excluded_fields", excluded),
    ].join(",\n")}`,
  ];
  for (const section of REPORT_SECTIONS) {
    parts.push(`,\n  ${JSON.stringify(section)}: `);
    let after: string | undefined;
    let written = false;
    do {
      const paging = { after, limit: REPORT_PAGE_SIZE };
      const page = await askAgain(() => getReportPage(workspaceId, runId, section, paging, signal), signal);
      if (page.rows.length > 0) {
        const chunk = page.rows.map(row => indent(JSON.stringify(asInSingleImport(section, row, projectKey), null, 2), "    ")).join(",\n");
        parts.push(new Blob([`${written ? ",\n" : "[\n"}${chunk}`]));
        written = true;
      }
      after = page.next ?? undefined;
    } while (after !== undefined);
    parts.push(written ? "\n  ]" : "[]");
  }
  if (stateOf(await read()) !== stateOf(run)) {
    throw new PlainError("The import changed while the report was downloaded. Download it again.");
  }
  parts.push("\n}");
  return new Blob(parts, { type: "application/json" });
}
