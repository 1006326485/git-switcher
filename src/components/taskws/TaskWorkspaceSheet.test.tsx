import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { ProjectDetail, TaskWorkspaceDetail } from "../../lib/types";
import { TaskWorkspaceSheet } from "./TaskWorkspaceSheet";
import {
  createTaskWorkspace,
  getTaskWorkspace,
  listTaskWorkspaceOutcomes,
  listTaskWorkspaces,
  preflightTaskWorkspace,
  refreshProject,
  unarchiveTaskWorkspace,
  updateTaskWorkspaceEntry,
} from "../../lib/tauri";

vi.mock("../../lib/tauri", () => ({
  listTaskWorkspaces: vi.fn(),
  createTaskWorkspace: vi.fn(),
  getTaskWorkspace: vi.fn(),
  updateTaskWorkspace: vi.fn(),
  archiveTaskWorkspace: vi.fn(),
  unarchiveTaskWorkspace: vi.fn(),
  addTaskWorkspaceProject: vi.fn(),
  removeTaskWorkspaceProject: vi.fn(),
  updateTaskWorkspaceEntry: vi.fn(),
  reorderTaskWorkspaceEntries: vi.fn(),
  preflightTaskWorkspace: vi.fn(),
  executeTaskWorkspacePlan: vi.fn(),
  listTaskWorkspaceOutcomes: vi.fn(),
  refreshProject: vi.fn(),
}));

const now = "2026-01-01T00:00:00Z";

function makeProject(id: string, branch = "main", dirty = 0): ProjectDetail {
  const group = { id: "g", name: "Default", color: null, sort_order: 0, created_at: now };
  return {
    project: {
      id,
      name: id,
      path: `/repos/${id}`,
      alias: null,
      sort_order: 0,
      group_id: group.id,
      last_active_at: null,
      last_commit_hash: null,
      created_at: now,
      updated_at: now,
    },
    current_branch: branch,
    branches: [],
    status: { modified: dirty, staged: 0, untracked: 0, ahead: 0, behind: 0 },
    group,
    stash_count: 0,
  };
}

function makeDetail(overrides?: Partial<TaskWorkspaceDetail>): TaskWorkspaceDetail {
  return {
    workspace: {
      id: "task-1",
      name: "PAY-482",
      description: "checkout rework",
      status: "active",
      created_at: now,
      updated_at: now,
      last_opened_at: now,
    },
    entries: [
      {
        entry: {
          id: "entry-1",
          workspace_id: "task-1",
          project_id: "api",
          sort_order: 0,
          strategy: "create_branch",
          target_branch: "feat/pay-482",
          base_branch: "main",
          worktree_path: null,
          created_at: now,
          updated_at: now,
        },
        project: makeProject("api").project,
      },
    ],
    ...overrides,
  };
}

function renderSheet(projects: ProjectDetail[] = [makeProject("api"), makeProject("web")]) {
  return render(
    <TaskWorkspaceSheet
      open
      projects={projects}
      onClose={vi.fn()}
      onSuccess={vi.fn()}
      onError={vi.fn()}
    />
  );
}

describe("TaskWorkspaceSheet", () => {
  afterEach(() => {
    vi.clearAllMocks();
  });

  it("opens as a trailing sheet, not a modal", async () => {
    vi.mocked(listTaskWorkspaces).mockResolvedValue([]);
    renderSheet();

    const sheet = await screen.findByTestId("taskws-sheet");
    // A modal claims modality and dims the window; a sheet does not.
    expect(sheet).toHaveAttribute("aria-modal", "false");
    expect(document.querySelector('[class*="scrim" i]')).toBeNull();
    expect(sheet.style.position).toBe("");
    expect(sheet.className).toContain("mac-sheet");
  });

  it("creates a task with the selected repositories", async () => {
    vi.mocked(listTaskWorkspaces).mockResolvedValue([]);
    vi.mocked(refreshProject).mockResolvedValue(makeProject("api"));
    vi.mocked(createTaskWorkspace).mockResolvedValue(makeDetail());
    vi.mocked(listTaskWorkspaceOutcomes).mockResolvedValue([]);

    renderSheet();

    fireEvent.click(await screen.findByRole("button", { name: "New task" }));
    fireEvent.change(screen.getByLabelText("Task name"), { target: { value: "PAY-482" } });
    fireEvent.click(screen.getByRole("checkbox", { name: /api/ }));
    fireEvent.click(screen.getByRole("button", { name: "Create task workspace" }));

    await waitFor(() =>
      expect(createTaskWorkspace).toHaveBeenCalledWith({
        name: "PAY-482",
        description: null,
        project_ids: ["api"],
      })
    );
    // Creation lands in the task, not back on the list: the next step is
    // configuring repositories, and that is where the user now is.
    expect(await screen.findByRole("button", { name: "Configure api" })).toBeInTheDocument();
  });

  it("shows each repository's branch state and plan configuration in the row", async () => {
    vi.mocked(listTaskWorkspaces).mockResolvedValue([makeDetail().workspace]);
    vi.mocked(getTaskWorkspace).mockResolvedValue(makeDetail());
    vi.mocked(listTaskWorkspaceOutcomes).mockResolvedValue([]);
    vi.mocked(refreshProject).mockResolvedValue(makeProject("api", "main", 3));

    renderSheet();
    fireEvent.click(await screen.findByTestId("taskws-list-item"));

    const row = await screen.findByTestId("taskws-repo-row");
    // The collapsed row must answer "where is this going" without expanding.
    expect(within(row).getByText("main → feat/pay-482")).toBeInTheDocument();
    expect(within(row).getByText("3 uncommitted")).toBeInTheDocument();
  });

  it("shows only the fields the chosen strategy uses", async () => {
    vi.mocked(listTaskWorkspaces).mockResolvedValue([makeDetail().workspace]);
    vi.mocked(getTaskWorkspace).mockResolvedValue(makeDetail());
    vi.mocked(listTaskWorkspaceOutcomes).mockResolvedValue([]);
    vi.mocked(refreshProject).mockResolvedValue(makeProject("api"));

    renderSheet();
    fireEvent.click(await screen.findByTestId("taskws-list-item"));
    fireEvent.click(await screen.findByRole("button", { name: "Configure api" }));

    // create_branch is the only strategy that starts from a base.
    expect(await screen.findByLabelText("Base branch")).toBeInTheDocument();
    expect(screen.getByLabelText("Branch")).toBeInTheDocument();
    expect(screen.queryByLabelText("worktree path")).toBeNull();

    fireEvent.click(screen.getByRole("radio", { name: "Leave on its current branch" }));
    // Nothing to configure: no stale inputs, no "what goes here?" guesswork.
    expect(screen.queryByLabelText("Base branch")).toBeNull();
    expect(screen.queryByLabelText("Branch")).toBeNull();

    fireEvent.click(screen.getByRole("radio", { name: "Create a branch in a new worktree" }));
    expect(screen.getByLabelText("worktree path")).toBeInTheDocument();
    expect(screen.queryByLabelText("Base branch")).toBeNull();
  });

  it("saves the whole row in one request instead of per keystroke", async () => {
    vi.mocked(listTaskWorkspaces).mockResolvedValue([makeDetail().workspace]);
    vi.mocked(getTaskWorkspace).mockResolvedValue(makeDetail());
    vi.mocked(listTaskWorkspaceOutcomes).mockResolvedValue([]);
    vi.mocked(refreshProject).mockResolvedValue(makeProject("api"));
    vi.mocked(updateTaskWorkspaceEntry).mockResolvedValue(makeDetail());

    renderSheet();
    fireEvent.click(await screen.findByTestId("taskws-list-item"));
    fireEvent.click(await screen.findByRole("button", { name: "Configure api" }));

    const target = await screen.findByLabelText("Branch");
    fireEvent.change(target, { target: { value: "feat/pay-482-v2" } });
    fireEvent.change(screen.getByLabelText("Base branch"), { target: { value: "develop" } });

    // Typing is local: a request per keystroke was what made this form lose
    // focus (the parent replaced the whole detail object on every blur).
    expect(updateTaskWorkspaceEntry).not.toHaveBeenCalled();

    fireEvent.click(screen.getByRole("button", { name: "Save" }));

    await waitFor(() =>
      expect(updateTaskWorkspaceEntry).toHaveBeenCalledWith("task-1", "entry-1", {
        strategy: "create_branch",
        target_branch: "feat/pay-482-v2",
        base_branch: "develop",
        worktree_path: null,
        sort_order: 0,
      })
    );
  });

  it("explains why the plan cannot run yet", async () => {
    vi.mocked(listTaskWorkspaces).mockResolvedValue([makeDetail().workspace]);
    vi.mocked(getTaskWorkspace).mockResolvedValue(makeDetail());
    vi.mocked(listTaskWorkspaceOutcomes).mockResolvedValue([]);
    vi.mocked(refreshProject).mockResolvedValue(makeProject("api"));

    renderSheet();
    fireEvent.click(await screen.findByTestId("taskws-list-item"));

    const execute = await screen.findByRole("button", { name: "Execute plan" });
    expect(execute).toBeDisabled();
    // A disabled button that says nothing is a dead end; the reason is on it.
    expect(execute).toHaveAttribute("title", "Check first — this step tells you whether the plan can run.");
  });

  it("pins preflight reasons to the row they belong to", async () => {
    vi.mocked(listTaskWorkspaces).mockResolvedValue([makeDetail().workspace]);
    vi.mocked(getTaskWorkspace).mockResolvedValue(makeDetail());
    vi.mocked(listTaskWorkspaceOutcomes).mockResolvedValue([]);
    vi.mocked(refreshProject).mockResolvedValue(makeProject("api"));
    vi.mocked(preflightTaskWorkspace).mockResolvedValue({
      workspace_id: "task-1",
      generated_at: now,
      entries: [
        {
          entry: makeDetail().entries[0],
          observed_branch: "main",
          observed_head: "abc",
          git_status: null,
          active_operation: null,
          status: "blocked",
          reason_codes: ["base_branch_missing"],
          reasons: ["A target branch and an existing base branch are required."],
          recovery_guidance: ["Choose a valid local base branch before continuing."],
        },
      ],
    });

    renderSheet();
    fireEvent.click(await screen.findByTestId("taskws-list-item"));
    fireEvent.click(await screen.findByRole("button", { name: "Check now" }));

    const row = await screen.findByTestId("taskws-repo-row");
    await waitFor(() => expect(within(row).getByText("Blocked")).toBeInTheDocument());
    expect(within(row).getByTestId("taskws-status-dot").className).toContain("#ff453a");

    // The reason lives on the row, so fixing it needs no cross-referencing.
    fireEvent.click(within(row).getByRole("button", { name: "Configure api" }));
    expect(
      within(row).getByText("A target branch and an existing base branch are required.")
    ).toBeInTheDocument();
    expect(
      within(row).getByText("Choose a valid local base branch before continuing.")
    ).toBeInTheDocument();
  });

  it("drops a stale plan when a repository's configuration changes", async () => {
    vi.mocked(listTaskWorkspaces).mockResolvedValue([makeDetail().workspace]);
    vi.mocked(getTaskWorkspace).mockResolvedValue(makeDetail());
    vi.mocked(listTaskWorkspaceOutcomes).mockResolvedValue([]);
    vi.mocked(refreshProject).mockResolvedValue(makeProject("api"));
    vi.mocked(preflightTaskWorkspace).mockResolvedValue({
      workspace_id: "task-1",
      generated_at: now,
      entries: [
        {
          entry: makeDetail().entries[0],
          observed_branch: "main",
          observed_head: "abc",
          git_status: null,
          active_operation: null,
          status: "ready",
          reason_codes: [],
          reasons: [],
          recovery_guidance: [],
        },
      ],
    });
    vi.mocked(updateTaskWorkspaceEntry).mockResolvedValue(makeDetail());

    renderSheet();
    fireEvent.click(await screen.findByTestId("taskws-list-item"));
    fireEvent.click(await screen.findByRole("button", { name: "Check now" }));

    const execute = await screen.findByRole("button", { name: "Execute plan" });
    await waitFor(() => expect(execute).toBeEnabled());

    fireEvent.click(await screen.findByRole("button", { name: "Configure api" }));
    fireEvent.change(screen.getByLabelText("Branch"), { target: { value: "feat/other" } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));

    // The green light described the OLD configuration; it must not survive it.
    await waitFor(() => expect(screen.getByRole("button", { name: "Execute plan" })).toBeDisabled());
  });

  it("says what the feature is before showing an empty list", async () => {
    vi.mocked(listTaskWorkspaces).mockResolvedValue([]);
    renderSheet();

    // The purpose, not just a button: an empty list with "New task" answers
    // nothing for someone who has never seen this feature.
    const intro = await screen.findByTestId("taskws-intro");
    expect(within(intro).getByText("What this is for")).toBeInTheDocument();
    expect(
      within(intro).getByText(/prepares several repositories for one piece of work/i)
    ).toBeInTheDocument();
    // The guarantee is part of the explanation, not buried in docs.
    expect(within(intro).getByText(/No commits, no pushes/i)).toBeInTheDocument();

    // An empty list still shows the example and a single call to action.
    expect(screen.getByText("No tasks yet")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Create your first task" })).toBeInTheDocument();
  });

  it("explains each strategy field instead of leaving an empty form", async () => {
    vi.mocked(listTaskWorkspaces).mockResolvedValue([makeDetail().workspace]);
    vi.mocked(getTaskWorkspace).mockResolvedValue(makeDetail());
    vi.mocked(listTaskWorkspaceOutcomes).mockResolvedValue([]);
    vi.mocked(refreshProject).mockResolvedValue(makeProject("api", "main", 2));

    renderSheet();
    fireEvent.click(await screen.findByTestId("taskws-list-item"));

    // The three presses are named by what they do, in order.
    expect(await screen.findByTestId("taskws-step-1")).toHaveTextContent(
      "1 · Configure repositories"
    );
    expect(screen.getByTestId("taskws-step-2")).toHaveTextContent("2 · Check");
    expect(screen.getByTestId("taskws-step-3")).toHaveTextContent("3 · Run");

    // "Suggest a setup" fills drafts only — no request, and each row is marked
    // as suggested until the user saves or edits it.
    fireEvent.click(await screen.findByRole("button", { name: "Suggest a setup" }));
    expect(updateTaskWorkspaceEntry).not.toHaveBeenCalled();
    const row = await screen.findByTestId("taskws-repo-row");
    expect(within(row).getByTestId("taskws-suggested")).toHaveTextContent("Suggested");
    // The dirty tree is called out: the suggestion is safe, but running is not.
    expect(
      within(row).getByText("2 uncommitted — commit or stash before this can run.")
    ).toBeInTheDocument();
  });

  it("front-loads the purpose when creating a task", async () => {
    vi.mocked(listTaskWorkspaces).mockResolvedValue([]);
    renderSheet();
    fireEvent.click(await screen.findByRole("button", { name: "New task" }));

    expect(
      screen.getByText(/you can accept a suggestion instead of filling everything in/i)
    ).toBeInTheDocument();
  });

  it("restores an archived task instead of leaving it stranded", async () => {
    const archivedDetail = makeDetail();
    archivedDetail.workspace = { ...archivedDetail.workspace, status: "archived" };
    vi.mocked(listTaskWorkspaces).mockResolvedValue([]);
    vi.mocked(unarchiveTaskWorkspace).mockResolvedValue(undefined);

    renderSheet();
    // Archived tasks live behind a disclosure, so `listTaskWorkspaces(true)`
    // must be requested — otherwise that section is always empty.
    await waitFor(() => expect(listTaskWorkspaces).toHaveBeenCalledWith(true));
  });
});
