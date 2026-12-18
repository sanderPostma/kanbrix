// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { CompactRichEditor } from "./MarkdownEditor";
import { MediaUploadContext, type MediaUploader } from "../lib/mediaUpload";

afterEach(cleanup);

function paste(target: HTMLElement, files: File[]) {
  const event = new Event("paste", { bubbles: true, cancelable: true });
  Object.defineProperty(event, "clipboardData", {
    value: { files, types: ["Files"], items: [], getData: () => "" },
  });
  fireEvent(target, event);
}

async function renderEditor(uploader: MediaUploader | null) {
  const onChange = vi.fn();
  render(
    <MediaUploadContext.Provider value={uploader}>
      <CompactRichEditor label="Write a comment" initialContent="" placeholder="Write…" onChange={onChange} />
    </MediaUploadContext.Provider>,
  );
  const textbox = await screen.findByRole("textbox", { name: "Write a comment" }, { timeout: 10_000 });
  return { textbox, onChange };
}

const screenshot = () => new File([new Uint8Array([137, 80, 78, 71])], "image.png", { type: "image/png" });

describe("RichText pasted media", () => {
  it("uploads a pasted screenshot as an attachment and links it", async () => {
    const uploader = vi.fn<MediaUploader>().mockResolvedValue("/api/v1/issues/i1/attachments/a1?inline=true");
    const { textbox, onChange } = await renderEditor(uploader);

    paste(textbox, [screenshot()]);

    await waitFor(() => expect(onChange).toHaveBeenLastCalledWith(
      expect.stringContaining('src="/api/v1/issues/i1/attachments/a1?inline=true"'),
    ));
    expect(uploader).toHaveBeenCalledOnce();
    expect(onChange.mock.lastCall?.[0]).not.toContain("data:image");
  });

  it("uploads a pasted video and inserts a video player", async () => {
    const uploader = vi.fn<MediaUploader>().mockResolvedValue("/api/v1/issues/i1/attachments/v1?inline=true");
    const { textbox, onChange } = await renderEditor(uploader);

    paste(textbox, [new File([new Uint8Array([0, 0, 0, 24])], "clip.mp4", { type: "video/mp4" })]);

    await waitFor(() => expect(onChange).toHaveBeenLastCalledWith(
      expect.stringMatching(/<video[^>]+src="\/api\/v1\/issues\/i1\/attachments\/v1\?inline=true"/),
    ));
  });

  it("shows the upload error and inserts nothing when the upload fails", async () => {
    const uploader = vi.fn<MediaUploader>().mockRejectedValue(new Error("Edit access required"));
    const { textbox, onChange } = await renderEditor(uploader);

    paste(textbox, [screenshot()]);

    expect(await screen.findByRole("alert")).toHaveTextContent("Edit access required");
    expect(onChange).not.toHaveBeenCalled();
  });

  it("leaves non-media files to the default paste handling", async () => {
    const uploader = vi.fn<MediaUploader>();
    const { textbox } = await renderEditor(uploader);

    paste(textbox, [new File(["%PDF"], "spec.pdf", { type: "application/pdf" })]);

    expect(uploader).not.toHaveBeenCalled();
  });

  it("inlines pasted media where no issue is available", async () => {
    const { textbox, onChange } = await renderEditor(null);

    paste(textbox, [screenshot()]);

    await waitFor(() => expect(onChange).toHaveBeenLastCalledWith(expect.stringContaining('src="data:image/png;base64,')));
  });
});
