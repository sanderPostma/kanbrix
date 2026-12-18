import { describe, expect, it } from "vitest";
import { mediaFiles } from "./mediaUpload";

describe("mediaUpload", () => {
  it("keeps only images and videos from pasted or dropped files", () => {
    const png = new File(["x"], "shot.png", { type: "image/png" });
    const mp4 = new File(["x"], "clip.mp4", { type: "video/mp4" });
    const pdf = new File(["x"], "spec.pdf", { type: "application/pdf" });
    expect(mediaFiles([png, pdf, mp4])).toEqual([png, mp4]);
    expect(mediaFiles(null)).toEqual([]);
  });
});
