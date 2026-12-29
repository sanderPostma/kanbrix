import { afterEach, expect, it, vi } from "vitest";
import { developmentApi } from "./development";

afterEach(() => vi.unstubAllGlobals());

it("reads an issue's development and sends and takes back corrections", async () => {
  const fetch = vi.fn().mockResolvedValue(new Response(null, { status: 204 }));
  vi.stubGlobal("fetch", fetch);
  const correction = { source: "github" as const, repository_ref: "123", kind: "branch" as const, item: "feature/KEY-12" };

  await developmentApi.get("issue-1");
  await developmentApi.remove("issue-1", correction);
  await developmentApi.restore("issue-1", correction);

  expect(fetch.mock.calls.map(([url, options]) => [url, options.method ?? "GET", options.body])).toEqual([
    ["/api/v1/issues/issue-1/development", "GET", undefined],
    ["/api/v1/issues/issue-1/development/corrections", "PUT", JSON.stringify(correction)],
    ["/api/v1/issues/issue-1/development/corrections", "DELETE", JSON.stringify(correction)],
  ]);
});
