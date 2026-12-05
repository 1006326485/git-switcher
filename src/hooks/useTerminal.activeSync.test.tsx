import { act, renderHook } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { useTerminal } from "./useTerminal";
import * as api from "../lib/tauri";

/**
 * Regression for the reported bug: the built-in terminal panel and the summoned
 * global terminal window each keep their own `useTerminal` selection, so they
 * used to drift onto different active tabs. The selection now lives in the
 * backend, which broadcasts every switch. These cases mount two hooks over one
 * fake backend + event bus to prove they cannot disagree.
 */

interface Session {
  id: string;
  title: string;
  cwd: string;
  projectKey: string;
  projectTitle: string;
  command?: string;
  exited: boolean;
}

type Handler = (event: { payload: unknown }) => void;

const h = vi.hoisted(() => {
  const state = {
    sessions: [] as Session[],
    active: null as string | null,
    /** Multiple listeners per event, one pair per mounted hook. */
    listeners: new Map<string, Handler[]>(),
  };
  function emit(name: string, payload: unknown) {
    for (const handler of state.listeners.get(name) ?? []) handler({ payload });
  }
  return { state, emit };
});

vi.mock("@xterm/xterm", () => ({
  Terminal: class {
    loadAddon() {}
    open() {}
    focus() {}
    dispose() {}
    onData() {
      return { dispose() {} };
    }
    onTitleChange() {
      return { dispose() {} };
    }
    getSelection() {
      return "";
    }
    selectAll() {}
    clear() {}
    write(_data: unknown, callback?: () => void) {
      callback?.();
    }
  },
}));

vi.mock("@xterm/addon-fit", () => ({ FitAddon: class { fit() {} } }));

vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn((name: string, handler: Handler) => {
    const list = h.state.listeners.get(name) ?? [];
    list.push(handler);
    h.state.listeners.set(name, list);
    return Promise.resolve(() => {
      const current = h.state.listeners.get(name) ?? [];
      const index = current.indexOf(handler);
      if (index >= 0) current.splice(index, 1);
    });
  }),
}));

vi.mock("../lib/tauri", () => ({
  terminalList: vi.fn(async () => h.state.sessions),
  terminalGetActive: vi.fn(async () => h.state.active),
  terminalSetActive: vi.fn(async (id: string) => {
    if (h.state.active === id) return;
    if (!h.state.sessions.some((s) => s.id === id)) throw new Error("not found");
    h.state.active = id;
    h.emit("terminal-active", { id });
  }),
  terminalOpen: vi.fn(),
  terminalWrite: vi.fn(async () => {}),
  terminalResize: vi.fn(async () => {}),
  terminalClose: vi.fn(async () => {}),
  terminalReorder: vi.fn(async () => {}),
  terminalSetTitle: vi.fn(async () => {}),
}));

function session(id: string, projectKey = `p-${id}`): Session {
  return {
    id,
    title: id,
    cwd: `/tmp/${id}`,
    projectKey,
    projectTitle: projectKey,
    exited: false,
  };
}

function renderTwoWindows() {
  return renderHook(() => ({ a: useTerminal(), b: useTerminal() }));
}

beforeEach(() => {
  vi.clearAllMocks();
  h.state.sessions = [];
  h.state.active = null;
  h.state.listeners.clear();
});

describe("useTerminal active-tab sharing", () => {
  it("adopts the tab the backend already reports instead of resetting to the last session", async () => {
    // The other window is on s1; a naive local default would jump to the last
    // session (s2) and pull every window with it.
    h.state.sessions = [session("s1", "pa"), session("s2", "pb")];
    h.state.active = "s1";

    const { result } = renderTwoWindows();
    await act(async () => {});

    expect(result.current.a.activeId).toBe("s1");
    expect(result.current.b.activeId).toBe("s1");
  });

  it("carries a switch made in one window to the other", async () => {
    h.state.sessions = [session("s1", "pa"), session("s2", "pb")];
    h.state.active = "s1";

    const { result } = renderTwoWindows();
    await act(async () => {});
    expect(result.current.b.activeId).toBe("s1");

    await act(async () => {
      result.current.a.selectTerminal("s2");
    });

    expect(result.current.a.activeId).toBe("s2");
    // The surface that did not switch must follow.
    expect(result.current.b.activeId).toBe("s2");
    expect(h.state.active).toBe("s2");
  });

  it("never adopts a broadcast for a tab it does not have", async () => {
    h.state.sessions = [session("s1", "pa"), session("s2", "pb")];
    h.state.active = "s1";

    const { result } = renderTwoWindows();
    await act(async () => {});

    await act(async () => {
      h.emit("terminal-active", { id: "ghost" });
    });

    expect(result.current.a.activeId).toBe("s1");
    expect(result.current.b.activeId).toBe("s1");
  });

  it("does not echo an adopted broadcast back into a redundant round trip", async () => {
    h.state.sessions = [session("s1", "pa"), session("s2", "pb")];
    h.state.active = "s1";

    const { result } = renderTwoWindows();
    await act(async () => {});

    await act(async () => {
      result.current.a.selectTerminal("s2");
    });
    vi.mocked(api.terminalSetActive).mockClear();

    // Let any (unwanted) further effects settle.
    await act(async () => {});

    expect(vi.mocked(api.terminalSetActive)).not.toHaveBeenCalled();
  });
});
