// A whole Jira project on the fake server of the import routes: a run that is listed, read, reviewed,
// started and imported by the steps that the page makes. Tests of the page use it, and change single
// answers with `server.on(...)` where they need something to go wrong.
import { WS, fail, makeRun, ok, step, type FakeServer } from "./importRunsFake";
import type { ImportRun, PeoplePage, StartBody } from "./importRuns";

export const WORKFLOW_ROUTE = "api/v1/projects/p-1/workflow";
export const renumberRoute = (project: string) => `api/v1/workspaces/${WS}/projects/${project}/renumber`;

export type Column = { id: string; name: string };

export type SimulationOptions = {
  /** Issues in the project. */
  total?: number;
  /** Issues one step reads or imports. */
  batch?: number;
  statuses?: string[];
  /** Issues that fail when the import runs. */
  failing?: number;
  /** Jira Server and Data Center runs do not copy comments or files. */
  contentCopy?: boolean;
  attachments?: { count: number; bytes: number };
  sprints?: Partial<ImportRun["sprints"]>;
  people?: PeoplePage;
  /** Answers to `start` with 202 this many times first. */
  preparing?: number;
};

export type Simulation = {
  server: FakeServer;
  columns: Column[];
  revision: number;
  /** The bodies of the calls to start, in order. */
  started: StartBody[];
  /** The bodies of the calls to mapping, in order. */
  mapped: Record<string, string>[];
  /** Everything the fake server was asked, as one string, for a search of the secrets. */
  everything: () => string;
};

/** A run that is ready, as the review shows it. */
export function readyRun(over: Partial<ImportRun> = {}, total = 250): ImportRun {
  return makeRun({
    status: "ready",
    total,
    scanned: total,
    issues: { pending: total, created: 0, updated: 0, skipped: 0, failed: 0 },
    statuses: [{ name: "Open", count: total }],
    sample: [{ external_id: "KEY-1", title: "Migrate auth tokens", issue_type: "task", status: "Open" }],
    destination: null,
    options: null,
    ...over,
  });
}

export function simulate(server: FakeServer, o: SimulationOptions = {}): Simulation {
  const total = o.total ?? 250;
  const batch = o.batch ?? 100;
  const statuses = o.statuses ?? ["Open"];
  const sim: Simulation = {
    server,
    columns: [
      { id: "column-1", name: "Open" },
      { id: "column-2", name: "Done" },
    ],
    revision: 1,
    started: [],
    mapped: [],
    everything: () => JSON.stringify(server.seen.map(call => [call.route, call.method, call.query.toString(), call.body])),
  };
  let preparing = o.preparing ?? 0;
  const counts = () => statuses.map((name, index) => ({ name, count: Math.floor(total / statuses.length) + (index === 0 ? total % statuses.length : 0) }));

  server.on("create", () => {
    server.run = makeRun({
      status: "listing",
      content_copy: o.contentCopy ?? true,
      total,
      total_is_estimate: true,
      scanned: 0,
      issues: { pending: 0, created: 0, updated: 0, skipped: 0, failed: 0 },
      statuses: [],
      sample: [],
      destination: null,
      options: null,
      attachments: o.attachments ?? { count: 0, bytes: 0 },
      sprints: { known: true, active: 0, planned: 0, completed: 0, unknown_issues: 0, empty_issues: 0, state: "none", reason: null, imported: 0, ...o.sprints },
    });
    return ok(server.run, 201);
  });
  server.on("list", () => ok({ runs: [] }));
  server.on("step", () => {
    const run = server.run;
    switch (run.status) {
      case "listing":
        server.run = { ...run, status: "scanning", total_is_estimate: false, issues: { ...run.issues, pending: total } };
        return step({ status: "scanning", phase: "listing", units: 1 });
      case "scanning": {
        const scanned = Math.min(total, run.scanned + batch);
        const done = scanned === total;
        server.run = {
          ...run,
          scanned,
          status: done ? "ready" : "scanning",
          statuses: done ? counts() : [],
          sample: done ? [{ external_id: "KEY-1", title: "Migrate auth tokens", issue_type: "task", status: statuses[0] }] : [],
        };
        return step({ status: server.run.status, phase: "scanning", units: 1 });
      }
      case "importing": {
        const doing = Math.min(batch, run.issues.pending);
        const failing = Math.min(o.failing ?? 0, run.issues.failed + doing);
        const pending = run.issues.pending - doing;
        const failed = pending === 0 ? failing : run.issues.failed;
        const created = run.issues.created + doing - (failed - run.issues.failed);
        const done = pending === 0;
        server.run = {
          ...run,
          status: done ? "finished" : "importing",
          issues: { ...run.issues, pending, created, failed },
          sprints: done && run.sprints.state === "pending" ? { ...run.sprints, state: "done", imported: run.sprints.active + run.sprints.planned + run.sprints.completed } : run.sprints,
        };
        return step({ status: server.run.status, phase: "issues", units: 1 });
      }
      default:
        return step({ status: run.status, phase: null, units: 0 });
    }
  });
  server.on("start", call => {
    const body = call.body as StartBody;
    sim.started.push(body);
    if (preparing > 0) {
      preparing -= 1;
      return ok({ status: "preparing" }, 202);
    }
    if (body.status_mapping.workflow_revision !== sim.revision) {
      return fail(409, "CONFLICT", "The workflow of the destination changed. Load it again and check the mapping.");
    }
    server.run = {
      ...server.run,
      status: "importing",
      started_by_name: "Jane Doe",
      destination: { project_id: body.target_project_id, project_key: "KEY" },
      options: {
        keep_source_ids: body.keep_source_ids ?? true,
        import_attachments: body.import_attachments ?? true,
        import_sprints: body.import_sprints ?? true,
      },
      sprints: server.run.sprints.active + server.run.sprints.planned + server.run.sprints.completed > 0 && body.import_sprints !== false
        ? { ...server.run.sprints, state: "pending" }
        : server.run.sprints,
    };
    return ok(server.run);
  });
  server.on("mapping", call => {
    sim.mapped.push((call.body as { status_ids: Record<string, string> }).status_ids);
    return ok(server.run);
  });
  server.on("cancel", () => {
    server.run = { ...server.run, status: "cancelled", finished_at: new Date().toISOString() };
    return ok(server.run);
  });
  server.on("retry", () => {
    if (server.run.status !== "finished") return fail(409, "CONFLICT", "Only a finished import can be retried.");
    server.run = {
      ...server.run,
      status: "ready",
      finished_at: null,
      issues: { ...server.run.issues, pending: server.run.issues.failed, failed: 0 },
    };
    return ok(server.run);
  });
  // Every issue has its Jira number.
  for (const project of ["p-1", "p-2"]) {
    server.on(renumberRoute(project), () => ok({ project_key: "KEY", plan_id: "plan-1", moves: [], conflicts: [] }));
  }
  server.on("people", () => ok(o.people ?? { unmatched_count: 0, by_name_count: 0, people: [], next: null }));
  server.on("report", () => ok({ rows: [], next: null }));
  server.on(WORKFLOW_ROUTE, () => ok({ revision: sim.revision, columns: sim.columns }));
  return sim;
}
