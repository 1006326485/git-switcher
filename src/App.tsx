import { useState, useEffect, useCallback, useMemo, useRef, lazy, Suspense } from "react";
import { listen } from "@tauri-apps/api/event";
import { ScrollParentProvider } from "./hooks/useVirtualList";
import { Header } from "./components/Header";
import { ProjectGrid } from "./components/ProjectGrid";
import { ProjectGroupsPanel } from "./components/ProjectGroupsPanel";
import { ErrorBoundary } from "./components/ui/ErrorBoundary";
import { ToastContainer } from "./components/Toast";
import { OfflineBanner, type AutoFetchFailure } from "./components/OfflineBanner";
import type { AutoFetchProgress } from "./components/RefreshStatus";
import { LoadingBar } from "./components/ui/loading";
import { ActiveOpsIndicator } from "./components/ActiveOpsIndicator";
import { ProjectProvider } from "./context/ProjectContext";

const AddProjectDialog = lazy(() => import("./components/AddProjectDialog"));
const BulkImportDialog = lazy(() => import("./components/BulkImportDialog"));
import { ConfirmDialog } from "./components/ConfirmDialog";
import { OperationConfirmDialog } from "./components/OperationConfirmDialog";
const ExportImportDialog = lazy(() => import("./components/ExportImportDialog"));
const ExportArchiveDialog = lazy(() => import("./components/ExportArchiveDialog"));
const SettingsDialog = lazy(() => import("./components/SettingsDialog"));
const ShortcutsHelp = lazy(() => import("./components/ShortcutsHelp"));
const QuickDiffPanel = lazy(() => import("./components/QuickDiffPanel"));
const TerminalPanel = lazy(() => import("./components/TerminalPanel"));
const CommandPalette = lazy(() => import("./components/CommandPalette"));
const ScriptPickerDialog = lazy(() => import("./components/ScriptPickerDialog"));
const TaskWorkspaceSheet = lazy(() => import("./components/taskws/TaskWorkspaceSheet").then((module) => ({ default: module.TaskWorkspaceSheet })));
const TaskManagerDialog = lazy(() => import("./components/TaskManagerDialog").then((module) => ({ default: module.TaskManagerDialog })));
const ConflictResolver = lazy(() => import("./components/ConflictResolver").then((module) => ({ default: module.ConflictResolver })));
import { useProjects } from "./hooks/useProjects";
import { useTheme } from "./hooks/useTheme";
import { useToast } from "./hooks/useToast";
import { useBatchOps } from "./hooks/useBatchOps";
import { useKeyboardShortcuts } from "./hooks/useKeyboardShortcuts";
import { useAutoRefresh } from "./hooks/useAutoRefresh";
import { useAppSettings } from "./hooks/useAppSettings";
import { useCommandPalette } from "./hooks/useCommandPalette";
import { useRecentProjects } from "./hooks/useRecentProjects";
import { useGitOpTracker } from "./hooks/useGitOpTracker";
import { useOperationHistory } from "./hooks/useOperationHistory";
import { syncLanguageFromSettings } from "./hooks/useLanguage";
import type { SortOption, RunPresetItem, AppSettings } from "./lib/types";
import type { ActionId } from "./lib/inAppShortcuts";
import { parseError, isBenignFetchFailure, createErrorAggregator } from "./lib/types";
import { setRecentCommand } from "./lib/recentCommands";
import { isShortcutCapturing } from "./lib/shortcutCapture";
import { isDirtyChord } from "./lib/heldKeys";
import { filterByFuzzy, parseFuzzyQuery } from "./lib/fuzzyMatch";
import { overridesFromSettings } from "./lib/inAppShortcuts";
import type { DashboardFilter } from "./components/DashboardView";
import { gitFetch, gitPull, gitPush, gitStash, getSettings, openInTerminal, openInFinder, openInVscode, onDragDropEnter, onDragDropLeave, onDragDropResult, onProjectsChanged, logOperation } from "./lib/tauri";
import { useTranslation } from "react-i18next";
import { Modal } from "./components/ui/primitives";

export default function App() {
  const { t } = useTranslation();
  const { theme, setTheme } = useTheme();
  const rawToast = useToast();
  const toastSinkRef = useRef(rawToast.error);
  toastSinkRef.current = rawToast.error;
  // Collapse bursts of identical errors (one per repo during batch work or
  // while offline) into a single aggregated toast instead of one per repo.
  const aggregatedError = useMemo(
    () =>
      createErrorAggregator((message, retry, rawError, path) =>
        toastSinkRef.current(message, retry, rawError, path)
      ),
    []
  );
  const toast = useMemo(() => ({ ...rawToast, error: aggregatedError }), [rawToast, aggregatedError]);
  const toastRef = useRef(toast);
  toastRef.current = toast;

  const [dialogOpen, setDialogOpen] = useState(false);
  const [searchQuery, setSearchQuery] = useState("");
  const [activeFilter, setActiveFilter] = useState("all");
  const [confirmDelete, setConfirmDelete] = useState<{
    id: string;
    name: string;
  } | null>(null);
  // Batch push/sync operations are batch-destructive per the backend policy
  // catalogue, so they never run directly — a request parks them here until
  // the OperationConfirmDialog is confirmed.
  const [batchConfirm, setBatchConfirm] = useState<{
    operation: "push_all" | "push_ahead" | "sync_all";
    run: () => void;
  } | null>(null);
  const [showSidebar, setShowSidebar] = useState(() => localStorage.getItem("showSidebar") === "true");
  // Sidebar visibility is plain mount-gating now — the View Transition API
  // (wired in handleToggleSidebar) captures old/new states and FLIPs the
  // sidebar + main area via GPU-composited transforms, so no width keyframe
  // or usePresence exit timer is needed.
  const [activeGroup, setActiveGroup] = useState<string | null>(() => localStorage.getItem("activeGroup"));
  const [sortBy, setSortBy] = useState<SortOption>("custom");
  const [exportImportOpen, setExportImportOpen] = useState(false);
  const [bulkImportOpen, setBulkImportOpen] = useState(false);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [taskWorkspacesOpen, setTaskWorkspacesOpen] = useState(false);
  const [conflictResolvePath, setConflictResolvePath] = useState<string | null>(null);
  const [shortcutsHelpOpen, setShortcutsHelpOpen] = useState(false);
  const [taskManagerOpen, setTaskManagerOpen] = useState(false);
  const [quickDiffOpen, setQuickDiffOpen] = useState(false);
  const [terminalPanelOpen, setTerminalPanelOpen] = useState(false);
  // FR6: bare-key navigation switch (loaded from settings below).
  const [bareKeysDisabled, setBareKeysDisabled] = useState(false);
  const [terminalInitial, setTerminalInitial] = useState<{
    cwd: string;
    title: string;
    command?: string;
    tabTitle?: string;
  } | null>(null);
  const [workspaceLaunch, setWorkspaceLaunch] = useState<{
    items: RunPresetItem[];
    token: number;
  } | null>(null);
  const [exportArchiveOpen, setExportArchiveOpen] = useState(false);
  const [exportArchivePath, setExportArchivePath] = useState("");
  const scrollParentRef = useRef<HTMLElement>(null);

  const [focusIndex, setFocusIndex] = useState(-1);
  const [dragOver, setDragOver] = useState(false);

  // Keep the persistent sidebar from consuming the entire narrow viewport. It
  // remains available through the header toggle as an overlay drawer.
  useEffect(() => {
    const mediaQuery = window.matchMedia("(max-width: 1023px)");
    const closePersistentSidebar = () => {
      if (mediaQuery.matches) setShowSidebar(false);
    };
    closePersistentSidebar();
    mediaQuery.addEventListener("change", closePersistentSidebar);
    return () => mediaQuery.removeEventListener("change", closePersistentSidebar);
  }, []);

  const {
    projects,
    loading,
    isRefreshing,
    isRefreshingAll,
    refreshingProjectCount,
    refreshingPaths,
    lastRefreshedAt,
    addProject,
    removeProject,
    importWorkspace,
    initProject,
    switchBranch,
    refreshProject,
    refreshAll,
    updateAlias,
    setProjectColorLocally,
    reorderProjects,
  } = useProjects(toast, activeGroup);

  const { batchLoading, batchProgress, batchTotal, batchStalled, dismissBatch, fetchAll, pullAll, pushAll, pullBehind, pushAhead, syncAll } = useBatchOps(toast, refreshAll, activeGroup);

  // Sensitive batch operations require confirmation no matter which entry
  // point (header menu or command palette) triggers them.
  const requestPushAll = useCallback(() => setBatchConfirm({ operation: "push_all", run: pushAll }), [pushAll]);
  const requestPushAhead = useCallback(() => setBatchConfirm({ operation: "push_ahead", run: pushAhead }), [pushAhead]);
  const requestSyncAll = useCallback(() => setBatchConfirm({ operation: "sync_all", run: syncAll }), [syncAll]);
  const handleConfirmBatch = useCallback(async () => {
    const pending = batchConfirm;
    setBatchConfirm(null);
    await pending?.run();
  }, [batchConfirm]);
  const handleCancelBatch = useCallback(() => setBatchConfirm(null), []);

  const { viewMode, setViewMode, settingsVersion, notifySettingsChanged, accentColor, setAccentColor } = useAppSettings(
    useCallback((msg: string) => toastRef.current.error(msg), [])
  );

  useAutoRefresh(refreshAll, useCallback((msg: string) => toastRef.current.error(msg), []), settingsVersion);

  // ── Background refresh & tray events ────────────────────────────────
  useEffect(() => {
    const unlistenRefresh = listen("background-refresh-done", () => {
      if (!document.hidden) {
        refreshAll();
      }
    });
    const unlistenTrayRefresh = listen("request-refresh-all", () => {
      refreshAll();
    });
    const unlistenHidden = listen("window-hidden-to-tray", () => {
      if (!localStorage.getItem("tray-hint-shown")) {
        toastRef.current.info(t("app.backgroundHint"));
        localStorage.setItem("tray-hint-shown", "1");
      }
    });
    // Global terminal hotkey while this window is focused — see hotkeys::handle_terminal_hotkey.
    const unlistenTerminal = listen("toggle-builtin-terminal", () => {
      setTerminalPanelOpen((v) => !v);
    });
    // The Settings page persists the language through the backend; when the
    // terminal window is the one that saved, this window learns about it here.
    const unlistenSettings = listen("settings-changed", () => {
      void syncLanguageFromSettings();
    });
    return () => {
      unlistenRefresh.then((f) => f());
      unlistenTrayRefresh.then((f) => f());
      unlistenHidden.then((f) => f());
      unlistenTerminal.then((f) => f());
      unlistenSettings.then((f) => f());
    };
  }, [refreshAll, t]);

  // ── Drag & drop import ───────────────────────────────────────────────
  useEffect(() => {
    const unlistenFns: (() => void)[] = [];

    onDragDropEnter(() => {
      setDragOver(true);
    }).then((f) => unlistenFns.push(f));

    onDragDropLeave(() => {
      setDragOver(false);
    }).then((f) => unlistenFns.push(f));

    onDragDropResult((result) => {
      setDragOver(false);
      for (const p of result.imported) {
        toastRef.current.success(`Imported "${p.project.name}"`);
      }
      if (result.skipped > 0) {
        toastRef.current.info(`${result.skipped} project(s) already added`);
      }
      for (const err of result.errors) {
        toastRef.current.error(err);
      }
      if (result.imported.length > 0) {
        refreshAll();
      }
    }).then((f) => unlistenFns.push(f));

    return () => {
      unlistenFns.forEach((f) => f());
    };
  }, [refreshAll, t]);

  const { activeOps, cancelOp, isOpActive, getActiveOp, getAnyActiveOp } = useGitOpTracker();

  // ── Undo last destructive git operation ───────────────────────────────
  const { undoPrompt, undoLast, dismissUndo } = useOperationHistory({
    onDone: (msg) => toastRef.current.success(msg),
    onError: (msg, rawError) => toastRef.current.error(msg, undefined, rawError),
    onAfterUndo: () => refreshAll(),
  });

  // ── Connectivity ───────────────────────────────────────────────────────
  const [online, setOnline] = useState(() => navigator.onLine);
  useEffect(() => {
    const goOnline = () => setOnline(true);
    const goOffline = () => setOnline(false);
    window.addEventListener("online", goOnline);
    window.addEventListener("offline", goOffline);
    return () => {
      window.removeEventListener("online", goOnline);
      window.removeEventListener("offline", goOffline);
    };
  }, []);

  const projectsRef = useRef(projects);
  projectsRef.current = projects;

  // ── Live git changes from the filesystem watcher ──────────────────────
  // The backend watcher (services/watcher.rs) debounces external git activity
  // (stash / commit / checkout / …) into one `projects-changed` event naming
  // the repos that changed. Refresh only those rows — never the whole list —
  // and skip while hidden (the focus handler catches up on return).
  useEffect(() => {
    const unlisten = onProjectsChanged((paths) => {
      if (document.hidden || paths.length === 0) return;
      const changed = new Set(paths);
      for (const p of projectsRef.current) {
        if (changed.has(p.project.path)) void refreshProject(p.project.path);
      }
    });
    return () => {
      unlisten.then((f) => {
        if (typeof f === "function") f();
      });
    };
  }, [refreshProject]);

  // ── Auto-fetch on launch ─────────────────────────────────────────────
  // Fetches each project through the tracked per-project command so failures
  // can be aggregated and shown, instead of being swallowed silently.
  const autoFetchDoneRef = useRef(false);
  // Re-entrancy guard: the offline banner's Retry button used to be able to
  // start a second concurrent sweep over the same repositories.
  const autoFetchRunningRef = useRef(false);
  const [autoFetchFailures, setAutoFetchFailures] = useState<AutoFetchFailure[]>([]);
  const [autoFetchProgress, setAutoFetchProgress] = useState<AutoFetchProgress | null>(null);
  const runAutoFetch = useCallback(async () => {
    if (autoFetchRunningRef.current) return;
    const targets = projectsRef.current.map((p) => ({ name: p.project.name, path: p.project.path }));
    if (targets.length === 0) return;

    autoFetchRunningRef.current = true;
    // Seed the counter before the first await so the header can say
    // "fetching 0/12" on the very frame the sweep begins.
    setAutoFetchProgress({ total: targets.length, done: 0, failed: 0, running: true });

    const failures: AutoFetchFailure[] = [];
    const queue = [...targets];
    const worker = async () => {
      for (;;) {
        const target = queue.shift();
        if (!target) return;
        let failed = false;
        try {
          await gitFetch(target.path);
        } catch (e) {
          const message = parseError(e);
          if (!isBenignFetchFailure(message)) {
            failures.push({ ...target, message });
            failed = true;
          }
        }
        setAutoFetchProgress((prev) =>
          prev ? { ...prev, done: prev.done + 1, failed: prev.failed + (failed ? 1 : 0) } : prev
        );
      }
    };
    try {
      await Promise.all(Array.from({ length: Math.min(3, queue.length) }, worker));
    } finally {
      autoFetchRunningRef.current = false;
      setAutoFetchFailures(failures);
      // Fold the finished sweep into the refresh status immediately rather
      // than leaving a stuck "running" pill behind.
      setAutoFetchProgress(null);
    }
  }, []);

  useEffect(() => {
    if (loading || projects.length === 0 || autoFetchDoneRef.current) return;
    autoFetchDoneRef.current = true;

    getSettings()
      .then((s) => {
        if (!s.auto_fetch_on_launch || !navigator.onLine) return;
        runAutoFetch()
          .then(() => refreshAll())
          .catch(() => {});
      })
      .catch(() => {});
  }, [loading, projects.length, refreshAll, runAutoFetch]);

  // Compute status stats for batch toolbar and attention badge
  const { behindCount, aheadCount, needsAttention } = useMemo(() => {
    let behind = 0, ahead = 0, attention = 0;
    for (const p of projects) {
      if (p.status.behind > 0) behind++;
      if (p.status.ahead > 0) ahead++;
      if (p.status.behind > 0 || p.status.modified + p.status.staged + p.status.untracked > 0) attention++;
    }
    return { behindCount: behind, aheadCount: ahead, needsAttention: attention };
  }, [projects]);

  const filterCounts = useMemo(() => {
    let changed = 0, behind = 0, ahead = 0, stale = 0;
    const staleThreshold = Date.now() - 30 * 24 * 60 * 60 * 1000;
    for (const p of projects) {
      if (p.status.modified + p.status.staged + p.status.untracked > 0) changed++;
      if (p.status.behind > 0) behind++;
      if (p.status.ahead > 0) ahead++;
      if (!p.project.last_active_at || new Date(p.project.last_active_at).getTime() < staleThreshold) stale++;
    }
    return { all: projects.length, changed, behind, ahead, stale };
  }, [projects]);

  // Pure client-side filter: refetching would redo git branch/status walks per project.
  const groupProjects = useMemo(
    () => (activeGroup ? projects.filter((p) => p.project.group_id === activeGroup) : projects),
    [projects, activeGroup]
  );

  // Filter projects by active filter, search query, and group
  const filteredProjects = useMemo(() => {
    const staleThreshold = Date.now() - 30 * 24 * 60 * 60 * 1000;
    let source = groupProjects;

    if (activeFilter === "changed") {
      source = source.filter((p) => p.status.modified + p.status.staged + p.status.untracked > 0);
    } else if (activeFilter === "behind") {
      source = source.filter((p) => p.status.behind > 0);
    } else if (activeFilter === "ahead") {
      source = source.filter((p) => p.status.ahead > 0);
    } else if (activeFilter === "stale") {
      source = source.filter((p) => !p.project.last_active_at || new Date(p.project.last_active_at).getTime() < staleThreshold);
    }

    if (!searchQuery.trim()) return source;
    return filterByFuzzy(source, parseFuzzyQuery(searchQuery), (p) => [
      p.project.name,
      p.project.alias || "",
      p.project.path,
      p.current_branch,
    ]);
  }, [groupProjects, activeFilter, searchQuery]);

  const collator = useMemo(() => new Intl.Collator(undefined, { sensitivity: "base", numeric: true }), []);

  const sortedProjects = useMemo(() => {
    if (sortBy === "custom") return filteredProjects;
    const copy = [...filteredProjects];
    switch (sortBy) {
      case "name-asc":
        copy.sort((a, b) => collator.compare(a.project.name, b.project.name));
        break;
      case "name-desc":
        copy.sort((a, b) => collator.compare(b.project.name, a.project.name));
        break;
      case "modified":
        copy.sort((a, b) => {
          const ta = a.project.last_active_at ? new Date(a.project.last_active_at).getTime() : 0;
          const tb = b.project.last_active_at ? new Date(b.project.last_active_at).getTime() : 0;
          return tb - ta;
        });
        break;
      case "changes":
        copy.sort((a, b) => {
          const ca = a.status.modified + a.status.staged + a.status.untracked;
          const cb = b.status.modified + b.status.staged + b.status.untracked;
          return cb - ca;
        });
        break;
      case "branch":
        copy.sort((a, b) => collator.compare(a.current_branch, b.current_branch));
        break;
    }
    return copy;
  }, [filteredProjects, sortBy, collator]);

  const handleRemoveRequest = useCallback(async (id: string) => {
    const project = projectsRef.current.find((p) => p.project.id === id);
    if (project) {
      if (localStorage.getItem("skip-remove-confirm") === "skip") {
        try {
          await removeProject(id);
          toastRef.current.success(t("app.projectRemoved", { name: project.project.name }));
        } catch (e) {
          toastRef.current.error(t("app.removeFailed", { error: parseError(e) }));
        }
      } else {
        setConfirmDelete({ id, name: project.project.name });
      }
    }
  }, [removeProject, t]);

  const confirmDeleteRef = useRef(confirmDelete);
  confirmDeleteRef.current = confirmDelete;

  const handleConfirmDelete = useCallback(async () => {
    const item = confirmDeleteRef.current;
    if (!item) return;
    try {
      await removeProject(item.id);
      toastRef.current.success(t("app.projectRemoved", { name: item.name }));
    } catch (e) {
      toastRef.current.error(t("app.removeFailed", { error: parseError(e) }));
    }
    setConfirmDelete(null);
  }, [removeProject, t]);

  const handleAddProject = useCallback(() => setDialogOpen(true), []);
  // Sidebar toggle — always-mounted aside animates via CSS width (wide)
  // or translateX (narrow), so this is just a plain state flip.
  const handleToggleSidebar = useCallback(() => {
    setShowSidebar((s) => {
      const next = !s;
      localStorage.setItem("showSidebar", String(next));
      return next;
    });
  }, []);
  const handleGroupChange = useCallback((groupId: string | null) => {
    setActiveGroup(groupId);
    if (groupId) {
      localStorage.setItem("activeGroup", groupId);
    } else {
      localStorage.removeItem("activeGroup");
    }
    if (window.matchMedia("(max-width: 1023px)").matches) {
      setShowSidebar(false);
    }
  }, []);
  const handleOpenExportImport = useCallback(() => setExportImportOpen(true), []);
  const handleOpenBulkImport = useCallback(() => setBulkImportOpen(true), []);
  const handleCloseBulkImport = useCallback(() => setBulkImportOpen(false), []);
  const handleOpenSettings = useCallback(() => setSettingsOpen(true), []);
  const handleCloseDialog = useCallback(() => setDialogOpen(false), []);
  const handleCloseExportImport = useCallback(() => setExportImportOpen(false), []);
  const handleCloseSettings = useCallback(() => {
    setSettingsOpen(false);
    notifySettingsChanged();
  }, [notifySettingsChanged]);
  const handleOpenShortcutsHelp = useCallback(() => setShortcutsHelpOpen(true), []);
  const handleOpenTaskManager = useCallback(() => setTaskManagerOpen(true), []);
  const handleOpenQuickDiff = useCallback(() => setQuickDiffOpen(true), []);
  // Keyboard-driven counterparts: Cmd+/ and Cmd+D toggle, matching what the
  // chord already did in the old inline handler (open-only made it impossible
  // to close the panel from the keyboard).
  const handleToggleShortcutsHelp = useCallback(() => setShortcutsHelpOpen((v) => !v), []);
  const handleToggleQuickDiff = useCallback(() => setQuickDiffOpen((v) => !v), []);
  const handleCloseQuickDiff = useCallback(() => setQuickDiffOpen(false), []);
  const handleOpenBuiltInTerminal = useCallback((path: string, title: string) => {
    setTerminalInitial({ cwd: path, title });
    setTerminalPanelOpen(true);
  }, []);
  const handleRunProjectScript = useCallback(
    (path: string, title: string, script: { name: string; command: string }) => {
      setRecentCommand(path, { name: script.name, command: script.command });
      setTerminalInitial({ cwd: path, title, command: script.command, tabTitle: script.name });
      setTerminalPanelOpen(true);
    },
    []
  );
  const handleLaunchWorkspace = useCallback((items: RunPresetItem[]) => {
    setWorkspaceLaunch({ items, token: Date.now() });
    setTerminalPanelOpen(true);
  }, []);
  const [batchPickerOpen, setBatchPickerOpen] = useState(false);
  const handleRunCommandAll = useCallback(() => setBatchPickerOpen(true), []);
  const handleBatchRun = useCallback(
    (script: { name: string; command: string }) => {
      setBatchPickerOpen(false);
      // Scope to the active group, matching the other batch operations. Only in
      // the "All projects" group (activeGroup === null) is `groupProjects` the
      // full list, so the run applies to every project only there.
      if (groupProjects.length === 0) return;
      for (const p of groupProjects) {
        setRecentCommand(p.project.path, { name: script.name, command: script.command });
      }
      handleLaunchWorkspace(
        groupProjects.map((p) => ({
          cwd: p.project.path,
          projectTitle: p.project.name,
          title: script.name,
          command: script.command,
        }))
      );
    },
    [groupProjects, handleLaunchWorkspace]
  );
  const handleToggleTerminalPanel = useCallback(() => setTerminalPanelOpen((v) => !v), []);

  // Palette commands for terminal focus/clear (Phase 2, FR10). Opening the
  // panel is part of the action — a closed panel has nothing to focus —
  // and the signal makes TerminalWorkspace act even when the panel was
  // already open (its existing open/activeId effect only fires on open).
  const [terminalFocusSignal, setTerminalFocusSignal] = useState(0);
  const [terminalClearSignal, setTerminalClearSignal] = useState(0);
  const handleFocusTerminal = useCallback(() => {
    setTerminalPanelOpen(true);
    setTerminalFocusSignal((s) => s + 1);
  }, []);
  const handleClearTerminal = useCallback(() => {
    setTerminalPanelOpen(true);
    setTerminalClearSignal((s) => s + 1);
  }, []);

  // Palette commands for per-project "open in …" actions (Phase 2, FR10).
  // These reuse the exact implementations behind the context menu.
  const handleOpenSystemTerminal = useCallback((path: string) => {
    void openInTerminal(path).catch((e) => toast.error(parseError(e)));
  }, [toast]);
  const handleOpenFinder = useCallback((path: string) => {
    void openInFinder(path).catch((e) => toast.error(parseError(e)));
  }, [toast]);
  const handleOpenVscode = useCallback((path: string) => {
    void openInVscode(path).catch((e) => toast.error(parseError(e)));
  }, [toast]);
  const handleCopyPath = useCallback((path: string) => {
    void navigator.clipboard
      .writeText(path)
      .then(() => toast.success(t("cmd.copiedPath")))
      .catch((e) => toast.error(parseError(e)));
  }, [toast, t]);
  const handleCloseTerminalPanel = useCallback(() => {
    setTerminalPanelOpen(false);
    setTerminalInitial(null);
  }, []);
  const handleOpenExportArchive = useCallback((path: string) => {
    setExportArchivePath(path);
    setExportArchiveOpen(true);
  }, []);
  const handleCloseExportArchive = useCallback(() => {
    setExportArchiveOpen(false);
    setExportArchivePath("");
  }, []);
  const handleFilterChange = useCallback((filter: string) => setActiveFilter(filter), []);
  const handleDashboardDrillDown = useCallback((filter: DashboardFilter) => {
    setActiveFilter(filter);
    setViewMode("list");
  }, [setViewMode]);
  const handleCancelDelete = useCallback(() => setConfirmDelete(null), []);

  const scrollToProject = useCallback((id: string) => {
    const el = document.querySelector(`[data-project-id="${id}"]`);
    if (!el) return;
    el.scrollIntoView({ behavior: "smooth", block: "center" });
    el.classList.add("project-pulse");
    setTimeout(() => el.classList.remove("project-pulse"), 1500);
    const toggleBtn = el.querySelector('button[aria-expanded]') as HTMLButtonElement | null;
    if (toggleBtn && toggleBtn.getAttribute("aria-expanded") === "false") {
      toggleBtn.click();
    }
  }, []);

  const { recent: recentProjectsList, addRecent } = useRecentProjects();

  const { open: paletteOpen, toggle: togglePalette, setOpen: setPaletteOpen, commands: paletteCommands, query: paletteQuery, setQuery: setPaletteQuery, matchedProjects, recentProjects } = useCommandPalette(
    {
      onAddProject: handleAddProject,
      onRefreshAll: refreshAll,
      onToggleSidebar: handleToggleSidebar,
      onExportImport: handleOpenExportImport,
      onBulkImport: handleOpenBulkImport,
      onSettings: handleOpenSettings,
      onOpenTaskManager: handleOpenTaskManager,
      onExportArchive: handleOpenExportArchive,
      onFetchAll: fetchAll,
      onPullAll: pullAll,
      onPushAll: requestPushAll,
      onQuickDiff: handleOpenQuickDiff,
      onThemeChange: setTheme,
      onViewModeChange: setViewMode,
      currentTheme: theme,
      onRunProjectScript: handleRunProjectScript,
      onLaunchWorkspace: handleLaunchWorkspace,
      onOpenBuiltInTerminal: (path) =>
        handleOpenBuiltInTerminal(
          path,
          projects.find((p) => p.project.path === path)?.project.name ?? path
        ),
      onOpenSystemTerminal: handleOpenSystemTerminal,
      onOpenFinder: handleOpenFinder,
      onOpenVscode: handleOpenVscode,
      onCopyPath: handleCopyPath,
      onFocusTerminal: handleFocusTerminal,
      onClearTerminal: handleClearTerminal,
    },
    projects,
    recentProjectsList,
    addRecent,
  );

  const handleAttentionClick = useCallback(() => {
    setPaletteQuery("behind");
    setPaletteOpen(true);
  }, [setPaletteOpen, setPaletteQuery]);

  const handleReorder = useCallback(async (orderedIds: string[]) => {
    try {
      let idsToSave = orderedIds;
      // When a group is active, `orderedIds` only covers the visible group
      // subset (ProjectGrid operates on the filtered list). Saving that
      // subset directly would assign duplicate `sort_order` values against
      // untouched projects from other groups. Merge the visible order back
      // into the full global order by filling the group's global slots.
      if (activeGroup) {
        let vi = 0;
        idsToSave = projectsRef.current.map((p) =>
          p.project.group_id === activeGroup
            ? (orderedIds[vi++] ?? p.project.id)
            : p.project.id
        );
      }
      await reorderProjects(idsToSave);
    } catch {
      // Error already handled in useProjects
    }
  }, [reorderProjects, activeGroup]);

  const handleFetchProject = useCallback(async (path: string) => {
    try {
      await gitFetch(path);
      await refreshProject(path);
      logOperation("fetch", path, undefined, undefined, "success").catch(() => {});
      toastRef.current.success(t("app.fetchCompleted"));
    } catch (e) {
      logOperation("fetch", path, undefined, undefined, "error", parseError(e)).catch(() => {});
      toastRef.current.error(t("app.fetchFailed", { error: parseError(e) }), undefined, e, path);
    }
  }, [refreshProject, t]);

  const handlePullProject = useCallback(async (path: string) => {
    try {
      await gitPull(path);
      await refreshProject(path);
      logOperation("pull", path, undefined, undefined, "success").catch(() => {});
      toastRef.current.success(t("app.pullCompleted"));
    } catch (e) {
      logOperation("pull", path, undefined, undefined, "error", parseError(e)).catch(() => {});
      toastRef.current.error(t("app.pullFailed", { error: parseError(e) }), undefined, e, path);
    }
  }, [refreshProject, t]);

  const handlePushProject = useCallback(async (path: string) => {
    try {
      await gitPush(path);
      await refreshProject(path);
      logOperation("push", path, undefined, undefined, "success").catch(() => {});
      toastRef.current.success(t("app.pushCompleted"));
    } catch (e) {
      logOperation("push", path, undefined, undefined, "error", parseError(e)).catch(() => {});
      toastRef.current.error(t("app.pushFailed", { error: parseError(e) }), undefined, e, path);
    }
  }, [refreshProject, t]);

  const handleToastAction = useCallback(async (actionType: string, path?: string) => {
    if (!path) return;
    try {
      switch (actionType) {
        case "pull":
          await gitPull(path);
          await refreshProject(path);
          toastRef.current.success(t("app.pullCompleted"));
          break;
        case "fetch":
          await gitFetch(path);
          await refreshProject(path);
          toastRef.current.success(t("app.fetchCompleted"));
          break;
        case "stash":
          await gitStash(path);
          await refreshProject(path);
          toastRef.current.success(t("app.changesStashed"));
          break;
        case "abort_merge":
          toastRef.current.info(t("app.abortMergeHint"));
          break;
        case "resolve_conflicts":
          setConflictResolvePath(path);
          break;
        default:
          break;
      }
    } catch (e) {
      toastRef.current.error(t("app.actionFailed", { error: parseError(e) }));
    }
  }, [refreshProject, t]);

  // Keyboard shortcuts — Escape stays here (closes multiple dialogs)
  useEffect(() => {
    const handler = (e: KeyboardEvent) => {
      if (isShortcutCapturing()) return;
      const tag = (e.target as HTMLElement).tagName;
      if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") return;

      // A modifier chord only counts while nothing else is still held down
      // (`Ctrl` `z` `1` must not be `Ctrl+1`). Bare keys/Escape are unaffected.
      const chordClean = !isDirtyChord(e);

      // View modes, fetch-all, and Open Settings are NOT handled here
      // anymore: since Phase 2 they are rebindable actions owned by
      // useKeyboardShortcuts (registry entries viewCard…viewDashboard,
      // fetchAll, openSettings), just like refreshAll since Phase 1. A
      // rebind there can no longer leave a hardcoded chord behind here.

      // Escape or Cmd+W closes whatever dialog/panel is open.
      const closingChord = (e.metaKey || e.ctrlKey) && e.key === "w";
      if (e.key === "Escape" || closingChord) {
        if (closingChord) {
          // Dirty chord: keep Cmd+W away from the webview, but do not close.
          if (!chordClean) {
            e.preventDefault();
            return;
          }
          // Nothing in-app to close: let Cmd+W reach the native menu
          // (hide-to-tray) or the terminal-tab handler (capture runs first).
          const anyDialogOpen =
            dialogOpen ||
            confirmDelete !== null ||
            batchConfirm !== null ||
            exportImportOpen ||
            exportArchiveOpen ||
            bulkImportOpen ||
            settingsOpen ||
            paletteOpen ||
            shortcutsHelpOpen ||
            taskManagerOpen ||
            quickDiffOpen ||
            taskWorkspacesOpen ||
            conflictResolvePath !== null ||
            batchPickerOpen ||
            terminalPanelOpen;
          if (!anyDialogOpen) return;
          e.preventDefault();
        }
        setDialogOpen(false);
        setConfirmDelete(null);
        setBatchConfirm(null);
        setExportImportOpen(false);
        setExportArchiveOpen(false);
        setBulkImportOpen(false);
        setSettingsOpen(false);
        setPaletteOpen(false);
        setShortcutsHelpOpen(false);
        setTaskManagerOpen(false);
        setQuickDiffOpen(false);
        setTaskWorkspacesOpen(false);
        setConflictResolvePath(null);
        setBatchPickerOpen(false);
        handleCloseTerminalPanel();
      }
    };
    window.addEventListener("keydown", handler);
    return () => window.removeEventListener("keydown", handler);
  }, [handleCloseTerminalPanel, dialogOpen, confirmDelete, batchConfirm, exportImportOpen, exportArchiveOpen, bulkImportOpen, settingsOpen, paletteOpen, shortcutsHelpOpen, taskManagerOpen, quickDiffOpen, taskWorkspacesOpen, conflictResolvePath, batchPickerOpen, terminalPanelOpen]);

  // Project keyboard navigation (↑/↓/Enter/Space)
  useEffect(() => {
    const handler = (e: KeyboardEvent) => {
      if (isShortcutCapturing()) return;
      const el = e.target as HTMLElement;
      if (el.tagName === "INPUT" || el.tagName === "TEXTAREA" || el.tagName === "SELECT" || el.isContentEditable) return;
      // Skip if any dialog or panel is open (FR2: dialog context outranks
      // list context, so list keys never fire underneath an overlay).
      if (
        paletteOpen ||
        dialogOpen ||
        settingsOpen ||
        exportImportOpen ||
        exportArchiveOpen ||
        bulkImportOpen ||
        shortcutsHelpOpen ||
        taskManagerOpen ||
        quickDiffOpen ||
        taskWorkspacesOpen ||
        conflictResolvePath !== null ||
        batchPickerOpen ||
        terminalPanelOpen ||
        confirmDelete ||
        batchConfirm
      )
        return;

      const count = sortedProjects.length;
      if (count === 0) return;

      // FR6: with bare-key navigation disabled, J/K/Space never navigate
      // here. Arrows and Enter are unaffected (Enter also activates
      // focused controls, so it is not a navigation-only key).
      const bare = (e.key === "j" || e.key === "k" || e.key === " ") && bareKeysDisabled;
      if (bare) return;

      if (e.key === "ArrowDown" || e.key === "j") {
        e.preventDefault();
        setFocusIndex((i) => Math.min(i + 1, count - 1));
      } else if (e.key === "ArrowUp" || e.key === "k") {
        e.preventDefault();
        setFocusIndex((i) => Math.max(i - 1, 0));
      } else if (e.key === "Enter" && focusIndex >= 0 && focusIndex < count) {
        e.preventDefault();
        const projectEl = document.querySelector(`[data-project-index="${focusIndex}"]`);
        if (projectEl) {
          const toggleBtn = projectEl.querySelector('button[aria-expanded]') as HTMLButtonElement | null;
          toggleBtn?.click();
        }
      } else if (e.key === " " && focusIndex >= 0 && focusIndex < count) {
        e.preventDefault();
        const project = sortedProjects[focusIndex];
        if (project) refreshProject(project.project.path);
      }
    };
    window.addEventListener("keydown", handler);
    return () => window.removeEventListener("keydown", handler);
  }, [paletteOpen, dialogOpen, settingsOpen, exportImportOpen, exportArchiveOpen, bulkImportOpen, shortcutsHelpOpen, taskManagerOpen, quickDiffOpen, taskWorkspacesOpen, conflictResolvePath, batchPickerOpen, terminalPanelOpen, confirmDelete, batchConfirm, sortedProjects, focusIndex, refreshProject, bareKeysDisabled]);

  // Scroll focused project into view
  useEffect(() => {
    if (focusIndex < 0) return;
    const el = document.querySelector(`[data-project-index="${focusIndex}"]`);
    if (el) el.scrollIntoView({ block: "nearest", behavior: "smooth" });
  }, [focusIndex]);

  const [inAppBindings, setInAppBindings] = useState<Partial<Record<ActionId, string>>>({});
  const [globalTerminalHotkey, setGlobalTerminalHotkey] = useState("");
  useEffect(() => {
    let cancelled = false;
    const load = () => {
      getSettings()
        .then((s: AppSettings) => {
          if (cancelled) return;
          // Registry-driven: every rebindable action's stored binding is
          // picked up here automatically, including Phase 2 additions.
          setInAppBindings(overridesFromSettings(s as unknown as Record<string, unknown>));
          setBareKeysDisabled(s.disable_bare_key_navigation ?? false);
          setGlobalTerminalHotkey(s.terminal_hotkey ?? "");
        })
        .catch(() => {});
    };
    load();
    const unlisten = listen("settings-changed", load);
    return () => {
      cancelled = true;
      unlisten.then((f) => f());
    };
  }, [settingsVersion]);

  // FR2: while focus is inside the terminal workspace, the terminal context
  // owns the keyboard (its capture handler resolves CmdOrCtrl+N as "new
  // terminal tab"); no app action may fire behind it. Focus outside the
  // workspace — the main window's project list, a dialog — leaves the gate
  // inactive, so CmdOrCtrl+N stays "add project" there.
  const [terminalContextFocus, setTerminalContextFocus] = useState(false);
  useEffect(() => {
    const inTerminalContext = (node: EventTarget | null): boolean =>
      node instanceof Element && !!node.closest('[data-terminal-context="true"]');
    const onFocusIn = (e: FocusEvent) => setTerminalContextFocus(inTerminalContext(e.target));
    document.addEventListener("focusin", onFocusIn);
    // The workspace's own handler owns chords pressed on any of its
    // elements, so the same containment decides here even when focus moved
    // elsewhere (a press with no focus, a programmatic dispatch).
    const onKeyDown = (e: KeyboardEvent) => {
      if (inTerminalContext(e.target)) setTerminalContextFocus(true);
    };
    document.addEventListener("keydown", onKeyDown, true);
    return () => {
      document.removeEventListener("focusin", onFocusIn);
      document.removeEventListener("keydown", onKeyDown, true);
    };
  }, []);

  // Closing the panel hands the keyboard back to the app. The terminal panel
  // stays mounted (just hidden), so xterm's helper textarea would otherwise
  // keep focus inside a closed panel: the terminal-context gate above would
  // keep dropping app shortcuts, and the very chord that reopens the panel
  // would never reach the app level again.
  useEffect(() => {
    if (terminalPanelOpen) return;
    const active = document.activeElement;
    if (active instanceof HTMLElement && active.closest('[data-terminal-context="true"]')) {
      active.blur();
    }
    setTerminalContextFocus(false);
  }, [terminalPanelOpen]);

  useKeyboardShortcuts(
    {
      onAddProject: handleAddProject,
      onRefreshAll: refreshAll,
      onToggleSidebar: handleToggleSidebar,
      onExportImport: handleOpenExportImport,
      onToggleCommandPalette: togglePalette,
      onToggleShortcutsHelp: handleToggleShortcutsHelp,
      onToggleQuickDiff: handleToggleQuickDiff,
      onToggleTerminal: handleToggleTerminalPanel,
      onViewModeChange: setViewMode,
      onFetchAll: fetchAll,
      onOpenSettings: handleOpenSettings,
    },
    inAppBindings,
    globalTerminalHotkey,
    { bareKeysDisabled, terminalContextOwnsFocus: terminalContextFocus }
  );

  // Stable identity on purpose: this value lives in ProjectContext, and every
  // project row / panel keys its loaders on it. Recreating it whenever the
  // toast list or the refresh bookkeeping changed used to re-fire those
  // loaders (an open Git Operations panel re-read itself forever).
  const projectError = useCallback(
    (msg: string, rawError?: unknown, path?: string) =>
      toastRef.current.error(msg, undefined, rawError, path),
    []
  );

  const projectActions = useMemo(
    () => ({
      onSwitchBranch: switchBranch,
      onRefresh: refreshProject,
      onRemove: handleRemoveRequest,
      onSuccess: toast.success,
      onError: projectError,
      onInfo: toast.info,
      onReorder: handleReorder,
      onAliasChange: updateAlias,
      onColorChange: setProjectColorLocally,
      isOpActive,
      getActiveOp,
      getAnyActiveOp,
      cancelOp,
      onFetch: handleFetchProject,
      onPull: handlePullProject,
      onPush: handlePushProject,
      onOpenBuiltInTerminal: handleOpenBuiltInTerminal,
      onRunProjectScript: handleRunProjectScript,
      refreshingPaths,
    }),
    [switchBranch, refreshProject, handleRemoveRequest, toast, projectError, handleReorder, updateAlias, setProjectColorLocally, isOpActive, getActiveOp, getAnyActiveOp, cancelOp, handleFetchProject, handlePullProject, handlePushProject, handleOpenBuiltInTerminal, handleRunProjectScript, refreshingPaths]
  );

  return (
    <div className="app-root window-root h-screen min-w-0 flex flex-col">
      {/* Title bar — draggable top band of the unified window chrome */}
      <div
        data-tauri-drag-region
        role="presentation"
        className="app-titlebar h-[var(--titlebar-h)] pl-20 select-none shrink-0"
      />

      {/* Drag & drop overlay */}
      {dragOver && (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-[var(--accent)]/10 backdrop-blur-sm pointer-events-none">
          <div className="flex max-w-[calc(100vw-2rem)] flex-col items-center gap-3 px-6 py-6 text-center sm:px-12 sm:py-8 rounded-2xl border-2 border-dashed border-[var(--accent)] bg-[var(--surface-1)]/90 shadow-2xl">
            <svg className="w-10 h-10 text-[var(--accent)]" fill="none" viewBox="0 0 24 24" strokeWidth={1.5} stroke="currentColor">
              <path strokeLinecap="round" strokeLinejoin="round" d="M12 16.5V9.75m0 0 3 3m-3-3-3 3M6.75 19.5a4.5 4.5 0 0 1-1.41-8.775 5.25 5.25 0 0 1 10.233-2.33 3 3 0 0 1 3.758 3.848A3.752 3.752 0 0 1 18 19.5H6.75Z" />
            </svg>
            <span className="text-base font-medium text-[var(--text-1)]">{t("app.dropFolders")}</span>
            <span className="text-xs text-[var(--text-2)]">{t("app.dropFoldersHint")}</span>
          </div>
        </div>
      )}

      <ProjectProvider value={projectActions}>
        <div
          className={`flex flex-1 min-w-0 overflow-hidden p-[var(--panel-gap)] transition-[gap] duration-300 ease-[var(--ease-spring)] ${
            showSidebar ? "gap-[var(--panel-gap)]" : "gap-0"
          }`}
        >
          {/* Sidebar: docked on wide windows, drawer on narrow windows.
              The aside is always mounted so its width/transform can be
              CSS-transitioned — no mount/unmount flicker. On wide screens
              the outer width animates 0↔14rem while the inner content stays
              a fixed 14rem (clipped by overflow-hidden), so the sidebar's
              list never reflows mid-animation. On narrow screens the aside
              slides as a fixed overlay via translate-x. */}
          <button
            type="button"
            className={`fixed inset-0 top-[var(--titlebar-h)] z-30 bg-black/30 transition-opacity duration-300 ease-[var(--ease-out-soft)] lg:hidden ${
              showSidebar ? "opacity-100" : "pointer-events-none opacity-0"
            }`}
            aria-hidden={!showSidebar}
            aria-label={t("app.closeSidebar")}
            onClick={handleToggleSidebar}
          />
          <aside
            // Collapsed width 0 still leaves the .app-panel 1px border
            // visible (unlayered rule beats Tailwind's layered border-0),
            // so the border is zeroed inline when closed.
            style={showSidebar ? undefined : { borderWidth: 0 }}
            // Always mounted for CSS width/transform animation, so the
            // hidden sidebar must be removed from the tab order / a11y tree.
            inert={!showSidebar}
            className={`app-panel fixed bottom-[var(--panel-gap)] left-[var(--panel-gap)] top-[calc(var(--titlebar-h)+var(--panel-gap))] z-40 w-72 max-w-[85vw] overflow-hidden transition-transform duration-300 ease-[var(--ease-spring)] lg:relative lg:bottom-auto lg:left-auto lg:top-auto lg:z-auto lg:max-w-none lg:translate-x-0 lg:transition-[width] lg:duration-300 lg:ease-[var(--ease-spring)] lg:shrink-0 ${
              showSidebar
                ? "translate-x-0 lg:w-56"
                : "-translate-x-full pointer-events-none lg:w-0"
            }`}
          >
            <div className="h-full w-72 overflow-y-auto p-4 lg:w-56">
              <ProjectGroupsPanel
                activeGroup={activeGroup}
                onGroupChange={handleGroupChange}
                onSuccess={toast.success}
                onError={toast.error}
              />
            </div>
          </aside>

        {/* Main area: toolbar + content */}
        <div
          className="relative flex-1 min-w-0 flex flex-col overflow-hidden gap-[var(--panel-gap)]"
        >
          {/* Background refreshes keep the list on screen and only raise this
              hairline — a skeleton would throw away data the user is reading. */}
          <LoadingBar active={isRefreshing} label={t("header.activity.refreshingAll")} />
          {/* Menu bar — 流内 header 面板，内容不再从其下方滚过 */}
          <div className="app-panel shrink-0 z-20">
            <Header
            projectCount={sortedProjects.length}
            totalCount={projects.length}
            theme={theme}
            viewMode={viewMode}
            searchQuery={searchQuery}
            activeFilter={activeFilter}
            filterCounts={filterCounts}
            sortBy={sortBy}
            onSearchChange={setSearchQuery}
            onFilterChange={handleFilterChange}
            onThemeChange={setTheme}
            onViewModeChange={setViewMode}
            onSortChange={setSortBy}
            onAddProject={handleAddProject}
            onToggleSidebar={handleToggleSidebar}
            onExportImport={handleOpenExportImport}
            onBulkImport={handleOpenBulkImport}
            onSettings={handleOpenSettings}
            onTaskWorkspaces={() => setTaskWorkspacesOpen(true)}
            onOpenTaskManager={handleOpenTaskManager}
            onToggleCommandPalette={togglePalette}
            onToggleTerminal={handleToggleTerminalPanel}
            batchLoading={batchLoading}
            batchProgress={batchProgress}
            onFetchAll={fetchAll}
            onPullAll={pullAll}
            onPushAll={requestPushAll}
            onPullBehind={pullBehind}
            onPushAhead={requestPushAhead}
            onSyncAll={requestSyncAll}
            onRunCommandAll={handleRunCommandAll}
            behindCount={behindCount}
            aheadCount={aheadCount}
            needsAttention={needsAttention}
            isRefreshingAll={isRefreshingAll}
            refreshingProjectCount={refreshingProjectCount}
            autoFetch={autoFetchProgress}
            lastRefreshedAt={lastRefreshedAt}
            batchTotal={batchTotal}
            batchStalled={batchStalled}
            onDismissBatch={dismissBatch}
            onAttentionClick={handleAttentionClick}
            onOpenShortcutsHelp={handleOpenShortcutsHelp}
          />
          </div>

          {/* Main content */}
          <main
            ref={scrollParentRef}
            className="app-panel flex-1 min-h-[240px] min-w-0 overflow-y-auto px-3 pt-3 pb-3 sm:px-4 sm:pt-4 sm:pb-4 lg:px-6 lg:pt-6 lg:pb-6"
          >
            <ErrorBoundary>
              <ActiveOpsIndicator ops={activeOps} onCancel={cancelOp} />
              <OfflineBanner
                online={online}
                failures={autoFetchFailures}
                onRetry={() => {
                  runAutoFetch().then(() => refreshAll()).catch(() => {});
                }}
                onDismissFailures={() => setAutoFetchFailures([])}
              />
              <ScrollParentProvider value={scrollParentRef}>
                <ProjectGrid
                  projects={sortedProjects}
                  loading={loading}
                  viewMode={viewMode}
                  isFiltered={searchQuery.trim().length > 0 || activeFilter !== "all" || activeGroup !== null}
                  sortBy={sortBy}
                  onSortChange={setSortBy}
                  onAddProject={handleAddProject}
                  onBulkImport={handleOpenBulkImport}
                  onDashboardDrillDown={handleDashboardDrillDown}
                  onReorder={!searchQuery.trim() && activeFilter === "all" && sortBy === "custom" ? handleReorder : undefined}
                  focusedIndex={focusIndex}
                />
              </ScrollParentProvider>
            </ErrorBoundary>
          </main>
        </div>
        </div>
      </ProjectProvider>

      <Suspense fallback={null}>
        <AddProjectDialog
          open={dialogOpen}
          onClose={handleCloseDialog}
          onAddProject={addProject}
          onImportWorkspace={importWorkspace}
          onInitProject={initProject}
        />
      </Suspense>

      <Suspense fallback={null}>
        <ConfirmDialog
          open={confirmDelete !== null}
          title={t("app.removeTitle")}
          skipKey="skip-remove-confirm"
          message={
            <>
              {t("app.removeConfirmPrefix")}{" "}
              <span className="font-semibold text-(--accent)">{confirmDelete?.name}</span>
              ? {t("app.removeConfirmSuffix")}
            </>
          }
          confirmLabel={t("common.remove")}
          onConfirm={handleConfirmDelete}
          onCancel={handleCancelDelete}
        />
      </Suspense>

      <OperationConfirmDialog
        open={batchConfirm !== null}
        operation={batchConfirm?.operation ?? "push_all"}
        targets={[
          {
            path: activeGroup ?? "/",
            label: activeGroup ? t("batchOps.groupScope") : t("batchOps.allProjects"),
          },
        ]}
        onConfirm={handleConfirmBatch}
        onCancel={handleCancelBatch}
      />

      <Suspense fallback={null}>
        <ExportImportDialog
          open={exportImportOpen}
          onClose={handleCloseExportImport}
          onSuccess={toast.success}
          onError={(msg: string, rawError?: unknown) => toast.error(msg, undefined, rawError)}
          onImportDone={refreshAll}
          activeGroup={activeGroup}
        />
      </Suspense>

      <Suspense fallback={null}>
        <ExportArchiveDialog
          open={exportArchiveOpen}
          onClose={handleCloseExportArchive}
          repoPath={exportArchivePath}
          onSuccess={toast.success}
          onError={(msg: string, rawError?: unknown) => toast.error(msg, undefined, rawError)}
        />
      </Suspense>

      <Suspense fallback={null}>
        <BulkImportDialog
          open={bulkImportOpen}
          onClose={handleCloseBulkImport}
          onSuccess={toast.success}
          onError={(msg: string, rawError?: unknown) => toast.error(msg, undefined, rawError)}
          onImportDone={refreshAll}
          activeGroup={activeGroup}
        />
      </Suspense>

      <Suspense fallback={null}>
        <TaskWorkspaceSheet
          open={taskWorkspacesOpen}
          projects={projects}
          onClose={() => setTaskWorkspacesOpen(false)}
          onSuccess={toast.success}
          onError={(msg: string, rawError?: unknown) => toast.error(msg, undefined, rawError)}
        />
      </Suspense>

      <Suspense fallback={null}>
        <SettingsDialog
          open={settingsOpen}
          onClose={handleCloseSettings}
          onSuccess={toast.success}
          onError={(msg: string, rawError?: unknown) => toast.error(msg, undefined, rawError)}
          accentColor={accentColor}
          onAccentChange={setAccentColor}
        />
      </Suspense>

      <Suspense fallback={null}>
        <TaskManagerDialog
          open={taskManagerOpen}
          onClose={() => setTaskManagerOpen(false)}
          onError={(msg: string) => toast.error(msg)}
        />
      </Suspense>

      <Suspense fallback={null}>
        {conflictResolvePath && (
          <Modal open onClose={() => setConflictResolvePath(null)} title={t("app.resolveConflicts")} width="xl">
            <div className="p-3">
              <Suspense fallback={null}>
                <ConflictResolver
                  path={conflictResolvePath}
                  onSuccess={toast.success}
                  onError={(msg: string) => toast.error(msg)}
                  onRefresh={() => { refreshProject(conflictResolvePath); }}
                  onComplete={() => setConflictResolvePath(null)}
                />
              </Suspense>
            </div>
          </Modal>
        )}
      </Suspense>

      <ToastContainer toasts={toast.toasts} onRemove={toast.removeToast} onPause={toast.pauseToast} onResume={toast.resumeToast} onAction={handleToastAction} undo={undoPrompt} onUndo={undoLast} onUndoDismiss={dismissUndo} />

      <Suspense fallback={null}>
        <ShortcutsHelp
          open={shortcutsHelpOpen}
          onClose={() => setShortcutsHelpOpen(false)}
        />
      </Suspense>

      <Suspense fallback={null}>
        <QuickDiffPanel
          open={quickDiffOpen}
          onClose={handleCloseQuickDiff}
        />
      </Suspense>

      <Suspense fallback={null}>
        <TerminalPanel
          open={terminalPanelOpen}
          initial={terminalInitial}
          workspaceLaunch={workspaceLaunch}
          onClose={handleCloseTerminalPanel}
          focusSignal={terminalFocusSignal}
          clearSignal={terminalClearSignal}
        />
      </Suspense>

      <Suspense fallback={null}>
        <ScriptPickerDialog
          open={batchPickerOpen}
          projectPath={groupProjects[0]?.project.path ?? ""}
          projectTitle={activeGroup ? t("batchOps.groupScope") : t("app.allProjects")}
          targets={groupProjects.map((p) => ({ path: p.project.path, title: p.project.name }))}
          onRun={handleBatchRun}
          onClose={() => setBatchPickerOpen(false)}
        />
      </Suspense>

      <Suspense fallback={null}>
        <CommandPalette
          open={paletteOpen}
          onClose={() => setPaletteOpen(false)}
          commands={paletteCommands}
          matchedProjects={matchedProjects}
          recentProjects={recentProjects}
          query={paletteQuery}
          onQueryChange={setPaletteQuery}
          onScrollToProject={scrollToProject}
          onAddRecent={addRecent}
        />
      </Suspense>
    </div>
  );
}
