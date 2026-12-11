import { act, renderHook, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { useGitOpTracker } from "./useGitOpTracker";
import * as api from "../lib/tauri";

type Handler = (event: { payload: unknown }) => void;

const listeners = new Map<string, Handler>();

vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn((name: string, handler: Handler) => {
    listeners.set(name, handler);
    return Promise.resolve(() => listeners.delete(name));
  }),
}));

vi.mock("../lib/tauri", () => ({
  cancelGitOp: vi.fn(),
}));

const cancelGitOp = vi.mocked(api.cancelGitOp);

/** `not_owner` is newer than the generated `CancelOutcome` union. */
function reply(outcome: string) {
  cancelGitOp.mockResolvedValueOnce(outcome as never);
}

function emit(name: string, payload: unknown) {
  const handler = listeners.get(name);
  if (!handler) throw new Error(`no listener for ${name}`);
  act(() => handler({ payload }));
}

function start(id: number, op = "push", path = "/repo") {
  emit("git-op-start", { id, op, path });
}

function ids(ops: { id: number }[]) {
  return ops.map((o) => o.id);
}

beforeEach(() => {
  listeners.clear();
  cancelGitOp.mockReset();
  vi.spyOn(console, "warn").mockImplementation(() => {});
  vi.spyOn(console, "error").mockImplementation(() => {});
});

async function renderTracker() {
  const rendered = renderHook(() => useGitOpTracker());
  await waitFor(() => expect(listeners.has("git-op-start")).toBe(true));
  return rendered;
}

describe("useGitOpTracker cancellation honesty", () => {
  it("keeps a signalled operation visible until its terminal event arrives", async () => {
    const { result: hook } = await renderTracker();
    start(7);
    expect(ids(hook.current.activeOps)).toEqual([7]);

    reply("signalled");
    await act(async () => {
      await hook.current.cancelOp(7);
    });

    // The request was delivered but the worker has not stopped: the repository
    // is still fenced, so the UI must not claim the op is gone.
    expect(ids(hook.current.activeOps)).toEqual([7]);

    emit("git-op-done", { id: 7, op: "push", path: "/repo" });
    expect(hook.current.activeOps).toEqual([]);
  });

  it("treats a duplicate cancel request the same way", async () => {
    const { result: hook } = await renderTracker();
    start(8);
    reply("already_signalled");
    await act(async () => {
      await hook.current.cancelOp(8);
    });
    expect(ids(hook.current.activeOps)).toEqual([8]);
  });

  it("does not drop a non-cancellable operation", async () => {
    const { result: hook } = await renderTracker();
    start(3);
    reply("not_cancellable");
    await act(async () => {
      await hook.current.cancelOp(3);
    });
    expect(ids(hook.current.activeOps)).toEqual([3]);

    emit("git-op-error", { id: 3, op: "rebase", path: "/repo" });
    expect(hook.current.activeOps).toEqual([]);
  });

  it("refuses to cancel an operation owned by another window", async () => {
    const { result: hook } = await renderTracker();
    start(9);
    reply("not_owner");
    await act(async () => {
      await hook.current.cancelOp(9);
    });
    expect(ids(hook.current.activeOps)).toEqual([9]);
  });

  it("drops a stale row when the backend says the op is already gone", async () => {
    const { result: hook } = await renderTracker();
    start(1);
    reply("already_terminal");
    await act(async () => {
      await hook.current.cancelOp(1);
    });
    expect(hook.current.activeOps).toEqual([]);

    start(2);
    reply("not_found");
    await act(async () => {
      await hook.current.cancelOp(2);
    });
    expect(hook.current.activeOps).toEqual([]);
  });

  it("keeps the row when the cancel call itself fails", async () => {
    const { result: hook } = await renderTracker();
    start(4);
    cancelGitOp.mockRejectedValueOnce(new Error("ipc exploded"));
    await act(async () => {
      await hook.current.cancelOp(4);
    });
    expect(ids(hook.current.activeOps)).toEqual([4]);
  });

  it("keeps the row on an outcome the UI does not understand yet", async () => {
    const { result: hook } = await renderTracker();
    start(5);
    reply("some_future_outcome");
    await act(async () => {
      await hook.current.cancelOp(5);
    });
    expect(ids(hook.current.activeOps)).toEqual([5]);
  });

  it("registers each operation once and clears it on a terminal event", async () => {
    const { result: hook } = await renderTracker();
    start(6);
    start(6);
    expect(ids(hook.current.activeOps)).toEqual([6]);
    expect(hook.current.getActiveOp("push", "/repo")?.id).toBe(6);
    expect(hook.current.getAnyActiveOp("/repo")?.id).toBe(6);
    expect(hook.current.isOpActive("push", "/repo")).toBe(true);

    emit("git-op-done", { id: 6, op: "push", path: "/repo" });
    expect(hook.current.activeOps).toEqual([]);
    expect(hook.current.isOpActive("push", "/repo")).toBe(false);
  });
});
