import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { open } from "@tauri-apps/plugin-dialog";
import type {
  ProjectDetail,
  ProjectStats,
  AppSettings,
  BatchResult,
  BranchCompareResult,
  BranchDiff,
  CommitInfo,
  Group,
  GitFileEntry,
  GitignoreTemplate,
  GitHook,
  GitOperationState,
  MergeResult,
  ReviewResult,
  StashInfo,
  SubmoduleInfo,
  TagInfo,
  WorktreeInfo,
  OperationPreview,
  OperationTarget,
  UpdateTaskWorkspaceInput,
  UpdateTaskWorkspaceEntryInput,
  TaskWorkspaceDetail,
  TaskWorkspace,
  TaskWorkspacePlan,
  TaskWorkspaceExecution,
  TaskWorkspaceOutcome,
  CreateTaskWorkspaceInput,
  FileDiffStats,
  BlameLine,
  BackgroundStatus,
  BranchHealthReport,
  SearchResult,
  FileCommitEntry,
  LogEntry,
  BisectState,
  GitNotification,
  SearchOptions,
  ProjectDiffSummary,
  BulkImportResult,
  ImportResult,
  ReflogEntry,
  RemoteInfo,
  ProjectScript,
  RunPreset,
  RunPresetItem,
  DestructiveOpKind,
  DestructiveOpRecord,
  PreOpSnapshot,
  TaskSnapshot,
} from "./types";
import type { TerminalSessionState } from "./terminalTabs";

// ── Undo tracking ─────────────────────────────────────────────────────────
//
// Destructive git wrappers capture the pre-op HEAD/branch (refresh_project
// resolves HEAD the way git rev-parse does) before running, so the UI can
// offer "undo last operation" once they complete.

export type DestructiveOpListener = (record: DestructiveOpRecord) => void;

let destructiveOpListener: DestructiveOpListener | null = null;
let undoRecordingEnabled = true;
let destructiveOpSeq = 0;

export function setDestructiveOpRecorder(listener: DestructiveOpListener | null): void {
  destructiveOpListener = listener;
}

/** Run an operation (e.g. an undo itself) without recording a new undo entry. */
export async function runWithoutUndoRecording<T>(run: () => Promise<T>): Promise<T> {
  undoRecordingEnabled = false;
  try {
    return await run();
  } finally {
    undoRecordingEnabled = true;
  }
}

async function capturePreOpSnapshot(path: string): Promise<PreOpSnapshot> {
  try {
    const detail = await refreshProject(path);
    const branch = detail.current_branch;
    return {
      head: detail.project.last_commit_hash ?? null,
      branch: branch && !branch.startsWith("(") ? branch : null,
    };
  } catch {
    return { head: null, branch: null };
  }
}

async function trackDestructiveOp<T>(
  kind: DestructiveOpKind,
  path: string,
  run: () => Promise<T>
): Promise<T> {
  if (!undoRecordingEnabled || !destructiveOpListener) return run();
  const pre = await capturePreOpSnapshot(path);
  const result = await run();
  destructiveOpListener({ id: ++destructiveOpSeq, kind, path, pre, at: Date.now() });
  return result;
}

// ── Projects ────────────────────────────────────────────────────────────

export async function addProject(path: string, groupId: string): Promise<ProjectDetail> {
  return invoke("add_project", { path, groupId });
}

export async function removeProject(id: string): Promise<void> {
  return invoke("remove_project", { id });
}

export async function listProjects(): Promise<ProjectDetail[]> {
  return invoke("list_projects");
}

/// P1 §9: the backend owns the workspace-file dialog; `filePath` is only a
/// start-directory hint and `null` means "let the backend pick". A `null`
/// result means the user cancelled the native dialog.
export async function importWorkspace(
  filePath: string | null,
  groupId: string
): Promise<ProjectDetail[] | null> {
  return invoke("import_workspace", { filePath, groupId });
}

/// P1 §9: the backend owns the folder dialog (the initialized directory is the
/// one the user picks there). `path` is only a hint. `null` result = cancelled.
export async function initGitProject(
  path: string | null,
  name: string,
  groupId: string
): Promise<ProjectDetail | null> {
  return invoke("init_git_project", { path, name, groupId });
}

export async function exportProjects(): Promise<string> {
  return invoke("export_projects");
}

export async function importProjects(json: string, groupId: string): Promise<ProjectDetail[]> {
  return invoke("import_projects", { json, groupId });
}

/**
 * GATE D2: the destination is chosen by a **backend-owned native dialog**. The
 * renderer used to call the `fs` plugin's `writeTextFile` with its own path,
 * which was an arbitrary-file-write primitive. Returns the path actually
 * written, or `null` when the user cancelled.
 */
export async function exportProjectsFile(): Promise<string | null> {
  return invoke("export_projects_file", {});
}

/**
 * GATE D2: the source is chosen by a **backend-owned native dialog**. Returns
 * the file's JSON so the renderer can preview it before importing, or `null`
 * when the user cancelled. The renderer never supplies a path, so this cannot
 * read arbitrary files.
 */
export async function importProjectsFile(): Promise<string | null> {
  return invoke("import_projects_file", {});
}

/**
 * GATE D2: the destination is chosen by a **backend-owned native dialog**, never
 * by the renderer. The parameter is deliberately absent so the type system
 * prevents a caller from supplying a path. Returns the path the backend actually
 * wrote, or `null` when the user cancelled.
 */
export async function exportAllSettings(): Promise<string | null> {
  return invoke("export_all_settings", {});
}

/**
 * GATE D2: the source is chosen by a **backend-owned native dialog**, never by
 * the renderer — hence no parameter. Returns `null` when the user cancelled,
 * which is not an error.
 */
export async function importAllSettings(): Promise<ImportResult | null> {
  return invoke<ImportResult | null>("import_all_settings", {});
}

/// P1 §9: scanning is authorized by a backend-owned native folder dialog;
/// `path` is only a hint. `null` result means the user cancelled.
export async function scanDirectoryForRepos(path?: string | null): Promise<string[] | null> {
  return invoke("scan_directory_for_repos", { path: path ?? null });
}

export async function bulkImportProjects(paths: string[], groupId: string): Promise<BulkImportResult> {
  return invoke("bulk_import_projects", { paths, groupId });
}

// ── Git Operations ──────────────────────────────────────────────────────

export async function switchBranch(path: string, branch: string): Promise<ProjectDetail> {
  return trackDestructiveOp("checkout", path, () => invoke("switch_branch", { path, branch }));
}

export async function refreshProject(path: string): Promise<ProjectDetail> {
  return invoke("refresh_project", { path });
}

export interface GitLogFilters {
  author?: string;
  message_contains?: string;
  since?: number;
  until?: number;
}

export async function gitGetLog(
  path: string,
  limit?: number,
  offset?: number,
  filters?: GitLogFilters,
): Promise<CommitInfo[]> {
  return invoke("git_get_log", {
    path,
    limit,
    offset,
    author: filters?.author ?? null,
    message_contains: filters?.message_contains ?? null,
    since: filters?.since ?? null,
    until: filters?.until ?? null,
  });
}

export async function gitGetFiles(path: string): Promise<GitFileEntry[]> {
  return invoke("git_get_files", { path });
}

export async function gitStageFile(path: string, file: string): Promise<void> {
  return invoke("git_stage_file", { path, file });
}

export async function gitUnstageFile(path: string, file: string): Promise<void> {
  return invoke("git_unstage_file", { path, file });
}

export async function gitDiscardFile(path: string, file: string): Promise<void> {
  return invoke("git_discard_file", { path, file });
}

export async function gitStageAll(path: string): Promise<void> {
  return invoke("git_stage_all", { path });
}

export async function gitUnstageAll(path: string): Promise<void> {
  return invoke("git_unstage_all", { path });
}

export async function gitGetStagedDiff(path: string): Promise<string> {
  return invoke("git_get_staged_diff", { path });
}

export async function gitCommit(path: string, message: string): Promise<string> {
  return invoke("git_commit", { path, message });
}

export async function gitPush(path: string, branch?: string, forceWithLease?: boolean): Promise<string> {
  return invoke("git_push", { path, branch, forceWithLease: forceWithLease ?? false });
}

export async function gitPull(path: string): Promise<string> {
  return invoke("git_pull", { path });
}

export async function gitFetch(path: string): Promise<string> {
  return invoke("git_fetch", { path });
}

export async function syncProject(path: string): Promise<string> {
  return invoke("sync_project", { path });
}

export async function syncAll(groupId?: string): Promise<void> {
  return invoke("sync_all", { groupId: groupId ?? null });
}

export async function gitStash(path: string, message?: string, includeUntracked?: boolean): Promise<string> {
  return invoke("git_stash", { path, message: message ?? null, includeUntracked: includeUntracked ?? false });
}

export async function gitStashApply(path: string, index: number): Promise<string> {
  return invoke("git_stash_apply", { path, index });
}

export async function gitStashPop(path: string, index?: number): Promise<string> {
  return invoke("git_stash_pop", { path, index: index ?? null });
}

export async function gitStashShow(path: string, index: number): Promise<string> {
  return invoke("git_stash_show", { path, index });
}

export async function gitStashList(path: string): Promise<StashInfo[]> {
  return invoke("git_stash_list", { path });
}

export async function gitStashDrop(path: string, index: number): Promise<void> {
  return invoke("git_stash_drop", { path, index });
}

/** Outcomes of a cancellation request, mirroring the Rust `CancelOutcome`. */
export type CancelOutcome =
  | "signalled"
  | "already_signalled"
  | "not_owner"
  | "not_cancellable"
  | "already_terminal"
  | "not_found";

export async function cancelGitOp(id: number): Promise<CancelOutcome> {
  return invoke("cancel_git_op", { id });
}

// ── Branch Management ───────────────────────────────────────────────────

export async function createBranch(path: string, name: string, fromBranch?: string): Promise<void> {
  return invoke("create_branch", { path, name, fromBranch });
}

export async function deleteBranch(path: string, name: string): Promise<void> {
  return invoke("delete_branch", { path, name });
}

export async function mergeBranch(path: string, branch: string, strategy?: string): Promise<MergeResult> {
  return trackDestructiveOp("merge", path, () =>
    invoke("merge_branch", { path, branch, strategy: strategy || null })
  );
}


export async function gitListConflicts(path: string): Promise<string[]> {
  return invoke("git_list_conflicts", { path });
}

export async function gitResolveConflict(path: string, filePath: string, resolution: string): Promise<void> {
  return invoke("git_resolve_conflict", { path, filePath, resolution });
}

export async function gitAbortMerge(path: string): Promise<string> {
  return invoke("git_abort_merge", { path });
}

export async function gitAbortCherryPick(path: string): Promise<string> {
  return invoke("git_abort_cherry_pick", { path });
}

export async function gitMergeContinue(path: string): Promise<string> {
  return invoke("git_merge_continue", { path });
}

export async function gitCherryPickContinue(path: string): Promise<string> {
  return invoke("git_cherry_pick_continue", { path });
}

export async function gitCleanPreview(path: string, includeIgnored?: boolean): Promise<string[]> {
  return invoke("git_clean_preview", { path, includeIgnored: includeIgnored ?? false });
}

export async function gitCleanExecute(path: string, includeIgnored?: boolean): Promise<string[]> {
  return invoke("git_clean_execute", { path, includeIgnored: includeIgnored ?? false });
}

export async function gitBisectStart(path: string, good: string, bad: string): Promise<BisectState> {
  return invoke("git_bisect_start", { path, good, bad });
}

export async function gitBisectGood(path: string): Promise<BisectState> {
  return invoke("git_bisect_good", { path });
}

export async function gitBisectBad(path: string): Promise<BisectState> {
  return invoke("git_bisect_bad", { path });
}

export async function gitBisectReset(path: string): Promise<void> {
  return invoke("git_bisect_reset", { path });
}

export async function gitBisectStatus(path: string): Promise<BisectState | null> {
  return invoke("git_bisect_status", { path });
}

export async function gitLog(path: string, maxCount?: number): Promise<LogEntry[]> {
  return invoke("git_log", { path, maxCount: maxCount ?? null });
}

export async function gitFileHistory(path: string, filePath: string, maxCount?: number): Promise<FileCommitEntry[]> {
  return invoke("git_file_history", { path, filePath, maxCount: maxCount ?? null });
}
export async function gitCompareBranches(path: string, branchA: string, branchB: string): Promise<BranchCompareResult> {
  return invoke("git_compare_branches", { path, branchA, branchB });
}

// ── Tag Management ─────────────────────────────────────────────────────

export async function gitListTags(path: string): Promise<TagInfo[]> {
  return invoke("git_list_tags", { path });
}

export async function gitCreateTag(path: string, name: string, message?: string): Promise<void> {
  return invoke("git_create_tag", { path, name, message: message ?? null });
}

export async function gitDeleteTag(path: string, name: string): Promise<void> {
  return invoke("git_delete_tag", { path, name });
}

export async function gitPushTag(path: string, name: string, remote?: string): Promise<void> {
  return invoke("git_push_tag", { path, name, remote: remote ?? null });
}

// ── Remote Management ─────────────────────────────────────────────────

export async function gitListRemotes(path: string): Promise<RemoteInfo[]> {
  return invoke("git_list_remotes", { path });
}

export async function gitAddRemote(path: string, name: string, url: string): Promise<void> {
  return invoke("git_add_remote", { path, name, url });
}

export async function gitRemoveRemote(path: string, name: string): Promise<void> {
  return invoke("git_remove_remote", { path, name });
}

export async function gitSetRemoteUrl(path: string, name: string, url: string): Promise<void> {
  return invoke("git_set_remote_url", { path, name, url });
}

// ── Worktree Management ─────────────────────────────────────────────────

export async function gitListWorktrees(path: string): Promise<WorktreeInfo[]> {
  return invoke("git_list_worktrees", { path });
}

export async function gitAddWorktree(
  path: string,
  name: string,
  branch?: string,
  createBranch?: boolean
): Promise<WorktreeInfo> {
  return invoke("git_add_worktree", {
    path,
    name,
    branch: branch ?? null,
    createBranch: createBranch ?? false,
  });
}

export async function gitRemoveWorktree(path: string, name: string): Promise<void> {
  return invoke("git_remove_worktree", { path, name });
}

export async function gitPruneWorktrees(path: string): Promise<string[]> {
  return invoke("git_prune_worktrees", { path });
}

// ── Submodule Management ────────────────────────────────────────────────

export async function gitListSubmodules(path: string): Promise<SubmoduleInfo[]> {
  return invoke("git_list_submodules", { path });
}

export async function gitUpdateSubmodule(path: string, name: string): Promise<string> {
  return invoke("git_update_submodule", { path, name });
}

export async function gitInitSubmodules(path: string): Promise<string> {
  return invoke("git_init_submodules", { path });
}

// ── Cherry-pick / Rebase ──────────────────────────────────────────────

export async function gitCherryPick(path: string, commitHash: string): Promise<MergeResult> {
  return trackDestructiveOp("cherry_pick", path, () => invoke("git_cherry_pick", { path, commitHash }));
}

export async function gitCherryPickRange(path: string, from: string, to: string): Promise<MergeResult> {
  return trackDestructiveOp("cherry_pick", path, () => invoke("git_cherry_pick_range", { path, from, to }));
}

// ── Patch Operations ─────────────────────────────────────────────────

export async function gitCreatePatch(path: string, commitHash: string): Promise<string> {
  return invoke("git_create_patch", { path, commitHash });
}

export async function gitCheckPatch(path: string, patchContent: string): Promise<string> {
  return invoke("git_check_patch", { path, patchContent });
}

export async function gitApplyPatch(path: string, patchContent: string): Promise<string> {
  return invoke("git_apply_patch", { path, patchContent });
}

export async function gitSquashCommits(path: string, n: number, message?: string): Promise<MergeResult> {
  return trackDestructiveOp("squash", path, () => invoke("git_squash_commits", { path, n, message: message ?? null }));
}

export async function gitRebase(path: string, ontoBranch: string): Promise<MergeResult> {
  return trackDestructiveOp("rebase", path, () => invoke("git_rebase", { path, ontoBranch }));
}

export async function gitRewordCommit(path: string, commitHash: string, newMessage: string): Promise<string> {
  return trackDestructiveOp("reword", path, () => invoke("git_reword_commit", { path, commitHash, newMessage }));
}

export async function gitDropCommit(path: string, commitHash: string): Promise<string> {
  return trackDestructiveOp("drop", path, () => invoke("git_drop_commit", { path, commitHash }));
}

export async function gitRevertCommit(path: string, commitHash: string): Promise<MergeResult> {
  return trackDestructiveOp("revert", path, () => invoke("git_revert_commit", { path, commitHash }));
}

export async function gitAmendCommit(path: string, message?: string): Promise<string> {
  return trackDestructiveOp("amend", path, () => invoke("git_amend_commit", { path, message: message ?? null }));
}

export async function gitOperationState(path: string): Promise<GitOperationState> {
  return invoke("git_operation_state", { path });
}

export async function gitRebaseContinue(path: string): Promise<string> {
  return invoke("git_rebase_continue", { path });
}

export async function gitRebaseSkip(path: string): Promise<string> {
  return invoke("git_rebase_skip", { path });
}

export async function gitRebaseAbort(path: string): Promise<string> {
  return invoke("git_rebase_abort", { path });
}

export async function gitRevertContinue(path: string): Promise<string> {
  return invoke("git_revert_continue", { path });
}

export async function gitRevertAbort(path: string): Promise<string> {
  return invoke("git_revert_abort", { path });
}

export async function gitDeleteRemoteBranch(path: string, remote: string, branch: string): Promise<string> {
  return invoke("git_delete_remote_branch", { path, remote, branch });
}

export async function gitReset(path: string, target: string, mode: string): Promise<string> {
  return trackDestructiveOp("reset", path, () => invoke("git_reset", { path, target, mode }));
}

// ── Batch Operations ────────────────────────────────────────────────────

export async function fetchAll(groupId?: string): Promise<void> {
  return invoke("fetch_all", { groupId: groupId ?? null });
}

export async function gitAutoFetchAll(): Promise<void> {
  return invoke("git_auto_fetch_all");
}

export async function pullAll(groupId?: string): Promise<void> {
  return invoke("pull_all", { groupId: groupId ?? null });
}

export async function pushAll(groupId?: string): Promise<void> {
  return invoke("push_all", { groupId: groupId ?? null });
}

export async function pullBehind(groupId?: string): Promise<void> {
  return invoke("pull_behind", { groupId: groupId ?? null });
}

export async function pushAhead(groupId?: string): Promise<void> {
  return invoke("push_ahead", { groupId: groupId ?? null });
}

// ── Diff ──────────────────────────────────────────────────────────────────

export async function getFileDiff(path: string, filePath: string, staged?: boolean): Promise<string> {
  return invoke("get_file_diff", { path, filePath, staged: staged ?? false });
}

export async function getFileDiffStats(path: string, filePath: string, staged?: boolean): Promise<FileDiffStats> {
  return invoke("get_file_diff_stats", { path, filePath, staged: staged ?? false });
}

export async function blameFile(path: string, filePath: string): Promise<BlameLine[]> {
  return invoke("blame_file", { path, filePath });
}

// ── Groups ──────────────────────────────────────────────────────────────

export async function createGroup(name: string, color?: string): Promise<Group> {
  return invoke("create_group", { name, color });
}

export async function listGroups(): Promise<Group[]> {
  return invoke("list_groups");
}

export async function deleteGroup(id: string): Promise<void> {
  return invoke("delete_group", { id });
}

export async function assignToGroup(projectId: string, groupId: string): Promise<void> {
  return invoke("assign_to_group", { projectId, groupId });
}

export async function updateGroup(group: Group): Promise<Group> {
  return invoke("update_group", { group });
}

export async function setProjectAlias(id: string, alias: string): Promise<void> {
  return invoke("set_project_alias", { id, alias });
}

export async function setProjectColor(id: string, color: string | null): Promise<void> {
  return invoke("set_project_color", { id, color });
}

export async function setProjectDescription(id: string, description: string | null): Promise<void> {
  return invoke("set_project_description", { id, description });
}

export async function setProjectNotes(id: string, notes: string | null): Promise<void> {
  return invoke("set_project_notes", { id, notes });
}

export async function reorderProjects(orderedIds: string[]): Promise<void> {
  return invoke("reorder_projects", { orderedIds });
}

export async function getReadmePreview(path: string): Promise<string | null> {
  return invoke("get_readme_preview", { path });
}

// ── Terminal / Open ─────────────────────────────────────────────────────

export async function openInTerminal(path: string): Promise<void> {
  return invoke("open_in_terminal", { path });
}

export async function terminalOpen(
  cwd: string,
  cols: number,
  rows: number,
  opts: { title?: string; projectTitle?: string; command?: string } = {}
): Promise<TerminalSessionState> {
  return invoke("terminal_open", {
    cwd,
    cols,
    rows,
    title: opts.title,
    projectTitle: opts.projectTitle,
    command: opts.command,
  });
}

export async function terminalList(): Promise<TerminalSessionState[]> {
  return invoke("terminal_list");
}

/** The tab currently in front, shared by every window (`null` before any selection). */
export async function terminalGetActive(): Promise<string | null> {
  return invoke("terminal_get_active");
}

/** Reports this window's active tab so the backend can broadcast it to the others. */
export async function terminalSetActive(id: string): Promise<void> {
  return invoke("terminal_set_active", { id });
}

/** Persists the shared tab order (drag-reorder) for every window. */
export async function terminalReorder(orderedIds: string[]): Promise<void> {
  return invoke("terminal_reorder", { orderedIds });
}

export async function terminalWrite(id: string, data: string): Promise<void> {
  return invoke("terminal_write", { id, data });
}

export async function terminalResize(id: string, cols: number, rows: number): Promise<void> {
  return invoke("terminal_resize", { id, cols, rows });
}

/** Mirrors a shell's own OSC title report into the shared tab list. */
export async function terminalSetTitle(id: string, title: string): Promise<void> {
  return invoke("terminal_set_title", { id, title });
}

export async function terminalClose(id: string): Promise<void> {
  return invoke("terminal_close", { id });
}

export async function terminalWindowDismiss(): Promise<void> {
  return invoke("terminal_window_dismiss");
}

/** Chrome-style resource snapshot for the in-app task manager. */
export async function taskManagerSnapshot(): Promise<TaskSnapshot> {
  return invoke("task_manager_snapshot");
}

export async function listProjectScripts(path: string): Promise<ProjectScript[]> {
  return invoke("list_project_scripts", { path });
}

export async function createRunPreset(name: string, items: RunPresetItem[]): Promise<RunPreset> {
  return invoke("create_run_preset", { name, items });
}

export async function listRunPresets(): Promise<RunPreset[]> {
  return invoke("list_run_presets");
}

export async function deleteRunPreset(id: string): Promise<void> {
  return invoke("delete_run_preset", { id });
}

export async function openInFinder(path: string): Promise<void> {
  return invoke("open_in_finder", { path });
}

export async function openInVscode(path: string): Promise<void> {
  return invoke("open_in_vscode", { path });
}

// ── Settings ────────────────────────────────────────────────────────────

export async function getSettings(): Promise<AppSettings> {
  return invoke("get_settings");
}

export async function updateSettings(settings: AppSettings): Promise<AppSettings> {
  return invoke("update_settings", { newSettings: settings });
}

// ── File Dialog ─────────────────────────────────────────────────────────

export async function pickDirectory(): Promise<string | null> {
  return open({ directory: true });
}

export async function pickWorkspaceFile(): Promise<string | null> {
  return open({
    filters: [{ name: "Workspace", extensions: ["code-workspace"] }],
  });
}

export async function pickPatchFile(): Promise<string | null> {
  return open({
    filters: [{ name: "Patch", extensions: ["patch", "diff"] }],
  });
}

/**
 * GATE D2: file access is scoped by the backend to a registered project root.
 * `projectPath` must be a registered project and `file` must be a relative path
 * inside it; the backend canonicalizes the root, refuses traversal, refuses
 * symlinks (including a symlinked final component, via O_NOFOLLOW) and verifies
 * the opened handle before any byte is written.
 */
export async function readRepoFileText(projectPath: string, file: string): Promise<string> {
  return invoke("read_file_text", { projectPath, file });
}

export async function writeRepoFileText(
  projectPath: string,
  file: string,
  content: string
): Promise<void> {
  return invoke("write_repo_file_text", { projectPath, file, content });
}

export async function updateSettingsPartial(patch: Partial<AppSettings>): Promise<AppSettings> {
  return invoke("update_settings_partial", { patch });
}

export async function rebuildTrayMenu(): Promise<void> {
  return invoke("rebuild_tray_menu");
}

export async function setLlmApiKey(key: string): Promise<void> {
  return invoke("set_llm_api_key", { key });
}

export interface LlmKeyStatus {
  has_key: boolean;
  key_in_keychain: boolean;
}

export async function getLlmApiKey(): Promise<LlmKeyStatus> {
  return invoke("get_llm_api_key");
}

// ── AI Code Review ────────────────────────────────────────────────────

export async function getBranchDiff(
  path: string,
  baseBranch: string,
  headBranch: string
): Promise<BranchDiff> {
  return invoke("get_branch_diff", { path, baseBranch, headBranch });
}

export async function aiReview(
  path: string,
  baseBranch: string,
  headBranch: string
): Promise<ReviewResult> {
  return invoke("ai_review", { path, baseBranch, headBranch });
}

export async function aiReviewStreaming(
  path: string,
  baseBranch: string,
  headBranch: string
): Promise<ReviewResult> {
  return invoke("ai_review_streaming", { path, baseBranch, headBranch });
}

/** Model ids offered by an OpenAI-compatible endpoint (`GET {base}/models`). */
export async function listLlmModels(endpoint: string, apiKey?: string): Promise<string[]> {
  return invoke("list_llm_models", { endpoint, apiKey: apiKey || null });
}

export async function generateCommitMsg(path: string): Promise<string> {
  return invoke("generate_commit_msg", { path });
}

export async function listReviews(path: string): Promise<ReviewResult[]> {
  return invoke("list_reviews", { path });
}

export async function deleteReview(id: string): Promise<void> {
  return invoke("delete_review", { id });
}

// ── Background Refresh ─────────────────────────────────────────────────

export async function pauseBackgroundRefresh(): Promise<void> {
  return invoke("pause_background_refresh");
}

export async function resumeBackgroundRefresh(): Promise<void> {
  return invoke("resume_background_refresh");
}

export async function setBackgroundInterval(secs: number): Promise<void> {
  return invoke("set_background_interval", { secs });
}

export async function getBackgroundStatus(): Promise<BackgroundStatus> {
  return invoke("get_background_status");
}

// ── Branch Health ──────────────────────────────────────────────────────

export async function analyzeBranchHealth(path: string): Promise<BranchHealthReport> {
  return invoke("analyze_branch_health", { path });
}

export async function deleteMergedBranches(path: string, branches: string[]): Promise<BatchResult[]> {
  return invoke("delete_merged_branches", { path, branches });
}

// ── Global Search ─────────────────────────────────────────────────────

export async function searchContent(query: string, options?: SearchOptions): Promise<SearchResult[]> {
  return invoke("search_content", { query, options: options ?? null });
}

// ── Notifications ────────────────────────────────────────────────────

export async function getNotifications(): Promise<GitNotification[]> {
  return invoke("get_notifications");
}

export async function markNotificationRead(id: string): Promise<void> {
  return invoke("mark_notification_read", { id });
}

export async function clearNotifications(): Promise<void> {
  return invoke("clear_notifications");
}

export async function getUnreadCount(): Promise<number> {
  return invoke("get_unread_count");
}

// ── Custom Commands ────────────────────────────────────────────────

import type { CustomCommand } from "./types";

export async function createCustomCommand(
  name: string,
  command: string,
  shortcut?: string,
  projectPath?: string | null,
): Promise<CustomCommand> {
  return invoke("create_custom_command", { name, command, shortcut, projectPath });
}

export async function listCustomCommands(): Promise<CustomCommand[]> {
  return invoke("list_custom_commands");
}

export async function deleteCustomCommand(id: string): Promise<void> {
  return invoke("delete_custom_command", { id });
}

// ── Operation Log ──────────────────────────────────────────────────

import type { OperationLogEntry } from "./types";

export async function logOperation(
  operationType: string,
  projectPath: string,
  projectName?: string,
  details?: string,
  status?: string,
  errorMessage?: string,
): Promise<void> {
  return invoke("log_operation", {
    operationType,
    projectPath,
    projectName,
    details,
    status: status ?? "success",
    errorMessage,
  });
}

export async function getOperationLog(limit?: number): Promise<OperationLogEntry[]> {
  return invoke("get_operation_log", { limit });
}

// ── Quick Diff ───────────────────────────────────────────────────────

export async function gitQuickDiffAll(): Promise<ProjectDiffSummary[]> {
  return invoke("git_quick_diff_all");
}

// ── Project Stats ────────────────────────────────────────────────────

export async function getProjectStats(path: string): Promise<ProjectStats> {
  return invoke("get_project_stats", { path });
}

// ── Gitignore ──────────────────────────────────────────────────────

export async function getGitignore(path: string): Promise<string | null> {
  return invoke("get_gitignore", { path });
}

export async function saveGitignore(path: string, content: string): Promise<void> {
  return invoke("save_gitignore", { path, content });
}

export async function getGitignoreTemplates(): Promise<GitignoreTemplate[]> {
  return invoke("get_gitignore_templates");
}

// ── Git Hooks ──────────────────────────────────────────────────────

export async function listHooks(path: string): Promise<GitHook[]> {
  return invoke("list_hooks", { path });
}

export async function toggleHook(path: string, name: string, active: boolean): Promise<void> {
  return invoke("toggle_hook", { path, name, active });
}

export async function getHookContent(path: string, name: string): Promise<string> {
  return invoke("get_hook_content", { path, name });
}

// ── Archive ─────────────────────────────────────────────────────────

/**
 * Export a repository archive. The destination is chosen by the backend's own
 * native save dialog; the renderer cannot name a path. Resolves to the chosen
 * path, or `null` when the user cancels the dialog.
 */
export async function createArchive(
  path: string,
  format: string,
  refName?: string
): Promise<string | null> {
  return invoke("create_archive", { path, format, refName: refName ?? null });
}

// ── Reflog ─────────────────────────────────────────────────────────────

export async function gitGetReflog(path: string, maxCount?: number): Promise<ReflogEntry[]> {
  return invoke("git_get_reflog", { path, max_count: maxCount ?? null });
}

export async function gitCheckoutCommit(path: string, hash: string): Promise<void> {
  return trackDestructiveOp("checkout", path, () => invoke("git_checkout_commit", { path, hash }));
}

export interface IndexLockDiagnostic {
  /** "none" | "present" | "symlink" */
  state: string;
  lock_path: string;
  age_secs: number | null;
  /** Localized manual recovery instructions (close every Git client first). */
  recovery: string;
}

/**
 * Describe `.git/index.lock`. Read-only: Git Switcher never deletes a lock,
 * because an external Git client may still hold it.
 */
export async function gitIndexLockStatus(path: string): Promise<IndexLockDiagnostic> {
  return invoke("git_index_lock_status", { path });
}

// ── Drag & Drop ────────────────────────────────────────────────────────

export interface DragDropResult {
  imported: ProjectDetail[];
  skipped: number;
  errors: string[];
}

export function onDragDropEnter(callback: (paths: string[]) => void): Promise<() => void> {
  return listen<{ paths: string[]; x: number; y: number }>("drag-drop-enter", (e) => {
    callback(e.payload.paths);
  });
}

export function onDragDropLeave(callback: () => void): Promise<() => void> {
  return listen<null>("drag-drop-leave", () => {
    callback();
  });
}

export function onDragDropResult(callback: (result: DragDropResult) => void): Promise<() => void> {
  return listen<DragDropResult>("drag-drop-result", (e) => {
    callback(e.payload);
  });
}

// ── Live project changes (filesystem watcher) ──────────────────────────
// Emitted by the Rust `ProjectWatcher` (services/watcher.rs) a few hundred ms
// after external git activity (stash / commit / checkout / merge / …) touches a
// repository, carrying the paths of the projects that changed.
export interface ProjectsChangedPayload {
  paths: string[];
}

export function onProjectsChanged(callback: (paths: string[]) => void): Promise<() => void> {
  return listen<ProjectsChangedPayload>("projects-changed", (e) => {
    callback(e.payload?.paths ?? []);
  });
}

// ── Destructive operation policy ───────────────────────────────────────

export async function getOperationPreview(operation: string, targets: OperationTarget[]): Promise<OperationPreview> {
  return invoke("get_operation_preview", { operation, targets });
}

// ── Task Workspaces ────────────────────────────────────────────────────

export async function createTaskWorkspace(input: CreateTaskWorkspaceInput): Promise<TaskWorkspaceDetail> {
  return invoke("create_task_workspace", { input });
}

export async function listTaskWorkspaces(includeArchived = false): Promise<TaskWorkspace[]> {
  return invoke("list_task_workspaces", { includeArchived });
}

export async function getTaskWorkspace(id: string): Promise<TaskWorkspaceDetail> {
  return invoke("get_task_workspace", { id });
}

export async function updateTaskWorkspace(id: string, input: UpdateTaskWorkspaceInput): Promise<TaskWorkspace> {
  return invoke("update_task_workspace", { id, input });
}

export async function archiveTaskWorkspace(id: string): Promise<void> {
  return invoke("archive_task_workspace", { id });
}

export async function unarchiveTaskWorkspace(id: string): Promise<void> {
  return invoke("unarchive_task_workspace", { id });
}

export async function addTaskWorkspaceProject(workspaceId: string, projectId: string): Promise<TaskWorkspaceDetail> {
  return invoke("add_task_workspace_project", { workspaceId, projectId });
}

export async function removeTaskWorkspaceProject(workspaceId: string, entryId: string): Promise<TaskWorkspaceDetail> {
  return invoke("remove_task_workspace_project", { workspaceId, entryId });
}

export async function updateTaskWorkspaceEntry(workspaceId: string, entryId: string, input: UpdateTaskWorkspaceEntryInput): Promise<TaskWorkspaceDetail> {
  return invoke("update_task_workspace_entry", { workspaceId, entryId, input });
}

export async function preflightTaskWorkspace(workspaceId: string): Promise<TaskWorkspacePlan> {
  return invoke("preflight_task_workspace", { workspaceId });
}

export async function executeTaskWorkspacePlan(plan: TaskWorkspacePlan, continueOnFailure = false): Promise<TaskWorkspaceExecution> { return invoke("execute_task_workspace_plan", { plan, continueOnFailure }); }
export async function listTaskWorkspaceOutcomes(workspaceId: string): Promise<TaskWorkspaceOutcome[]> { return invoke("list_task_workspace_outcomes", { workspaceId }); }

export async function reorderTaskWorkspaceEntries(workspaceId: string, entryIds: string[]): Promise<TaskWorkspaceDetail> { return invoke("reorder_task_workspace_entries", { workspaceId, entryIds }); }

import type { GitCredential } from "./types";

export async function getGitCredentials(): Promise<GitCredential[]> {
  return invoke("get_git_credentials");
}

export async function upsertGitCredential(input: {
  id: string;
  project_path: string;
  remote_url: string;
  username: string;
  secret: string;
}): Promise<void> {
  return invoke("upsert_git_credential", {
    id: input.id,
    projectPath: input.project_path,
    remoteUrl: input.remote_url,
    username: input.username,
    secret: input.secret,
  });
}

export async function deleteGitCredential(id: string): Promise<void> {
  return invoke("delete_git_credential", { id });
}
