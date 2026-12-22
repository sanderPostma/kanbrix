import { request } from "./api";

const MAX_ATTACHMENT_BYTES = 100 * 1024 * 1024;

export function attachmentUrl(issue: string, id: string, inline = false) {
  const base = `/api/v1/issues/${issue}/attachments/${id}`;
  return inline ? `${base}?inline=true` : base;
}

/** Uploads one file to an issue, optionally under another name, and returns its attachment. */
export async function uploadAttachment(issue: string, file: File, filename = file.name) {
  if (!file.size || file.size > MAX_ATTACHMENT_BYTES) {
    throw new Error("Select nonempty files up to 100 MiB each");
  }
  const body = new FormData();
  body.append("file", file, filename);
  return request<{ id: string }>(`/issues/${issue}/attachments`, { method: "POST", body });
}
