import { render, fireEvent } from "@testing-library/react";
import { describe, it, vi, beforeEach } from "vitest";
import App from "./App";
import type { ProjectDetail } from "./lib/types";

vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(() => Promise.resolve(() => {})),
}));

vi.mock("@tauri-apps/plugin-dialog", () => ({
  open: vi.fn(() => Promise.resolve(null)),
  save: vi.fn(() => Promise.resolve(null)),
  message: vi.fn(() => Promise.resolve()),
  ask: vi.fn(() => Promise.resolve(true)),
  confirm: vi.fn(() => Promise.resolve(true)),
}));

const groupA = { id: "g-a", name: "Group A", color: "#3B82F6", sort_order: 0, created_at: "2026-06-03T00:49:14Z" };
const groupB = { id: "g-b", name: "Group B", color: "#10B981", sort_order: 1, created_at: "2026-06-03T00:49:14Z" };

const projects: ProjectDetail[] = [
  {
    project: {
      id: "p1",
      name: "alpha",
      path: "/tmp/alpha",
      alias: null,
      sort_order: 0,
      group_id: "g-a",
      last_active_at: null,
      last_commit_hash: null,
      created_at: "2026-06-03T00:49:14Z",
      updated_at: "2026-06-03T00:49:14Z",
    },
    current_branch: "main",
    branches: [],
    status: { modified: 0, staged: 0, untracked: 0, ahead: 0, behind: 0 },
    group: groupA,
    stash_count: 0,
  },
  {
    project: {
      id: "p2",
      name: "beta",
      path: "/tmp/beta",
      alias: null,
      sort_order: 1,
      group_id: "g-b",
      last_active_at: null,
      last_commit_hash: null,
      created_at: "2026-06-03T00:49:14Z",
      updated_at: "2026-06-03T00:49:14Z",
    },
    current_branch: "main",
    branches: [],
    status: { modified: 0, staged: 0, untracked: 0, ahead: 0, behind: 0 },
    group: groupB,
    stash_count: 0,
  },
];

const invokeMock = vi.fn((cmd: string, _args?: Record<string, unknown>) => {
  const table: Record<string, unknown> = {
    get_settings: {
      theme: "light",
      auto_refresh: false,
      refresh_interval_secs: 30,
      view_mode: "card",
      llm: {
        enabled: false,
        api_key: "",
        endpoint: "",
        model: "",
        temperature: 0.3,
        max_tokens: 4096,
        key_in_keychain: false,
      },
      auto_fetch_on_launch: false,
      terminal_hotkey: "CmdOrCtrl+Shift+`",
      terminal_hide_on_blur: false,
    },
    get_background_status: { paused: true, interval_secs: 30, last_run_at: null },
    list_groups: [groupA, groupB],
    list_projects: projects,
    list_custom_commands: [],
  };
  return Promise.resolve(table[cmd] ?? []);
});

vi.mock("@tauri-apps/api/core", () => ({
  invoke: (...args: unknown[]) => invokeMock(...(args as [string, Record<string, unknown>?])),
}));

beforeEach(() => {
  vi.clearAllMocks();
  localStorage.clear();
  localStorage.setItem("showSidebar", "true");
  window.matchMedia = vi.fn().mockImplementation((query: string) => ({
    matches: false,
    media: query,
    onchange: null,
    addListener: vi.fn(),
    removeListener: vi.fn(),
    addEventListener: vi.fn(),
    removeEventListener: vi.fn(),
    dispatchEvent: vi.fn(),
  }));
  class ObserverStub {
    observe() {}
    unobserve() {}
    disconnect() {}
  }
  window.ResizeObserver = ObserverStub as unknown as typeof ResizeObserver;
  window.IntersectionObserver = ObserverStub as unknown as typeof IntersectionObserver;
  Element.prototype.scrollIntoView = vi.fn();
});

describe("Run Command scope", () => {
  it("targets only the active group's projects", async () => {
    localStorage.setItem("activeGroup", "g-a");
    const { findByText, findAllByTitle } = render(<App />);

    await findByText("alpha", undefined, { timeout: 5000 });
    fireEvent.click((await findAllByTitle("More actions"))[0]);
    fireEvent.click(await findByText("Run Command…"));

    // One project in group A → picker header reports a single target, even
    // though two projects exist overall.
    await findByText("Run on 1 project", undefined, { timeout: 5000 });
  });

  it("targets every project when no group is active (All projects)", async () => {
    const { findByText, findAllByTitle } = render(<App />);

    await findByText("alpha", undefined, { timeout: 5000 });
    fireEvent.click((await findAllByTitle("More actions"))[0]);
    fireEvent.click(await findByText("Run Command…"));

    await findByText("Run on 2 projects", undefined, { timeout: 5000 });
  });
});
