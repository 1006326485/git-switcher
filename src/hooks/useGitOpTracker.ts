import { useEffect, useRef, useState, useCallback } from "react";
import { listen } from "@tauri-apps/api/event";
import type { GitOpEvent } from "../lib/types";
import * as api from "../lib/tauri";

export interface ActiveGitOp {
  id: number;
  op: string;
  path: string;
  startedAt: number;
}

export function useGitOpTracker() {
  const [activeOps, setActiveOps] = useState<ActiveGitOp[]>([]);
  const opsRef = useRef(activeOps);
  opsRef.current = activeOps;

  useEffect(() => {
    const unlistenStart = listen<GitOpEvent>("git-op-start", (event) => {
      const { id, op, path } = event.payload;
      setActiveOps((prev) => {
        if (prev.some((o) => o.id === id)) return prev;
        return [...prev, { id, op, path, startedAt: Date.now() }];
      });
    });

    const unlistenDone = listen<GitOpEvent>("git-op-done", (event) => {
      setActiveOps((prev) => prev.filter((o) => o.id !== event.payload.id));
    });

    const unlistenError = listen<GitOpEvent>("git-op-error", (event) => {
      setActiveOps((prev) => prev.filter((o) => o.id !== event.payload.id));
    });

    return () => {
      unlistenStart.then((fn) => fn()).catch(() => {});
      unlistenDone.then((fn) => fn()).catch(() => {});
      unlistenError.then((fn) => fn()).catch(() => {});
    };
  }, []);

  const cancelOp = useCallback(async (id: number) => {
    try {
      // `CancelOutcome` in tauri.ts predates `not_owner`; widen locally until the
      // generated bindings are refreshed.
      const outcome: string = await api.cancelGitOp(id);
      switch (outcome) {
        case "signalled":
        case "already_signalled":
          // The worker was told to stop but has not stopped yet — the repository
          // is still fenced. Keep the op on screen; its own terminal event
          // (git-op-done / git-op-error) removes it once the worker really stops.
          return;
        case "not_cancellable":
          console.warn(`Operation ${id} is not cancellable; it will finish on its own.`);
          return;
        case "not_owner":
          console.warn(`Operation ${id} belongs to another window; cancel refused.`);
          return;
        case "already_terminal":
        case "not_found":
          // Nothing is running any more; drop a stale row.
          break;
        default:
          console.warn(`Operation ${id} returned an unknown cancel outcome: ${outcome}`);
          return;
      }
      setActiveOps((prev) => prev.filter((o) => o.id !== id));
    } catch (e) {
      console.error("Failed to cancel operation:", e);
    }
  }, []);

  const isOpActive = useCallback(
    (op: string, path: string) => opsRef.current.some((o) => o.op === op && o.path === path),
    []
  );

  const getActiveOp = useCallback(
    (op: string, path: string) => opsRef.current.find((o) => o.op === op && o.path === path),
    []
  );

  const getAnyActiveOp = useCallback(
    (path: string) => opsRef.current.find((o) => o.path === path),
    []
  );

  return { activeOps, cancelOp, isOpActive, getActiveOp, getAnyActiveOp };
}
