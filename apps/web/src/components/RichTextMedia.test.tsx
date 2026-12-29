// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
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

function heldUploads() {
  const held: Array<{ resolve: (url: string) => void; reject: (error: Error) => void }> = [];
  const uploader = vi.fn<MediaUploader>(() => new Promise<string>((resolve, reject) => {
    held.push({ resolve, reject });
  }));
  return { held, uploader };
}

/** Records the pending reports and the text changes of one editor in the order they arrive. */
async function renderTracked(uploader: MediaUploader) {
  const events: string[] = [];
  const view = render(
    <MediaUploadContext.Provider value={uploader}>
      <CompactRichEditor label="Write a comment" initialContent="" placeholder="Write…"
        onChange={html => events.push(html)}
        onPendingChange={pending => events.push(`pending:${pending}`)} />
    </MediaUploadContext.Provider>,
  );
  const textbox = await screen.findByRole("textbox", { name: "Write a comment" }, { timeout: 10_000 });
  return { textbox, events, unmount: view.unmount };
}

const link = (id: string) => `/api/v1/issues/i1/attachments/${id}?inline=true`;

describe("RichText pending uploads", () => {
  it("reports pending at once and settles only after the link reached the text", async () => {
    const { held, uploader } = heldUploads();
    const { textbox, events } = await renderTracked(uploader);

    paste(textbox, [screenshot()]);
    expect(events).toEqual(["pending:true"]);

    held[0].resolve(link("a1"));
    await waitFor(() => expect(events[events.length - 1]).toBe("pending:false"));
    expect(events).toEqual(["pending:true", expect.stringContaining(link("a1")), "pending:false"]);
  });

  it.each([[0, 1], [1, 0]])("stays pending until both files are done (file %i first)", async (first, second) => {
    const { held, uploader } = heldUploads();
    const { textbox, events } = await renderTracked(uploader);
    const reports = () => events.filter(event => event.startsWith("pending:"));

    paste(textbox, [screenshot(), screenshot()]);
    held[first].resolve(link(`a${first}`));
    // A file that is ready first waits for the ones pasted before it.
    const waiting = first === 0 ? "Uploading attachment…" : "Uploading 2 attachments…";
    await waitFor(() => expect(screen.getByRole("status")).toHaveTextContent(waiting));
    expect(reports()).toEqual(["pending:true"]);

    held[second].resolve(link(`a${second}`));
    await waitFor(() => expect(events[events.length - 1]).toBe("pending:false"));
    expect(reports()).toEqual(["pending:true", "pending:false"]);
    expect(events[events.length - 2]).toContain(link("a0"));
    expect(events[events.length - 2]).toContain(link("a1"));
  });

  it("settles after a failed upload", async () => {
    const { held, uploader } = heldUploads();
    const { textbox, events } = await renderTracked(uploader);

    paste(textbox, [screenshot()]);
    held[0].reject(new Error("Edit access required"));

    expect(await screen.findByRole("alert")).toHaveTextContent("Edit access required");
    await waitFor(() => expect(events).toEqual(["pending:true", "pending:false"]));
  });

  it("does not wait for a file pasted before it that failed", async () => {
    const { held, uploader } = heldUploads();
    const { textbox, events } = await renderTracked(uploader);

    paste(textbox, [screenshot(), screenshot()]);
    held[1].resolve(link("a1"));
    held[0].reject(new Error("Edit access required"));

    expect(await screen.findByRole("alert")).toHaveTextContent("Edit access required");
    await waitFor(() => expect(events[events.length - 1]).toBe("pending:false"));
    expect(events[events.length - 2]).toContain(link("a1"));
  });

  it("keeps the error of one file when the other succeeds", async () => {
    const { held, uploader } = heldUploads();
    const { textbox, events } = await renderTracked(uploader);

    paste(textbox, [screenshot(), screenshot()]);
    held[0].reject(new Error("Edit access required"));
    await screen.findByRole("alert");
    held[1].resolve(link("a1"));

    await waitFor(() => expect(screen.queryByRole("status")).not.toBeInTheDocument());
    expect(screen.getByRole("alert")).toHaveTextContent("Edit access required");
    expect(events.join()).toContain(link("a1"));
  });

  it("settles when unmounted with an upload pending and reports nothing afterwards", async () => {
    const { held, uploader } = heldUploads();
    const { textbox, events, unmount } = await renderTracked(uploader);

    paste(textbox, [screenshot()]);
    unmount();
    expect(events).toEqual(["pending:true", "pending:false"]);

    await act(async () => {
      held[0].reject(new Error("too late"));
    });
    expect(events).toEqual(["pending:true", "pending:false"]);
  });
});
