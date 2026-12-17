import { createContext } from "react";
import { request } from "./api/client";

/** Uploads a pasted, dropped or picked image/video and returns the URL to embed. */
export type MediaUploader = (file: File) => Promise<string>;

/**
 * Provided where rich text belongs to an issue. Editors inside it upload media as issue
 * attachments and link them, instead of embedding base64 in the saved HTML.
 */
export const MediaUploadContext = createContext<MediaUploader | null>(null);

export const MAX_ATTACHMENT_BYTES = 100 * 1024 * 1024;

export function isMediaFile(file: File) {
  return file.type.startsWith("image/") || file.type.startsWith("video/");
}

export function mediaFiles(files: FileList | File[] | null | undefined): File[] {
  return Array.from(files ?? []).filter(isMediaFile);
}

const EXTENSIONS: Record<string, string> = {
  "image/png": "png",
  "image/jpeg": "jpg",
  "image/gif": "gif",
  "image/webp": "webp",
  "image/svg+xml": "svg",
  "video/mp4": "mp4",
  "video/webm": "webm",
  "video/ogg": "ogv",
  "video/quicktime": "mov",
};

/** Clipboard screenshots arrive as "image.png"; give them a name that is useful in the attachment list. */
export function attachmentFileName(file: File, now = new Date()) {
  const generic = !file.name || /^(image|video|blob)(\.[a-z0-9]+)?$/i.test(file.name);
  if (!generic) return file.name;
  const pad = (n: number) => String(n).padStart(2, "0");
  const stamp = `${now.getFullYear()}${pad(now.getMonth() + 1)}${pad(now.getDate())}-${pad(now.getHours())}${pad(now.getMinutes())}${pad(now.getSeconds())}`;
  const kind = file.type.startsWith("video/") ? "video" : "screenshot";
  const ext = EXTENSIONS[file.type] ?? file.name.split(".").pop() ?? "bin";
  return `${kind}-${stamp}.${ext}`;
}

export function issueAttachmentUrl(issueId: string, attachmentId: string) {
  return `/api/v1/issues/${issueId}/attachments/${attachmentId}?inline=true`;
}

export function createIssueMediaUploader(issueId: string, onUploaded?: () => void): MediaUploader {
  return async (file) => {
    if (!file.size || file.size > MAX_ATTACHMENT_BYTES) {
      throw new Error("Attachments must be nonempty and at most 100 MiB.");
    }
    const body = new FormData();
    body.append("file", file, attachmentFileName(file));
    const attachment = await request<{ id: string }>(`/issues/${issueId}/attachments`, { method: "POST", body });
    onUploaded?.();
    return issueAttachmentUrl(issueId, attachment.id);
  };
}
