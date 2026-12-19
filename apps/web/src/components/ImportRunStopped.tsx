import { useState, type MutableRefObject } from "react";
import type { Credentials, ImportRun } from "../lib/importRuns";
import { stoppedSummary } from "../lib/importText";
import type { Stopped } from "../lib/useImportSession";
import { Button } from "./ui/Button";
import { ImportColumnRepair } from "./ImportColumnRepair";
import { ImportCredentialsForm } from "./ImportCredentialsForm";
import { ImportPhaseHeading } from "./ImportPhaseHeading";
import { ImportStopDialog } from "./ImportStopDialog";

/** The work stopped by itself: what is and is not imported, why, and the way on. */
export function ImportRunStopped({
  run,
  stopped,
  workspaceId,
  email,
  onEmailChange,
  busy,
  hasToken,
  userCaused,
  onGoOn,
  onRepair,
  problem,
  onRefresh,
  onStop,
  onBack,
}: {
  run: ImportRun;
  stopped: Stopped;
  workspaceId: string;
  email: string;
  onEmailChange: (email: string) => void;
  busy: boolean;
  hasToken: boolean;
  userCaused: MutableRefObject<boolean>;
  onGoOn: (credentials?: Credentials) => void;
  onRepair: (statuses: Record<string, string>) => Promise<boolean | undefined>;
  problem: string;
  onRefresh: () => Promise<void>;
  onStop: () => Promise<void>;
  onBack: () => void;
}) {
  const [asking, setAsking] = useState(false);
  const columnMissing = stopped.kind === "conflict" && stopped.code === "IMPORT_COLUMN_MISSING";
  let way: React.ReactNode;
  if (stopped.kind === "forbidden") {
    way = (
      <div className="space-y-3">
        <p className="text-sm text-foreground">{stopped.message}</p>
        <Button type="button" size="sm" variant="outline" onClick={onBack}>Back to the start</Button>
      </div>
    );
  } else if (stopped.kind === "credentials" || !hasToken) {
    way = (
      <ImportCredentialsForm
        legend="Enter a new token"
        site={run.source.base_url}
        intro={
          <p className="text-sm text-foreground">
            {stopped.kind === "credentials"
              ? "Jira no longer accepts the token. Enter a new one to continue."
              : "Enter your token to continue."}
          </p>
        }
        email={email}
        onEmailChange={onEmailChange}
        submitLabel="Continue"
        busy={busy}
        focusToken={stopped.kind === "credentials"}
        onSubmit={onGoOn}
      />
    );
  } else if (columnMissing) {
    way = (
      <ImportColumnRepair
        run={run}
        workspaceId={workspaceId}
        message={stopped.message}
        busy={busy}
        onRepair={onRepair}
        problem={problem}
        onGoOn={() => onGoOn()}
      />
    );
  } else {
    way = (
      <div className="space-y-3">
        <p className="text-sm text-foreground">{stopped.message}</p>
        {stopped.kind === "unavailable" && (
          <p className="text-sm text-muted-foreground">Check the connection and that Jira is up, then continue.</p>
        )}
        <Button type="button" size="sm" onClick={() => onGoOn()}>Continue</Button>
      </div>
    );
  }

  return (
    <div className="space-y-4 rounded-xl border border-border bg-secondary/20 p-4">
      <ImportPhaseHeading userCaused={userCaused}>Import stopped</ImportPhaseHeading>
      <p className="text-sm font-medium text-foreground">{stoppedSummary(run)}</p>
      {way}
      {stopped.kind !== "forbidden" && (
        <div>
          <Button type="button" size="sm" variant="outline" onClick={() => setAsking(true)}>Stop import</Button>
        </div>
      )}
      {asking && <ImportStopDialog run={run} onRefresh={onRefresh} onStop={onStop} onClose={() => setAsking(false)} />}
    </div>
  );
}
