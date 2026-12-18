// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { CompactRichEditor } from "./MarkdownEditor";

afterEach(cleanup);

function paste(target: HTMLElement, files: File[]) {
  const event = new Event("paste", { bubbles: true, cancelable: true });
  Object.defineProperty(event, "clipboardData", {
    value: { files, types: ["Files"], items: [], getData: () => "" },
  });
  fireEvent(target, event);
}

async function renderEditor() {
  const onChange = vi.fn();
  render(<CompactRichEditor label="Write a comment" initialContent="" placeholder="Write…" onChange={onChange} />);
  const textbox = await screen.findByRole("textbox", { name: "Write a comment" }, { timeout: 10_000 });
  return { textbox, onChange };
}

const screenshot = () => new File([new Uint8Array([137, 80, 78, 71])], "image.png", { type: "image/png" });

describe("RichText pasted media", () => {
  it("inserts a pasted image", async () => {
    const { textbox, onChange } = await renderEditor();

    paste(textbox, [screenshot()]);

    await waitFor(() => expect(onChange).toHaveBeenLastCalledWith(expect.stringContaining('src="data:image/png;base64,')));
  });

  it("leaves non-media files to the default paste handling", async () => {
    const { textbox, onChange } = await renderEditor();

    paste(textbox, [new File(["%PDF"], "spec.pdf", { type: "application/pdf" })]);

    expect(onChange).not.toHaveBeenCalled();
  });
});
