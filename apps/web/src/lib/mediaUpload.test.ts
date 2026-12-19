import { afterEach, describe, expect, it, vi } from "vitest";
import { attachmentFileName, createIssueMediaUploader, mediaFiles } from "./mediaUpload";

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

  it("uploads to the issue's attachments under a useful name and returns an inline URL", async () => {
    const fetchMock = vi.spyOn(globalThis, "fetch").mockResolvedValue(
      new Response(JSON.stringify({ id: "att-1" }), { status: 201, headers: { "Content-Type": "application/json" } }),
    );
    const uploaded = vi.fn();
    const upload = createIssueMediaUploader("issue-1", uploaded);

    const url = await upload(new File(["x"], "image.png", { type: "image/png" }));

    expect(url).toBe("/api/v1/issues/issue-1/attachments/att-1?inline=true");
    const [endpoint, init] = fetchMock.mock.calls[0];
    expect(endpoint).toBe("/api/v1/issues/issue-1/attachments");
    expect((((init as RequestInit).body as FormData).get("file") as File).name).toMatch(/^screenshot-\d{8}-\d{6}\.png$/);
    expect(uploaded).toHaveBeenCalledOnce();
  });

  it("does not report an upload that fails", async () => {
    vi.spyOn(globalThis, "fetch");
    const uploaded = vi.fn();
    const upload = createIssueMediaUploader("issue-1", uploaded);
    await expect(upload(new File([], "empty.png", { type: "image/png" }))).rejects.toThrow(/nonempty/);
    expect(uploaded).not.toHaveBeenCalled();
  });
});
