import { afterEach, describe, expect, it, vi } from "vitest";
import { attachmentFileName, createIssueMediaUploader, issueAttachmentUrl, mediaFiles } from "./mediaUpload";

describe("mediaUpload", () => {
  afterEach(() => vi.restoreAllMocks());

  it("keeps only images and videos from pasted or dropped files", () => {
    const png = new File(["x"], "shot.png", { type: "image/png" });
    const mp4 = new File(["x"], "clip.mp4", { type: "video/mp4" });
    const pdf = new File(["x"], "spec.pdf", { type: "application/pdf" });
    expect(mediaFiles([png, pdf, mp4])).toEqual([png, mp4]);
    expect(mediaFiles(null)).toEqual([]);
  });

  it("names clipboard screenshots after the moment they were pasted", () => {
    const now = new Date(2026, 11, 17, 9, 5, 7);
    expect(attachmentFileName(new File(["x"], "image.png", { type: "image/png" }), now)).toBe("screenshot-20261217-090507.png");
    expect(attachmentFileName(new File(["x"], "", { type: "video/mp4" }), now)).toBe("video-20261217-090507.mp4");
    expect(attachmentFileName(new File(["x"], "design.png", { type: "image/png" }), now)).toBe("design.png");
  });

  it("uploads to the issue's attachments and returns an inline URL", async () => {
    const fetchMock = vi.spyOn(globalThis, "fetch").mockResolvedValue(
      new Response(JSON.stringify({ id: "att-1", filename: "shot.png", size: 1, content_type: "image/png" }), {
        status: 201,
        headers: { "Content-Type": "application/json" },
      }),
    );
    const uploaded = vi.fn();
    const upload = createIssueMediaUploader("issue-1", uploaded);

    const url = await upload(new File(["x"], "shot.png", { type: "image/png" }));

    expect(url).toBe(issueAttachmentUrl("issue-1", "att-1"));
    expect(url).toBe("/api/v1/issues/issue-1/attachments/att-1?inline=true");
    const [endpoint, init] = fetchMock.mock.calls[0];
    expect(endpoint).toBe("/api/v1/issues/issue-1/attachments");
    expect(init?.method).toBe("POST");
    expect((init as RequestInit).body).toBeInstanceOf(FormData);
    expect(((init as RequestInit).body as FormData).get("file")).toBeInstanceOf(File);
    expect(uploaded).toHaveBeenCalledOnce();
  });

  it("rejects empty files without uploading", async () => {
    const fetchMock = vi.spyOn(globalThis, "fetch");
    const upload = createIssueMediaUploader("issue-1");
    await expect(upload(new File([], "empty.png", { type: "image/png" }))).rejects.toThrow(/nonempty/);
    expect(fetchMock).not.toHaveBeenCalled();
  });
});
