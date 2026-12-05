import { useCallback, useEffect, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import type { ProjectDetail, TaskWorkspace, TaskWorkspaceDetail } from "../../lib/types";
import * as api from "../../lib/tauri";
import { refreshProject } from "../../lib/tauri";
import { Sheet } from "../ui/Sheet";
import { Button } from "../ui/primitives";
import { LoadingState } from "../ui/loading";
import { WorkspaceDetail } from "./WorkspaceDetail";
import { IntroHint } from "./IntroHint";

interface TaskWorkspaceSheetProps {
  open: boolean;
  projects: ProjectDetail[];
  onClose: () => void;
  onSuccess: (message: string) => void;
  onError: (message: string) => void;
}

export interface Observation {
  branch: string | null;
  dirty: number;
}

/**
 * Task workspaces, as a trailing-edge sheet.
 *
 * A task is working context, not a form you fill once: it stays open while the
 * user checks a repository, runs the plan, and comes back to it. A centred
 * modal would take the window hostage for that, so this is a sheet — the page
 * behind stays visible and Escape/press-outside dismisses it.
 *
 * The sheet has exactly two screens: the list (what tasks exist) and one task
 * (what it will do). The create form is a screen, not a box wedged under the
 * list, so the first run does not start with a half-filled form on top of data
 * the user has not read yet.
 */
export function TaskWorkspaceSheet({
  open,
  projects,
  onClose,
  onSuccess,
  onError,
}: TaskWorkspaceSheetProps) {
  const { t } = useTranslation();
  const [workspaces, setWorkspaces] = useState<TaskWorkspace[]>([]);
  const [detail, setDetail] = useState<TaskWorkspaceDetail | null>(null);
  const [listLoading, setListLoading] = useState(false);
  const [listError, setListError] = useState<string | null>(null);
  const [creating, setCreating] = useState(false);
  const [name, setName] = useState("");
  const [description, setDescription] = useState("");
  const [projectIds, setProjectIds] = useState<Set<string>>(new Set());
  const [creatingBusy, setCreatingBusy] = useState(false);
  const [createError, setCreateError] = useState<string | null>(null);
  const [showArchived, setShowArchived] = useState(false);
  const [observations, setObservations] = useState<Record<string, Observation>>({});

  const load = useCallback(async () => {
    setListLoading(true);
    setListError(null);
    try {
      setWorkspaces(await api.listTaskWorkspaces(true));
    } catch (error) {
      setListError(String(error));
    } finally {
      setListLoading(false);
    }
  }, []);

  // Reset to the list every time the sheet opens: landing in a half-edited
  // task after dismissing it once would make dismissing feel unsafe.
  useEffect(() => {
    if (!open) return;
    setDetail(null);
    setCreating(false);
    setCreateError(null);
    void load();
  }, [open, load]);

  /**
   * Branch + dirty state for each repository in the task. This is the whole
   * reason the sheet can explain itself: "needs a decision" is only actionable
   * when the row also shows which branch you are on and how much is uncommitted.
   */
  const observe = useCallback(async (entries: TaskWorkspaceDetail["entries"]) => {
    const results = await Promise.all(
      entries.map(async (item) => {
        try {
          const { current_branch: branch, status } = await refreshProject(item.project.path);
          return [
            item.project.path,
            {
              branch: branch || null,
              dirty: status.modified + status.staged + status.untracked,
            },
          ] as const;
        } catch {
          return [item.project.path, { branch: null, dirty: 0 }] as const;
        }
      })
    );
    setObservations(Object.fromEntries(results));
  }, []);

  const openWorkspace = useCallback(
    async (id: string) => {
      try {
        const next = await api.getTaskWorkspace(id);
        setDetail(next);
        setCreating(false);
        void observe(next.entries);
      } catch (error) {
        onError(String(error));
      }
    },
    [observe, onError]
  );

  const create = useCallback(async () => {
    const trimmed = name.trim();
    if (!trimmed) {
      setCreateError(t("taskws.nameRequired"));
      return;
    }
    setCreatingBusy(true);
    setCreateError(null);
    try {
      const created = await api.createTaskWorkspace({
        name: trimmed,
        description: description.trim() || null,
        project_ids: [...projectIds],
      });
      setName("");
      setDescription("");
      setProjectIds(new Set());
      setCreating(false);
      setDetail(created);
      await load();
      void observe(created.entries);
      onSuccess(t("taskws.created", { name: created.workspace.name }));
    } catch (error) {
      setCreateError(String(error));
    } finally {
      setCreatingBusy(false);
    }
  }, [description, load, name, observe, onSuccess, projectIds, t]);

  const toggleProject = (id: string) =>
    setProjectIds((current) => {
      const next = new Set(current);
      next.has(id) ? next.delete(id) : next.add(id);
      return next;
    });

  const activeList = useMemo(
    () => workspaces.filter((workspace) => workspace.status === "active"),
    [workspaces]
  );
  const archivedList = useMemo(
    () => workspaces.filter((workspace) => workspace.status === "archived"),
    [workspaces]
  );

  const restore = useCallback(
    async (workspace: TaskWorkspace) => {
      try {
        await api.unarchiveTaskWorkspace(workspace.id);
        await load();
        onSuccess(t("taskws.restored", { name: workspace.name }));
      } catch (error) {
        onError(String(error));
      }
    },
    [load, onError, onSuccess, t]
  );

  const title = detail ? detail.workspace.name : t("taskws.title");
  const subtitle = detail ? undefined : t("taskws.subtitle");

  return (
    <Sheet
      open={open}
      onClose={onClose}
      title={title}
      subtitle={subtitle}
      widthClassName="max-w-[480px]"
    >
      {detail ? (
        <WorkspaceDetail
          detail={detail}
          projects={projects}
          observations={observations}
          onDetailChange={(next) => {
            setDetail(next);
            void observe(next.entries);
          }}
          onRefreshList={load}
          onBack={() => {
            setDetail(null);
            void load();
          }}
          onSuccess={onSuccess}
          onError={onError}
        />
      ) : creating ? (
        <div className="space-y-2 px-4 py-3">
          <h3 className="text-[12.5px] font-semibold text-[var(--mac-text-primary)]">
            {t("taskws.createTitle")}
          </h3>
          <p className="text-[11px] leading-[1.45] text-[var(--mac-text-secondary)]">
            {t("taskws.createExplain")}
          </p>
          <div>
            <label
              htmlFor="taskws-new-name"
              className="block text-[10.5px] font-medium text-[var(--mac-text-secondary)]"
            >
              {t("taskws.nameLabel")}
            </label>
            <input
              id="taskws-new-name"
              value={name}
              onChange={(event) => {
                setName(event.target.value);
                setCreateError(null);
              }}
              onKeyDown={(event) => {
                if (event.key === "Enter") void create();
              }}
              placeholder={t("taskws.namePlaceholder")}
              aria-invalid={createError ? true : undefined}
              autoFocus
              className="mt-0.5 h-7 w-full rounded-[5px] bg-[var(--mac-control-bg)] px-1.5 text-[12.5px] text-[var(--mac-text-primary)] shadow-[inset_0_0_0_1px_var(--mac-separator)] outline-none placeholder:text-[var(--mac-text-tertiary)] focus:shadow-[inset_0_0_0_1px_var(--mac-tint)]"
            />
            {createError && (
              <p role="alert" className="mt-0.5 text-[10.5px] text-[#d70015] dark:text-[#ff6961]">
                {createError}
              </p>
            )}
          </div>
          <div>
            <label
              htmlFor="taskws-new-desc"
              className="block text-[10.5px] font-medium text-[var(--mac-text-secondary)]"
            >
              {t("taskws.descLabel")}
            </label>
            <textarea
              id="taskws-new-desc"
              value={description}
              onChange={(event) => setDescription(event.target.value)}
              placeholder={t("taskws.descPlaceholder")}
              rows={2}
              className="mt-0.5 w-full rounded-[5px] bg-[var(--mac-control-bg)] px-1.5 py-1 text-[12px] text-[var(--mac-text-primary)] shadow-[inset_0_0_0_1px_var(--mac-separator)] outline-none placeholder:text-[var(--mac-text-tertiary)] focus:shadow-[inset_0_0_0_1px_var(--mac-tint)]"
            />
          </div>
          <div>
            <p className="mb-1 text-[10.5px] font-medium text-[var(--mac-text-secondary)]">
              {t("taskws.repositories")}
            </p>
            <div className="max-h-52 space-y-0.5 overflow-y-auto rounded-[6px] bg-[var(--mac-control-bg)] p-1">
              {projects.length === 0 && (
                <p className="px-1.5 py-2 text-[10.5px] text-[var(--mac-text-tertiary)]">
                  {t("taskws.noProjectsAtAll")}
                </p>
              )}
              {projects.map(({ project }) => (
                <label
                  key={project.id}
                  className="mac-row flex cursor-pointer items-center gap-1.5 rounded-[5px] px-1.5 py-1 text-[11.5px]"
                >
                  <input
                    type="checkbox"
                    checked={projectIds.has(project.id)}
                    onChange={() => toggleProject(project.id)}
                  />
                  <span className="min-w-0 flex-1 truncate text-[var(--mac-text-primary)]">
                    {project.name}
                  </span>
                  <span className="shrink-0 truncate font-mono text-[10px] text-[var(--mac-text-tertiary)]">
                    {project.path}
                  </span>
                </label>
              ))}
            </div>
          </div>
          <div className="flex justify-end gap-1.5 pt-0.5">
            <Button onClick={() => setCreating(false)} disabled={creatingBusy}>
              {t("common.cancel")}
            </Button>
            <Button variant="accent" onClick={create} disabled={creatingBusy} aria-busy={creatingBusy}>
              {t("taskws.create")}
            </Button>
          </div>
        </div>
      ) : (
        <div className="min-h-0 flex-1 overflow-y-auto overscroll-contain px-2.5 py-2">
          <IntroHint />
          <div className="mb-1.5 flex items-center gap-1.5 px-1.5">
            <span className="text-[10.5px] font-medium uppercase tracking-[0.04em] text-[var(--mac-text-tertiary)]">
              {t("taskws.title")}
            </span>
            <Button
              size="sm"
              className="ml-auto"
              variant="accent"
              onClick={() => setCreating(true)}
            >
              {t("taskws.newTask")}
            </Button>
          </div>

          {listLoading ? (
            <LoadingState variant="inline" label={t("common.loading")} />
          ) : listError ? (
            <div role="alert" className="space-y-1.5 rounded-[6px] bg-[var(--mac-control-bg)] p-2">
              <p className="text-[11.5px] text-[#d70015] dark:text-[#ff6961]">
                {t("taskws.loadFailed")}
              </p>
              <Button size="sm" onClick={() => void load()}>
                {t("common.retry")}
              </Button>
            </div>
          ) : activeList.length === 0 ? (
            /* An empty list is the first thing a new user sees, so it carries
               the example and the one action instead of a bare sentence. */
            <div className="px-1.5 py-3">
              <p className="text-[12px] font-medium text-[var(--mac-text-primary)]">
                {t("taskws.emptyTitle")}
              </p>
              <p className="mt-1 text-[11.5px] leading-[1.45] text-[var(--mac-text-secondary)]">
                {t("taskws.emptyBody")}
              </p>
              <p className="mt-1 text-[11px] leading-[1.45] text-[var(--mac-text-tertiary)]">
                {t("taskws.emptyExample")}
              </p>
              <Button
                size="sm"
                variant="accent"
                className="mt-2"
                onClick={() => setCreating(true)}
              >
                {t("taskws.createFirst")}
              </Button>
            </div>
          ) : (
            <ul className="space-y-1">
              {activeList.map((workspace) => (
                <li key={workspace.id}>
                  <button
                    type="button"
                    onClick={() => void openWorkspace(workspace.id)}
                    data-testid="taskws-list-item"
                    className="mac-row w-full rounded-[8px] px-2 py-1.5 text-left"
                  >
                    <span className="flex items-baseline gap-1.5">
                      <span className="min-w-0 flex-1 truncate text-[12.5px] font-medium text-[var(--mac-text-primary)]">
                        {workspace.name}
                      </span>
                      <span className="shrink-0 text-[10px] text-[var(--mac-text-tertiary)]">
                        {workspace.last_opened_at
                          ? t("taskws.openedAt", {
                              time: new Date(workspace.last_opened_at).toLocaleDateString(),
                            })
                          : ""}
                      </span>
                    </span>
                    <span className="block truncate text-[10.5px] text-[var(--mac-text-secondary)]">
                      {workspace.description || t("taskws.noDescription")}
                    </span>
                  </button>
                </li>
              ))}
            </ul>
          )}

          {archivedList.length > 0 && (
            <div className="mt-2 border-t border-[var(--mac-separator)] px-1.5 pt-1.5">
              <button
                type="button"
                onClick={() => setShowArchived((value) => !value)}
                aria-expanded={showArchived}
                className="flex w-full items-center gap-1 text-[10.5px] font-medium text-[var(--mac-text-secondary)] hover:text-[var(--mac-text-primary)]"
              >
                <span className={`transition-transform duration-150 ${showArchived ? "rotate-90" : ""}`}>
                  ›
                </span>
                {t("taskws.archivedSection")}
                <span className="text-[var(--mac-text-tertiary)]">{archivedList.length}</span>
              </button>
              {showArchived && (
                <ul className="mt-1 space-y-0.5">
                  {archivedList.map((workspace) => (
                    <li
                      key={workspace.id}
                      className="flex items-center gap-1.5 rounded-[6px] px-1 py-0.5"
                    >
                      <span className="min-w-0 flex-1 truncate text-[11.5px] text-[var(--mac-text-secondary)]">
                        {workspace.name}
                      </span>
                      <Button size="sm" onClick={() => void restore(workspace)}>
                        {t("taskws.restore")}
                      </Button>
                    </li>
                  ))}
                </ul>
              )}
            </div>
          )}
        </div>
      )}
    </Sheet>
  );
}
