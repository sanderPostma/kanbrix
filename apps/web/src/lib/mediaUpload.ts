import { createContext, useCallback, useRef, useState } from "react";
import { attachmentUrl, uploadAttachment } from "./attachments";

/** Uploads a pasted, dropped or picked image/video and returns the URL to embed. */
export type MediaUploader = (file: File) => Promise<string>;

/**
 * Provided where rich text belongs to an issue. Editors inside it upload media as issue
 * attachments and link them, instead of embedding base64 in the saved HTML.
 */
export const MediaUploadContext = createContext<MediaUploader | null>(null);

/**
 * The pending uploads of one editor, for the parent that saves its text. `pending` is for
 * rendering; `isPending()` is for save handlers: it is true from the start of an upload, before
 * the next render, and stays true until the render that has the text with the link.
 */
export function useUploadPending() {
  const [pending, setPending] = useState(false);
  const latest = useRef(false);
  const onPendingChange = useCallback((next: boolean) => {
    latest.current = next;
    setPending(next);
  }, []);
  const isPending = () => latest.current || pending;
  return { pending, isPending, onPendingChange };
}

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

export function createIssueMediaUploader(issueId: string, onUploaded?: () => void): MediaUploader {
  return async (file) => {
    const { id } = await uploadAttachment(issueId, file, attachmentFileName(file));
    onUploaded?.();
    return attachmentUrl(issueId, id, true);
  };
}
