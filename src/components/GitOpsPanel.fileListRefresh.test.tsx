// Regression: the panel's changed-files list must re-read the index after
// every operation that can change it. Staging moves a row from Unstaged to
// Staged; a stash/apply/pop performed inside the StashManager rewrites both
// the working tree and the index, so the panel list must follow (previously
// the manager's onRefresh only reloaded the stash list, leaving phantom
// staged rows after a stash and hiding popped files).
import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { GitOpsPanel } from "./GitOpsPanel";
import { gitGetFiles, gitStageFile, gitStash, gitStashList } from "../lib/tauri";

const noop = async () => {};

vi.mock("../lib/tauri", () => ({
  onProjectsChanged: vi.fn(() => Promise.resolve(() => {})),
  gitGetFiles: vi.fn().mockResolvedValue([]),
  gitStashList: vi.fn().mockResolvedValue([]),
  gitGetStagedDiff: vi.fn().mockResolvedValue(""),
  gitStageFile: vi.fn().mockResolvedValue(undefined),
  gitUnstageFile: vi.fn().mockResolvedValue(undefined),
  gitStageAll: vi.fn().mockResolvedValue(undefined),
  gitUnstageAll: vi.fn().mockResolvedValue(undefined),
  gitStash: vi.fn().mockResolvedValue(""),
  getFileDiff: vi.fn().mockResolvedValue(""),
  getFileDiffStats: vi.fn().mockResolvedValue({ additions: 0, deletions: 0 }),
}));

const UNSTAGED = { path: "src/edited.ts", status: "modified" as const, staged: false };
const STAGED = { path: "src/edited.ts", status: "modified" as const, staged: true };

function section(name: string) {
  return screen.getByRole("group", { name });
}

describe("GitOpsPanel file list freshness", () => {
  afterEach(() => {
    vi.clearAllMocks();
  });

  it("moves a file out of Unstaged after staging it", async () => {
    let staged = false;
    vi.mocked(gitGetFiles).mockImplementation(async () => (staged ? [STAGED] : [UNSTAGED]) as never);
    vi.mocked(gitStageFile).mockImplementation(async () => {
      staged = true;
    });

    render(<GitOpsPanel path="/repos/x" onRefresh={noop} onSuccess={noop} onError={noop} onInfo={noop} />);
    fireEvent.click(screen.getByLabelText("Toggle git operations"));
    await screen.findByTestId("gitops-file-list");

    expect(within(section("Unstaged")).getByText("src/edited.ts")).toBeInTheDocument();

    fireEvent.click(screen.getByTitle("Stage"));

    await waitFor(() => {
      expect(screen.queryByRole("group", { name: "Unstaged" })).toBeNull();
    });
    expect(within(section("Staged")).getByText("src/edited.ts")).toBeInTheDocument();
  });

  it("empties the panel file list after stashing from the StashManager", async () => {
    let stashed = false;
    vi.mocked(gitGetFiles).mockImplementation(async () => (stashed ? [] : [STAGED]) as never);
    vi.mocked(gitStash).mockImplementation(async () => {
      stashed = true;
      return "";
    });
    vi.mocked(gitStashList).mockImplementation(
      async () =>
        (stashed
          ? [{ index: 0, message: "WIP", oid: "abc", timestamp: 1, branch: "main" }]
          : []) as never
    );

    render(<GitOpsPanel path="/repos/x" onRefresh={noop} onSuccess={noop} onError={noop} onInfo={noop} />);
    fireEvent.click(screen.getByLabelText("Toggle git operations"));
    await screen.findByTestId("gitops-file-list");
    expect(within(section("Staged")).getByText("src/edited.ts")).toBeInTheDocument();

    // Open the Stash Manager and stash from there.
    fireEvent.click(await screen.findByRole("button", { name: /Stash List/ }));
    const manager = await screen.findByRole("dialog", { name: "Stash Manager" });
    fireEvent.click(within(manager).getByRole("button", { name: /^Stash$/i }));

    await waitFor(() => expect(gitStash).toHaveBeenCalled());
    // The panel list must reflect the clean tree.
    await waitFor(() => {
      expect(screen.queryByTestId("gitops-file-list")).toBeNull();
    });
  });

  it("offers no stage action for submodule-internal dirt, but keeps it for moved HEADs", async () => {
    vi.mocked(gitGetFiles).mockResolvedValue([
      // HEAD moved: staging records the new gitlink — a real action.
      { path: "submodules/moved", status: "modified", staged: false, submodule: { stageable: true, dirty_content: false } },
      // Dirty content inside the submodule: staging from here is a no-op, so
      // the row must not offer it.
      { path: "submodules/dirty", status: "modified", staged: false, submodule: { stageable: false, dirty_content: true } },
    ] as never);

    render(<GitOpsPanel path="/repos/x" onRefresh={noop} onSuccess={noop} onError={noop} onInfo={noop} />);
    fireEvent.click(screen.getByLabelText("Toggle git operations"));
    await screen.findByTestId("gitops-file-list");

    const unstaged = section("Unstaged");
    const movedRow = within(unstaged).getByText("submodules/moved").closest("[data-testid='gitops-file-row']") as HTMLElement;
    const dirtyRow = within(unstaged).getByText("submodules/dirty").closest("[data-testid='gitops-file-row']") as HTMLElement;

    expect(within(movedRow).getByTitle("Stage")).toBeInTheDocument();
    expect(within(dirtyRow).queryByTitle("Stage")).toBeNull();
    expect(within(dirtyRow).getByTestId("gitops-submodule-dirty")).toBeInTheDocument();

    // Right-clicking the dirty row offers no Stage or Discard either.
    fireEvent.contextMenu(dirtyRow);
    expect(screen.getByRole("menu")).toBeInTheDocument();
    expect(screen.getByRole("menuitem", { name: "Copy Path" })).toBeInTheDocument();
    expect(screen.queryByRole("menuitem", { name: "Stage" })).toBeNull();
    expect(screen.queryByRole("menuitem", { name: /Discard/ })).toBeNull();
  });
});
