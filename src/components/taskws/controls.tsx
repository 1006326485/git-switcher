import { memo } from "react";
import { useTranslation } from "react-i18next";
import type { PreflightStatus, TaskStrategy } from "../../lib/types";
import { Button } from "../ui/primitives";

// ── Copy tables ──────────────────────────────────────────────────────────

/** Strategy label + the one-line promise of what it does to the repository. */
export const STRATEGY_LABEL = {
  retain_current: "taskws.strategyRetainCurrent",
  switch_existing: "taskws.strategySwitchExisting",
  create_branch: "taskws.strategyCreateBranch",
  create_worktree: "taskws.strategyCreateWorktree",
  reuse_worktree: "taskws.strategyReuseWorktree",
} as const;

export const STRATEGY_HINT = {
  retain_current: "taskws.strategyHintRetainCurrent",
  switch_existing: "taskws.strategyHintSwitchExisting",
  create_branch: "taskws.strategyHintCreateBranch",
  create_worktree: "taskws.strategyHintCreateWorktree",
  reuse_worktree: "taskws.strategyHintReuseWorktree",
} as const;

/** Only these read `target_branch`; `retain_current` reads nothing at all. */
const USES_TARGET: Record<TaskStrategy, boolean> = {
  retain_current: false,
  switch_existing: true,
  create_branch: true,
  create_worktree: true,
  reuse_worktree: false,
};

/** Only `create_branch` starts from a base — the others take the branch as-is. */
const USES_BASE: Record<TaskStrategy, boolean> = {
  retain_current: false,
  switch_existing: false,
  create_branch: true,
  create_worktree: false,
  reuse_worktree: false,
};

/** Worktree strategies are the two that name a directory on disk. */
const USES_WORKTREE_PATH: Record<TaskStrategy, boolean> = {
  retain_current: false,
  switch_existing: false,
  create_branch: false,
  create_worktree: true,
  reuse_worktree: true,
};

export const STRATEGY_ORDER: TaskStrategy[] = [
  "retain_current",
  "switch_existing",
  "create_branch",
  "create_worktree",
  "reuse_worktree",
];

export function strategyFields(strategy: TaskStrategy) {
  return {
    target: USES_TARGET[strategy],
    base: USES_BASE[strategy],
    worktreePath: USES_WORKTREE_PATH[strategy],
  };
}

export const STATUS_LABEL = {
  ready: "taskws.statusReady",
  warning: "taskws.statusWarning",
  needs_decision: "taskws.statusNeedsDecision",
  blocked: "taskws.statusBlocked",
  unavailable: "taskws.statusUnavailable",
} as const satisfies Record<PreflightStatus, string>;

/**
 * Preflight colour is a *system* signal, so it uses the platform status hues
 * rather than the app accent: green says go, amber says decide, red says stop.
 * The dot is the whole encoding; text stays in the normal text colour so the
 * sentence remains readable instead of turning into coloured noise.
 */
export const STATUS_DOT: Record<PreflightStatus, string> = {
  ready: "bg-[#28c840] dark:bg-[#30d158]",
  warning: "bg-[#ff9f0a] dark:bg-[#ffa53a]",
  needs_decision: "bg-[#ff9f0a] dark:bg-[#ffa53a]",
  blocked: "bg-[#ff453a] dark:bg-[#ff6961]",
  unavailable: "bg-[var(--mac-text-tertiary)]",
};

// ── Segmented strategy picker ────────────────────────────────────────────

/**
 * A scroller of five strategies reads poorly as a native `<select>`: the list
 * is the main decision on the row and selecting blind hides the alternatives.
 * A wrapping pill list keeps every strategy on screen and needs one press, and
 * `radiogroup` gives it the right semantics for screen readers.
 */
export const StrategyPicker = memo(function StrategyPicker({
  value,
  onChange,
  disabled,
  rowLabel,
}: {
  value: TaskStrategy;
  onChange: (next: TaskStrategy) => void;
  disabled?: boolean;
  /** Row identity, so the group is distinguishable among sibling rows. */
  rowLabel: string;
}) {
  const { t } = useTranslation();
  return (
    <div
      role="radiogroup"
      aria-label={t("taskws.strategy")}
      data-row={rowLabel}
      className="flex flex-wrap gap-1"
    >
      {STRATEGY_ORDER.map((strategy) => {
        const selected = strategy === value;
        return (
          <button
            key={strategy}
            type="button"
            role="radio"
            aria-checked={selected}
            disabled={disabled}
            onClick={() => onChange(strategy)}
            className={`mac-btn !h-[22px] !px-2 !text-[11px] ${
              selected ? "is-on !bg-[var(--mac-tint)] !text-white" : ""
            }`}
          >
            {t(STRATEGY_LABEL[strategy])}
          </button>
        );
      })}
    </div>
  );
});

// ── Inline field ─────────────────────────────────────────────────────────

/**
 * One labelled input on a row. Validation shows up under the field as one
 * sentence, and only after the field has been touched — a form that is red
 * before the user has typed anything just trains them to ignore red.
 */
export const Field = memo(function Field({
  id,
  label,
  value,
  placeholder,
  onChange,
  onBlur,
  error,
  mono = true,
  badge,
}: {
  id: string;
  label: string;
  value: string;
  placeholder?: string;
  onChange: (value: string) => void;
  onBlur?: () => void;
  error?: string | null;
  mono?: boolean;
  badge?: string;
}) {
  const errorId = error ? `${id}-error` : undefined;
  return (
    <div className="min-w-0">
      <label
        htmlFor={id}
        className="block text-[10.5px] font-medium tracking-[0.01em] text-[var(--mac-text-secondary)]"
      >
        <span className="inline-flex items-center gap-1.5">
          {label}
          {badge && (
            <span className="rounded-full bg-[var(--mac-control-bg)] px-1.5 text-[9.5px] font-semibold text-[var(--mac-text-secondary)]">
              {badge}
            </span>
          )}
        </span>
      </label>
      <input
        id={id}
        type="text"
        value={value}
        spellCheck={false}
        autoCapitalize="off"
        autoCorrect="off"
        onChange={(event) => onChange(event.target.value)}
        onBlur={onBlur}
        placeholder={placeholder}
        aria-invalid={error ? true : undefined}
        aria-describedby={errorId}
        className={`mt-0.5 h-6 w-full rounded-[5px] bg-[var(--mac-control-bg)] px-1.5 text-[11.5px] text-[var(--mac-text-primary)] shadow-[inset_0_0_0_1px_var(--mac-separator)] outline-none placeholder:text-[var(--mac-text-tertiary)] focus:shadow-[inset_0_0_0_1px_var(--mac-tint)] ${
          mono ? "font-mono" : ""
        } ${error ? "shadow-[inset_0_0_0_1px_#ff453a]" : ""}`}
      />
      {error && (
        <p id={errorId} className="mt-0.5 text-[10.5px] text-[#d70015] dark:text-[#ff6961]">
          {error}
        </p>
      )}
    </div>
  );
});

// ── Inline confirm ───────────────────────────────────────────────────────

/**
 * Destructive inline confirmation ("Remove this repository?"). A row action
 * that can be undone by re-adding does not deserve a modal; it deserves one
 * beat of hesitation in place, with focus already on the safe choice.
 */
export const InlineConfirm = memo(function InlineConfirm({
  message,
  confirmLabel,
  onConfirm,
  onCancel,
  pending,
}: {
  message: string;
  confirmLabel: string;
  onConfirm: () => void;
  onCancel: () => void;
  pending?: boolean;
}) {
  const { t } = useTranslation();
  return (
    <div
      role="group"
      aria-label={message}
      className="mt-1.5 flex items-center gap-1.5 rounded-[6px] bg-[var(--mac-control-bg)] px-1.5 py-1"
    >
      <span className="min-w-0 flex-1 truncate text-[11px] text-[var(--mac-text-secondary)]">
        {message}
      </span>
      <Button size="sm" onClick={onCancel} disabled={pending}>
        {t("common.cancel")}
      </Button>
      <Button size="sm" destructive onClick={onConfirm} disabled={pending} aria-busy={pending}>
        {confirmLabel}
      </Button>
    </div>
  );
});

