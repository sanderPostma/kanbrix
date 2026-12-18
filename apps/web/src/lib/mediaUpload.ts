export function isMediaFile(file: File) {
  return file.type.startsWith("image/") || file.type.startsWith("video/");
}

export function mediaFiles(files: FileList | File[] | null | undefined): File[] {
  return Array.from(files ?? []).filter(isMediaFile);
}
