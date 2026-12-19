import { useEffect, useRef, useState } from "react";
import { useQueryClient } from "@tanstack/react-query";
import { useLiveRefresh } from "../lib/useWebSocket";
import type { PresenceUser } from "../types";

/** An import changes the board after every batch: the board reloads at most this often. */
const RELOAD_INTERVAL_MS = 5000;

/**
 * Runs `reload` for the first request at once and then at most once per `interval`: requests that
 * come in the meantime lead to one more run at the end of it, so the last change is always shown
 * and nobody waits longer than `interval`. A run never starts while the previous one is still going;
 * it follows when that one ends.
 */
function createReloadLimiter(reload: () => Promise<unknown>, interval: number) {
  let lastStart = Number.NEGATIVE_INFINITY;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let running = false;
  let waiting = false;
  let stopped = false;

  function run() {
    timer = undefined;
    if (stopped) return;
    if (running) {
      waiting = true;
      return;
    }
    running = true;
    lastStart = Date.now();
    void reload()
      .catch(() => undefined)
      .finally(() => {
        running = false;
        if (waiting && !stopped) {
          waiting = false;
          request();
        }
      });
  }

  function request() {
    if (stopped || timer !== undefined) return;
    const wait = lastStart + interval - Date.now();
    if (wait <= 0) run();
    else timer = setTimeout(run, wait);
  }

  return {
    request,
    stop() {
      stopped = true;
      clearTimeout(timer);
      timer = undefined;
    },
  };
}

export function useLiveBoard(project: string | undefined, user: string | undefined): PresenceUser[] {
  const client = useQueryClient();
  const [presenceUsers, setPresenceUsers] = useState<PresenceUser[]>([]);

  useEffect(() => {
    void project;
    void user;
    setPresenceUsers([]);
  }, [project, user]);

  const reload = useRef(() => Promise.resolve<unknown>(undefined));
  reload.current = () =>
    Promise.all([
      client.invalidateQueries({ queryKey: ["board-issues", user, project] }),
      client.invalidateQueries({ queryKey: ["project-workflow", project] }),
    ]);
  const limiter = useRef<ReturnType<typeof createReloadLimiter>>();
  useEffect(() => {
    const own = createReloadLimiter(() => reload.current(), RELOAD_INTERVAL_MS);
    limiter.current = own;
    return () => {
      own.stop();
    };
  }, []);

  useLiveRefresh(
    project ? `/api/v1/projects/${project}/live` : undefined,
    user,
    () => {
      limiter.current?.request();
    },
    setPresenceUsers,
  );

  return presenceUsers;
}
