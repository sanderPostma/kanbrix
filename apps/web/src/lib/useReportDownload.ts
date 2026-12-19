import { useEffect, useRef, useState } from "react";
import { downloadReport } from "./importReport";
import type { ImportRun } from "./importRuns";
import { isAbort, reasonOf } from "./importWaits";

/** Downloads the report of a run as a file, for as long as its screen is shown. */
export function useReportDownload(workspaceId: string, run: ImportRun) {
  const [downloading, setDownloading] = useState(false);
  const [problem, setProblem] = useState("");
  const request = useRef<AbortController | null>(null);
  useEffect(
    () => () => {
      request.current?.abort();
      request.current = null;
    },
    [],
  );

  async function download() {
    if (request.current) return;
    const controller = new AbortController();
    request.current = controller;
    setDownloading(true);
    setProblem("");
    try {
      const blob = await downloadReport(workspaceId, run.id, controller.signal);
      if (controller.signal.aborted) return;
      const url = URL.createObjectURL(blob);
      const anchor = document.createElement("a");
      anchor.href = url;
      anchor.download = `${run.destination?.project_key ?? run.source.project_key}-import-report.json`;
      anchor.click();
      setTimeout(() => URL.revokeObjectURL(url), 1000);
    } catch (error) {
      if (!isAbort(error)) setProblem(reasonOf(error));
    } finally {
      if (request.current === controller) {
        request.current = null;
        setDownloading(false);
      }
    }
  }

  return { download, downloading, problem };
}
