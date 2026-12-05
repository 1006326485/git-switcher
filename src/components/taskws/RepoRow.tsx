import { memo } from "react";
import { useTranslation } from "react-i18next";
import type {
  PreflightStatus,
  TaskPreflightEntry,
  TaskStrategy,
  TaskWorkspaceEntry,
} from "../../lib/types";
import { ChevronRightIcon } from "../ui/icons";
import { DragHandle } from "../ui/DragHandle";
import { Button } from "../ui/primitives";
import {
  Field,
  STATUS_DOT,
  STATUS_LABEL,
  STRATEGY_HINT,
  StrategyPicker,
  strategyFields,
} from "./controls";

/** The editable half of a row. Null means "leave `<field>` as it is" — a
 *  strategy switch resets the fields it does not use, and sending `null` is how
 *  the backend clears them. */
export interface EntryDraft {
  strategy: TaskStrategy;
  target_branch: string | null;
  base_branch: string | null;
  worktree_path: string | null;
}

export function draftFromEntry(entry: TaskWorkspaceEntry): EntryDraft {
  return {
    strategy: entry.strategy,
    target_branch: entry.target_branch,
    base_branch: entry.base_branch,
    worktree_path: entry.worktree_path,
  };
}

/** Which branch the row is aiming at, if any — used for the at-a-glance
 *  "main → feat/x" line so the target is readable without opening the config. */
export function targetOf(draft: EntryDraft): string | null {
  return draft.strategy === "switch_existing" || draft.strategy === "create_branch" || draft.strategy === "create_worktree"
    ? (draft.target_branch ?? "")
    : null;
}

/** Empty when the draft is complete; the field name is which one is missing.
 *  Returned as a key so the row picks the wording (base vs branch). */
export function validateDraft(draft: EntryDraft): {
  target?: boolean;
  base?: boolean;
  worktreePath?: boolean;
} {
  const fields = strategyFields(draft.strategy);
  const blank = (value: string | null | undefined) => !value || !value.trim();
  return {
    target: fields.target && blank(draft.target_branch),
    base: fields.base && blank(draft.base_branch),
    worktreePath: fields.worktreePath && blank(draft.worktree_path),
  };
}

export function isDraftValid(draft: EntryDraft): boolean {
  const invalid = validateDraft(draft);
  return !invalid.target && !invalid.base && !invalid.worktreePath;
}

export function summarizePlan(plan: TaskPreflightEntry[]) {
  const ready = plan.filter((item) => item.status === "ready").length;
  const warning = plan.filter((item) => item.status === "warning").length;
  const attention = plan.filter(
    (item) => item.status === "blocked" || item.status === "needs_decision" || item.status === "unavailable"
  ).length;
  return { ready, warning, attention };
}

/** A branch name derived from the task's own name, e.g. "PAY-482" → "feat/pay-482".
 *  Deriving it from the task means the suggestion is already right for the work
 *  the user is doing, and it stays stable across repositories. */
export function suggestBranch(taskName: string): string {
  const slug = taskName
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "");
  return slug ? `feat/${slug}` : "";
}

/**
 * The setup a repository most likely wants: a new branch from where it stands.
 *
 * This exists because the hardest part of using a task workspace is the first
 * press — five strategies, three empty fields, no hint about which combination
 * is normal. Branching from the current branch leaves the repository's own
 * history untouched, which is the safe default for every strategy the backend
 * offers, so it is a suggestion and never an assumption: the row is marked and
 * the user can still change any field.
 */
export function suggestSetup(
  observedBranch: string | null,
  taskName: string,
): { strategy: TaskStrategy; target_branch: string; base_branch: string } | null {
  const target = suggestBranch(taskName);
  if (!target) return null;
  return {
    strategy: "create_branch",
    target_branch: target,
    base_branch: observedBranch || "main",
  };
}

/** True when the row still carries exactly what was suggested, so the badge
 *  disappears the moment the user makes it their own. */
export function isSuggested(draft: EntryDraft, suggestion: ReturnType<typeof suggestSetup>): boolean {
  return Boolean(
    suggestion &&
      draft.strategy === suggestion.strategy &&
      draft.target_branch === suggestion.target_branch &&
      draft.base_branch === suggestion.base_branch
  );
}

export interface RepoRowProps {
  entry: TaskWorkspaceEntry;
  projectName: string;
  projectPath: string;
  observedBranch: string | null;
  dirtyCount: number;
  draft: EntryDraft;
  /** Preflight result for this row, once a plan has been generated. */
  preflight?: TaskPreflightEntry;
  /** An execution outcome for this row, if a plan has run. */
  outcomeState?: string;
  outcomeMessage?: string;
  expanded: boolean;
  busy: boolean;
  showHandle?: boolean;
  dragHandle?: { attributes?: Record<string, unknown>; listeners?: Record<string, unknown> };
  onToggleExpanded: () => void;
  onDraftChange: (next: EntryDraft) => void;
  onStrategyChange: (next: TaskStrategy) => void;
  onSave: () => void;
  onDiscard: () => void;
  onRemove: () => void;
  /** True when this row's setup was written by the sheet's suggestion. */
  suggested?: boolean;
  /** Why that setup is the suggested one, shown only while it is still applied. */
  suggestionLine?: string | null;
}

function outcomeTone(state: string) {
  switch (state) {
    case "succeeded":
      return "text-[#248a3d] dark:text-[#30d158]";
    case "failed":
      return "text-[#d70015] dark:text-[#ff6961]";
    case "skipped":
      return "text-[var(--mac-text-tertiary)]";
    default:
      return "text-[var(--mac-text-secondary)]";
  }
}

/**
 * One repository in a task: what is happening to it, why it cannot proceed,
 * and — one press away — the configuration that decides it.
 *
 * The collapsed row has to answer three questions on its own, because that is
 * all the user scans while the sheet is closed to a list: which repo, where it
 * is going (`main → feat/x`), and whether it is ready (`status` dot + label).
 * Everything else lives behind the chevron so five repositories do not read as
 * a form.
 */
export const RepoRow = memo(function RepoRow({
  entry,
  projectName,
  projectPath,
  observedBranch,
  dirtyCount,
  draft,
  preflight,
  outcomeState,
  outcomeMessage,
  expanded,
  busy,
  showHandle,
  dragHandle,
  onToggleExpanded,
  onDraftChange,
  onStrategyChange,
  onSave,
  onDiscard,
  onRemove,
  suggested,
  suggestionLine,
}: RepoRowProps) {
  const { t } = useTranslation();
  const invalid = validateDraft(draft);
  const fields = strategyFields(draft.strategy);
  const target = targetOf(draft);
  const detailId = `taskws-row-${entry.id}`;

  const targetLine =
    draft.strategy === "retain_current"
      ? observedBranch
        ? t("taskws.currentBranch", { branch: observedBranch })
        : null
      : draft.strategy === "reuse_worktree"
        ? draft.worktree_path
        : target && draft.base_branch && draft.strategy === "create_branch"
          ? t("taskws.branchPair", { base: draft.base_branch, target })
          : target;

  return (
    <li
      data-testid="taskws-repo-row"
      data-strategy={draft.strategy}
      data-status={preflight?.status ?? "none"}
      className="mac-row rounded-[8px] px-1.5 py-1.5"
    >
      <div className="flex items-center gap-1.5">
        {showHandle && dragHandle && <DragHandle {...dragHandle} width={8} height={12} />}
        <button
          type="button"
          onClick={onToggleExpanded}
          aria-expanded={expanded}
          aria-controls={detailId}
          aria-label={t("taskws.configureRepo", { name: projectName })}
          className="flex min-w-0 flex-1 items-center gap-1.5 rounded-[6px] px-1 py-0.5 text-left outline-none focus-visible:shadow-[0_0_0_3px_var(--mac-tint)]"
        >
          <span
            className={`shrink-0 transition-transform duration-150 ${expanded ? "rotate-90" : ""} text-[var(--mac-text-tertiary)]`}
            aria-hidden="true"
          >
            <ChevronRightIcon size={11} />
          </span>
          {preflight && (
            <span
              data-testid="taskws-status-dot"
              className={`h-2 w-2 shrink-0 rounded-full ${STATUS_DOT[preflight.status as PreflightStatus]}`}
              aria-hidden="true"
            />
          )}
          <span className="min-w-0 flex-1">
            <span className="flex min-w-0 items-baseline gap-1.5">
              <span className="truncate text-[12.5px] font-medium text-[var(--mac-text-primary)]">
                {projectName}
              </span>
              {suggested && (
                <span
                  data-testid="taskws-suggested"
                  className="shrink-0 rounded-full bg-[var(--mac-control-bg)] px-1.5 text-[9.5px] font-semibold text-[var(--mac-text-secondary)]"
                >
                  {t("taskws.suggested")}
                </span>
              )}
              {targetLine && (
                <span className="min-w-0 truncate font-mono text-[10.5px] text-[var(--mac-text-secondary)]">
                  {targetLine}
                </span>
              )}
            </span>
            <span className="flex min-w-0 items-center gap-1.5 text-[10.5px] text-[var(--mac-text-tertiary)]">
              <span className="truncate font-mono">{projectPath}</span>
              {dirtyCount > 0 && (
                <span className="shrink-0 text-[#c93400] dark:text-[#ffa53a]">
                  {t("taskws.dirtyFiles", { count: dirtyCount })}
                </span>
              )}
            </span>
          </span>
          {preflight && (
            <span className="shrink-0 text-[10.5px] text-[var(--mac-text-secondary)]">
              {t(STATUS_LABEL[preflight.status as PreflightStatus])}
            </span>
          )}
          {outcomeState && (
            <span className={`shrink-0 text-[10.5px] font-medium ${outcomeTone(outcomeState)}`}>
              {t(`taskws.state${outcomeState.charAt(0).toUpperCase()}${outcomeState.slice(1)}` as never)}
            </span>
          )}
        </button>
      </div>

      {expanded && (
        <div id={detailId} data-testid="taskws-repo-config" className="mt-1.5 space-y-1.5 pl-4">
          <StrategyPicker
            value={draft.strategy}
            onChange={onStrategyChange}
            disabled={busy}
            rowLabel={projectName}
          />
          <p className="text-[10.5px] text-[var(--mac-text-secondary)]">
            {t(STRATEGY_HINT[draft.strategy])}
          </p>
          {suggested && suggestionLine && (
            <p
              data-testid="taskws-suggestion"
              className="text-[10.5px] leading-[1.4] text-[var(--mac-text-tertiary)]"
            >
              {suggestionLine}
            </p>
          )}

          {(fields.target || fields.base || fields.worktreePath) && (
            <div className="grid grid-cols-2 gap-1.5">
              {fields.base && (
                <Field
                  id={`${entry.id}-base`}
                  label={t("taskws.baseBranch")}
                  value={draft.base_branch ?? ""}
                  placeholder={observedBranch ?? t("taskws.baseBranchNone")}
                  onChange={(value) => onDraftChange({ ...draft, base_branch: value })}
                  error={invalid.base ? t("taskws.baseRequired") : null}
                />
              )}
              {fields.target && (
                <Field
                  id={`${entry.id}-target`}
                  label={t("taskws.existingBranch")}
                  value={draft.target_branch ?? ""}
                  onChange={(value) => onDraftChange({ ...draft, target_branch: value })}
                  error={invalid.target ? t("taskws.branchRequired") : null}
                />
              )}
              {fields.worktreePath && (
                <div className={fields.target ? "col-span-2" : ""}>
                  <Field
                    id={`${entry.id}-worktree`}
                    label={t("taskws.worktreePath")}
                    value={draft.worktree_path ?? ""}
                    onChange={(value) => onDraftChange({ ...draft, worktree_path: value })}
                    error={invalid.worktreePath ? t("taskws.worktreePathRequired") : null}
                  />
                </div>
              )}
            </div>
          )}

          {preflight && (preflight.reasons.length > 0 || preflight.recovery_guidance.length > 0) && (
            <div className="space-y-0.5 rounded-[6px] bg-[var(--mac-control-bg)] px-1.5 py-1">
              {preflight.reasons.map((reason) => (
                <p key={reason} className="text-[10.5px] text-[var(--mac-text-secondary)]">
                  {reason}
                </p>
              ))}
              {preflight.recovery_guidance.map((hint) => (
                <p key={hint} className="text-[10px] text-[var(--mac-text-tertiary)]">
                  {hint}
                </p>
              ))}
            </div>
          )}

          {outcomeMessage && (
            <p className={`text-[10.5px] ${outcomeTone(outcomeState ?? "")}`}>{outcomeMessage}</p>
          )}

          <div className="flex items-center justify-end gap-1.5">
            {!isDraftValid(draft) && (
              <span className="mr-auto text-[10.5px] text-[var(--mac-text-tertiary)]">
                {invalid.base
                  ? t("taskws.baseRequired")
                  : invalid.target
                    ? t("taskws.branchRequired")
                    : t("taskws.worktreePathRequired")}
              </span>
            )}
            <Button size="sm" destructive onClick={onRemove} disabled={busy}>
              {t("common.remove")}
            </Button>
            <Button size="sm" onClick={onDiscard} disabled={busy}>
              {t("taskws.discardChanges")}
            </Button>
            <Button size="sm" variant="accent" onClick={onSave} disabled={busy || !isDraftValid(draft)} aria-busy={busy}>
              {t("common.save")}
            </Button>
          </div>
        </div>
      )}
    </li>
  );
});
