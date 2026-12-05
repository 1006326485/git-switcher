import { describe, it, expect, vi, afterEach } from "vitest";
import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { GitOpsPanel } from "./GitOpsPanel";
import { gitStashList, gitStashPop } from "../lib/tauri";
import type { StashInfo } from "../lib/types";

vi.mock("../lib/tauri", () => ({
  onProjectsChanged: vi.fn(() => Promise.resolve(() => {})),
  gitGetFiles: vi.fn().mockResolvedValue([]),
  gitStashList: vi.fn().mockResolvedValue([]),
  gitStashPop: vi.fn().mockResolvedValue(""),
}));

const STASHES: StashInfo[] = [
  { index: 0, message: "WIP: parser refactor", oid: "abc1234", timestamp: 1700000000, branch: "main" },
  { index: 1, message: "WIP: tests", oid: "def5678", timestamp: 1700000500, branch: "main" },
];

function card(title: string) {
  const heading = screen.getByRole("heading", { level: 3, name: new RegExp(`^${title}`) });
  return heading.closest("section") as HTMLElement;
}

async function renderPanel() {
  render(<GitOpsPanel path="/repo" columns onRefresh={async () => {}} onSuccess={() => {}} onError={() => {}} />);
  fireEvent.click(screen.getByLabelText("Toggle git operations"));
  // No files, so no file list to wait for: the sync card is the anchor.
  return screen.findByRole("heading", { level: 3, name: "Sync & stash" });
}

describe("GitOpsPanel stash list", () => {
  afterEach(() => {
    vi.mocked(gitStashList).mockReset().mockResolvedValue([]);
    vi.mocked(gitStashPop).mockReset().mockResolvedValue("");

  });

  it("shows the stash count as the one entry to the Stash Manager", async () => {
    vi.mocked(gitStashList).mockResolvedValue(STASHES);
    await renderPanel();

    // The list is not rendered in the panel: no per-entry rows or actions.
    const syncCard = card("Sync & stash");
    expect(within(syncCard).queryByText("WIP: parser refactor")).toBeNull();
    expect(within(syncCard).queryByRole("button", { name: "Apply" })).toBeNull();
    expect(within(syncCard).queryByRole("button", { name: /stash manager/i })).toBeNull();

    const entry = within(syncCard).getByRole("button", { name: "Stash List (2)" });
    expect(entry).toHaveAttribute("title", "Open stash manager");
    expect(screen.queryByRole("dialog")).toBeNull();

    fireEvent.click(entry);

    const manager = await screen.findByRole("dialog", { name: "Stash Manager" });
    expect(await within(manager).findByText("WIP: parser refactor")).toBeInTheDocument();
    expect(within(manager).getByText("WIP: tests")).toBeInTheDocument();
  });

  it("refreshes the count after the Stash Manager acts", async () => {
    // The manager loads the list itself, so model the repo rather than one
    // scripted call: two entries until the pop, none after it.
    let popped = false;
    vi.mocked(gitStashList).mockImplementation(async () => (popped ? [] : STASHES));
    vi.mocked(gitStashPop).mockImplementation(async () => {
      popped = true;
      return "";
    });
    await renderPanel();

    fireEvent.click(await screen.findByRole("button", { name: "Stash List (2)" }));
    const manager = await screen.findByRole("dialog", { name: "Stash Manager" });
    fireEvent.click((await within(manager).findAllByRole("button", { name: "Pop" }))[0]);

    await waitFor(() => expect(gitStashPop).toHaveBeenCalledWith("/repo", 0));
    expect(await screen.findByRole("button", { name: "Stash List" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Stash List (2)" })).toBeNull();
  });
});
