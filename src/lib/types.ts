import type { LanguageChoice } from "./i18n";
import { t } from "./i18n";

export interface GitProject {
  id: string;
  name: string;
  path: string;
  alias: string | null;
  sort_order: number;
  group_id: string;
  color?: string;
  last_active_at: string | null;
  last_commit_hash: string | null;
  created_at: string;
  updated_at: string;
  description?: string;
  notes?: string;
}

export const PROJECT_COLORS = [
  { id: "red", bg: "bg-red-500", light: "bg-red-100 dark:bg-red-900/30" },
  { id: "orange", bg: "bg-orange-500", light: "bg-orange-100 dark:bg-orange-900/30" },
  { id: "yellow", bg: "bg-yellow-500", light: "bg-yellow-100 dark:bg-yellow-900/30" },
  { id: "green", bg: "bg-green-500", light: "bg-green-100 dark:bg-green-900/30" },
  { id: "blue", bg: "bg-blue-500", light: "bg-blue-100 dark:bg-blue-900/30" },
  { id: "purple", bg: "bg-purple-500", light: "bg-purple-100 dark:bg-purple-900/30" },
  { id: "pink", bg: "bg-pink-500", light: "bg-pink-100 dark:bg-pink-900/30" },
  { id: "gray", bg: "bg-gray-500", light: "bg-gray-100 dark:bg-gray-900/30" },
] as const;

export interface BranchInfo {
  name: string;
  is_current: boolean;
  is_remote: boolean;
  is_merged: boolean;
  is_tag: boolean;
  /** Committer timestamp (unix seconds) of the ref's tip commit; absent in older mocks. */
  last_commit_timestamp?: number;
}

export interface GitStatus {
  modified: number;
  staged: number;
  untracked: number;
  ahead: number;
  behind: number;
  /** True while a merge is in progress (MERGE_HEAD exists). Absent in older mocks. */
  is_merging?: boolean;
}

export interface ProjectDetail {
  project: GitProject;
  current_branch: string;
  branches: BranchInfo[];
  status: GitStatus;
  group: Group;
  stash_count: number;
}

export interface ProjectStats {
  total_commits: number;
  contributors: string[];
  last_commit_date: number;
  commits_last_7_days: number;
  commits_last_30_days: number;
  branch_count: number;
  tag_count: number;
}

export type Theme = "light" | "dark" | "system";
export type ViewMode = "card" | "list" | "dashboard";
export type SortOption = "custom" | "name-asc" | "name-desc" | "modified" | "changes" | "branch";

export interface LlmConfig {
  enabled: boolean;
  /**
   * Write-only. GATE A / A2: the backend redacts this field from every
   * settings response — it never crosses the IPC boundary. Read `has_api_key`
   * to find out whether a key is stored, and send the key through
   * `setLlmApiKey` only.
   */
  api_key: string;
  /**
   * Whether an API key is stored (in the OS Keychain or, for a not-yet-migrated
   * legacy settings file, on disk). The key itself is never sent to the UI.
   */
  has_api_key?: boolean;
  endpoint: string;
  model: string;
  /**
   * Reviewer instructions sent before the diff. An empty string means "use the
   * built-in prompt" (`LLM_DEFAULT_REVIEW_PROMPT`), and `{{diff}}` marks where
   * the diff goes; without the placeholder the diff is appended.
   */
  review_prompt: string;
  temperature: number;
  max_tokens: number;
  key_in_keychain: boolean;
  /** SEC-4: opt-in to local/private-network LLM endpoints (e.g. Ollama). */
  allow_local_network?: boolean;
}

export interface TraySettings {
  git_actions: boolean;
  recent_projects: boolean;
  quick_launch: boolean;
  recent_limit: number;
  /** Pinned run entries: `preset:<id>` or `saved:<id>`. */
  pinned_commands: string[];
  notifications: boolean;
}

export interface AppSettings {
  theme: Theme;
  /** Interface language: a supported language code, or "system". */
  language: LanguageChoice;
  auto_refresh: boolean;
  refresh_interval_secs: number;
  view_mode: ViewMode;
  llm: LlmConfig;
  auto_fetch_on_launch: boolean;
  /** Global hotkey that summons the standalone terminal window. */
  terminal_hotkey: string;
  in_app_add_project?: string;
  in_app_refresh_all?: string;
  in_app_focus_search?: string;
  in_app_export_import?: string;
  in_app_toggle_sidebar?: string;
  in_app_command_palette?: string;
  in_app_shortcuts_help?: string;
  in_app_quick_diff?: string;
  in_app_navigate_down?: string;
  in_app_navigate_up?: string;
  in_app_select_focused?: string;
  in_app_toggle_terminal?: string;
  in_app_view_card?: string;
  in_app_view_list?: string;
  in_app_view_dashboard?: string;
  in_app_fetch_all?: string;
  in_app_open_settings?: string;
  in_app_terminal_switch_group_prev?: string;
  in_app_terminal_switch_group_next?: string;
  in_app_terminal_switch_tab_prev?: string;
  in_app_terminal_switch_tab_next?: string;
  in_app_terminal_jump_index?: string;
  in_app_terminal_jump_project?: string;
  in_app_terminal_new_tab?: string;
  in_app_terminal_new_tab_in_project?: string;
  in_app_terminal_close_tab?: string;
  in_app_terminal_focus_input?: string;
  in_app_terminal_clear_screen?: string;
  disable_bare_key_navigation?: boolean;
  /** Hide the summoned terminal window as soon as it loses focus. */
  terminal_hide_on_blur: boolean;
  /** Reclaim terminals left idle past their timeout (stops idle shells,
   *  closes finished tabs). Off by default. */
  terminal_idle_reclaim?: boolean;
  /** Minutes a terminal must stay idle before it is reclaimed. */
  terminal_idle_timeout_mins?: number;
  tray: TraySettings;
}

/** One row of the in-app task manager (Chrome-style resource monitor). */
export interface TaskUsageRow {
  id: string;
  /** "terminal" (a shell + its job tree) | "app" (host process) | "webview" (render helpers). */
  kind: "terminal" | "app" | "webview";
  title: string;
  pid: number | null;
  /** CPU percent; may exceed 100 on multi-core machines. */
  cpu: number;
  /** Resident memory in bytes. */
  memory: number;
  processCount: number;
  status: "running" | "exited";
  /** Milliseconds since the tab last had input/output/selection; null when N/A. */
  idleMs: number | null;
  command: string | null;
  /** Project this terminal belongs to; empty for app/webview rows. */
  projectKey: string;
  projectTitle: string;
}

export interface TaskSnapshot {
  rows: TaskUsageRow[];
  totalCpu: number;
  totalMemory: number;
  processCount: number;
  sampledAtMs: number;
  supported: boolean;
}

export interface CommitInfo {
  hash: string;
  short_hash: string;
  message: string;
  author: string;
  email: string;
  timestamp: number;
  parents: string[];
  refs: string[];  // NEW: branch/tag names pointing to this commit
}

export interface Group {
  id: string;
  name: string;
  color: string | null;
  sort_order: number;
  created_at: string;
}

export type FileStatus = "modified" | "deleted" | "untracked" | "renamed" | "added";

export interface GitFileEntry {
  path: string;
  status: FileStatus;
  staged: boolean;
  /** Present for submodule (gitlink) rows only. */
  submodule?: {
    /** The parent can stage this row (submodule HEAD moved vs the index). */
    stageable: boolean;
    /** Dirty content inside the submodule's own worktree — the parent's
     *  index never sees it, so stage/stash here can never clear it. */
    dirty_content: boolean;
  };
}

export interface MergeResult {
  success: boolean;
  message: string;
  conflicts: string[];
}

/** Coarse repository state reported by git_operation_state. */
export type GitOperationState =
  | "clean"
  | "merge"
  | "rebase"
  | "cherry_pick"
  | "revert"
  | "bisect"
  | "am";

// ── AI Code Review types ──────────────────────────────────────────────

export interface DiffStats {
  files_changed: number;
  total_additions: number;
  total_deletions: number;
}

export interface ReviewFinding {
  severity: "critical" | "warning" | "info" | "suggestion";
  category: "bug" | "security" | "performance" | "quality" | "best-practice";
  file_path: string | null;
  line_hint: string | null;
  title: string;
  description: string;
  suggestion: string | null;
}

export interface ReviewResult {
  id: string;
  base_branch: string;
  head_branch: string;
  summary: string;
  findings: ReviewFinding[];
  stats: DiffStats;
  model: string;
  created_at: string;
}

export interface BatchResult {
  project_name: string;
  success: boolean;
  message: string;
}

export interface BulkImportResult {
  imported: ProjectDetail[];
  skipped: number;
  errors: string[];
}

export interface ImportResult {
  settings_applied: boolean;
  groups_imported: number;
  projects_imported: number;
  projects_skipped: number;
}

export interface GitOpEvent {
  id: number;
  op: string;
  path: string;
  error?: string;
}

export interface StashInfo {
  index: number;
  message: string;
  oid: string;
  timestamp: number;
  branch: string;
}

export interface TagInfo {
  name: string;
  oid: string;
  target_oid: string;
  tagger: string | null;
  message: string | null;
}

export interface RemoteInfo {
  name: string;
  url: string;
  push_url: string | null;
}

export interface ReflogEntry {
  hash: string;
  short_hash: string;
  message: string;
  author: string;
  timestamp: number;
}

export interface GitCredential {
  id: string;
  /** Empty string means the credential applies to every project. */
  project_path: string;
  /** Remote URL, e.g. "https://github.com/acme/web.git". */
  remote_url: string;
  username: string;
  /** Whether a secret is stored (in the OS Keychain). The secret itself is never sent to the UI. */
  has_secret: boolean;
  /**
   * GATE A / A3: where the secret actually lives — "keychain", "plaintext"
   * (a legacy row that has not been migrated yet) or "none".
   */
  secret_store: "keychain" | "plaintext" | "none";
  created_at: string;
  updated_at: string;
}



export interface GitNotification {
  id: string;
  project_name: string;
  event_type: string;
  message: string;
  timestamp: number;
  read: boolean;
}

export interface CustomCommand {
  id: string;
  name: string;
  command: string;
  shortcut: string | null;
  project_path: string | null;
  sort_order: number;
  created_at: string;
}

export interface OperationLogEntry {
  id: string;
  operation_type: string;
  project_path: string;
  project_name: string | null;
  details: string | null;
  status: string;
  error_message: string | null;
  created_at: string;
}


export interface BisectState {
  active: boolean;
  current_commit: string;
  good_commit: string;
  bad_commit: string;
  steps_remaining: number;
  total_steps: number;
  message: string;
}
export interface LogEntry {
  hash: string;
  short_hash: string;
  message: string;
  author: string;
  timestamp: number;
  parents: string[];
  refs: string[];
  lane: number;
}
export interface FileCommitEntry {
  hash: string;
  message: string;
  author: string;
  timestamp: number;
  additions: number;
  deletions: number;
}
export interface ChangedFileInfo {
  path: string;
  additions: number;
  deletions: number;
}

export interface BranchCompareResult {
  ahead: number;
  behind: number;
  ahead_commits: CommitInfo[];
  behind_commits: CommitInfo[];
  changed_files: ChangedFileInfo[];
}

export interface WorktreeInfo {
  name: string;
  path: string;
  branch: string | null;
  head: string;
  is_locked: boolean;
  is_prunable: boolean;
}

export interface SubmoduleInfo {
  name: string;
  path: string;
  url: string;
  head: string;
  active: boolean;
}

export interface FileDiffStats {
  additions: number;
  deletions: number;
}

export interface DiffFile {
  path: string;
  status: string;
  additions: number;
  deletions: number;
  patch: string;
}

export interface BranchDiff {
  base_branch: string;
  head_branch: string;
  files: DiffFile[];
  stats: DiffStats;
}

export interface BlameLine {
  line: number;
  content: string;
  commit_id: string;
  author: string;
  timestamp: number;
}

export interface BranchHealthItem {
  name: string;
  behind: number;
  last_commit_timestamp: number;
  is_merged: boolean;
  days_stale: number;
}

export interface BranchHealthReport {
  merged: BranchHealthItem[];
  stale: BranchHealthItem[];
  behind: BranchHealthItem[];
}

// ── Gitignore ─────────────────────────────────────────────────────────

export interface GitignoreTemplate {
  name: string;
  content: string;
}

export interface BackgroundStatus {
  active: boolean;
  interval_secs: number;
  last_refresh: number | null;
}

export interface ProjectDiffSummary {
  project_name: string;
  project_id: string;
  path: string;
  additions: number;
  deletions: number;
  files_changed: number;
  files: string[];
  current_branch: string;
}

// ── Global search ─────────────────────────────────────────────────────

export interface SearchResult {
  projectName: string;
  filePath: string;
  lineNumber: number;
  lineContent: string;
  matchScore: number;
}

export interface SearchOptions {
  extensions?: string[];
  maxResults?: number;
  excludeDirs?: string[];
}

// ── Git Hooks ─────────────────────────────────────────────────────────

export interface GitHook {
  name: string;
  path: string;
  active: boolean;
  content: string | null;
}

// ── Structured error from backend ──────────────────────────────────────────

export interface AppError {
  type: "not_found" | "git" | "database" | "io" | "config" | "llm" | "other";
  message: string;
}

export interface ErrorSuggestion {
  title: string;
  description: string;
  action_label: string;
  action_type: "pull" | "stash" | "checkout" | "abort_merge" | "fetch" | "discard" | "commit" | "resolve_conflicts";
}

/**
 * Parse an error from a Tauri invoke call into a user-friendly message.
 * Backend errors are serialized as {type, message}. Plain strings and
 * Error objects are also handled gracefully.
 */
export function parseError(error: unknown): string {
  if (typeof error === "string") return error;
  if (error instanceof Error) return error.message;
  if (error && typeof error === "object") {
    const rec = error as Record<string, unknown>;
    if (typeof rec.message === "string" && rec.message) return rec.message;
    try {
      const json = JSON.stringify(error);
      if (json && json !== "{}") return json;
    } catch {
      /* fall through */
    }
  }
  return String(error);
}

/**
 * Get a user-friendly hint based on the error type.
 */
export function getErrorHint(error: unknown): string | null {
  if (error && typeof error === "object" && "type" in error) {
    const appErr = error as AppError;
    switch (appErr.type) {
      case "git": return "Check git status and try again";
      case "llm": return "Check your LLM settings";
      case "database": return "Database error — try restarting the app";
      case "config": return "Check your settings";
      case "io": return "File system error — check permissions";
      default: return null;
    }
  }
  return null;
}

/**
 * Get recovery suggestions for an error. Returns actionable suggestions
 * that can be displayed in the UI to help users fix common git issues.
 *
 * NOTE: matching is on lower-cased English substrings only — the backend
 * sends English messages regardless of the UI language, so this keeps
 * working after the interface switches. The returned copy is translated.
 */
export function getSuggestions(error: unknown, operation?: string): ErrorSuggestion[] {
  const msg = parseError(error).toLowerCase();

  if (msg.includes("push rejected") || msg.includes("rejected") || msg.includes("failed to push")) {
    return [{
      title: t("errors.suggestions.remoteNewer.title"),
      description: t("errors.suggestions.remoteNewer.description"),
      action_label: t("errors.suggestions.remoteNewer.action"),
      action_type: "pull",
    }];
  }

  if (msg.includes("merge conflict") || msg.includes("conflict") && msg.includes("merge")) {
    return [
      {
        title: t("errors.suggestions.mergeConflict.title"),
        description: t("errors.suggestions.mergeConflict.resolveDescription"),
        action_label: t("errors.suggestions.mergeConflict.resolveAction"),
        action_type: "resolve_conflicts",
      },
      {
        title: t("errors.suggestions.mergeConflict.title"),
        description: t("errors.suggestions.mergeConflict.manualDescription"),
        action_label: t("errors.suggestions.mergeConflict.abortAction"),
        action_type: "abort_merge",
      },
    ];
  }

  if (msg.includes("dirty") || msg.includes("uncommitted changes") || msg.includes("working tree")) {
    return [
      {
        title: t("errors.suggestions.dirty.title"),
        description: t("errors.suggestions.dirty.stashDescription"),
        action_label: t("errors.suggestions.dirty.stashAction"),
        action_type: "stash",
      },
      {
        title: t("errors.suggestions.dirty.commitTitle"),
        description: t("errors.suggestions.dirty.commitDescription"),
        action_label: t("errors.suggestions.dirty.commitAction"),
        action_type: "commit",
      },
    ];
  }

  if (msg.includes("detached head")) {
    return [{
      title: t("errors.suggestions.detached.title"),
      description: t("errors.suggestions.detached.description"),
      action_label: t("errors.suggestions.detached.action"),
      action_type: "checkout",
    }];
  }

  if (msg.includes("not found") || msg.includes("unknown revision") || msg.includes("does not exist")) {
    return [{
      title: t("errors.suggestions.notFound.title"),
      description: t("errors.suggestions.notFound.description"),
      action_label: t("errors.suggestions.notFound.action"),
      action_type: "fetch",
    }];
  }

  if (msg.includes("nothing to commit") || msg.includes("no changes")) {
    return [{
      title: t("errors.suggestions.empty.title"),
      description: t("errors.suggestions.empty.description"),
      action_label: t("errors.suggestions.empty.action"),
      action_type: "discard",
    }];
  }

  if (msg.includes("timed out") || msg.includes("timeout")) {
    return [{
      title: t("errors.suggestions.timeout.title"),
      description: t("errors.suggestions.timeout.description"),
      action_label: t("errors.suggestions.timeout.action"),
      action_type: operation === "push" ? "pull" : "fetch",
    }];
  }

  return [];
}


export type OperationRisk = "destructive" | "history_rewrite" | "batch_destructive";

export interface OperationPolicy {
  operation: string;
  risk: OperationRisk;
  title: string;
  description: string;
  confirm_label: string;
  requires_confirmation: boolean;
  allow_skip_confirmation: boolean;
}

export interface OperationTarget {
  path: string;
  label: string;
}

export interface OperationPreview {
  policy: OperationPolicy;
  targets: OperationTarget[];
}

export type TaskWorkspaceStatus = "active" | "archived";
export type TaskStrategy = "retain_current" | "switch_existing" | "create_branch" | "create_worktree" | "reuse_worktree";
export type PreflightStatus = "ready" | "warning" | "needs_decision" | "blocked" | "unavailable";

export interface TaskWorkspace {
  id: string;
  name: string;
  description: string | null;
  status: TaskWorkspaceStatus;
  created_at: string;
  updated_at: string;
  last_opened_at: string | null;
}

export interface TaskWorkspaceEntry {
  id: string;
  workspace_id: string;
  project_id: string;
  sort_order: number;
  strategy: TaskStrategy;
  target_branch: string | null;
  base_branch: string | null;
  worktree_path: string | null;
  created_at: string;
  updated_at: string;
}

export interface TaskWorkspaceEntryDetail {
  entry: TaskWorkspaceEntry;
  project: GitProject;
}

export interface TaskWorkspaceDetail {
  workspace: TaskWorkspace;
  entries: TaskWorkspaceEntryDetail[];
}

export interface CreateTaskWorkspaceInput {
  name: string;
  description?: string | null;
  project_ids: string[];
}

export interface UpdateTaskWorkspaceInput {
  name: string;
  description?: string | null;
}

export interface UpdateTaskWorkspaceEntryInput {
  strategy: TaskStrategy;
  target_branch?: string | null;
  base_branch?: string | null;
  worktree_path?: string | null;
  sort_order: number;
}

export interface TaskPreflightEntry {
  entry: TaskWorkspaceEntryDetail;
  observed_branch: string | null;
  observed_head: string | null;
  git_status: GitStatus | null;
  active_operation: string | null;
  status: PreflightStatus;
  reason_codes: string[];
  reasons: string[];
  recovery_guidance: string[];
}

export interface TaskWorkspacePlan {
  workspace_id: string;
  generated_at: string;
  entries: TaskPreflightEntry[];
}

export type TaskExecutionState = "pending" | "running" | "succeeded" | "failed" | "skipped";
export interface TaskWorkspaceOutcome { id: string; workspace_id: string; entry_id: string; state: TaskExecutionState; message: string; start_branch: string | null; start_head: string | null; result_branch: string | null; worktree_path: string | null; created_at: string; }
export interface TaskWorkspaceExecution { workspace_id: string; executed_at: string; outcomes: TaskWorkspaceOutcome[]; }

export interface ProjectScript {
  name: string;
  command: string;
}

export interface RunPresetItem {
  cwd: string;
  projectTitle: string;
  title: string;
  command?: string;
}

export interface RunPreset {
  id: string;
  name: string;
  items: RunPresetItem[];
  sort_order: number;
  created_at: string;
}

// ── Undo / operation history ────────────────────────────────────────────

/** Git operations that move HEAD or rewrite history, and are therefore undoable. */
export type DestructiveOpKind =
  | "checkout"
  | "reset"
  | "merge"
  | "rebase"
  | "cherry_pick"
  | "squash"
  | "reword"
  | "drop"
  | "revert"
  | "amend";

/** Repo state captured right before a destructive operation runs (git rev-parse equivalent). */
export interface PreOpSnapshot {
  head: string | null;
  branch: string | null;
}

export interface DestructiveOpRecord {
  id: number;
  kind: DestructiveOpKind;
  path: string;
  pre: PreOpSnapshot;
  at: number;
}

/** How to restore the pre-op state — or that only manual recovery is safe. */
export type UndoPlan =
  | { kind: "reset_hard"; target: string }
  | { kind: "checkout_branch"; branch: string }
  | { kind: "manual" };

// ── Error aggregation (batch/network failures) ──────────────────────────

export type ErrorReporter = (
  message: string,
  retry?: () => void | Promise<void>,
  rawError?: unknown,
  path?: string
) => void;

/** True when the message points at a connectivity problem rather than a repo problem. */
export function isNetworkError(error: unknown): boolean {
  const msg = parseError(error).toLowerCase();
  return /network|unreachable|connection|econnrefused|etimedout|timed out|dns|socket|offline|failed to fetch|could not resolve|no route to host|connection reset|connection refused|operation in progress/.test(
    msg
  );
}

/** Fetch failures that just mean "nothing to fetch" and should not alarm the user. */
export function isBenignFetchFailure(message: string): boolean {
  const m = message.toLowerCase();
  return (
    m.includes("no remote") ||
    /remote .* does not exist/.test(m) ||
    m.includes("does not appear to be a git repository")
  );
}

/**
 * Wrap an error reporter so bursts of identical errors (one per repository
 * during batch work) collapse into a single aggregated toast instead of one
 * toast per repository. While offline every failure is merged into one
 * message, since the cause is shared.
 */
export function createErrorAggregator(show: ErrorReporter, windowMs = 600): ErrorReporter {
  let buffer: { message: string; retry?: () => void | Promise<void>; rawError?: unknown; path?: string }[] = [];
  let timer: ReturnType<typeof setTimeout> | null = null;

  const flush = () => {
    timer = null;
    const entries = buffer;
    buffer = [];
    if (entries.length === 0) return;
    if (typeof navigator !== "undefined" && !navigator.onLine) {
      show(`Offline: ${entries.length} operation(s) failed — ${entries[0].message}`);
      return;
    }
    const groups = new Map<
      string,
      { entry: (typeof entries)[number]; count: number }
    >();
    for (const e of entries) {
      const g = groups.get(e.message);
      if (g) g.count++;
      else groups.set(e.message, { entry: e, count: 1 });
    }
    for (const [message, g] of groups) {
      show(
        g.count > 1 ? `${message} (×${g.count})` : message,
        g.entry.retry,
        g.entry.rawError,
        g.entry.path
      );
    }
  };

  return (message, retry, rawError, path) => {
    buffer.push({ message, retry, rawError, path });
    if (timer === null) timer = setTimeout(flush, windowMs);
  };
}
