import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { GitOpsPanel } from "./GitOpsPanel";
import { gitGetFiles, gitGetStagedDiff } from "../lib/tauri";

const noop = async () => {};

vi.mock("../lib/tauri", () => ({
  onProjectsChanged: vi.fn(() => Promise.resolve(() => {})),
  gitGetFiles: vi.fn().mockResolvedValue([]),
  gitStashList: vi.fn().mockResolvedValue([]),
  gitGetStagedDiff: vi.fn().mockResolvedValue("+added line"),
  gitStageFile: vi.fn().mockResolvedValue(undefined),
  gitUnstageFile: vi.fn().mockResolvedValue(undefined),
  gitStageAll: vi.fn().mockResolvedValue(undefined),
  gitUnstageAll: vi.fn().mockResolvedValue(undefined),
}));

const STAGED = { path: "src/staged.ts", status: "modified" as const, staged: true };
const UNSTAGED = { path: "src/edited.ts", status: "modified" as const, staged: false };

async function renderPanel(files: unknown[], columns: boolean) {
  vi.mocked(gitGetFiles).mockResolvedValue(files as never);
  render(
    <GitOpsPanel
      path="/repos/x"
      onRefresh={noop}
      onSuccess={noop}
      onError={noop}
      onInfo={noop}
      columns={columns}
    />
  );
  fireEvent.click(screen.getByLabelText("Toggle git operations"));
  return screen.findByTestId("gitops-file-list");
}

function card(title: string) {
  const heading = screen.getByRole("heading", { level: 3, name: new RegExp(`^${title}`) });
  return heading.closest("section") as HTMLElement;
}

describe("GitOpsPanel card layout", () => {
  afterEach(() => {
    vi.mocked(gitGetFiles).mockReset().mockResolvedValue([]);
    vi.mocked(gitGetStagedDiff).mockClear();
  });

  it("groups the expanded body into titled cards", async () => {
    await renderPanel([STAGED, UNSTAGED], true);

    // Three cards are always there; the diff card is on demand.
    expect(screen.getAllByTestId("gitops-card")).toHaveLength(3);
    expect(within(card("Sync & stash")).getByLabelText("Fetch from remote")).toBeInTheDocument();
    expect(within(card("Changed files")).getByTestId("gitops-file-list")).toBeInTheDocument();
    expect(within(card("Commit")).getByLabelText("Commit message")).toBeInTheDocument();
  });

  it("dresses each card as a macOS grouped box instead of a bare strip", async () => {
    await renderPanel([STAGED], true);

    const classes = card("Changed files").className.split(/\s+/);
    // The grouped-box primitive supplies the radius, the translucent surface
    // and the hairline inset separator (see src/styles/macos.css).
    expect(classes).toContain("mac-group");
    expect(classes).toContain("p-2.5");
    // ...and nothing re-adds a web border on top of it.
    expect(classes.some((c) => c.startsWith("border-"))).toBe(false);
    expect(classes).not.toContain("rounded-xl");
  });

  it("renders transport actions as quiet macOS push buttons", async () => {
    await renderPanel([STAGED], true);

    const syncCard = card("Sync & stash");
    for (const label of ["Fetch from remote", "Pull from remote", "Push to remote"]) {
      const button = within(syncCard).getByLabelText(label);
      expect(button.className).toContain("mac-btn");
      // Colour at rest is reserved for the default action; a toolbar of five
      // tinted buttons is the web idiom this replaced.
      expect(button.className).not.toContain("mac-btn--accent");
      expect(button.className).not.toMatch(/bg-(blue|green|amber|purple|red)-/);
    }
    // The one destructive action keeps its warning without a red fill.
    const force = within(syncCard).getByLabelText("Force push to remote");
    expect(force.className).toContain("mac-btn--destructive");
  });

  it("never moves or scales a control on press", async () => {
    await renderPanel([UNSTAGED], true);

    // A control that shrinks under the pointer reads as a card being picked
    // up; press feedback is colour only — see src/styles/macos.css.
    const stage = within(card("Changed files")).getByLabelText("Stage src/edited.ts");
    expect(stage.className).not.toMatch(/scale|transform/);
    for (const button of card("Sync & stash").querySelectorAll("button")) {
      expect(button.className).not.toMatch(/scale|transform/);
    }
  });

  it("keeps every reachable control free of press motion", async () => {
    await renderPanel([UNSTAGED], true);

    // Source-level guard: the cards and the stash manager they open are all
    // colour-only, so no button may carry a scale/press-motion utility.
    const sources = await Promise.all([
      import("./GitOpsPanel.tsx?raw").then((m) => (m as { default: string }).default),
      import("./StashManager.tsx?raw").then((m) => (m as { default: string }).default),
      import("./ProjectCard.tsx?raw").then((m) => (m as { default: string }).default),
      import("./ui/primitives.tsx?raw").then((m) => (m as { default: string }).default),
    ]);
    for (const source of sources) {
      expect(source).not.toContain("active:scale");
      expect(source).not.toContain("active:translate");
    }
  });

  it("leaves press state to CSS instead of mirroring pointer events in state", async () => {
    await renderPanel([STAGED], true);

    const commit = within(card("Commit")).getByRole("button", { name: "Commit" });
    // Pressing is the browser's `:active`; wiring pointerdown into React would
    // re-render the panel on every press for a purely visual change.
    fireEvent.pointerDown(commit);
    expect(commit.className).not.toContain("is-active");
    fireEvent.pointerUp(commit);
    expect(commit.className).not.toContain("is-active");
  });

  it("marks a held-open disclosure with the toggle state, not the pressed shade", async () => {
    await renderPanel([STAGED], true);

    const preview = within(card("Commit")).getByLabelText("Preview staged diff");
    // The accessible name stays stable while the visible label flips to
    // "Hide Diff"; only the visual state changes.
    fireEvent.click(preview);
    expect(preview).toHaveTextContent("Hide Diff");
    // Toggle-on and pressed are different ideas; sharing a class made an open
    // "Hide Diff" button look permanently mid-click.
    expect(preview.className).toContain("is-on");
    expect(preview.className).not.toMatch(/\bis-active\b/);
  });

  it("gives the commit card a footer holding the default action", async () => {
    await renderPanel([STAGED], true);

    const commitCard = card("Commit");
    const commit = within(commitCard).getByRole("button", { name: "Commit" });
    expect(commit.className).toContain("mac-btn--accent");
    // Secondary controls stay secondary: only one accent in the group.
    expect(
      within(commitCard).getByLabelText("Preview staged diff").className,
    ).not.toContain("mac-btn--accent");
    expect(commitCard.querySelector(".border-t")).not.toBeNull();
  });

  it("shows the file count as card meta and keeps the buckets inside the card", async () => {
    await renderPanel([STAGED, UNSTAGED], true);

    const filesCard = card("Changed files");
    expect(within(filesCard).getByText("2 files")).toBeInTheDocument();
    expect(within(filesCard).getByRole("group", { name: "Staged" })).toBeInTheDocument();
    expect(within(filesCard).getByRole("group", { name: "Unstaged" })).toBeInTheDocument();
    // The list is no longer its own bordered box inside the card.
    expect(screen.getByTestId("gitops-file-list").className).not.toContain("border");
  });

  it("mounts the staged diff as a fourth card only while previewing", async () => {
    await renderPanel([STAGED], true);

    expect(screen.queryByRole("heading", { level: 3, name: /Staged Changes/ })).toBeNull();
    fireEvent.click(screen.getByLabelText("Preview staged diff"));

    await waitFor(() => expect(gitGetStagedDiff).toHaveBeenCalledWith("/repos/x"));
    const diffCard = card("Staged Changes");
    expect(diffCard).toBeInTheDocument();
    expect(within(diffCard).getByLabelText("Refresh diff")).toBeInTheDocument();
    expect(await within(diffCard).findByText(/\+added line/)).toBeInTheDocument();

    fireEvent.click(screen.getByTitle("Preview staged diff"));
    await waitFor(() =>
      expect(screen.queryByRole("heading", { level: 3, name: /Staged Changes/ })).toBeNull()
    );
  });

  it("uses the two-column card grid only in the wide layout", async () => {
    await renderPanel([STAGED], true);
    const wide = screen.getByTestId("gitops-body-grid");
    expect(wide.className).toContain("md:grid-cols-2");
    cleanup();

    // Narrow views (list / compact / table) fall back to one column.
    vi.mocked(gitGetFiles).mockClear();
    render(<GitOpsPanel path="/repos/x" onRefresh={noop} onSuccess={noop} onError={noop} />);
    fireEvent.click(screen.getByLabelText("Toggle git operations"));
    // The narrow panel reads files asynchronously; the grid exists as soon as
    // the body mounts, so assert on it directly.
    expect(await screen.findByTestId("gitops-body-grid")).toBeInTheDocument();
    const narrow = screen.getByTestId("gitops-body-grid");
    expect(narrow.className).toContain("grid-cols-1");
    expect(narrow.className).not.toContain("md:grid-cols-2");
  });
});
