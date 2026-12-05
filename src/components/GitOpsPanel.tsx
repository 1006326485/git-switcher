import { useState, useCallback, useEffect, useMemo, useRef, memo, lazy, Suspense, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import * as api from "../lib/tauri";
import type { GitFileEntry, StashInfo } from "../lib/types";
import { DiffViewer } from "./DiffViewer";
import {
  AiGenerateIcon,
  ChevronRightIcon,
  PlusIcon,
  RefreshIcon,
  StashIcon,
  UndoIcon,
  WarningIcon,
} from "./ui/icons";
import { OperationConfirmDialog } from "./OperationConfirmDialog";
import { ConfirmDialog } from "./ConfirmDialog";
import { ContextMenu, MenuSeparator } from "./ui/ContextMenu";
import { CARD_FOLD_MS, CARD_FOLD_STALL_MS, MenuItem, cardExpandInAnimation, expandBodyAnimation, expandBodyExitAnimation, listItemAnimation, prefersReducedMotion, usePresence } from "./ui/primitives";
import { useContextMenu } from "../hooks/useContextMenu";
import { Skeleton, SkeletonGroup, Spinner } from "./ui/loading";

const StashManager = lazy(() => import("./StashManager").then((m) => ({ default: m.StashManager })));
const FileHistoryView = lazy(() => import("./FileHistoryView").then((m) => ({ default: m.FileHistoryView })));
const BlameView = lazy(() => import("./BlameView").then((m) => ({ default: m.BlameView })));

// Interactive controls keep the native context menu; the custom file menu only
// opens when the event target misses these (mirrors ProjectRowShell).
const FILE_MENU_SKIP = 'button, input, textarea, a, [role="button"]';

type FileMenuTarget = { kind: "file"; file: GitFileEntry } | { kind: "container" } | null;

// Short porcelain-style status codes stay one character wide so a column of
// paths lines up; the localized name is carried as the badge's tooltip.
const STATUS_CODE: Record<GitFileEntry["status"], string> = {
  untracked: "??",
  modified: "M",
  deleted: "D",
  renamed: "R",
  added: "A",
};

// Status colour pairings shared by the badge and the row's leading rail, so a
// stage/unstage flip never swaps one palette for an unrelated one.
// `key` stays a literal union so the typed `t()` accepts it — the catalogs
// hold exactly these five names (checked by scripts/check-i18n.mjs).
type StatusLabelKey =
  | "panel.statusUntracked"
  | "panel.statusModified"
  | "panel.statusDeleted"
  | "panel.statusRenamed"
  | "panel.statusAdded";

const STATUS_TONE: Record<GitFileEntry["status"], { badge: string; rail: string; key: StatusLabelKey }> = {
  untracked: {
    // macOS status hues, muted: the badge is a label, not an alert. Untracked
    // stays neutral — a new file is not a state to worry about.
    badge: "bg-black/[0.05] dark:bg-white/[0.09] text-[var(--mac-text-secondary)]",
    rail: "bg-[var(--mac-text-tertiary)]",
    key: "panel.statusUntracked",
  },
  modified: {
    badge: "bg-[#f7a500]/12 text-[#9a6700] dark:bg-[#f7a500]/18 dark:text-[#ffd60a]",
    rail: "bg-[#f7a500]/80",
    key: "panel.statusModified",
  },
  deleted: {
    badge: "bg-[#d70015]/10 text-[#d70015] dark:bg-[#ff453a]/18 dark:text-[#ff453a]",
    rail: "bg-[#d70015]/70 dark:bg-[#ff453a]/80",
    key: "panel.statusDeleted",
  },
  renamed: {
    badge: "bg-[var(--mac-tint)]/12 text-[#0060df] dark:bg-[var(--mac-tint)]/20 dark:text-[#64b5ff]",
    rail: "bg-[var(--mac-tint)]/70",
    key: "panel.statusRenamed",
  },
  added: {
    badge: "bg-[#28c840]/12 text-[#248a3d] dark:bg-[#30d158]/18 dark:text-[#30d158]",
    rail: "bg-[#28c840]/80 dark:bg-[#30d158]/80",
    key: "panel.statusAdded",
  },
};

/**
 * One changed file. Layout, left to right: a 2px status rail, a fixed-width
 * code badge, the path (truncated from the start so the file name survives),
 * and a fixed-width action area.
 *
 * The action button never changes width: its label swaps between "+"/"-" and a
 * spinner inside the same box, so a row being staged cannot push its
 * neighbours around. Paths use `dir="rtl"` with `bidi-isolate` on a `dir="ltr"`
 * span — the standard trick for "ellipsis at the start" without measuring the
 * string in JS.
 */
const FileRow = memo(function FileRow({
  file,
  pending,
  onStage,
  onUnstage,
  onOpenDiff,
  onContextMenu,
}: {
  file: GitFileEntry;
  pending: boolean;
  onStage: (path: string) => void;
  onUnstage: (path: string) => void;
  onOpenDiff: (path: string) => void;
  onContextMenu: (e: React.MouseEvent, target: FileMenuTarget) => void;
}) {
  const { t } = useTranslation();
  const tone = STATUS_TONE[file.status];
  // A submodule row whose only change is dirty content *inside* the submodule
  // can never be staged from the parent — the parent's index only records the
  // gitlink. Offering "+" there was a guaranteed no-op that left the row in
  // place and read as a refresh bug.
  const canStage = !file.submodule || file.submodule.stageable;
  const dirtyInside = Boolean(file.submodule?.dirty_content);
  return (
    <div
      data-testid="gitops-file-row"
      data-staged={file.staged ? "1" : "0"}
      aria-busy={pending || undefined}
      className={`mac-row flex items-center gap-2 text-xs px-1.5 py-[5px] ${pending ? "opacity-60" : ""}`}
      onContextMenu={(e) => onContextMenu(e, { kind: "file", file })}
    >
      <span aria-hidden="true" className={`self-stretch w-0.5 shrink-0 rounded-full ${tone.rail}`} />
      <span
        // Keyed by status, never by `staged`: staging flips the badge/buttons
        // in place (a 150ms colour swap) instead of remounting the row.
        className={`w-9 shrink-0 text-center px-1 py-0.5 rounded-[4px] text-[10px] font-medium leading-[14px] font-mono tracking-tight ${tone.badge}`}
        title={t(tone.key)}
      >
        {STATUS_CODE[file.status]}
      </span>
      <button
        onClick={() => onOpenDiff(file.path)}
        dir="rtl"
        className="flex-1 min-w-0 truncate text-[12.5px] font-mono text-left text-[var(--mac-text-primary)] hover:text-[var(--mac-tint)]"
        title={t("panel.viewDiff")}
      >
        <bdi dir="ltr">{file.path}</bdi>
      </button>
      {/* Fixed box: "+" → spinner → "-" all occupy the same width. */}
      <span className="w-6 h-6 shrink-0 flex items-center justify-center">
        {file.staged ? (
          <button
            onClick={() => onUnstage(file.path)}
            disabled={pending}
            className="w-[22px] h-[22px] flex items-center justify-center rounded-full text-[var(--mac-text-secondary)] hover:text-[var(--mac-text-primary)] hover:bg-black/[0.06] active:bg-black/[0.1] dark:hover:bg-white/10 dark:active:bg-white/[0.14] transition-colors duration-150 disabled:opacity-50"
            aria-label={t("panel.unstageAria", { path: file.path })}
            title={t("panel.unstage")}
          >
            {pending ? <Spinner size="sm" /> : <UndoIcon size={12} />}
          </button>
        ) : canStage ? (
          // The one tinted affordance in the row: staging is the forward action.
          <button
            onClick={() => onStage(file.path)}
            disabled={pending}
            className="w-[22px] h-[22px] flex items-center justify-center rounded-full text-[#28c840] dark:text-[#30d158] bg-black/[0.05] dark:bg-white/10 hover:bg-[#28c840]/15 active:bg-[#28c840]/25 dark:hover:bg-[#30d158]/20 dark:active:bg-[#30d158]/30 transition-colors duration-150 disabled:opacity-50"
            aria-label={t("panel.stageAria", { path: file.path })}
            title={dirtyInside ? t("panel.submoduleStageHint") : t("panel.stage")}
          >
            {pending ? <Spinner size="sm" /> : <PlusIcon size={11} />}
          </button>
        ) : (
          // Non-actionable marker: the change lives inside the submodule, so
          // the row stays until it is committed there. The tooltip says why
          // no stage button is offered.
          <span
            data-testid="gitops-submodule-dirty"
            className="w-[22px] h-[22px] flex items-center justify-center text-[var(--mac-text-tertiary)]"
            title={t("panel.submoduleDirtyHint")}
          >
            <WarningIcon size={11} />
          </span>
        )}
      </span>
    </div>
  );
});

/**
 * One bucket of the stage area ("Staged" or "Unstaged"). The header stays
 * pinned while the list scrolls, so a long list never loses the context of
 * which bucket a row belongs to.
 */
const FileSection = memo(function FileSection({
  title,
  files,
  showToggleAll,
  toggleAllTone,
  toggleAllLabel,
  toggleAllAria,
  toggleAllBusyLabel,
  toggleAllPending,
  onToggleAll,
  renderRow,
}: {
  title: string;
  files: GitFileEntry[];
  showToggleAll: boolean;
  /** Stages (green) or unstages (red) the whole bucket. */
  toggleAllTone: "stage" | "unstage";
  toggleAllLabel: string;
  toggleAllAria: string;
  toggleAllBusyLabel: string;
  toggleAllPending: boolean;
  onToggleAll: () => void;
  renderRow: (file: GitFileEntry) => ReactNode;
}) {
  return (
    <div role="group" aria-label={title} className="space-y-0.5">
      {/* Sticky so a long bucket never loses which bucket it is. The heading
          is a macOS list-section label: 11px semibold, secondary, tracked
          slightly open because it is small type; the count rides along in a
          quiet capsule instead of as bare digits. The bulk action is a
          secondary push button — in macOS a row-level action belongs at the
          trailing edge of the row it affects, not on a tinted chip. */}
      <div className="sticky top-0 z-10 flex items-center gap-2 -mx-1 px-1.5 py-1 bg-[var(--mac-group-bg)] backdrop-blur-md rounded-[6px]">
        <span className="min-w-0 truncate text-[11px] font-semibold tracking-[0.01em] text-[var(--mac-text-secondary)]">
          {title}
        </span>
        <span className="shrink-0 min-w-[16px] px-1 rounded-full text-center text-[10px] font-semibold leading-[15px] tabular-nums text-[var(--mac-text-secondary)] bg-[var(--mac-control-bg)]">
          {files.length}
        </span>
        <div className="flex-1" />
        {showToggleAll && (
          <Button
            size="sm"
            onClick={onToggleAll}
            disabled={toggleAllPending}
            // Green stages, red unstages — the label carries the direction and
            // the colour only reinforces it.
            className={
              toggleAllTone === "stage"
                ? "!text-[#248a3d] dark:!text-[#30d158]"
                : "!text-[var(--mac-text-secondary)]"
            }
            aria-label={toggleAllAria}
            aria-busy={toggleAllPending || undefined}
            icon={toggleAllTone === "stage" ? <PlusIcon size={10} /> : <UndoIcon size={10} />}
          >
            {toggleAllPending ? toggleAllBusyLabel : toggleAllLabel}
          </Button>
        )}
      </div>
      <div className="space-y-0.5">{files.map(renderRow)}</div>
    </div>
  );
});

/**
 * One card of the expanded panel. The expanded body used to be a flat stack of
 * unstyled rows, which made nine transport/stash buttons, the file list and the
 * commit form read as one undifferentiated block. Cards give each task its own
 * surface, so "commit this" and "sync that" are findable at a glance.
 *
 * Renders as a macOS grouped box (.mac-group): a translucent panel with a
 * hairline inset separator, a 12.5px medium title in secondary text, and a
 * footer slot for the group's primary action. Cards never nest a second
 * bordered box; inner hierarchy comes from spacing and the row hover surface.
 */
const PanelCard = memo(function PanelCard({
  title,
  meta,
  actions,
  footer,
  className = "",
  children,
}: {
  title: string;
  /** Small count/state shown right after the title. */
  meta?: ReactNode;
  /** Controls pinned to the header's right edge. */
  actions?: ReactNode;
  /** Row below a hairline separator — the group's primary action lives here. */
  footer?: ReactNode;
  className?: string;
  children: ReactNode;
}) {
  return (
    <section
      data-testid="gitops-card"
      className={`mac-group min-w-0 p-2.5 ${className}`}
    >
      <header className="flex items-center gap-2 px-1.5 min-w-0">
        <h3 className="min-w-0 truncate text-[12.5px] font-semibold tracking-[-0.01em] text-[var(--mac-text-primary)]">
          {title}
        </h3>
        {meta}
        <div className="flex-1" />
        {actions}
      </header>
      <div className="mt-2 min-w-0">{children}</div>
      {footer ? (
        <div className="mt-2.5 pt-2 px-1 border-t border-[var(--mac-separator)]">
          {footer}
        </div>
      ) : null}
    </section>
  );
});

/**
 * A macOS push button: quiet by default, tinted only for the one default action
 * in its group.
 *
 * Press feedback is CSS-only (`.mac-btn:active`) on purpose. An earlier version
 * mirrored `pointerdown` into React state to drive an `.is-active` class, which
 * meant every press re-rendered the pressed button — and, because the whole
 * panel shares one row renderer, could re-render a list of 200 files for a
 * visual change the stylesheet already knows how to make. `:active` is also
 * more accurate: the browser cancels it when the pointer drags off the button
 * or the gesture is interrupted, which is exactly the "press and change your
 * mind" affordance.
 *
 * `active` (the toggle-on state) is a different thing from pressed, so it gets
 * its own weight (`is-on`) instead of borrowing the pressed shade.
 */
const Button = memo(function Button({
  children,
  onClick,
  disabled,
  title,
  className = "",
  size = "md",
  variant = "default",
  destructive = false,
  active = false,
  icon,
  ...aria
}: {
  children?: ReactNode;
  onClick?: (e: React.MouseEvent<HTMLButtonElement>) => void;
  disabled?: boolean;
  title?: string;
  className?: string;
  size?: "sm" | "md";
  /** `accent` is the blue default action; at most one per group. */
  variant?: "default" | "accent";
  /** Tints the label red without filling the button. */
  destructive?: boolean;
  /** Toggled-on state (e.g. a disclosure that is currently open). */
  active?: boolean;
  icon?: ReactNode;
  "aria-label"?: string;
  "aria-expanded"?: boolean;
  "aria-busy"?: boolean;
}) {
  return (
    <button
      type="button"
      onClick={onClick}
      disabled={disabled}
      title={title}
      className={[
        "mac-btn",
        size === "sm" ? "!h-[20px] !px-2 !text-[11px]" : "",
        variant === "accent" ? "mac-btn--accent" : "",
        destructive ? "mac-btn--destructive" : "",
        active ? "is-on" : "",
        className,
      ]
        .filter(Boolean)
        .join(" ")}
      {...aria}
    >
      {icon}
      {children}
    </button>
  );
});

interface GitOpsPanelProps {
  path: string;
  onRefresh: () => Promise<void>;
  onSuccess: (msg: string) => void;
  onError: (msg: string) => void;
  onInfo?: (msg: string) => void;
  /**
   * Controlled open state. Card view lifts it to the grid so the expanded
   * card can take its whole row (see ProjectGrid); other list-style views
   * leave it undefined and the panel self-manages.
   */
  open?: boolean;
  /** Controlled toggle handler (used together with `open`). */
  onToggle?: () => void;
  /** Set false when the trigger button is rendered elsewhere. */
  showTrigger?: boolean;
  /** Extra classes for the expanded content wrapper. */
  className?: string;
  /** Inline style for the expanded content wrapper. */
  style?: React.CSSProperties;
  /**
   * Wide layout: content is grouped into two columns (left = actions + stash
   * + files, right = commit form + diff preview) instead of one vertical
   * stack. Used by the card view, where the expanded card spans a whole
   * grid row; narrower views keep the linear layout.
   */
  columns?: boolean;
  /**
   * How the body enters when the panel opens (card view only):
   * - "manual": unfold now, with the card fading in alongside.
   * - "instant": unfold now, motionless (reduced motion).
   * Undefined keeps the plain unfold the other views rely on.
   */
  expandEnter?: "manual" | "instant";
  /**
   * Staged unfolding (card view, wide layout). `false` keeps the body mounted
   * but folded at 0fr, so the parent can reflow the card first and unfold the
   * body only once that reflow has landed; `true` runs the unfold. Undefined
   * means "no staging": the body follows `open`.
   *
   * The body is mounted from `open` alone either way — a staged panel is never
   * unmounted while it waits, or the unfold would have nothing to animate.
   */
  bodyOpen?: boolean;
  /**
   * Render the body fully open on the first committed frame, with no unfold
   * animation of its own. The card view uses this while it morphs the card's
   * box with FLIP, so the body is revealed by the growing card rather than by
   * a competing `cardExpandIn` — the two-beat "wide then tall" seam.
   */
  bodyInstant?: boolean;
  /** Called once the body has finished folding shut (see `open` → false). */
  onBodyFolded?: () => void;
}

export const GitOpsPanel = memo(function GitOpsPanel({ path, onRefresh, onSuccess, onError, onInfo, open: openProp, onToggle, showTrigger = true, className, style, columns = false, expandEnter, bodyOpen: bodyOpenProp, bodyInstant = false, onBodyFolded }: GitOpsPanelProps) {
  // Controlled or self-managed open state.
  const { t } = useTranslation();
  const [internalOpen, setInternalOpen] = useState(false);
  const isControlled = openProp !== undefined;
  const open = isControlled ? openProp : internalOpen;
  // ── Body staging (card view) ───────────────────────────────────────────
  // The grid opens the panel in two steps: the card takes its row first, and
  // only then may the body unfold. `bodyOpen` is that permission; `undefined`
  // means the parent does not stage at all (list/compact/table views), so the
  // body simply follows `open`.
  //
  // The body is mounted from `open` alone — a staged panel that unmounted
  // while it waited would have nothing to animate. While it waits it is pinned
  // at 0fr with no animation class, which is also the state the browser
  // snapshots for the reflow.
  const staged = bodyOpenProp !== undefined;
  const unfolded = staged ? !!bodyOpenProp && open : open;
  // Presence owns the exit: it keeps the folded body mounted for one animation
  // cycle so `cardExpandOut` has something to run on.
  const { present, closing } = usePresence(open);
  // `bodyInstant` (card FLIP path) renders the body's presence straight off
  // `open` with no presence hold, so a closing card collapses to its final
  // height in the same commit — the grid measures the true target box instead
  // of a body still animating its fold.
  const bodyPresent = bodyInstant ? open : present;
  // Tracking whether the body ever actually opened is what lets a fold that
  // started too early be dropped instead of playing 240ms of nothing.
  const [unfoldedOnce, setUnfoldedOnce] = useState(unfolded);
  if (unfolded && !unfoldedOnce) setUnfoldedOnce(true);
  // Who decides that a fold is starting depends on the mode. Staged: the parent
  // withdraws `bodyOpen` while the card is still expanded — `open` is still
  // true, so presence never enters its closing window — and the body has to
  // fold on its own. Unstaged: the usual `open=false` exit, via presence.
  const bodyClosing = bodyInstant ? false : staged ? unfoldedOnce && !unfolded : closing && unfoldedOnce;
  // Fold finished: report it up so the grid can shrink the card. The two
  // phases are strictly sequential — the fold has to be over before the row
  // may be released — so the report comes from the END of the fold animation,
  // never from the start. `usePresence` above keeps `closing` true from the
  // moment the fold begins, so it cannot be the trigger.
  //
  // Latching: `animationend` and the safety timer are two clocks racing to the
  // same signal, so whichever lands first wins and the grid is never asked to
  // shrink the same card twice.
  const onBodyFoldedRef = useRef(onBodyFolded);
  onBodyFoldedRef.current = onBodyFolded;
  const foldedReportedRef = useRef(false);
  const reportFolded = useCallback(() => {
    if (foldedReportedRef.current) return;
    foldedReportedRef.current = true;
    onBodyFoldedRef.current?.();
  }, []);
  // The animation is the precise signal. The timer only covers the case where
  // it never fires (background tab, no keyframes) — long enough that a real
  // fold has always finished first, except under reduced motion where there is
  // no fold to wait for at all.
  useEffect(() => {
    if (!bodyClosing || !onBodyFoldedRef.current) return;
    foldedReportedRef.current = false;
    const timer = window.setTimeout(
      reportFolded,
      prefersReducedMotion() ? 0 : CARD_FOLD_MS + CARD_FOLD_STALL_MS,
    );
    return () => window.clearTimeout(timer);
  }, [bodyClosing, reportFolded]);

  const [commitMsg, setCommitMsg] = useState("");
  const [files, setFiles] = useState<GitFileEntry[]>([]);
  // First load for a path shows a skeleton where the file list will appear;
  // every later refresh keeps the stale rows on screen instead of flashing
  // bars. `git_get_files` is fast but not instant, so an expanded panel used
  // to look like "no changes" for its first few hundred milliseconds.
  const [filesFirstLoading, setFilesFirstLoading] = useState(false);
  const filesLoadedPathRef = useRef<string | null>(null);
  const [loadingOps, setLoadingOps] = useState<Set<string>>(new Set());
  const [stagingFiles, setStagingFiles] = useState<Set<string>>(new Set());
  const [generatingMsg, setGeneratingMsg] = useState(false);
  // Only the count is shown here: the list itself, and everything done to a
  // specific entry, belongs to the Stash Manager (see the stash row below).
  const [stashList, setStashList] = useState<StashInfo[]>([]);
  const [stashMsg, setStashMsg] = useState("");
  const [showDiff, setShowDiff] = useState(false);
  const [stagedDiff, setStagedDiff] = useState<string | null>(null);
  const [loadingDiff, setLoadingDiff] = useState(false);
  const [diffFile, setDiffFile] = useState<string | null>(null);
  const [confirmForcePush, setConfirmForcePush] = useState(false);
  const [stashManagerOpen, setStashManagerOpen] = useState(false);
  const [fileMenuTarget, setFileMenuTarget] = useState<FileMenuTarget>(null);
  const [confirmDiscard, setConfirmDiscard] = useState<GitFileEntry | null>(null);
  const [blameFile, setBlameFile] = useState<string | null>(null);
  const [historyFile, setHistoryFile] = useState<string | null>(null);
  const fileMenu = useContextMenu();

  // The parent re-creates these callbacks whenever the shared refresh
  // bookkeeping flips — which the refresh started by the effect below does.
  // Reading them through refs keeps the "opened" effect keyed on `open`/`path`
  // only; depending on their identity turned one open into an endless re-read
  // loop (the row spinner never settled).
  const onRefreshRef = useRef(onRefresh);
  onRefreshRef.current = onRefresh;
  const onErrorRef = useRef(onError);
  onErrorRef.current = onError;

  const loadFiles = useCallback(async () => {
    const firstLoad = filesLoadedPathRef.current !== path;
    if (firstLoad) setFilesFirstLoading(true);
    try {
      const f = await api.gitGetFiles(path);
      setFiles(f);
      filesLoadedPathRef.current = path;
    } catch (e) {
      onErrorRef.current(t("panelToast.loadFiles", { error: String(e) }));
    } finally {
      if (firstLoad) setFilesFirstLoading(false);
    }
  }, [path, t]);

  const loadStashList = useCallback(async () => {
    try {
      const list = await api.gitStashList(path);
      setStashList(list);
    } catch (e) {
      onErrorRef.current(t("panelToast.loadStash", { error: String(e) }));
    }
  }, [path, t]);

  const loadStagedDiff = useCallback(async () => {
    setLoadingDiff(true);
    try {
      const diff = await api.gitGetStagedDiff(path);
      setStagedDiff(diff);
    } catch (e) {
      onError(t("panelToast.loadDiff", { error: String(e) }));
    } finally {
      setLoadingDiff(false);
    }
  }, [path, onError]);

  const handleToggle = useCallback(() => {
    if (onToggle) {
      onToggle();
      return;
    }
    setInternalOpen((v) => !v);
  }, [onToggle]);

  // Load panel data whenever it opens (controlled or self-managed).
  // Also refresh the card badges/branch state so external git changes made
  // while the panel was closed are visible immediately on open.
  // Deliberately not keyed on `onRefresh`: it is a callback prop, and a parent
  // that hands down a fresh identity on every render would otherwise re-read
  // the whole panel (and re-refresh the project) on each of its renders.
  useEffect(() => {
    if (!open) return;
    void onRefreshRef.current();
    void Promise.all([loadFiles(), loadStashList()]);
  }, [open, loadFiles, loadStashList]);

  // External git changes while the panel stays open (e.g. `git stash` run in a
  // terminal): re-read the file + stash lists for this project only. Without
  // this the open panel would keep showing stale rows until it was closed and
  // reopened.
  useEffect(() => {
    if (!open) return;
    let cancelled = false;
    let unlisten: (() => void) | null = null;
    api
      .onProjectsChanged((paths) => {
        if (cancelled || !paths.includes(path)) return;
        void loadFiles();
        void loadStashList();
        void onRefreshRef.current();
      })
      .then((f) => {
        if (typeof f !== "function") return;
        if (cancelled) f();
        else unlisten = f;
      });
    return () => {
      cancelled = true;
      if (typeof unlisten === "function") unlisten();
    };
  }, [open, path, loadFiles, loadStashList]);

  const handleAction = useCallback(
    async (name: string, fn: () => Promise<void>, successMsg?: string) => {
      setLoadingOps((prev) => new Set(prev).add(name));
      const label = (t(`panelActing.${name}`, { defaultValue: name }) as string) ?? name;
      onInfo?.(`${label}...`);
      try {
        await fn();
        if (successMsg) onSuccess(successMsg);
        await Promise.all([onRefresh(), loadFiles(), loadStashList()]);
      } catch (e) {
        onError(String(e));
      } finally {
        setLoadingOps((prev) => {
          const next = new Set(prev);
          next.delete(name);
          return next;
        });
      }
    },
    [onRefresh, onSuccess, onError, loadFiles, loadStashList, t]
  );

  const handleCommit = useCallback(async () => {
    if (!commitMsg.trim()) return;
    setLoadingOps((prev) => new Set(prev).add("commit"));
    try {
      const hash = await api.gitCommit(path, commitMsg.trim());
      onSuccess(t("panelToast.committed", { hash: hash.slice(0, 7) }));
      setCommitMsg("");
      setStagedDiff(null);
      await Promise.all([onRefresh(), loadFiles()]);
    } catch (e) {
      onError(String(e));
    } finally {
      setLoadingOps((prev) => {
        const next = new Set(prev);
        next.delete("commit");
        return next;
      });
    }
  }, [path, commitMsg, onRefresh, onSuccess, onError, loadFiles, t]);

  const handleStage = useCallback(
    async (filePath: string) => {
      setStagingFiles((prev) => new Set(prev).add(filePath));
      try {
        await api.gitStageFile(path, filePath);
        await Promise.all([loadFiles(), onRefresh()]);
      } catch (e) {
        onError(String(e));
      } finally {
        setStagingFiles((prev) => {
          const next = new Set(prev);
          next.delete(filePath);
          return next;
        });
      }
    },
    [path, loadFiles, onError, onRefresh]
  );

  const handleUnstage = useCallback(
    async (filePath: string) => {
      setStagingFiles((prev) => new Set(prev).add(filePath));
      try {
        await api.gitUnstageFile(path, filePath);
        await Promise.all([loadFiles(), onRefresh()]);
      } catch (e) {
        onError(String(e));
      } finally {
        setStagingFiles((prev) => {
          const next = new Set(prev);
          next.delete(filePath);
          return next;
        });
      }
    },
    [path, loadFiles, onError, onRefresh]
  );

  const handleStageAll = useCallback(() => handleAction("stage_all", async () => { await api.gitStageAll(path); }, t("panelToast.staged")), [handleAction, path, t]);
  const handleUnstageAll = useCallback(() => handleAction("unstage_all", async () => { await api.gitUnstageAll(path); }, t("panelToast.unstaged")), [handleAction, path, t]);
  const handleFetch = useCallback(() => handleAction("fetch", async () => { await api.gitFetch(path); }, t("app.fetchCompleted")), [handleAction, path, t]);
  const handlePull = useCallback(() => handleAction("pull", async () => { await api.gitPull(path); }, t("app.pullCompleted")), [handleAction, path, t]);
  const handlePush = useCallback(() => handleAction("push", async () => { await api.gitPush(path); }, t("app.pushCompleted")), [handleAction, path, t]);
  const handleForcePush = useCallback(() => handleAction("force_push", async () => { await api.gitPush(path, undefined, true); }, t("panelToast.forcePushed", { defaultValue: "Force push completed" })), [handleAction, path, t]);
  const handlePop = useCallback(() => handleAction("pop", async () => { await api.gitStashPop(path); }, t("panelToast.stashPopped", { defaultValue: "Stash popped" })), [handleAction, path, t]);

  const handleStash = useCallback(() => {
    const msg = stashMsg.trim();
    return handleAction("stash", async () => {
      await api.gitStash(path, msg || undefined);
    }, t("panelToast.stashed", { defaultValue: "Stashed changes" }));
  }, [handleAction, path, stashMsg, t]);

  const handleGenerateMsg = useCallback(async () => {
    setGeneratingMsg(true);
    try {
      const msg = await api.generateCommitMsg(path);
      setCommitMsg(msg);
    } catch (e) {
      onError(String(e));
    } finally {
      setGeneratingMsg(false);
    }
  }, [path, onError]);

  const handleDiscard = useCallback(
    (file: GitFileEntry) => handleAction("discard", async () => { await api.gitDiscardFile(path, file.path); }, `${t("gitops.stashDiffPrefix")}${file.path}`),
    [handleAction, path, t]
  );

  const handleCopyPath = useCallback(
    async (filePath: string) => {
      try {
        await navigator.clipboard.writeText(filePath);
      } catch (e) {
        onError(String(e));
      }
    },
    [onError]
  );

  // Both the file rows and the list container open the same custom menu;
  // interactive targets fall through to the native menu and text selections
  // are exempted by useContextMenu.
  const openFileMenu = useCallback(
    (e: React.MouseEvent, target: FileMenuTarget) => {
      const el = e.target as HTMLElement | null;
      if (el?.closest(FILE_MENU_SKIP)) return;
      e.preventDefault();
      e.stopPropagation();
      setFileMenuTarget(target);
      fileMenu.onContextMenu(e);
    },
    [fileMenu.onContextMenu]
  );

  const closeFileMenu = useCallback(() => {
    fileMenu.close();
    setFileMenuTarget(null);
  }, [fileMenu.close]);

  const handleToggleDiff = useCallback(async () => {
    const next = !showDiff;
    setShowDiff(next);
    if (next) {
      await loadStagedDiff();
    }
  }, [showDiff, loadStagedDiff]);

  const isLoading = (name: string) => loadingOps.has(name);

  // Two buckets, not one list with a filter: the index already has this split,
  // and seeing "these will be committed / these will not" is the whole point
  // of an expanded panel. Order inside a bucket is git's own order, so the
  // rows don't shuffle when a file flips between them.
  const stagedFiles = useMemo(() => files.filter((f) => f.staged), [files]);
  const unstagedFiles = useMemo(() => files.filter((f) => !f.staged), [files]);
  // Sections receive a shared row renderer rather than a per-file closure, so
  // FileRow's memo actually holds while one row is being staged.
  const renderFileRow = useCallback(
    (f: GitFileEntry) => (
      <FileRow
        key={f.path}
        file={f}
        pending={stagingFiles.has(f.path)}
        onStage={handleStage}
        onUnstage={handleUnstage}
        onOpenDiff={setDiffFile}
        onContextMenu={openFileMenu}
      />
    ),
    [stagingFiles, handleStage, handleUnstage, openFileMenu]
  );

  return (
    <>
    {showTrigger && (
    <div className="border-t border-gray-200 dark:border-gray-700">
      <button
        onClick={handleToggle}
        aria-expanded={open}
        aria-label={t("panel.toggle")}
        className="w-full px-4 py-2 text-xs text-gray-500 dark:text-gray-400 hover:bg-gray-50 dark:hover:bg-gray-800/50 flex items-center gap-2 transition-colors"
      >
        <span className={`transition-transform duration-200 ${open ? "rotate-90" : ""}`}>&#x25B6;</span>
        {t("panel.trigger")}
      </button>
    </div>
    )}

    {bodyPresent && (
      <div
        // The fold-end signal the grid waits for before shrinking the card.
        // `cardExpandOut` is the only animation that ends on this node's
        // track; `cardExpandIn` ending is an unfold, not a fold.
        onAnimationEnd={(e) => {
          // Only the fold ends the wait; an unfold ending here means the body
          // is open, and a child's own animation must not shrink the card.
          if (e.target !== e.currentTarget) return;
          if (e.animationName !== "cardExpandOut") return;
          reportFolded();
        }}
        className={`grid ${bodyClosing ? expandBodyExitAnimation : unfolded ? (bodyInstant ? "grid-rows-[1fr]" : expandEnter === "manual" ? cardExpandInAnimation : expandBodyAnimation) : "grid-rows-[0fr]"}`}
      >
      <div className="overflow-hidden min-w-0">
      <div
        data-testid="gitops-body-grid"
        className={`px-4 pb-3 pt-0.5 grid gap-2.5 items-start ${columns ? "md:grid-cols-2" : "grid-cols-1"}${className ? ` ${className}` : ""}`}
        style={style}
      >
          {/* Left column (wide card): sync/stash, then the changed files. */}
          <div className="flex flex-col gap-2.5 min-w-0">
          <PanelCard title={t("gitops.syncSection")}>
          {/* Transport and stash actions in one card: they all touch the
              working tree / remote index, and the destructive Force Push is
              kept at the end of the run instead of leading it.
              These are plain macOS push buttons — the tint is reserved for the
              one action in the panel that really is the default (Commit) and
              for the label of a destructive one, so the row reads as a toolbar
              rather than as six competing calls to action. */}
          <div className="flex flex-wrap items-center gap-1.5 min-w-0">
            <Button
              onClick={handleFetch}
              disabled={isLoading("fetch")}
              aria-label={t("gitops.fetchAria")}
            >
              {isLoading("fetch") ? t("gitops.fetchLoading") : t("gitops.fetch")}
            </Button>
            <Button
              onClick={handlePull}
              disabled={isLoading("pull")}
              aria-label={t("gitops.pullAria")}
            >
              {isLoading("pull") ? t("gitops.pullLoading") : t("gitops.pull")}
            </Button>
            <Button
              onClick={handlePush}
              disabled={isLoading("push")}
              aria-label={t("gitops.pushAria")}
            >
              {isLoading("push") ? t("gitops.pushLoading") : t("gitops.push")}
            </Button>

            {/* Destructive run, set apart by a hairline rather than a red
                fill — macOS keeps danger quiet until it is committed. */}
            <span aria-hidden="true" className="mx-0.5 h-4 w-px bg-[var(--mac-separator)]" />
            <Button
              destructive
              onClick={() => setConfirmForcePush(true)}
              disabled={isLoading("force_push")}
              aria-label={t("panel.forcePushAria")}
              icon={<WarningIcon size={12} />}
            >
              {isLoading("force_push") ? t("panel.forcePushLoading") : t("panel.forcePush")}
            </Button>
          </div>

          {/* Stash has one row: a message field with its two quick actions
              (stash what is dirty now, pop the newest entry back). The list
              itself is not rendered here — applying, popping or dropping a
              specific entry, and reading its diff, all live in the Stash
              Manager, so this button opens it instead of duplicating it. */}
          <div className="mt-2 flex flex-wrap items-center gap-1.5 min-w-0">
            <input
              type="text"
              value={stashMsg}
              onChange={(e) => setStashMsg(e.target.value)}
              onKeyDown={(e) => e.key === "Enter" && handleStash()}
              placeholder={t("gitops.stashMsgPlaceholder")}
              aria-label={t("gitops.stashMsgAria")}
              className="min-w-0 flex-1 basis-24 h-6 px-2 rounded-[5px] bg-[var(--mac-control-bg)] text-[12px] text-[var(--mac-text-primary)] placeholder:text-[var(--mac-text-tertiary)] shadow-[inset_0_0_0_1px_var(--mac-separator)] focus:outline-none focus:ring-2 focus:ring-[rgb(0_122_255/0.35)]"
            />
            <Button
              onClick={handleStash}
              disabled={isLoading("stash")}
              aria-label={t("gitops.stashAria")}
              icon={<StashIcon size={12} />}
            >
              {isLoading("stash") ? t("gitops.stashLoading") : t("gitops.stash")}
            </Button>
            <Button
              onClick={handlePop}
              disabled={isLoading("pop")}
              aria-label={t("gitops.popAria")}
              icon={<UndoIcon size={12} />}
            >
              {isLoading("pop") ? t("gitops.popLoading") : t("gitops.pop")}
            </Button>
            <Button
              onClick={() => setStashManagerOpen(true)}
              title={t("panel.openStashManager")}
              icon={<ChevronRightIcon size={10} />}
            >
              {t("gitops.stashList", { count: stashList.length })}
            </Button>
          </div>
          </PanelCard>

          {/* Changed files, split into the two buckets the index actually has:
              what is staged (will be committed) and what is not. Each bucket
              owns its bulk action, so "Stage all" can no longer be mistaken
              for "stage everything, including what I staged before". */}
          <PanelCard
            title={t("panel.changedFiles")}
            meta={
              files.length > 0 ? (
                <span className="shrink-0 px-1.5 rounded-full text-[10px] font-semibold leading-[15px] tabular-nums text-[var(--mac-text-secondary)] bg-[var(--mac-control-bg)]">
                  {t("panel.fileCount", { count: files.length })}
                </span>
              ) : undefined
            }
          >
          {filesFirstLoading ? (
            <div className="space-y-1" aria-busy="true" data-testid="gitops-files-skeleton">
              <SkeletonGroup className="space-y-1.5">
                {[1, 2, 3].map((i) => (
                  <div key={i} className="flex items-center gap-2">
                    <Skeleton className="h-4 w-9 rounded" />
                    <Skeleton className="h-3 flex-1 max-w-[55%]" />
                  </div>
                ))}
              </SkeletonGroup>
              <span className="sr-only">{t("common.loading")}</span>
            </div>
          ) : files.length > 0 && (
            // No border of its own: the card is the surface, and a box inside a
            // box reads as furniture. `-mx-1 px-1` lets row hovers reach the
            // card padding, so a hovered row doesn't look inset.
            <div
              data-testid="gitops-file-list"
              className="max-h-72 overflow-y-auto -mx-1 px-1 space-y-1.5"
              onContextMenu={(e) => openFileMenu(e, { kind: "container" })}
            >
                {stagedFiles.length > 0 && (
                  <FileSection
                    title={t("panel.stagedSection")}
                    files={stagedFiles}
                    showToggleAll={stagedFiles.length > 1}
                    toggleAllTone="unstage"
                    toggleAllLabel={t("panel.unstageAll")}
                    toggleAllAria={t("panel.unstageAllAria")}
                    toggleAllBusyLabel={t("panel.unstaging")}
                    toggleAllPending={isLoading("unstage_all")}
                    onToggleAll={handleUnstageAll}
                    renderRow={renderFileRow}
                  />
                )}
                {unstagedFiles.length > 0 && (
                  <FileSection
                    title={t("panel.unstagedSection")}
                    files={unstagedFiles}
                    showToggleAll={unstagedFiles.length > 1}
                    toggleAllTone="stage"
                    toggleAllLabel={t("panel.stageAll")}
                    toggleAllAria={t("panel.stageAllAria")}
                    toggleAllBusyLabel={t("panel.staging")}
                    toggleAllPending={isLoading("stage_all")}
                    onToggleAll={handleStageAll}
                    renderRow={renderFileRow}
                  />
                )}
              </div>
          )}
          </PanelCard>
          </div>

          {/* Right column (wide card): commit form, then its diff preview. */}
          <div className="flex flex-col gap-2.5 min-w-0">
          <PanelCard
            title={t("panel.commitSection")}
            footer={
              // The group's primary action sits in the footer, right-aligned,
              // with the secondary controls to its left — the macOS sheet
              // pattern for "Cancel … | … Default".
              <div className="flex items-center gap-1.5 min-w-0">
                <Button
                  onClick={handleGenerateMsg}
                  disabled={generatingMsg}
                  title={t("panel.genMsg")}
                  aria-label={t("panel.genMsg")}
                  icon={generatingMsg ? <Spinner size="sm" /> : <AiGenerateIcon size={12} />}
                />
                <Button
                  onClick={handleToggleDiff}
                  title={t("panel.previewDiff")}
                  aria-label={t("panel.previewDiff")}
                  aria-expanded={showDiff}
                  active={showDiff}
                >
                  {showDiff ? t("panel.hideDiff") : t("panel.showPreviewDiff")}
                </Button>
                <div className="flex-1" />
                <Button
                  variant="accent"
                  onClick={handleCommit}
                  disabled={!commitMsg.trim() || isLoading("commit")}
                >
                  {isLoading("commit") ? t("panel.commitLoading") : t("panel.commit")}
                </Button>
              </div>
            }
          >
          {/* The message owns its own row: a text field stretched across the
              group reads as a search field only when it is alone on the line. */}
          <input
              type="text"
              value={commitMsg}
              onChange={(e) => setCommitMsg(e.target.value)}
              onKeyDown={(e) => e.key === "Enter" && handleCommit()}
              placeholder={t("panel.commitPlaceholder")}
              aria-label={t("panel.commitAria")}
              className="block w-full h-7 px-2 rounded-[5px] bg-[var(--mac-control-bg)] text-[12.5px] text-[var(--mac-text-primary)] placeholder:text-[var(--mac-text-tertiary)] shadow-[inset_0_0_0_1px_var(--mac-separator)] focus:outline-none focus:ring-2 focus:ring-[rgb(0_122_255/0.35)]"
            />
          </PanelCard>

          {/* Staged diff preview: its own card, mounted on demand. The hook's
              list entrance is reused so a card appearing under the commit card
              doesn't pop into place. */}
          {showDiff && (
            <PanelCard
              className={listItemAnimation}
              title={t("panel.stagedChanges")}
              actions={
                <Button
                  size="sm"
                  onClick={loadStagedDiff}
                  disabled={loadingDiff}
                  icon={
                    loadingDiff ? (
                      <Spinner size="sm" />
                    ) : (
                      <span aria-hidden="true" className="inline-flex rotate-0">
                        <RefreshIcon size={11} />
                      </span>
                    )
                  }
                  aria-label={t("panel.refreshDiff")}
                  title={t("panel.refreshDiff")}
                />
              }
            >
              <pre
                data-testid="gitops-diff"
                className="select-text text-[11.5px] leading-[1.55] font-mono max-h-48 overflow-y-auto whitespace-pre-wrap break-all rounded-[6px] bg-[var(--mac-control-bg)] px-2 py-1.5 -mx-0.5 text-[var(--mac-text-primary)] shadow-[inset_0_0_0_1px_var(--mac-separator)]"
              >
                {stagedDiff === null ? (
                  <span className="text-gray-400 italic">{t("panel.loadingDiff")}</span>
                ) : stagedDiff.length === 0 ? (
                  <span className="text-gray-400 italic">{t("panel.noStaged")}</span>
                ) : (
                  stagedDiff.split("\n").map((line, i) => (
                    <span
                      key={i}
                      className={
                        line.startsWith("+")
                          ? "text-[#248a3d] dark:text-[#30d158]"
                          : line.startsWith("-")
                          ? "text-[#d70015] dark:text-[#ff453a]"
                          : line.startsWith("@@")
                          ? "text-[var(--mac-text-tertiary)]"
                          : undefined
                      }
                    >
                      {line}
                      {"\n"}
                    </span>
                  ))
                )}
              </pre>
            </PanelCard>
          )}
          </div>
      </div>
      </div>
      </div>
    )}

      {diffFile && <DiffViewer path={path} filePath={diffFile} onClose={() => setDiffFile(null)} />}

      {stashManagerOpen && (
        <Suspense fallback={null}>
          <StashManager
            path={path}
            open
            onClose={() => setStashManagerOpen(false)}
            onRefresh={async () => {
              // The manager owns the list; this panel only shows its count,
              // so re-read it after every action the manager performs.
              // Stash/apply/pop also rewrite the working tree and the index,
              // so the changed-files list must be re-read too — otherwise
              // staged rows survive a stash and popped files never reappear.
              await onRefresh();
              await loadStashList();
              await loadFiles();
            }}
            onSuccess={onSuccess}
            onError={onError}
          />
        </Suspense>
      )}

      {confirmForcePush && (
        <OperationConfirmDialog
          open
          operation="git_push_force"
          targets={[{ path, label: "force-with-lease" }]}
          onConfirm={() => {
            setConfirmForcePush(false);
            return handleForcePush();
          }}
          onCancel={() => setConfirmForcePush(false)}
        />
      )}

      {confirmDiscard !== null && (
        <ConfirmDialog
          open
          title={t("panel.discardTitle")}
          message={t("panel.discardMessage", { path, file: confirmDiscard.path })}
          confirmLabel={t("panel.discard")}
          confirmColor="red"
          onConfirm={async () => {
            await handleDiscard(confirmDiscard);
            setConfirmDiscard(null);
          }}
          onCancel={() => setConfirmDiscard(null)}
        />
      )}

      {fileMenuTarget?.kind === "file" && (
        <ContextMenu
          open={fileMenu.anchor !== null && confirmDiscard === null}
          anchor={fileMenu.anchor ?? { x: 0, y: 0 }}
          onClose={closeFileMenu}
        >
          {fileMenuTarget.file.staged ? (
            <MenuItem label={t("panel.unstage")} onClick={() => handleUnstage(fileMenuTarget.file.path)} />
          ) : (
            // A submodule row whose change lives inside the submodule cannot
            // be staged from the parent — same rule as the row's action area.
            (!fileMenuTarget.file.submodule || fileMenuTarget.file.submodule.stageable) && (
              <MenuItem label={t("panel.stage")} onClick={() => handleStage(fileMenuTarget.file.path)} />
            )
          )}
          {fileMenuTarget.file.status !== "untracked" && !fileMenuTarget.file.submodule && (
            <>
              <MenuItem label={t("menu.tool.blame")} onClick={() => setBlameFile(fileMenuTarget.file.path)} />
              <MenuItem label={t("menu.tool.fileHistory")} onClick={() => setHistoryFile(fileMenuTarget.file.path)} />
            </>
          )}
          <MenuItem label={t("panel.viewDiff")} onClick={() => setDiffFile(fileMenuTarget.file.path)} />
          <MenuItem label={t("panel.copyPath")} onClick={() => void handleCopyPath(fileMenuTarget.file.path)} />
          {!fileMenuTarget.file.submodule && (
            <>
              <MenuSeparator />
              {/* The parent cannot discard changes that live inside a
                  submodule, so the destructive action stays off those rows. */}
              <MenuItem label={t("panel.discardEllipsis")} danger onClick={() => setConfirmDiscard(fileMenuTarget.file)} />
            </>
          )}
        </ContextMenu>
      )}

      {fileMenuTarget?.kind === "container" && (
        <ContextMenu
          open={fileMenu.anchor !== null}
          anchor={fileMenu.anchor ?? { x: 0, y: 0 }}
          onClose={closeFileMenu}
        >
          <MenuItem label={t("panel.stageAll")} onClick={handleStageAll} />
          <MenuItem label={t("panel.unstageAll")} onClick={handleUnstageAll} />
          <MenuItem label={t("panel.previewDiff")} onClick={() => void handleToggleDiff()} />
        </ContextMenu>
      )}

      {blameFile && (
        <Suspense fallback={null}>
          <BlameView path={path} filePath={blameFile} onClose={() => setBlameFile(null)} />
        </Suspense>
      )}

      {historyFile && (
        <Suspense fallback={null}>
          <FileHistoryView path={path} filePath={historyFile} onClose={() => setHistoryFile(null)} />
        </Suspense>
      )}
    </>
  );
});
