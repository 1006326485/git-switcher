import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { GitOpsPanel } from "./GitOpsPanel";
import { gitGetFiles, gitStageAll, gitStageFile, gitUnstageAll } from "../lib/tauri";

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
  // Reached when the path button mounts DiffViewer.
  getFileDiff: vi.fn().mockResolvedValue(""),
  getFileDiffStats: vi.fn().mockResolvedValue({ additions: 0, deletions: 0 }),
}));

const STAGED = { path: "src/staged.ts", status: "modified" as const, staged: true };
const STAGED_2 = { path: "src/also-staged.ts", status: "added" as const, staged: true };
const UNSTAGED = { path: "src/edited.ts", status: "modified" as const, staged: false };
const UNTRACKED = { path: "new.txt", status: "untracked" as const, staged: false };

async function renderPanel(files: unknown[]) {
  vi.mocked(gitGetFiles).mockResolvedValue(files as never);
  render(
    <GitOpsPanel path="/repos/x" onRefresh={noop} onSuccess={noop} onError={noop} onInfo={noop} />
  );
  fireEvent.click(screen.getByLabelText("Toggle git operations"));
  return screen.findByTestId("gitops-file-list");
}

/** Role="group" with the given accessible name (section header label). */
function section(name: string) {
  return screen.getByRole("group", { name });
}

describe("GitOpsPanel stage area grouping", () => {
  afterEach(() => {
    vi.mocked(gitGetFiles).mockReset().mockResolvedValue([]);
    vi.mocked(gitStageFile).mockClear();
    vi.mocked(gitStageAll).mockClear();
    vi.mocked(gitUnstageAll).mockClear();
  });

  it("splits the changed files into Staged and Unstaged buckets", async () => {
    const list = await renderPanel([STAGED, UNSTAGED, UNTRACKED]);

    // Only the two buckets this project already has; no merged flat list.
    expect(within(list).getAllByRole("group")).toHaveLength(2);
    expect(within(section("Staged")).getByText("src/staged.ts")).toBeInTheDocument();
    expect(within(section("Staged")).queryByText("src/edited.ts")).toBeNull();
    expect(within(section("Unstaged")).getByText("src/edited.ts")).toBeInTheDocument();
    expect(within(section("Unstaged")).getByText("new.txt")).toBeInTheDocument();
    expect(within(section("Unstaged")).queryByText("src/staged.ts")).toBeNull();
  });

  it("drops the empty bucket instead of leaving an empty header behind", async () => {
    await renderPanel([STAGED, STAGED_2]);

    expect(section("Staged")).toBeInTheDocument();
    expect(screen.queryByRole("group", { name: "Unstaged" })).toBeNull();
  });

  it("renders no bucket at all for a clean tree", async () => {
    vi.mocked(gitGetFiles).mockResolvedValue([] as never);
    render(
      <GitOpsPanel path="/repos/x" onRefresh={noop} onSuccess={noop} onError={noop} onInfo={noop} />
    );
    fireEvent.click(screen.getByLabelText("Toggle git operations"));
    // Wait for the first read to settle; the list stays absent when clean.
    await waitFor(() => expect(gitGetFiles).toHaveBeenCalled());
    expect(screen.queryByRole("group", { name: "Staged" })).toBeNull();
    expect(screen.queryByRole("group", { name: "Unstaged" })).toBeNull();
    expect(screen.queryByTestId("gitops-file-list")).toBeNull();
  });

  it("scopes each bulk action to its own bucket", async () => {
    await renderPanel([STAGED, STAGED_2, UNSTAGED, UNTRACKED]);

    // Stage All belongs to Unstaged, Unstage All to Staged — the old single
    // toolbar put both next to each other with no scope at all.
    expect(within(section("Staged")).getByRole("button", { name: "Unstage all files" })).toBeInTheDocument();
    expect(within(section("Staged")).queryByRole("button", { name: "Stage all files" })).toBeNull();
    expect(within(section("Unstaged")).getByRole("button", { name: "Stage all files" })).toBeInTheDocument();
    expect(within(section("Unstaged")).queryByRole("button", { name: "Unstage all files" })).toBeNull();

    fireEvent.click(within(section("Unstaged")).getByRole("button", { name: "Stage all files" }));
    await waitFor(() => expect(gitStageAll).toHaveBeenCalledWith("/repos/x"));

    fireEvent.click(within(section("Staged")).getByRole("button", { name: "Unstage all files" }));
    await waitFor(() => expect(gitUnstageAll).toHaveBeenCalledWith("/repos/x"));
  });

  it("hides the bulk action for a single-file bucket", async () => {
    await renderPanel([STAGED, UNSTAGED]);

    expect(within(section("Staged")).queryByRole("button", { name: "Unstage all files" })).toBeNull();
    expect(within(section("Unstaged")).queryByRole("button", { name: "Stage all files" })).toBeNull();
    // The per-row controls are still there.
    expect(screen.getAllByTitle("Stage")).toHaveLength(1);
    expect(screen.getAllByTitle("Unstage")).toHaveLength(1);
  });

  it("counts the files in the localized summary", async () => {
    await renderPanel([STAGED, UNSTAGED, UNTRACKED]);

    expect(screen.getByText("3 files")).toBeInTheDocument();
  });
});

describe("GitOpsPanel file row operability", () => {
  afterEach(() => {
    vi.mocked(gitGetFiles).mockReset().mockResolvedValue([]);
    vi.mocked(gitStageFile).mockReset().mockResolvedValue(undefined);
  });

  it("keeps the row stable while it is being staged", async () => {
    let resolveStage: () => void = () => {};
    vi.mocked(gitStageFile).mockReturnValue(
      new Promise<void>((resolve) => {
        resolveStage = resolve;
      })
    );
    await renderPanel([UNSTAGED]);

    const row = screen.getByText("src/edited.ts").closest('[data-testid="gitops-file-row"]')!;
    // The path stays the row's accessible text, not a truncated fragment.
    expect(row.textContent).toContain("src/edited.ts");

    fireEvent.click(within(row as HTMLElement).getByTitle("Stage"));

    // Pending state is announced on the row and the button keeps its identity
    // and title instead of turning into "...", which used to reflow the row.
    await waitFor(() => expect(row).toHaveAttribute("aria-busy", "true"));
    const button = within(row as HTMLElement).getByTitle("Stage");
    expect(button).toBeDisabled();
    expect(gitStageFile).toHaveBeenCalledWith("/repos/x", "src/edited.ts");

    resolveStage();
    await waitFor(() => expect(row).not.toHaveAttribute("aria-busy"));
  });

  it("marks each bucket row with its staged state for assistive tech", async () => {
    await renderPanel([STAGED, UNSTAGED]);

    const rows = screen.getAllByTestId("gitops-file-row");
    expect(rows).toHaveLength(2);
    const stagedRow = screen.getByText("src/staged.ts").closest('[data-testid="gitops-file-row"]')!;
    const unstagedRow = screen.getByText("src/edited.ts").closest('[data-testid="gitops-file-row"]')!;
    expect(stagedRow).toHaveAttribute("data-staged", "1");
    expect(unstagedRow).toHaveAttribute("data-staged", "0");
  });

  it("keeps the start-truncated path readable and openable", async () => {
    await renderPanel([UNSTAGED]);

    const pathButton = screen.getByText("src/edited.ts").closest("button")!;
    // The whole path lives in the accessible name and tooltip; the row only
    // shows its tail once it doesn't fit.
    expect(pathButton).toHaveAttribute("title", "View diff");
    expect(pathButton).toHaveTextContent("src/edited.ts");
    // `dir="rtl"` is what makes a long path truncate at the start, and the
    // inner `bdi` keeps the directory order left-to-right.
    expect(pathButton).toHaveAttribute("dir", "rtl");
    expect(pathButton.querySelector("bdi")).toHaveAttribute("dir", "ltr");
    expect(() => fireEvent.click(pathButton)).not.toThrow();
  });
});
