import { afterEach, describe, expect, it, vi } from "vitest";
import { attachmentUrl, uploadAttachment } from "./attachments";

describe("attachments", () => {
  afterEach(() => vi.restoreAllMocks());

  it("links to a download or an inline view", () => {
    expect(attachmentUrl("issue-1", "att-1")).toBe("/api/v1/issues/issue-1/attachments/att-1");
    expect(attachmentUrl("issue-1", "att-1", true)).toBe("/api/v1/issues/issue-1/attachments/att-1?inline=true");
  });

  it("posts the file to the issue and returns the attachment", async () => {
    const fetchMock = vi.spyOn(globalThis, "fetch").mockImplementation(async () =>
      new Response(JSON.stringify({ id: "att-1" }), { status: 201, headers: { "Content-Type": "application/json" } }));
    const file = new File(["x"], "plan.pdf", { type: "application/pdf" });

    expect((await uploadAttachment("issue-1", file)).id).toBe("att-1");
    await uploadAttachment("issue-1", file, "renamed.pdf");

    const names = fetchMock.mock.calls.map(([endpoint, init]) => {
      expect(endpoint).toBe("/api/v1/issues/issue-1/attachments");
      expect(init?.method).toBe("POST");
      return (((init as RequestInit).body as FormData).get("file") as File).name;
    });
    expect(names).toEqual(["plan.pdf", "renamed.pdf"]);
  });

  it("rejects an empty file without uploading", async () => {
    const fetchMock = vi.spyOn(globalThis, "fetch");
    await expect(uploadAttachment("issue-1", new File([], "empty.pdf"))).rejects.toThrow(/nonempty/);
    expect(fetchMock).not.toHaveBeenCalled();
  });
});
