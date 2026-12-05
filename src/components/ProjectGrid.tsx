import { memo, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { flushSync } from "react-dom";
import { useTranslation } from "react-i18next";
import {
  DndContext,
  closestCenter,
  KeyboardSensor,
  PointerSensor,
  useSensor,
  useSensors,
  type DragEndEvent,
} from "@dnd-kit/core";
import {
  SortableContext,
  sortableKeyboardCoordinates,
  rectSortingStrategy,
  verticalListSortingStrategy,
} from "@dnd-kit/sortable";
import type { ProjectDetail, ViewMode, SortOption } from "../lib/types";
import { ProjectCard } from "./ProjectCard";
import { prefersReducedMotion } from "./ui/primitives";
import { ProjectList } from "./ProjectList";
import { DashboardView, type DashboardFilter } from "./DashboardView";
import { SkeletonRow, SkeletonCard, SkeletonDashboard, SkeletonGroup, CARD_GRID } from "./ui/Skeleton";

/**
 * How long the skeleton→content crossfade runs. Matches the
 * `loadingFadeIn` keyframes in styles/globals.css (180ms) plus a frame of
 * slack, so the one-shot class is dropped only after the fade has finished.
 */
const CROSSFADE_MS = 200;

const SORT_KEYS: Record<SortOption, "custom" | "nameAsc" | "nameDesc" | "modified" | "changes" | "branch"> = {
  custom: "custom",
  "name-asc": "nameAsc",
  "name-desc": "nameDesc",
  modified: "modified",
  changes: "changes",
  branch: "branch",
};

/**
 * Columns the card grid paints at the current viewport, mirroring the
 * Tailwind breakpoints below (md=768px, xl=1280px, 2xl=1536px). Used to find
 * the visual row of the card being expanded, so it can take that whole row.
 */
function cardGridColumns(width: number) {
  return width >= 1536 ? 4 : width >= 1280 ? 3 : width >= 768 ? 2 : 1;
}

/**
 * Card-view Git Operations panel: which card currently owns the full row.
 * Null = nothing expanded. The body is shown by the card's own grow (one
 * continuous motion), so `bodyOpen` is always true while a card is open and
 * only exists to keep the staged-body contract GitOpsPanel already speaks.
 */
interface PanelState {
  id: string;
  bodyOpen: boolean;
}

/** FLIP timing, shared with the body/exit keyframes in styles/globals.css. */
const MORPH_MS = 260;
const MORPH_EASE = "cubic-bezier(0.22, 0.9, 0.24, 1)";

/**
 * Whether the card can morph with FLIP. Needs the Web Animations API and a
 * real layout; older WebKit and reduced-motion snap the layout in one commit
 * instead. jsdom (tests) has no `Element.animate`, so it takes the snap path.
 */
function canMorph() {
  return (
    typeof document !== "undefined" &&
    typeof Element !== "undefined" &&
    typeof Element.prototype.animate === "function" &&
    !prefersReducedMotion()
  );
}

interface ProjectGridProps {
  projects: ProjectDetail[];
  loading: boolean;
  viewMode: ViewMode;
  isFiltered: boolean;
  sortBy?: SortOption;
  onSortChange?: (sort: SortOption) => void;
  onAddProject?: () => void;
  onBulkImport?: () => void;
  onReorder?: (orderedIds: string[]) => void;
  onDashboardDrillDown?: (filter: DashboardFilter) => void;
  focusedIndex?: number;
}

export const ProjectGrid = memo(function ProjectGrid({
  projects,
  loading,
  viewMode,
  isFiltered,
  sortBy,
  onSortChange,
  onAddProject,
  onBulkImport,
  onReorder,
  onDashboardDrillDown,
  focusedIndex,
}: ProjectGridProps) {
  const { t } = useTranslation();
  // Card view: which card owns the full row. Null = nothing expanded. Other
  // views self-manage their panel state.
  const [panel, setPanel] = useState<PanelState | null>(null);
  // Read by the morph routine, which resolves outside React's render, so a
  // late continuation on a superseded card is a no-op.
  const panelRef = useRef(panel);
  panelRef.current = panel;
  const [columns, setColumns] = useState(() =>
    typeof window === "undefined" ? 1 : cardGridColumns(window.innerWidth)
  );
  const smooth = canMorph();
  // The card grid: the FLIP routine needs the live wrappers, not a render of
  // them, so it can measure old vs new boxes across the commit.
  const gridRef = useRef<HTMLDivElement | null>(null);

  // Tweens/overlays from the in-flight morph. A second click cancels them and
  // re-measures the settled layout, instead of stacking animations.
  const morphRef = useRef<{
    overlays: HTMLElement[];
    anims: Animation[];
    restore: Array<() => void>;
  } | null>(null);

  const cancelMorph = useCallback(() => {
    const active = morphRef.current;
    if (!active) return;
    active.anims.forEach((a) => {
      try {
        a.cancel();
      } catch {
        /* already finished */
      }
    });
    active.overlays.forEach((o) => o.remove());
    active.restore.forEach((fn) => fn());
    morphRef.current = null;
  }, []);

  useEffect(() => () => cancelMorph(), [cancelMorph]);

  const slotEls = useCallback(
    () => (gridRef.current ? (Array.from(gridRef.current.children) as HTMLElement[]) : []),
    [],
  );
  const slotId = (el: HTMLElement) => el.getAttribute("data-slot-id") ?? "";

  /**
   * Moves the card view to `nextId` (null = collapsed) as ONE continuous
   * motion.
   *
   * A grid `col-span` width cannot be tweened by the browser, and scaling a
   * view-transition snapshot of it stretches the header text — both were the
   * old "wide-then-tall" seam. So the layout is committed in a single
   * `flushSync` (the card takes/leaves the full row, the siblings re-flow),
   * and the boxes are animated by hand with FLIP:
   *   - the card that GROWS is redrawn as a fixed overlay interpolating
   *     left/top/width/height from its old cell to its new box; its content
   *     re-flows crisply at every frame (no snapshot), revealing the body as
   *     the height opens;
   *   - the card that SHRINKS keeps a clone of its open self and shrinks the
   *     same way;
   *   - every other card translates from its old slot to its new one.
   * The real cards stay at the committed layout (hidden while an overlay
   * covers them), so ending the tweens is a no-op hand-off.
   */
  const morphTo = useCallback(
    (nextId: string | null) => {
      const liveId = panelRef.current?.id ?? null;
      if (liveId === nextId) return;
      if (!canMorph()) {
        flushSync(() => setPanel(nextId ? { id: nextId, bodyOpen: true } : null));
        return;
      }
      cancelMorph();
      const wrappersBefore = slotEls();
      const before = new Map<string, DOMRect>();
      wrappersBefore.forEach((el) => before.set(slotId(el), el.getBoundingClientRect()));
      // Clone the currently-open card BEFORE the commit, so the shrink overlay
      // shows its open body rather than the already-folded one.
      let shrinkClone: HTMLElement | null = null;
      if (liveId && liveId !== nextId) {
        const el = wrappersBefore.find((w) => slotId(w) === liveId);
        if (el) shrinkClone = el.cloneNode(true) as HTMLElement;
      }
      flushSync(() => setPanel(nextId ? { id: nextId, bodyOpen: true } : null));
      const wrappersAfter = slotEls();
      const after = new Map<string, DOMRect>();
      wrappersAfter.forEach((el) => after.set(slotId(el), el.getBoundingClientRect()));

      const overlays: HTMLElement[] = [];
      const anims: Animation[] = [];
      const restore: Array<() => void> = [];
      const morphing = new Set<string>();
      if (liveId && liveId !== nextId) morphing.add(liveId);
      if (nextId) morphing.add(nextId);

      const overlayFor = (clone: HTMLElement, from: DOMRect, to: DOMRect, z: number) => {
        const ov = document.createElement("div");
        ov.style.cssText =
          `position:fixed;left:${from.left}px;top:${from.top}px;` +
          `width:${from.width}px;height:${from.height}px;overflow:hidden;` +
          `z-index:${z};pointer-events:none;margin:0;padding:0;`;
        clone.style.margin = "0";
        clone.style.width = "100%";
        clone.style.height = "auto";
        ov.appendChild(clone);
        document.body.appendChild(ov);
        overlays.push(ov);
        anims.push(
          ov.animate(
            [
              { left: `${from.left}px`, top: `${from.top}px`, width: `${from.width}px`, height: `${from.height}px` },
              { left: `${to.left}px`, top: `${to.top}px`, width: `${to.width}px`, height: `${to.height}px` },
            ],
            { duration: MORPH_MS, easing: MORPH_EASE, fill: "both" },
          ),
        );
      };

      // Grow the opening card from its old cell to its new full-row box,
      // cloning the committed (open) card so the overlay has the body to reveal.
      if (nextId) {
        const el = wrappersAfter.find((w) => slotId(w) === nextId);
        const from = before.get(nextId);
        const to = after.get(nextId);
        if (el && from && to) {
          overlayFor(el.cloneNode(true) as HTMLElement, from, to, 80);
          const prev = el.style.opacity;
          el.style.opacity = "0";
          restore.push(() => {
            el.style.opacity = prev;
          });
        }
      }
      // Shrink the closing card from its full-row box back into its column.
      if (liveId && liveId !== nextId && shrinkClone) {
        const from = before.get(liveId);
        const to = after.get(liveId);
        if (from && to) {
          overlayFor(shrinkClone, from, to, 81);
          const el = wrappersAfter.find((w) => slotId(w) === liveId);
          if (el) {
            const prev = el.style.opacity;
            el.style.opacity = "0";
            restore.push(() => {
              el.style.opacity = prev;
            });
          }
        }
      }
      // Slide every other card from its old slot to its new one.
      wrappersAfter.forEach((el) => {
        const id = slotId(el);
        if (morphing.has(id)) return;
        const from = before.get(id);
        const to = after.get(id);
        if (!from || !to) return;
        const dx = from.left - to.left;
        const dy = from.top - to.top;
        if (Math.abs(dx) < 0.5 && Math.abs(dy) < 0.5) return;
        el.style.transformOrigin = "top left";
        anims.push(
          el.animate(
            [{ transform: `translate(${dx}px, ${dy}px)` }, { transform: "translate(0px, 0px)" }],
            { duration: MORPH_MS, easing: MORPH_EASE, fill: "both" },
          ),
        );
        restore.push(() => {
          el.style.transform = "";
        });
      });

      const settle = () => {
        overlays.forEach((o) => o.remove());
        restore.forEach((fn) => fn());
        morphRef.current = null;
      };
      morphRef.current = { overlays, anims, restore };
      if (anims.length === 0) {
        settle();
        return;
      }
      Promise.all(anims.map((a) => a.finished.catch(() => undefined))).then(settle);
    },
    [cancelMorph, slotEls],
  );

  const handleToggleGitOps = useCallback(
    (id: string) => {
      const live = panelRef.current;
      // Same card → collapse; a different card (or none) → open it. Either way
      // it is one morph; opening another card shrinks the old one and grows the
      // new one in the same pass.
      morphTo(live && live.id === id ? null : id);
    },
    [morphTo],
  );


  useEffect(() => {
    const onResize = () => setColumns(cardGridColumns(window.innerWidth));
    window.addEventListener("resize", onResize);
    return () => window.removeEventListener("resize", onResize);
  }, []);

  // Crossfade: only the skeleton → content swap fades. The list itself stays
  // mounted across refreshes, so this one-shot class is raised exactly once
  // per placeholder replacement (and dropped again after the fade, so a later
  // remount cannot replay it out of context). Reduced motion cancels the
  // animation in CSS — the class then simply does nothing.
  const wasLoadingRef = useRef(loading);
  const [crossfading, setCrossfading] = useState(false);

  useEffect(() => {
    const replacedSkeleton = wasLoadingRef.current && !loading;
    wasLoadingRef.current = loading;
    if (!replacedSkeleton) return;
    setCrossfading(true);
    const timer = window.setTimeout(() => setCrossfading(false), CROSSFADE_MS);
    return () => window.clearTimeout(timer);
  }, [loading]);

  const crossfadeClass = crossfading ? " loading-fade-in" : "";

  const sensors = useSensors(
    useSensor(PointerSensor, {
      activationConstraint: { distance: 8 },
    }),
    useSensor(KeyboardSensor, {
      coordinateGetter: sortableKeyboardCoordinates,
    })
  );

  const handleDragEnd = useCallback(
    (event: DragEndEvent) => {
      const { active, over } = event;
      if (!over || active.id === over.id || !onReorder) return;

      const oldIndex = projects.findIndex((p) => p.project.id === active.id);
      const newIndex = projects.findIndex((p) => p.project.id === over.id);
      if (oldIndex === -1 || newIndex === -1) return;

      const orderedIds = projects.map((p) => p.project.id);
      const [moved] = orderedIds.splice(oldIndex, 1);
      orderedIds.splice(newIndex, 0, moved);
      onReorder(orderedIds);
    },
    [projects, onReorder]
  );

  const sortableIds = useMemo(() => projects.map((p) => p.project.id), [projects]);

  if (loading) {
    // One `animate-pulse` per view, not per bar: the bars carry the shimmer,
    // the group carries the breath, so the placeholder cannot stack opacity
    // and the card borders stay calm.
    if (viewMode === "list") {
      return (
        <SkeletonGroup className="flex flex-col gap-2">
          {Array.from({ length: 8 }).map((_, i) => (
            <SkeletonRow key={i} />
          ))}
        </SkeletonGroup>
      );
    }

    if (viewMode === "dashboard") {
      return (
        <SkeletonGroup>
          <SkeletonDashboard />
        </SkeletonGroup>
      );
    }

    // card (default)
    return (
      <SkeletonGroup className={CARD_GRID}>
        {Array.from({ length: 8 }).map((_, i) => (
          <SkeletonCard key={i} />
        ))}
      </SkeletonGroup>
    );
  }

  if (projects.length === 0) {
    return (
      <div className="flex flex-col items-center justify-center h-96 text-center px-4">
        {isFiltered ? (
          <>
            <svg className="w-16 h-16 text-gray-300 dark:text-gray-600 mb-4" fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth={1.5}>
              <path strokeLinecap="round" strokeLinejoin="round" d="M21 21l-5.197-5.197m0 0A7.5 7.5 0 105.196 5.196a7.5 7.5 0 0010.607 10.607z" />
            </svg>
            <h3 className="text-lg font-medium text-gray-600 dark:text-gray-400 mb-2">
              {t("grid.emptyTitle")}
            </h3>
            <p className="text-sm text-gray-500 dark:text-gray-500 max-w-md">
              {t("grid.emptyDesc")}
            </p>
          </>
        ) : (
          <div className="max-w-lg w-full space-y-6">
            {/* Welcome illustration */}
            <div className="flex justify-center">
              <div className="relative">
                <div className="w-20 h-20 rounded-2xl bg-[var(--surface-2)] border border-[var(--border-color)] flex items-center justify-center">
                  <svg className="w-10 h-10 text-gray-400 dark:text-gray-500" fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth={1.5}>
                    <path strokeLinecap="round" strokeLinejoin="round" d="M2.25 12.75V12A2.25 2.25 0 014.5 9.75h15A2.25 2.25 0 0121.75 12v.75m-8.69-6.44l-2.12-2.12a1.5 1.5 0 00-1.061-.44H4.5A2.25 2.25 0 002.25 6v12a2.25 2.25 0 002.25 2.25h15A2.25 2.25 0 0021.75 18V9a2.25 2.25 0 00-2.25-2.25h-5.379a1.5 1.5 0 01-1.06-.44z" />
                  </svg>
                </div>
                <div className="absolute -bottom-1 -right-1 w-6 h-6 rounded-full bg-green-500 border-2 border-[var(--surface-1)] flex items-center justify-center">
                  <svg className="w-3 h-3 text-white" fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth={3}>
                    <path strokeLinecap="round" strokeLinejoin="round" d="M12 4.5v15m7.5-7.5h-15" />
                  </svg>
                </div>
              </div>
            </div>

            <div>
              <h3 className="text-lg font-semibold text-gray-700 dark:text-gray-300 mb-1">
                {t("grid.welcomeTitle")}
              </h3>
              <p className="text-sm text-gray-500 dark:text-gray-400">
                {t("grid.welcomeDesc")}<br />
                {t("grid.welcomeDesc2")}
              </p>
            </div>

            {/* Quick start actions */}
            <div className="grid grid-cols-1 sm:grid-cols-3 gap-3">
              <button
                onClick={onAddProject}
                className="flex flex-col items-center gap-2 p-4 rounded-xl bg-[var(--surface-1)] border border-[var(--border-color)] hover:border-[var(--accent)] hover:shadow-md transition-all duration-150 group"
              >
                <div className="w-10 h-10 rounded-lg bg-blue-50 dark:bg-blue-900/30 flex items-center justify-center group-hover:bg-blue-100 dark:group-hover:bg-blue-900/50 transition-colors">
                  <svg className="w-5 h-5 text-blue-600 dark:text-blue-400" fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth={1.5}>
                    <path strokeLinecap="round" strokeLinejoin="round" d="M12 4.5v15m7.5-7.5h-15" />
                  </svg>
                </div>
                <span className="text-sm font-medium text-gray-700 dark:text-gray-300">{t("grid.addProjectTitle")}</span>
                <span className="text-xs text-gray-400 dark:text-gray-500">{t("grid.addProjectDesc")}</span>
              </button>

              <button
                onClick={onBulkImport}
                className="flex flex-col items-center gap-2 p-4 rounded-xl bg-[var(--surface-1)] border border-[var(--border-color)] hover:border-[var(--accent)] hover:shadow-md transition-all duration-150 group"
              >
                <div className="w-10 h-10 rounded-lg bg-purple-50 dark:bg-purple-900/30 flex items-center justify-center group-hover:bg-purple-100 dark:group-hover:bg-purple-900/50 transition-colors">
                  <svg className="w-5 h-5 text-purple-600 dark:text-purple-400" fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth={1.5}>
                    <path strokeLinecap="round" strokeLinejoin="round" d="M20.25 7.5l-.625 10.632a2.25 2.25 0 01-2.247 2.118H6.622a2.25 2.25 0 01-2.247-2.118L3.75 7.5m6 4.125l2.25 2.25m0 0l2.25 2.25M12 13.875l2.25-2.25M12 13.875l-2.25 2.25M3.375 7.5h17.25c.621 0 1.125-.504 1.125-1.125v-1.5c0-.621-.504-1.125-1.125-1.125H3.375c-.621 0-1.125.504-1.125 1.125v1.5c0 .621.504 1.125 1.125 1.125z" />
                  </svg>
                </div>
                <span className="text-sm font-medium text-gray-700 dark:text-gray-300">{t("grid.bulkImportTitle")}</span>
                <span className="text-xs text-gray-400 dark:text-gray-500">{t("grid.bulkImportDesc")}</span>
              </button>

              <button
                onClick={onAddProject}
                className="flex flex-col items-center gap-2 p-4 rounded-xl bg-[var(--surface-1)] border border-[var(--border-color)] hover:border-[var(--accent)] hover:shadow-md transition-all duration-150 group"
              >
                <div className="w-10 h-10 rounded-lg bg-green-50 dark:bg-green-900/30 flex items-center justify-center group-hover:bg-green-100 dark:group-hover:bg-green-900/50 transition-colors">
                  <svg className="w-5 h-5 text-green-600 dark:text-green-400" fill="none" viewBox="0 0 24 24" stroke="currentColor" strokeWidth={1.5}>
                    <path strokeLinecap="round" strokeLinejoin="round" d="M19.5 14.25v-2.625a3.375 3.375 0 00-3.375-3.375h-1.5A1.125 1.125 0 0113.5 7.125v-1.5a3.375 3.375 0 00-3.375-3.375H8.25m3.75 9v6m3-3H9m1.5-12H5.625c-.621 0-1.125.504-1.125 1.125v17.25c0 .621.504 1.125 1.125 1.125h12.75c.621 0 1.125-.504 1.125-1.125V11.25a9 9 0 00-9-9z" />
                  </svg>
                </div>
                <span className="text-sm font-medium text-gray-700 dark:text-gray-300">{t("grid.dragDrop")}</span>
                <span className="text-xs text-gray-400 dark:text-gray-500">{t("grid.dragDropDesc")}</span>
              </button>
            </div>

            {/* Keyboard hint */}
            <p className="text-xs text-gray-400 dark:text-gray-500">
              {t("grid.tipPart1")} <kbd className="px-1.5 py-0.5 rounded bg-[var(--surface-2)] border border-[var(--border-color)] font-mono text-[11px]">⌘ N</kbd> {t("grid.tipPart2")} <kbd className="px-1.5 py-0.5 rounded bg-[var(--surface-2)] border border-[var(--border-color)] font-mono text-[11px]">⌘ K</kbd> {t("grid.tipPart3")} <kbd className="px-1.5 py-0.5 rounded bg-[var(--surface-2)] border border-[var(--border-color)] font-mono text-[11px]">⌘ /</kbd> {t("grid.tipPart4")}
            </p>
          </div>
        )}
      </div>
    );
  }

  const sortable = viewMode !== "dashboard" && !!onReorder && sortBy === "custom";
  const strategy = viewMode === "card" ? rectSortingStrategy : verticalListSortingStrategy;

  const sortBanner = sortBy && sortBy !== "custom" && onSortChange ? (
    <div className="mb-3 flex flex-wrap items-center justify-between gap-2 rounded-lg bg-[var(--surface-2)] px-3 py-2 text-xs text-gray-600 dark:text-gray-400">
      <span>{t("grid.sortedBy", { label: t(`sortOrder.${SORT_KEYS[sortBy]}`) })} </span>
      <button
        onClick={() => onSortChange("custom")}
        className="px-2 py-0.5 rounded text-[11px] font-medium hover:bg-gray-300/40 dark:hover:bg-gray-600/40 transition-colors"
      >
        {t("grid.reset")}
      </button>
    </div>
  ) : null;

  const content = (() => {
    switch (viewMode) {
      case "dashboard":
        return (
          <div className={crossfadeClass}>
            <DashboardView projects={projects} onDrillDown={onDashboardDrillDown} />
          </div>
        );
      case "list":
        return (
          <div className={crossfadeClass}>
            <ProjectList projects={projects} sortable={sortable} focusedIndex={focusedIndex} />
          </div>
        );
      case "card":
      default: {
        // Expanding Git Operations makes the card itself take the whole grid
        // row (`col-span-full`) with the panel body still inside the card, so
        // the card, its border and its content stay one unit. A bare
        // full-row span would leave a hole mid-row, so the expanded card is
        // moved to the start of its visual row through CSS `order`; DOM
        // order is untouched and dnd-kit keeps sorting the logical list.
        // The FLIP morph in `morphTo` measures these wrappers (via
        // `data-slot-id`) before and after the commit and slides them into
        // place, so the expanded card lands at its row start without a
        // teleport and the cards it displaces follow it down.
        const activeIndex = panel
          ? projects.findIndex((p) => p.project.id === panel.id)
          : -1;
        const rowStartIndex =
          activeIndex >= 0 ? activeIndex - (activeIndex % columns) : -1;
        return (
          <div ref={gridRef} className={`${CARD_GRID} items-start${crossfadeClass}`}>
            {projects.map((detail, index) => {
              const expanded = index === activeIndex;
              // A bijection over [0..n): the expanded card takes the row's
              // first slot and every card it displaced slides one slot later,
              // so everything else keeps its position.
              const order =
                expanded
                  ? rowStartIndex
                  : activeIndex > index && index >= rowStartIndex
                    ? index + 1
                    : index;

              return (
                <div
                  key={detail.project.id}
                  data-slot-id={detail.project.id}
                  className={`min-w-0 ${expanded ? "col-span-full" : ""}`}
                  style={order === index ? undefined : { order }}
                >
                  <ProjectCard
                    detail={detail}
                    sortable={sortable}
                    projectIndex={index}
                    isFocused={focusedIndex === index}
                    // The body lives inside the card the whole time; it is
                    // revealed by the card's own growth, so it is rendered
                    // instantly open (`bodyInstant`) and needs no unfold of its
                    // own — that second beat was the old "wide then tall" seam.
                    gitOpsOpen={expanded}
                    gitOpsBodyOpen={expanded ? true : undefined}
                    gitOpsBodyInstant={smooth}
                    onToggleGitOps={() => handleToggleGitOps(detail.project.id)}
                  />
                </div>
              );
            })}
          </div>
        );
      }
    }
  })();

  if (!sortable) return <>{sortBanner}{content}</>;

  return (
    <>
      {sortBanner}
      <DndContext
        sensors={sensors}
        collisionDetection={closestCenter}
        onDragEnd={handleDragEnd}
      >
        <SortableContext items={sortableIds} strategy={strategy}>
          {content}
        </SortableContext>
      </DndContext>
    </>
  );
});
