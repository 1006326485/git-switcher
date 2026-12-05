import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import type { ComponentProps } from "react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { Header } from "./Header";
import * as api from "../lib/tauri";
import type { AppSettings } from "../lib/types";

type EventHandler = () => void;
const handlers = new Map<string, EventHandler>();

vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn((event: string, handler: EventHandler) => {
    handlers.set(event, handler);
    return Promise.resolve(() => {
      handlers.delete(event);
    });
  }),
}));

vi.mock("../lib/tauri", () => ({
  getSettings: vi.fn(),
  getUnreadCount: vi.fn(() => Promise.resolve(0)),
}));

// macOS platform, so CmdOrCtrl renders as ⌘. The default binding mirrors the
// registry default (shortcutRegistry -> CmdOrCtrl+`).
vi.mock("../lib/hotkey", () => ({
  detectMac: () => true,
  formatHotkey: (hotkey: string, isMac = true): string => {
    const symbols: Record<string, string> = isMac
      ? { cmdorctrl: "⌘", cmd: "⌘", alt: "⌥", shift: "⇧", ctrl: "⌃" }
      : { cmdorctrl: "Ctrl", cmd: "Win", alt: "Alt", shift: "Shift", ctrl: "Ctrl" };
    return hotkey
      .split("+")
      .map((part) => part.trim())
      .filter(Boolean)
      .map((part) => symbols[part.toLowerCase()] ?? part)
      .join(isMac ? "" : "+");
  },
}));

const DEFAULT_TERMINAL_HOTKEY = "CmdOrCtrl+`";
const MAC_DEFAULT_HINT = "Terminal (⌘`)";

const settings: AppSettings = {
  theme: "system",
  language: "system",
  auto_refresh: true,
  refresh_interval_secs: 30,
  view_mode: "card",
  llm: {
    enabled: false,
    api_key: "",
    endpoint: "https://api.openai.com/v1/chat/completions",
    model: "gpt-4o-mini",
    review_prompt: "",
    temperature: 0.3,
    max_tokens: 4096,
    key_in_keychain: false,
  },
  auto_fetch_on_launch: true,
  terminal_hotkey: "CmdOrCtrl+Shift+`",
  terminal_hide_on_blur: false,
  in_app_toggle_terminal: DEFAULT_TERMINAL_HOTKEY,
  in_app_shortcuts_help: "CmdOrCtrl+/",
  tray: {
    git_actions: true,
    recent_projects: true,
    quick_launch: true,
    recent_limit: 5,
    pinned_commands: [],
    notifications: true,
  },
};

const noop = () => {};

function renderHeader(overrides: Partial<ComponentProps<typeof Header>> = {}) {
  return render(
    <Header
      projectCount={1}
      totalCount={1}
      theme="system"
      viewMode="card"
      searchQuery=""
      activeFilter="all"
      filterCounts={{ all: 1, changed: 0, behind: 0, ahead: 0, stale: 0 }}
      sortBy="custom"
      onSearchChange={noop}
      onFilterChange={noop}
      onThemeChange={noop}
      onViewModeChange={noop}
      onSortChange={noop}
      onAddProject={noop}
      onToggleSidebar={noop}
      onExportImport={noop}
      onBulkImport={noop}
      onSettings={noop}
      onTaskWorkspaces={noop}
      onOpenTaskManager={noop}
      onToggleCommandPalette={noop}
      onToggleTerminal={noop}
      batchLoading={null}
      batchProgress={{} as never}
      onFetchAll={noop}
      onPullAll={noop}
      onPushAll={noop}
      onPullBehind={noop}
      onPushAhead={noop}
      onSyncAll={noop}
      onRunCommandAll={noop}
      isRefreshingAll={false}
      refreshingProjectCount={0}
      autoFetch={null}
      lastRefreshedAt={null}
      batchTotal={0}
      batchStalled={false}
      onDismissBatch={noop}
      behindCount={0}
      aheadCount={0}
      needsAttention={0}
      onAttentionClick={noop}
      onOpenShortcutsHelp={noop}
      {...overrides}
    />
  );
}

async function emitSettingsChanged() {
  await waitFor(() => expect(handlers.has("settings-changed")).toBe(true));
  await act(async () => {
    handlers.get("settings-changed")!();
  });
}

beforeEach(() => {
  vi.clearAllMocks();
  handlers.clear();
  vi.mocked(api.getSettings).mockResolvedValue(settings);
});

describe("Header terminal hint", () => {
  it("shows the default chord before settings load", () => {
    vi.mocked(api.getSettings).mockReturnValue(new Promise(() => {}));
    renderHeader();
    const button = screen.getByRole("button", { name: MAC_DEFAULT_HINT });
    expect(button).toHaveAttribute("title", MAC_DEFAULT_HINT);
  });

  it("shows the stored binding from settings", async () => {
    vi.mocked(api.getSettings).mockResolvedValue({ ...settings, in_app_toggle_terminal: "Alt+T" });
    renderHeader();
    const button = await screen.findByRole("button", { name: "Terminal (⌥T)" });
    expect(button).toHaveAttribute("title", "Terminal (⌥T)");
  });

  it("falls back to the registry default when the field is missing", async () => {
    vi.mocked(api.getSettings).mockResolvedValue({ ...settings, in_app_toggle_terminal: undefined });
    renderHeader();
    expect(await screen.findByRole("button", { name: MAC_DEFAULT_HINT })).toBeInTheDocument();
  });

  it("updates the hint when the Shortcuts panel records a new chord", async () => {
    renderHeader();
    expect(await screen.findByRole("button", { name: MAC_DEFAULT_HINT })).toBeInTheDocument();

    vi.mocked(api.getSettings).mockResolvedValue({
      ...settings,
      in_app_toggle_terminal: "CmdOrCtrl+Shift+T",
    });
    await emitSettingsChanged();

    expect(await screen.findByRole("button", { name: "Terminal (⌘⇧T)" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: MAC_DEFAULT_HINT })).not.toBeInTheDocument();
  });

  it("keeps the hint when an unrelated shortcut is re-recorded", async () => {
    vi.mocked(api.getSettings).mockResolvedValue({ ...settings, in_app_toggle_terminal: "Alt+T" });
    renderHeader();
    expect(await screen.findByRole("button", { name: "Terminal (⌥T)" })).toBeInTheDocument();

    vi.mocked(api.getSettings).mockResolvedValue({
      ...settings,
      in_app_toggle_terminal: undefined,
      in_app_shortcuts_help: "",
    });
    await emitSettingsChanged();

    expect(await screen.findByRole("button", { name: "Keyboard shortcuts (⌘/)" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Terminal (⌘`)" })).toBeInTheDocument();
  });

  it("stops listening when unmounted", async () => {
    const { unmount } = renderHeader();
    await waitFor(() => expect(handlers.has("settings-changed")).toBe(true));
    unmount();
    await waitFor(() => expect(handlers.has("settings-changed")).toBe(false));
  });
});

describe("Header More menu theme control", () => {
  it("renders the theme buttons as one icon-only row under a single Theme heading", async () => {
    renderHeader();
    // Before opening the menu only the toolbar's theme control exists.
    expect(screen.getAllByRole("radiogroup", { name: "Theme" })).toHaveLength(1);

    fireEvent.click(screen.getByRole("button", { name: "More actions" }));

    // Opening the More menu adds exactly one more theme group (the menu one).
    await waitFor(() => {
      expect(screen.getAllByRole("radiogroup", { name: "Theme" })).toHaveLength(2);
    });
    const groups = screen.getAllByRole("radiogroup", { name: "Theme" });
    const menuGroup = groups[groups.length - 1];

    // One horizontal row of icon-only buttons: each shows only its glyph.
    const radios = within(menuGroup).getAllByRole("radio");
    expect(radios.map((r) => r.getAttribute("aria-label"))).toEqual(["Light", "Dark", "System"]);
    expect(radios.map((r) => r.textContent?.trim())).toEqual(["☀", "☾", "⚙"]);
    // Each segment stretches to an equal share of the row width.
    expect(radios.every((r) => r.className.includes("flex-1"))).toBe(true);

    // A single "Theme" heading; the old per-option "Theme: Light" rows are gone.
    expect(screen.getByText("Theme")).toBeInTheDocument();
    expect(screen.queryByText(/^Theme:/)).not.toBeInTheDocument();
  });

  it("does not dismiss the panel when a theme button is clicked", async () => {
    const onThemeChange = vi.fn();
    renderHeader({ onThemeChange });

    fireEvent.click(screen.getByRole("button", { name: "More actions" }));
    await waitFor(() => {
      expect(screen.getAllByRole("radiogroup", { name: "Theme" })).toHaveLength(2);
    });

    const groups = screen.getAllByRole("radiogroup", { name: "Theme" });
    const menuGroup = groups[groups.length - 1];
    fireEvent.click(within(menuGroup).getByRole("radio", { name: "Dark" }));

    expect(onThemeChange).toHaveBeenCalledWith("dark");
    // Give the click-to-close wrapper's deferred close and its exit animation
    // ample time: the panel must survive the theme switch.
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 200));
    });
    expect(screen.getByRole("menu")).toBeInTheDocument();
    expect(screen.getAllByRole("radiogroup", { name: "Theme" })).toHaveLength(2);
  });
});

describe("Header More menu view control", () => {
  async function openMenuViewGroup() {
    fireEvent.click(screen.getByRole("button", { name: "More actions" }));
    await waitFor(() => {
      expect(screen.getAllByRole("radiogroup", { name: "View mode" })).toHaveLength(2);
    });
    const groups = screen.getAllByRole("radiogroup", { name: "View mode" });
    return groups[groups.length - 1];
  }

  it("renders the view modes as an equal-width row of icon-over-label buttons", async () => {
    renderHeader();
    // Before opening the menu only the toolbar's view control exists.
    expect(screen.getAllByRole("radiogroup", { name: "View mode" })).toHaveLength(1);

    const menuGroup = await openMenuViewGroup();
    const radios = within(menuGroup).getAllByRole("radio");
    expect(radios.map((r) => r.getAttribute("aria-label"))).toEqual(["Card", "List", "Dashboard"]);
    // Icon sits above its name inside each button.
    expect(radios.map((r) => r.textContent?.replace(/\s+/g, ""))).toEqual([
      "⊞Card",
      "☰List",
      "📊Dashboard",
    ]);
    // Equal width + single vertical column layout.
    expect(radios.every((r) => r.className.includes("flex-1"))).toBe(true);
    expect(radios.every((r) => r.className.includes("flex-col"))).toBe(true);

    // A single "View mode" heading; the old per-option "View: …" rows are gone.
    expect(screen.getByText("View mode")).toBeInTheDocument();
    expect(screen.queryByText(/^View:/)).not.toBeInTheDocument();
  });

  it("does not dismiss the panel when a view button is clicked", async () => {
    const onViewModeChange = vi.fn();
    renderHeader({ onViewModeChange });

    const menuGroup = await openMenuViewGroup();
    fireEvent.click(within(menuGroup).getByRole("radio", { name: "List" }));

    expect(onViewModeChange).toHaveBeenCalledWith("list");
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 200));
    });
    expect(screen.getByRole("menu")).toBeInTheDocument();
    expect(screen.getAllByRole("radiogroup", { name: "View mode" })).toHaveLength(2);
  });
});
