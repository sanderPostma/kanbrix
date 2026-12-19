import { useState } from "react";

/**
 * The text for a polite live region. It changes when `key` (the phase, or a wait) changes and when
 * the progress passes into a new tenth, so a poll every few seconds does not speak every time.
 */
export function useImportAnnouncement(key: string, percent: number | null, message: string) {
  const tenth = percent === null ? -1 : Math.floor(percent / 10);
  const [heard, setHeard] = useState({ key, tenth, message });
  if (heard.key !== key || heard.tenth !== tenth) setHeard({ key, tenth, message });
  return heard.message;
}
