import { render, fireEvent, waitFor } from "@testing-library/react";
import { describe, expect, it, vi, beforeEach } from "vitest";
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

const group = { id: "g-cc", name: "CC-UI related", color: "#3B82F6", sort_order: 0, created_at: "2026-06-03T00:49:14Z" };

const projects: ProjectDetail[] = [
  {
    project: {
      id: "p1",
      name: "cc-ui",
      path: "/Users/spire/Documents/workspace/cc-ui",
      alias: null,
      sort_order: 0,
      group_id: "g-cc",
      last_active_at: null,
      last_commit_hash: null,
      created_at: "2026-06-03T00:49:14Z",
      updated_at: "2026-06-03T00:49:14Z",
    },
    current_branch: "main",
    branches: [],
    status: { modified: 0, staged: 0, untracked: 0, ahead: 1, behind: 0 },
    group,
    stash_count: 0,
  },
];

const batchPreview = {
  policy: {
    operation: "push_all",
    risk: "batch_destructive",
    title: "Run batch Git operation",
    description: "This writes repository state across every listed project. Review the exact project set before continuing.",
    confirm_label: "Run batch operation",
    requires_confirmation: true,
    allow_skip_confirmation: false,
  },
  targets: [{ path: "/", label: "All projects" }],
};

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
    list_groups: [group],
    list_projects: projects,
    get_operation_preview: batchPreview,
    push_all: [],
    push_ahead: [],
    sync_all: [],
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

function batchInvokes(cmd: string) {
  return invokeMock.mock.calls.filter(([called]) => called === cmd);
}

describe("batch operation confirmation", () => {
  it("asks for confirmation before running push all, then runs it", async () => {
    const { findByText, findAllByTitle, findByRole } = render(<App />);

    await findByText("cc-ui", undefined, { timeout: 5000 });
    fireEvent.click((await findAllByTitle("More actions"))[0]);
    fireEvent.click(await findByText("Push All"));

    // The policy dialog shows; the batch command must NOT have run yet.
    await findByText("Run batch Git operation");
    expect(batchInvokes("push_all")).toHaveLength(0);

    fireEvent.click(await findByRole("button", { name: "Run batch operation" }));

    await waitFor(() => expect(batchInvokes("push_all")).toHaveLength(1));
  });

  it("does not run push ahead when the confirmation is cancelled", async () => {
    const { findByText, findAllByTitle, findByRole, queryByText } = render(<App />);

    await findByText("cc-ui", undefined, { timeout: 5000 });
    fireEvent.click((await findAllByTitle("More actions"))[0]);
    fireEvent.click(await findByText("Push Ahead"));

    await findByText("Run batch Git operation");
    fireEvent.click(await findByRole("button", { name: "Cancel" }));

    await waitFor(() =>
      expect(queryByText("Run batch Git operation")).not.toBeInTheDocument()
    );
    expect(batchInvokes("push_ahead")).toHaveLength(0);
  });
});
