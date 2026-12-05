import { memo, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  DndContext,
  KeyboardSensor,
  PointerSensor,
  closestCenter,
  useSensor,
  useSensors,
  type DragEndEvent,
} from "@dnd-kit/core";
import {
  SortableContext,
  sortableKeyboardCoordinates,
  useSortable,
  verticalListSortingStrategy,
} from "@dnd-kit/sortable";
import { CSS } from "@dnd-kit/utilities";
import type {
  ProjectDetail,
  TaskPreflightEntry,
  TaskStrategy,
  TaskWorkspaceDetail,
  TaskWorkspaceExecution,
  TaskWorkspaceOutcome,
  TaskWorkspacePlan,
} from "../../lib/types";
import * as api from "../../lib/tauri";
import { Button } from "../ui/primitives";
import { PlusIcon, RefreshIcon, WarningIcon } from "../ui/icons";
import { ConfirmPopover } from "../ui/ConfirmPopover";
import {
  RepoRow,
  draftFromEntry,
  isDraftValid,
  isSuggested,
  suggestSetup,
  summarizePlan,
  type EntryDraft,
} from "./RepoRow";

interface WorkspaceDetailProps {
  detail: TaskWorkspaceDetail;
  projects: ProjectDetail[];
  /** Branch + dirty state per project path, refreshed when the sheet opens. */
  observations: Record<string, { branch: string | null; dirty: number }>;
  onDetailChange: (detail: TaskWorkspaceDetail) => void;
  onRefreshList: () => Promise<void>;
  onBack: () => void;
  onSuccess: (message: string) => void;
  onError: (message: string) => void;
}

/** Anchor a popover on whatever button the user just pressed: the Button
 *  primitive reports clicks without an event, and the focused element IS that
 *  button at press time (pointer presses focus it too). */
function anchorFromFocused(): { x: number; y: number } {
  const rect = (document.activeElement as HTMLElement | null)?.getBoundingClientRect?.();
  if (!rect) return { x: 0, y: 0 };
  return { x: rect.right, y: rect.bottom };
}

/** Minutes-seconds with no leading noise: "just now" beats "0 minutes ago". */
function relativeTime(iso: string, t: (key: never, opts?: never) => string) {
  const then = new Date(iso).getTime();
  if (Number.isNaN(then)) return "";
  const minutes = Math.round((Date.now() - then) / 60000);
  if (minutes < 1) return t("taskws.justNow" as never);
  if (minutes < 60) return t("taskws.minutesAgo" as never, { count: minutes } as never);
  const hours = Math.round(minutes / 60);
  if (hours < 24) return t("taskws.hoursAgo" as never, { count: hours } as never);
  return t("taskws.daysAgo" as never, { count: Math.round(hours / 24) } as never);
}

/**
 * The sentence under the config that explains the suggestion, in the terms of
 * *this* repository: "branch from main" for a clean tree, a warning for a dirty
 * one. It is inert text, not a second validation — preflight owns the verdict.
 */
function suggestionLineFor(
  draft: EntryDraft,
  dirty: number,
  t: (key: never, opts?: never) => string,
): string | null {
  if (draft.strategy !== "create_branch" || !draft.base_branch) return null;
  if (dirty > 0) return t("taskws.suggestionDirty" as never, { count: dirty } as never);
  return t("taskws.suggestionCreateBranch" as never, { base: draft.base_branch } as never);
}

/**
 * One press in the three-step flow. A done step is de-emphasised (tick + grey)
 * so the only thing that reads as "next" is the step that is actually next.
 */
function Step({ index, done, children }: { index: number; done: boolean; children: React.ReactNode }) {
  return (
    <li
      data-testid={`taskws-step-${index}`}
      data-done={done || undefined}
      className={`flex items-center gap-1 ${done ? "text-[var(--mac-text-tertiary)]" : "text-[var(--mac-text-secondary)]"}`}
    >
      {done && <span aria-hidden="true">✓</span>}
      {children}
    </li>
  );
}

function SortableRow({ id, children }: { id: string; children: (args: Record<string, unknown>) => React.ReactNode }) {
  const { attributes, listeners, setNodeRef, transform, transition, isDragging } = useSortable({ id });
  return (
    <div
      ref={setNodeRef}
      style={{ transform: CSS.Transform.toString(transform), transition, opacity: isDragging ? 0.5 : 1 }}
    >
      {children({ attributes, listeners, isDragging })}
    </div>
  );
}

/**
 * A task workspace, open for editing.
 *
 * The shape follows the work: a header that says whether the plan can run, a
 * list of repositories where each row owns its configuration, and — once the
 * plan has run — the outcome on the row it belongs to rather than in a detached
 * results box. Drafts are local: nothing reaches the backend until the row's
 * Save, so typing never produces a request and never steals focus.
 */
export const WorkspaceDetail = memo(function WorkspaceDetail({
  detail,
  projects,
  observations,
  onDetailChange,
  onRefreshList,
  onBack,
  onSuccess,
  onError,
}: WorkspaceDetailProps) {
  const { t } = useTranslation();
  const workspace = detail.workspace;
  const [drafts, setDrafts] = useState<Record<string, EntryDraft>>(() =>
    Object.fromEntries(detail.entries.map((item) => [item.entry.id, draftFromEntry(item.entry)]))
  );
  const [expanded, setExpanded] = useState<Record<string, boolean>>({});
  const [savingId, setSavingId] = useState<string | null>(null);
  const [removingId, setRemovingId] = useState<string | null>(null);
  const [plan, setPlan] = useState<TaskWorkspacePlan | null>(null);
  const [execution, setExecution] = useState<TaskWorkspaceExecution | null>(null);
  const [outcomes, setOutcomes] = useState<TaskWorkspaceOutcome[]>([]);
  const [preflightBusy, setPreflightBusy] = useState(false);
  const [running, setRunning] = useState(false);
  const [continueOnFailure, setContinueOnFailure] = useState(false);
  const [executeAnchor, setExecuteAnchor] = useState<{ x: number; y: number } | null>(null);
  const [archiveAnchor, setArchiveAnchor] = useState<{ x: number; y: number } | null>(null);
  const [editingName, setEditingName] = useState(false);
  const [nameDraft, setNameDraft] = useState(workspace.name);
  const [addError, setAddError] = useState<string | null>(null);
  const nameRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    setNameDraft(workspace.name);
  }, [workspace.name]);

  useEffect(() => {
    if (editingName) requestAnimationFrame(() => nameRef.current?.select());
  }, [editingName]);

  // Load the previous run so a workspace remembers where it left off.
  useEffect(() => {
    let cancelled = false;
    api
      .listTaskWorkspaceOutcomes(workspace.id)
      .then((items) => {
        if (!cancelled) setOutcomes(items);
      })
      .catch(() => {
        /* history is a convenience: a missing list must not block editing */
      });
    return () => {
      cancelled = true;
    };
  }, [workspace.id]);

  // Entries can arrive from the parent (add/remove/reorder) while drafts are
  // already open; keep a draft for every entry and drop ones that are gone.
  useEffect(() => {
    setDrafts((current) => {
      const next: Record<string, EntryDraft> = {};
      for (const item of detail.entries) {
        next[item.entry.id] = current[item.entry.id] ?? draftFromEntry(item.entry);
      }
      return next;
    });
  }, [detail.entries]);

  const sensors = useSensors(
    useSensor(PointerSensor, { activationConstraint: { distance: 6 } }),
    useSensor(KeyboardSensor, { coordinateGetter: sortableKeyboardCoordinates })
  );

  const preflightById = useMemo(() => {
    const map = new Map<string, TaskPreflightEntry>();
    for (const item of plan?.entries ?? []) map.set(item.entry.entry.id, item);
    return map;
  }, [plan]);

  const outcomeById = useMemo(() => {
    const map = new Map<string, TaskWorkspaceOutcome>();
    for (const item of execution?.outcomes ?? outcomes) map.set(item.entry_id, item);
    return map;
  }, [execution, outcomes]);

  /**
   * Fill every repository with the suggested setup in one press.
   *
   * The point is not to guess — it is to make the first run cheap enough to try.
   * Nothing is saved here: this only fills drafts, and each row still shows the
   * suggested badge until the user saves or edits it.
   */
  const suggestedByPath = useMemo(() => {
    const map = new Map<string, ReturnType<typeof suggestSetup>>();
    for (const item of detail.entries) {
      map.set(item.entry.id, suggestSetup(observations[item.project.path]?.branch ?? null, workspace.name));
    }
    return map;
  }, [detail.entries, observations, workspace.name]);

  const applySuggestions = useCallback(() => {
    setDrafts((current) => {
      const next = { ...current };
      for (const item of detail.entries) {
        const suggestion = suggestedByPath.get(item.entry.id);
        if (!suggestion) continue;
        next[item.entry.id] = {
          strategy: suggestion.strategy,
          target_branch: suggestion.target_branch,
          base_branch: suggestion.base_branch,
          worktree_path: null,
        };
      }
      return next;
    });
    // The suggestion describes a configuration that has not been saved yet.
    setPlan(null);
    setExpanded(Object.fromEntries(detail.entries.map((item) => [item.entry.id, true])));
  }, [detail.entries, suggestedByPath]);

  const dirtyRows = detail.entries.filter((item) => {
    const draft = drafts[item.entry.id];
    return draft && !isDraftValid(draft);
  }).length;

  // Rows whose draft differs from what is saved: the plan would be a lie until
  // these are saved, so the toolbar says so instead of leaving a grey button.
  const unsavedRows = detail.entries.filter((item) => {
    const draft = drafts[item.entry.id];
    if (!draft) return false;
    const saved = draftFromEntry(item.entry);
    return (
      draft.strategy !== saved.strategy ||
      (draft.target_branch ?? "") !== (saved.target_branch ?? "") ||
      (draft.base_branch ?? "") !== (saved.base_branch ?? "") ||
      (draft.worktree_path ?? "") !== (saved.worktree_path ?? "")
    );
  }).length;

  const suggestedRows = detail.entries.filter((item) =>
    isSuggested(drafts[item.entry.id] ?? draftFromEntry(item.entry), suggestedByPath.get(item.entry.id) ?? null)
  ).length;

  const hasBlockers = Boolean(plan) && summarizePlan(plan!.entries).attention > 0;
  const canExecute = Boolean(plan) && !hasBlockers && dirtyRows === 0 && !running;

  const runPreflight = useCallback(async () => {
    setPreflightBusy(true);
    try {
      setPlan(await api.preflightTaskWorkspace(workspace.id));
    } catch (error) {
      onError(String(error));
    } finally {
      setPreflightBusy(false);
    }
  }, [onError, workspace.id]);

  const saveRow = useCallback(
    async (entryId: string) => {
      const draft = drafts[entryId];
      if (!draft) return;
      const item = detail.entries.find((candidate) => candidate.entry.id === entryId);
      if (!item) return;
      setSavingId(entryId);
      try {
        const next = await api.updateTaskWorkspaceEntry(workspace.id, entryId, {
          strategy: draft.strategy,
          target_branch: draft.target_branch || null,
          base_branch: draft.base_branch || null,
          worktree_path: draft.worktree_path || null,
          sort_order: item.entry.sort_order,
        });
        onDetailChange(next);
        // The plan was computed against the old configuration; it is now a
        // statement about a task that no longer exists. Drop it rather than
        // leave a stale green light on screen.
        setPlan(null);
      } catch (error) {
        onError(String(error));
      } finally {
        setSavingId(null);
      }
    },
    [detail.entries, drafts, onDetailChange, onError, workspace.id]
  );

  const changeStrategy = useCallback(
    (item: { entry: { id: string } }, strategy: TaskStrategy) => {
      setDrafts((current) => {
        const draft = current[item.entry.id];
        if (!draft) return current;
        // A strategy does not carry fields it cannot use: keeping a stale
        // worktree path through a switch back to "create a branch" is how the
        // wrong directory gets created later. Values the new strategy DOES use
        // are kept, so toggling between two branch strategies costs no retyping.
        const next: EntryDraft = {
          strategy,
          target_branch: strategy === "retain_current" || strategy === "reuse_worktree" ? null : draft.target_branch,
          base_branch: strategy === "create_branch" ? draft.base_branch : null,
          worktree_path:
            strategy === "create_worktree" || strategy === "reuse_worktree" ? draft.worktree_path : null,
        };
        return { ...current, [item.entry.id]: next };
      });
    },
    []
  );

  const removeRow = useCallback(
    async (entryId: string) => {
      setRemovingId(entryId);
      try {
        onDetailChange(await api.removeTaskWorkspaceProject(workspace.id, entryId));
        setPlan(null);
      } catch (error) {
        onError(String(error));
      } finally {
        setRemovingId(null);
      }
    },
    [onDetailChange, onError, workspace.id]
  );

  const execute = useCallback(async () => {
    if (!plan) return;
    setExecuteAnchor(null);
    setRunning(true);
    try {
      const result = await api.executeTaskWorkspacePlan(plan, continueOnFailure);
      setExecution(result);
      setOutcomes(result.outcomes);
      const failed = result.outcomes.filter((item) => item.state === "failed").length;
      if (failed === 0) onSuccess(t("taskws.executionSucceeded", { count: result.outcomes.length }));
      else onError(t("taskws.executionPartial", { failed, total: result.outcomes.length }));
    } catch (error) {
      onError(String(error));
    } finally {
      setRunning(false);
    }
  }, [continueOnFailure, onError, onSuccess, plan, t]);

  const handleDragEnd = useCallback(
    async (event: DragEndEvent) => {
      const { active, over } = event;
      if (!over || active.id === over.id) return;
      const ids = detail.entries.map((item) => item.entry.id);
      const from = ids.indexOf(String(active.id));
      const to = ids.indexOf(String(over.id));
      if (from < 0 || to < 0) return;
      const next = [...ids];
      next.splice(to, 0, ...next.splice(from, 1));
      try {
        onDetailChange(await api.reorderTaskWorkspaceEntries(workspace.id, next));
      } catch (error) {
        onError(String(error));
      }
    },
    [detail.entries, onDetailChange, onError, workspace.id]
  );

  const rename = useCallback(async () => {
    const name = nameDraft.trim();
    setEditingName(false);
    if (!name || name === workspace.name) {
      setNameDraft(workspace.name);
      return;
    }
    try {
      await api.updateTaskWorkspace(workspace.id, { name, description: workspace.description });
      await onRefreshList();
      onDetailChange({ ...detail, workspace: { ...workspace, name } });
    } catch (error) {
      setNameDraft(workspace.name);
      onError(String(error));
    }
  }, [detail, nameDraft, onDetailChange, onError, onRefreshList, workspace]);

  const addProject = useCallback(
    async (projectId: string) => {
      setAddError(null);
      try {
        onDetailChange(await api.addTaskWorkspaceProject(workspace.id, projectId));
        setPlan(null);
      } catch (error) {
        setAddError(String(error));
        onError(String(error));
      }
    },
    [onDetailChange, onError, workspace.id],
  );

  const restorable = workspace.status === "archived";
  const available = projects.filter(
    (project) => !detail.entries.some((item) => item.project.id === project.project.id)
  );
  const summary = plan ? summarizePlan(plan.entries) : null;
  const lastOutcome = outcomes[0];

  return (
    <div className="flex h-full min-h-0 flex-col">
      {/* ── Header: identity + the state of the plan ─────────────────── */}
      <div className="border-b border-[var(--mac-separator)] px-4 pb-2.5">
        <div className="flex items-center gap-1.5">
          <button
            type="button"
            onClick={onBack}
            className="mac-btn !h-[20px] !px-1.5 !text-[11px] !text-[var(--mac-text-secondary)]"
          >
            ‹ {t("taskws.back")}
          </button>
          <span className="ml-auto flex items-center gap-1">
            <Button
              size="sm"
              icon={<RefreshIcon size={11} />}
              onClick={runPreflight}
              disabled={preflightBusy || running}
              aria-busy={preflightBusy}
              title={t("taskws.preflightExplain")}
            >
              {t("taskws.checkPlan")}
            </Button>
            {restorable ? (
              <Button
                size="sm"
                onClick={async () => {
                  try {
                    await api.unarchiveTaskWorkspace(workspace.id);
                    await onRefreshList();
                    onSuccess(t("taskws.restored", { name: workspace.name }));
                  } catch (error) {
                    onError(String(error));
                  }
                }}
              >
                {t("taskws.restore")}
              </Button>
            ) : (
              <Button
                size="sm"
                destructive
                onClick={() => setArchiveAnchor(anchorFromFocused())}
                aria-haspopup="dialog"
                aria-expanded={Boolean(archiveAnchor)}
              >
                {t("taskws.archive")}
              </Button>
            )}
            <Button
              size="sm"
              variant="accent"
              disabled={!canExecute}
              aria-busy={running}
              title={
                !plan
                  ? t("taskws.checkFirst")
                  : hasBlockers
                    ? t("taskws.preflightAttention")
                    : dirtyRows > 0
                      ? t("taskws.executeHint")
                      : t("taskws.executeExplain")
              }
              aria-haspopup={canExecute ? "dialog" : undefined}
              aria-expanded={Boolean(executeAnchor)}
              onClick={() => setExecuteAnchor(anchorFromFocused())}
            >
              {t("taskws.executePlan")}
            </Button>
          </span>
        </div>

        {editingName ? (
          <input
            ref={nameRef}
            value={nameDraft}
            onChange={(event) => setNameDraft(event.target.value)}
            onBlur={rename}
            onKeyDown={(event) => {
              if (event.key === "Enter") rename();
              if (event.key === "Escape") {
                setNameDraft(workspace.name);
                setEditingName(false);
              }
            }}
            aria-label={t("taskws.renameAria")}
            className="mt-1 h-6 w-full rounded-[5px] bg-[var(--mac-control-bg)] px-1.5 text-[13px] font-semibold text-[var(--mac-text-primary)] shadow-[inset_0_0_0_1px_var(--mac-tint)] outline-none"
          />
        ) : (
          <button
            type="button"
            onClick={() => setEditingName(true)}
            className="mt-1 block max-w-full truncate rounded-[5px] text-left text-[13px] font-semibold text-[var(--mac-text-primary)] hover:text-[var(--mac-tint)]"
            title={t("taskws.renameHint")}
          >
            {workspace.name}
          </button>
        )}

        <div className="mt-0.5 flex flex-wrap items-center gap-x-2 gap-y-1 text-[10.5px] text-[var(--mac-text-secondary)]">
          {restorable && (
            <span className="rounded-full bg-[var(--mac-control-bg)] px-1.5 font-medium">
              {t("taskws.archivedBadge")}
            </span>
          )}
          <span>{t("taskws.repos", { count: detail.entries.length })}</span>
          {summary && (
            <>
              <span className="text-[var(--mac-text-tertiary)]">·</span>
              <span>{t("taskws.readyCount", { count: summary.ready })}</span>
              {summary.attention > 0 && (
                <span className="text-[#c93400] dark:text-[#ffa53a]">
                  {t("taskws.attentionCount", { count: summary.attention })}
                </span>
              )}
            </>
          )}
          {plan && (
            <>
              <span className="text-[var(--mac-text-tertiary)]">·</span>
              <span className="text-[var(--mac-text-tertiary)]">
                {t("taskws.preflightSummary", { time: relativeTime(plan.generated_at, t) })}
              </span>
            </>
          )}
          {!plan && lastOutcome && (
            <>
              <span className="text-[var(--mac-text-tertiary)]">·</span>
              <span className="text-[var(--mac-text-tertiary)]">
                {t("taskws.lastRun", { time: relativeTime(lastOutcome.created_at, t) })}
              </span>
            </>
          )}
        </div>
      </div>

      {/* ── What to do next ───────────────────────────────────────────────
          Three presses in order, each labelled with what it does rather than a
          noun: a newcomer has no idea that "Preflight" must precede "Execute".
          The current step is the only one that looks primary. */}
      <div className="border-b border-[var(--mac-separator)] px-4 py-1.5">
        <ol className="flex flex-wrap items-center gap-x-1.5 gap-y-1 text-[10.5px] text-[var(--mac-text-secondary)]">
          <Step index={1} done={suggestedRows > 0 || unsavedRows === 0 && plan !== null}>
            {t("taskws.stepConfigure")}
          </Step>
          <li aria-hidden="true" className="text-[var(--mac-text-tertiary)]">
            ›
          </li>
          <Step index={2} done={Boolean(plan)}>
            {t("taskws.stepCheck")}
          </Step>
          <li aria-hidden="true" className="text-[var(--mac-text-tertiary)]">
            ›
          </li>
          <Step index={3} done={Boolean(execution)}>
            {t("taskws.stepRun")}
          </Step>
        </ol>

        {detail.entries.length > 0 && (
          <div className="mt-1 flex flex-wrap items-center gap-1.5">
            <Button
              size="sm"
              onClick={applySuggestions}
              title={t("taskws.suggestAllHint")}
            >
              {t("taskws.suggestAll")}
            </Button>
            {unsavedRows > 0 && (
              <span className="text-[10.5px] text-[#c93400] dark:text-[#ffa53a]">
                {t("taskws.unsavedRows", { count: unsavedRows })}
              </span>
            )}
          </div>
        )}
      </div>

      {/* ── Repositories ──────────────────────────────────────────────── */}
      <div className="min-h-0 flex-1 overflow-y-auto overscroll-contain px-2.5 py-2">
        {detail.entries.length === 0 ? (
          <p className="px-1.5 py-6 text-center text-[11.5px] text-[var(--mac-text-secondary)]">
            {t("taskws.noRepos")}
          </p>
        ) : (
          <DndContext sensors={sensors} collisionDetection={closestCenter} onDragEnd={handleDragEnd}>
            <SortableContext
              items={detail.entries.map((item) => item.entry.id)}
              strategy={verticalListSortingStrategy}
            >
              <ul className="space-y-1">
                {detail.entries.map(({ entry, project }) => {
                  const draft = drafts[entry.id] ?? draftFromEntry(entry);
                  const observed = observations[project.path];
                  const outcome = outcomeById.get(entry.id);
                  return (
                    <SortableRow key={entry.id} id={entry.id}>
                      {(dragProps) => (
                        <RepoRow
                          entry={entry}
                          projectName={project.name}
                          projectPath={project.path}
                          observedBranch={observed?.branch ?? null}
                          dirtyCount={observed?.dirty ?? 0}
                          draft={draft}
                          preflight={preflightById.get(entry.id)}
                          outcomeState={outcome?.state}
                          outcomeMessage={outcome?.message}
                          expanded={Boolean(expanded[entry.id])}
                          busy={savingId === entry.id || removingId === entry.id}
                          showHandle={detail.entries.length > 1}
                          dragHandle={dragProps as never}
                          suggested={isSuggested(draft, suggestedByPath.get(entry.id) ?? null)}
                          suggestionLine={suggestionLineFor(draft, observed?.dirty ?? 0, t)}
                          onToggleExpanded={() =>
                            setExpanded((current) => ({ ...current, [entry.id]: !current[entry.id] }))
                          }
                          onDraftChange={(next) =>
                            setDrafts((current) => ({ ...current, [entry.id]: next }))
                          }
                          onStrategyChange={(strategy) => changeStrategy({ entry }, strategy)}
                          onSave={() => void saveRow(entry.id)}
                          onDiscard={() =>
                            setDrafts((current) => ({ ...current, [entry.id]: draftFromEntry(entry) }))
                          }
                          onRemove={() => void removeRow(entry.id)}
                        />
                      )}
                    </SortableRow>
                  );
                })}
              </ul>
            </SortableContext>
          </DndContext>
        )}

        {/* ── Add a repository ─────────────────────────────────────────── */}
        <div className="mt-2 px-1.5">
          {available.length === 0 ? (
            <p className="text-[10.5px] text-[var(--mac-text-tertiary)]">
              {t("taskws.noProjectsAvailable")}
            </p>
          ) : (
            <>
              <p className="mb-1 text-[10.5px] font-medium text-[var(--mac-text-secondary)]">
                {t("taskws.addRegistered")}
              </p>
              <div className="flex flex-wrap gap-1">
                {available.map(({ project }) => (
                  <Button
                    key={project.id}
                    size="sm"
                    icon={<PlusIcon size={10} />}
                    onClick={() => void addProject(project.id)}
                  >
                    {project.name}
                  </Button>
                ))}
              </div>
            </>
          )}
          {addError && (
            <p role="alert" className="mt-1 text-[10.5px] text-[#d70015] dark:text-[#ff6961]">
              {addError}
            </p>
          )}
        </div>
      </div>

      {/* ── Footer: only what the run needs ───────────────────────────── */}
      {(plan || running) && (
        <div className="border-t border-[var(--mac-separator)] px-4 py-2">
          {hasBlockers && (
            <p className="mb-1 flex items-center gap-1 text-[10.5px] text-[#c93400] dark:text-[#ffa53a]">
              <WarningIcon size={11} />
              {t("taskws.preflightAttention")}
            </p>
          )}
          {!hasBlockers && dirtyRows > 0 && (
            <p className="mb-1 text-[10.5px] text-[var(--mac-text-secondary)]">
              {t("taskws.executeHint")}
            </p>
          )}
          <label className="flex items-center gap-1.5 text-[10.5px] text-[var(--mac-text-secondary)]">
            <input
              type="checkbox"
              checked={continueOnFailure}
              onChange={(event) => setContinueOnFailure(event.target.checked)}
            />
            {t("taskws.continueOnFailure")}
          </label>
        </div>
      )}

      {executeAnchor && plan && (
        <ConfirmPopover
          open
          anchor={executeAnchor}
          title={t("taskws.executeTitle")}
          item={{
            headline: t("taskws.executeHeadline", { count: plan.entries.length }),
            detail: plan.entries.map((item) => item.entry.project.name).join(", "),
            consequence: t("taskws.executeConsequence", { count: summary?.ready ?? 0 }),
            recovery: t("taskws.executeRecovery"),
          }}
          confirmLabel={t("taskws.executePlan")}
          onConfirm={execute}
          onCancel={() => setExecuteAnchor(null)}
        />
      )}

      {archiveAnchor && (
        <ConfirmPopover
          open
          anchor={archiveAnchor}
          title={t("taskws.archiveTitle")}
          item={{
            headline: workspace.name,
            detail: t("taskws.repos", { count: detail.entries.length }),
            consequence: t("taskws.archiveConsequence"),
            recovery: t("taskws.archiveRecovery"),
          }}
          confirmLabel={t("taskws.archive")}
          onConfirm={async () => {
            setArchiveAnchor(null);
            try {
              await api.archiveTaskWorkspace(workspace.id);
              await onRefreshList();
              onSuccess(t("taskws.archived"));
              onBack();
            } catch (error) {
              onError(String(error));
            }
          }}
          onCancel={() => setArchiveAnchor(null)}
        />
      )}
    </div>
  );
});
