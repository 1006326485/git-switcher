import { useState, useRef, useEffect, useCallback, useId, memo, isValidElement, cloneElement } from "react";
import { useTranslation } from "react-i18next";
import { createPortal } from "react-dom";
import { CloseIcon } from "./icons";
import { isShortcutCapturing } from "../../lib/shortcutCapture";
import { Skeleton, SkeletonGroup } from "./loading";

// ═══════════════════════════════════════════════════════════════════════════
// Design System Primitives — single source of truth
// ═══════════════════════════════════════════════════════════════════════════

// ── Overlay Motion ────────────────────────────────────────────────────────
// Keyframes live in styles/globals.css; every floating layer must import
// its entrance from here (with the matching transform-origin) instead of
// declaring inline animate-[...] values. Exits are the exact mirrors,
// swapped in via usePresence's `closing` flag (scheme B: dialog 300ms in /
// 160ms out, menu 180ms in / 110ms out).
// Scheme-B entrances: spring settle for surfaces, soft ease for scrims.
export const popoverAnimation = "animate-[popoverIn_180ms_var(--ease-spring)]";
export const popoverExitAnimation = "animate-[popoverOut_110ms_ease-out_forwards]";
export const dialogAnimation = "animate-[sheetIn_300ms_var(--ease-spring)]";
export const dialogExitAnimation = "animate-[sheetOut_160ms_ease-out_forwards]";
export const scrimAnimation = "animate-[scrimIn_180ms_ease-out]";
export const scrimExitAnimation = "animate-[scrimOut_160ms_ease-out_forwards]";
export const toastAnimation = "animate-[toastIn_200ms_var(--ease-out-soft)]";
export const toastExitAnimation = "animate-[toastOut_160ms_ease-out_forwards]";
// List/filter entrances (scheme B): one-shot rise, staggered ≤8 × 14ms via
// inline animation-delay. Never on virtualized rows or polling remounts.
export const listItemAnimation = "animate-[itemIn_180ms_var(--ease-out-soft)_backwards]";
// Card view: the expanded card takes the whole grid row and its GitOps body
// unfolds in place. Expand and fold share one curve and near-equal durations
// (--ease-unified), so opening and closing read as the same gesture. The card
// itself carries no entrance animation: it already moves with the view
// transition, and a transform on a view-transition-named element fights the
// snapshot instead of adding to it.
export const expandBodyAnimation = "animate-[cardExpandIn_260ms_var(--ease-unified)]";
// Collapse mirror of expandBodyAnimation, a touch quicker so closing feels
// responsive. `forwards` pins the folded 0fr until the exiting subtree
// actually unmounts one animation cycle later.
export const expandBodyExitAnimation = "animate-[cardExpandOut_240ms_var(--ease-unified)_forwards]";

// Fallback path only (no view transitions): the unfolded body also fades in,
// because there is no browser tween to carry the card into place. Deliberately
// the same class string as expandBodyAnimation — identical keyframes on the
// same clock, and a shared constant cannot drift from it.
export const cardExpandInAnimation = expandBodyAnimation;

// Must stay in sync with the durations baked into the card-expand class
// strings: 260ms expand, 240ms fold. Tailwind needs the literal class name,
// so it cannot interpolate them.
export const CARD_EXPAND_MS = 260;
export const CARD_FOLD_MS = 240;
// How long past the end of the fold the panel waits before deciding the
// `animationend` will never arrive. A real fold always reports first; this only
// exists so a background tab (where animations may not tick) cannot leave the
// card stuck in its row.
export const CARD_FOLD_STALL_MS = 120;

/** True when the OS asked us to cut motion; exit windows then collapse to zero. */
export function prefersReducedMotion() {
  return (
    typeof window !== "undefined" &&
    typeof window.matchMedia === "function" &&
    window.matchMedia("(prefers-reduced-motion: reduce)").matches
  );
}

/**
 * Keeps an exiting subtree mounted for one animation cycle after `open` turns
 * false, so its CSS exit animation has something to animate.
 *
 * Returns `present` (still render the subtree), `closing` (it is on its way
 * out, so swap the entrance class for the matching exit one) and a
 * `closingRef` that always holds the current flag, so an effect can wait for
 * the fold to end without depending on it. Re-opening inside the window
 * cancels the pending unmount, so a double-click never flashes.
 */
export function usePresence(open: boolean, duration = CARD_FOLD_MS) {
  const [present, setPresent] = useState(open);
  const [closing, setClosing] = useState(false);
  const closingRef = useRef(false);
  closingRef.current = closing;

  // Sync-mount on open: flipping `present` during render (not in an effect)
  // keeps the portal in the SAME commit as the `open` change, so effects that
  // measure the fresh subtree (menu positioning, dialog autofocus) still see
  // it on their first run.
  if (open && !present) {
    setPresent(true);
  }

  // Sync-exit on close: flipping `closing` during render too, so the exit
  // class lands in the SAME commit as `open=false` and the exit animation
  // starts on the very first frame after the click. Previously `closing` was
  // set in an effect, which added a full extra render — the element sat
  // static for a frame before the exit keyframes even began, which is what
  // made sidebar collapse feel laggy.
  if (!open && present && !closing) {
    setClosing(true);
  }

  useEffect(() => {
    if (open) {
      setClosing(false);
      return;
    }
    if (!present) return;
    const timer = window.setTimeout(() => {
      setPresent(false);
      setClosing(false);
    }, prefersReducedMotion() ? 0 : duration);
    return () => window.clearTimeout(timer);
  }, [open, present, duration]);

  return { present, closing, closingRef };
}

// ── Disclosure (inline collapsible section) ─────────────────────────────
// Grid-rows fold shared by toolbar/panel sub-sections (stash list, tag list,
// patch preview, clean preview). Unlike Modal's sheetOut, the fold keeps the
// content's own height — the grid row animates 0fr↔1fr so the section grows
// out of / collapses into its trigger line instead of sliding as a sheet.
// Pure mount-gating stays for long/dynamic lists (virtualized, polling).
export function Disclosure({
  open,
  children,
  className = "",
}: {
  open: boolean;
  children: React.ReactNode;
  className?: string;
}) {
  const { present, closing } = usePresence(open);
  if (!present) return null;
  return (
    <div className={`grid ${closing ? expandBodyExitAnimation : expandBodyAnimation} ${className}`}>
      <div className="overflow-hidden min-w-0">{children}</div>
    </div>
  );
}

// ── Segmented Control ─────────────────────────────────────────────────────

export function SegmentedControl<T extends string>({
  options,
  value,
  onChange,
  ariaLabel,
  fill = false,
  showLabels = false,
}: {
  options: { value: T; icon: string; label: string; labelKey?: string }[];
  value: T;
  onChange: (v: T) => void;
  ariaLabel: string;
  /** Stretch the control to the full row and let every segment share the
   * width equally (used in the compact More menu, where it replaces rows). */
  fill?: boolean;
  /** Render the option's `label` under its icon (still no separate text row);
   * used when the glyph alone is ambiguous, e.g. view modes. */
  showLabels?: boolean;
}) {
  const handleKeyDown = useCallback(
    (e: React.KeyboardEvent) => {
      const idx = options.findIndex((o) => o.value === value);
      if (idx < 0) return;
      let next = idx;
      if (e.key === "ArrowRight" || e.key === "ArrowDown") {
        next = (idx + 1) % options.length;
      } else if (e.key === "ArrowLeft" || e.key === "ArrowUp") {
        next = (idx - 1 + options.length) % options.length;
      } else {
        return;
      }
      e.preventDefault();
      onChange(options[next].value);
    },
    [options, value, onChange]
  );

  return (
    <div
      className={`flex items-center bg-gray-100 dark:bg-gray-800 rounded-lg p-0.5 ${fill ? "w-full" : ""}`}
      role="radiogroup"
      aria-label={ariaLabel}
      aria-orientation="horizontal"
      onKeyDown={handleKeyDown}
    >
      {options.map((opt) => (
        <button
          key={opt.value}
          onClick={() => onChange(opt.value)}
          role="radio"
          aria-checked={value === opt.value}
          aria-label={opt.label}
          title={opt.label}
          tabIndex={value === opt.value ? 0 : -1}
          // Selected option lifts 1px into its white pill (spring 200ms) so
          // the segment switch reads as a press-settle, not a color snap.
          // transition-all survives the global theme rule via @layer base.
          className={`press px-2 rounded-md text-sm transition-all duration-200 ${
            fill ? "flex-1 " : ""
          }${
            showLabels
              ? "flex flex-col items-center justify-center gap-0.5 py-1.5"
              : "flex items-center justify-center py-1"
          } ${
            value === opt.value
              ? "bg-white dark:bg-gray-700 text-gray-900 dark:text-gray-100 shadow-sm -translate-y-px"
              : "text-gray-500 dark:text-gray-400 hover:text-gray-700 dark:hover:text-gray-300 hover:-translate-y-px"
          }`}
        >
          <span aria-hidden="true" className="leading-none">
            {opt.icon}
          </span>
          {showLabels && (
            <span className="text-[10px] leading-none whitespace-nowrap">{opt.label}</span>
          )}
        </button>
      ))}
    </div>
  );
}

/**
 * Placeholder rows shaped exactly like a `MenuItem`: `px-3 py-2` around a 20px
 * line box (`h-5`, the height of `text-sm`/leading-5). Callers whose items have
 * a description or a trailing action pass their own `loadingSkeleton`; the
 * default covers the single-line case.
 */
export function MenuSkeletonRows({ widths = ["72%", "52%", "60%"] }: { widths?: string[] }) {
  return (
    <SkeletonGroup>
      {widths.map((width, i) => (
        <div key={i} className="px-3 py-2 flex items-center gap-3">
          <div className="flex h-5 min-w-0 flex-1 items-center">
            <Skeleton className="h-4 rounded-sm" style={{ width }} />
          </div>
        </div>
      ))}
    </SkeletonGroup>
  );
}

// ── Dropdown Menu ─────────────────────────────────────────────────────────

export const DropdownMenu = memo(function DropdownMenu({
  trigger,
  children,
  align = "right",
  loading = false,
  loadingLabel,
  loadingSkeleton,
}: {
  trigger: React.ReactNode;
  children: React.ReactNode;
  align?: "left" | "right";
  /** The menu's items are still being fetched: say so instead of opening an
   * empty panel (or one that only has the static items). */
  loading?: boolean;
  loadingLabel?: string;
  /** Placeholder rows for the loading state. Defaults to single-line rows
   * shaped like `MenuItem`; pass your own when items carry a description, an
   * icon or a trailing action so the panel keeps its final geometry. */
  loadingSkeleton?: React.ReactNode;
}) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  const [pos, setPos] = useState<{ top?: number; bottom?: number; left: number; maxHeight: number }>({
    top: 0,
    left: 0,
    maxHeight: 0,
  });
  const triggerRef = useRef<HTMLDivElement>(null);
  const dropdownRef = useRef<HTMLDivElement>(null);
  // 110ms popoverOut exit: the portal stays mounted one cycle after `open`
  // turns false. Item click still closes via deferred setOpen (below) so the
  // action fires before the exit starts.
  const { present, closing } = usePresence(open, 110);

  const updatePos = useCallback(() => {
    if (!triggerRef.current) return;
    const GAP = 6;
    const EDGE = 8;
    const rect = triggerRef.current.getBoundingClientRect();
    const left = align === "right" ? rect.right - 200 : rect.left;
    const spaceBelow = window.innerHeight - rect.bottom - GAP - EDGE;
    const spaceAbove = rect.top - GAP - EDGE;
    // Prefer opening downward; flip up only when the space below is cramped
    // and there is more room above the trigger. Clamp maxHeight to the
    // available viewport space so tall menus stay scrollable.
    const next: { top?: number; bottom?: number; left: number; maxHeight: number } =
      spaceBelow < 160 && spaceAbove > spaceBelow
        ? { bottom: window.innerHeight - rect.top + GAP, left, maxHeight: Math.max(spaceAbove, 0) }
        : { top: rect.bottom + GAP, left, maxHeight: Math.max(spaceBelow, 0) };
    setPos((prev) =>
      prev.top === next.top &&
      prev.bottom === next.bottom &&
      prev.left === next.left &&
      prev.maxHeight === next.maxHeight
        ? prev
        : next
    );
  }, [align]);

  // Whatever the caller rendered with a menuitem-ish role.
  const menuItems = useCallback(() => {
    const panel = dropdownRef.current;
    return panel ? Array.from(panel.querySelectorAll<HTMLElement>('[role^="menuitem"]')) : [];
  }, []);

  const focusItem = useCallback((items: HTMLElement[], index: number) => {
    if (items.length === 0) return;
    items[((index % items.length) + items.length) % items.length].focus();
  }, []);

  const focusTrigger = useCallback(() => {
    const trigger = triggerRef.current;
    (trigger?.querySelector<HTMLElement>(
      'button, [href], input, select, textarea, [tabindex]:not([tabindex="-1"])'
    ) ?? trigger)?.focus();
  }, []);

  useEffect(() => {
    // `present` is already true in the same commit (render-phase sync above),
    // so positioning/focus run on their first pass over the mounted portal.
    // Listeners still gate on `open` so the closing cycle stops reacting.
    if (!present) return;
    updatePos();
    if (open) menuItems()[0]?.focus();
    const handleClick = (e: MouseEvent) => {
      const target = e.target as Node;
      if (
        triggerRef.current?.contains(target) ||
        dropdownRef.current?.contains(target)
      ) {
        return;
      }
      setOpen(false);
    };
    // Capture phase: Escape must be consumed before an enclosing Modal's
    // document listener sees it, or the dialog closes together with the menu.
    const handleKey = (e: KeyboardEvent) => {
      if (isShortcutCapturing()) return;
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopImmediatePropagation();
        setOpen(false);
        focusTrigger();
        return;
      }
      const target = e.target as Node;
      if (
        !triggerRef.current?.contains(target) &&
        !dropdownRef.current?.contains(target)
      ) {
        return;
      }
      const items = menuItems();
      const current = items.findIndex((el) => el === document.activeElement);
      if (e.key === "ArrowDown") {
        e.preventDefault();
        focusItem(items, current + 1);
      } else if (e.key === "ArrowUp") {
        e.preventDefault();
        focusItem(items, current < 0 ? items.length - 1 : current - 1);
      } else if (e.key === "Home") {
        e.preventDefault();
        focusItem(items, 0);
      } else if (e.key === "End") {
        e.preventDefault();
        focusItem(items, items.length - 1);
      }
    };
    document.addEventListener("mousedown", handleClick);
    document.addEventListener("keydown", handleKey, true);
    window.addEventListener("scroll", updatePos, true);
    return () => {
      document.removeEventListener("mousedown", handleClick);
      document.removeEventListener("keydown", handleKey, true);
      window.removeEventListener("scroll", updatePos, true);
    };
  }, [open, updatePos, menuItems, focusItem, focusTrigger]);

  return (
    <div ref={triggerRef}>
      <div onClick={() => setOpen(!open)}>
        {isValidElement(trigger)
          ? cloneElement(trigger as React.ReactElement<{ "aria-haspopup"?: string; "aria-expanded"?: boolean }>, {
              "aria-haspopup": "menu",
              "aria-expanded": open,
            })
          : trigger}
      </div>
      {present &&
        createPortal(
          <div
            ref={dropdownRef}
            role="menu"
            style={{
              position: "fixed",
              top: pos.top,
              bottom: pos.bottom,
              left: pos.left,
              maxHeight: pos.maxHeight,
              zIndex: 9999,
            }}
            className={`origin-top-left bg-(--surface-1) border border-(--border-color) rounded-xl shadow-lg py-1.5 min-w-50 overflow-y-auto overscroll-contain ${closing ? popoverExitAnimation : popoverAnimation}`}
          >
            {/* Outside the click-to-close wrapper: clicking a status row is
                not a selection and must not dismiss the menu. */}
            {loading && (
              <div data-testid="dropdown-menu-loading">
                {loadingSkeleton ?? <MenuSkeletonRows />}
                <span className="sr-only">{loadingLabel ?? t("ui.select.loading")}</span>
              </div>
            )}
            {!loading && (
              <div onClick={() => setTimeout(() => setOpen(false), 0)}>
                {children}
              </div>
            )}
          </div>,
          document.body
        )}
    </div>
  );
});

// ── Menu Item ─────────────────────────────────────────────────────────────

export const MenuItem = memo(function MenuItem({
  icon,
  label,
  description,
  onClick,
  danger,
  selected,
  disabled,
  shortcut,
}: {
  icon?: React.ReactNode;
  label: string;
  description?: string;
  onClick: () => void;
  danger?: boolean;
  // With `selected`, the item becomes a menuitemradio: checked state is
  // exposed via aria-checked instead of a text checkmark appended to the label.
  selected?: boolean;
  // Native disabled: unreachable by pointer and keyboard, onClick never fires.
  disabled?: boolean;
  // Decorative right-aligned hint (e.g. "⌘R"); it binds no key itself.
  shortcut?: string;
}) {
  return (
    <button
      type="button"
      role={selected === undefined ? "menuitem" : "menuitemradio"}
      aria-checked={selected}
      disabled={disabled}
      onClick={onClick}
      className={`press w-full text-left px-3 py-2 text-sm flex items-center gap-3 transition-colors duration-150 ${
        danger
          ? "hover:bg-red-50 dark:hover:bg-red-900/20 text-red-600 dark:text-red-400"
          : "hover:bg-gray-50 dark:hover:bg-gray-700/50 text-gray-700 dark:text-gray-300"
      }${disabled ? " opacity-50 cursor-not-allowed" : ""}`}
    >
      {icon && (
        <span className={`shrink-0 w-5 h-5 flex items-center justify-center ${danger ? "text-red-500 dark:text-red-400" : "text-gray-400 dark:text-gray-500"}`}>
          {icon}
        </span>
      )}
      <div className="flex-1 min-w-0">
        <div className={danger ? "" : "text-gray-900 dark:text-gray-100"}>{label}</div>
        {description && (
          <div className="text-xs text-gray-400 dark:text-gray-500 mt-0.5">{description}</div>
        )}
      </div>
      {shortcut && (
        <span className="shrink-0 font-mono text-xs text-gray-400 dark:text-gray-500">
          {shortcut}
        </span>
      )}
    </button>
  );
});

// ── Modal Shell ───────────────────────────────────────────────────────────
// Width scale — every dialog must pick a token; ad-hoc `max-w-*` strings are
// banned so the chrome stays visually coherent across the app.
//   sm — confirmations, pickers, empty states
//   md — simple single forms (default)
//   lg — tabbed / medium content (settings, shortcuts, branch, tag)
//   xl — data-heavy views (logs, stash, conflict resolution)
export const MODAL_WIDTHS = {
  sm: "max-w-sm",
  md: "max-w-md",
  lg: "max-w-lg",
  xl: "max-w-2xl",
  "2xl": "max-w-4xl",
} as const;

export const Modal = memo(function Modal({
  open,
  onClose,
  title,
  subtitle,
  width = "md",
  compact = false,
  bodyClassName,
  children,
}: {
  open: boolean;
  onClose: () => void;
  title: string;
  subtitle?: string;
  width?: keyof typeof MODAL_WIDTHS;
  /** Smaller header chrome (used alongside width="sm" for confirmations). */
  compact?: boolean;
  bodyClassName?: string;
  children: React.ReactNode;
}) {
  const { t } = useTranslation();
  const contentRef = useRef<HTMLDivElement>(null);
  const titleId = useId();
  // Exit presence: keeps the portal mounted for one 160ms cycle after `open`
  // turns false so sheetOut/scrimOut have something to animate. Focus restore
  // stays bound to `open` (effect below), so the opener regains focus the
  // moment the dialog starts closing — no waiting for the exit to finish.
  const { present, closing } = usePresence(open, 160);

  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;

  useEffect(() => {
    // Bound to `present` (same-commit mount via usePresence's render-phase
    // sync): the rAF autofocus below then finds contentRef on its first run.
    // Focus restore runs in the same cleanup, so the opener still regains
    // focus the moment the dialog starts closing.
    if (!present) return;
    // Remember the opener so focus returns to it when the dialog closes.
    const opener = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    const handleKey = (e: KeyboardEvent) => {
      // While a shortcut is being recorded, no real action may fire: only
      // the recorder itself handles keys.
      if (isShortcutCapturing()) {
        e.preventDefault();
        e.stopImmediatePropagation();
        return;
      }
      // A nested layer (dropdown/select) that consumed Escape marks the event
      // as handled; closing here too would drop the user's in-progress input.
      if (e.key === "Escape" && !e.defaultPrevented) onCloseRef.current();
      // Focus trap: keep Tab within the modal
      if (e.key === "Tab" && contentRef.current) {
        const focusable = contentRef.current.querySelectorAll<HTMLElement>(
          'button, [href], input, select, textarea, [tabindex]:not([tabindex="-1"])'
        );
        if (focusable.length === 0) return;
        const first = focusable[0];
        const last = focusable[focusable.length - 1];
        if (e.shiftKey && document.activeElement === first) {
          e.preventDefault();
          last.focus();
        } else if (!e.shiftKey && document.activeElement === last) {
          e.preventDefault();
          first.focus();
        }
      }
    };
    document.addEventListener("keydown", handleKey);
    // Focus the first focusable element on open
    const raf = requestAnimationFrame(() => {
      if (contentRef.current) {
        const first = contentRef.current.querySelector<HTMLElement>(
          'button, [href], input, select, textarea, [tabindex]:not([tabindex="-1"])'
        );
        first?.focus();
      }
    });
    return () => {
      cancelAnimationFrame(raf);
      document.removeEventListener("keydown", handleKey);
      if (opener?.isConnected) opener.focus();
    };
  }, [present]);

  if (!present) return null;

  // Portal to body: host containers (e.g. project cards) apply hover
  // translate, which traps fixed descendants as a containing block.
  return createPortal(
    <div className="fixed inset-0 z-50 flex items-center justify-center p-3 sm:p-4" role="dialog" aria-modal="true" aria-labelledby={titleId}>
      <div className={`absolute inset-0 bg-black/50 dark:bg-black/60 backdrop-blur-sm ${closing ? scrimExitAnimation : scrimAnimation}`} onClick={onClose} />
      <div
        ref={contentRef}
        className={`relative flex max-h-[calc(100dvh-1.5rem)] w-full max-w-[calc(100vw-1.5rem)] flex-col overflow-hidden ${compact ? "rounded-xl" : "rounded-2xl"} bg-[var(--surface-1)] shadow-xl sm:max-h-[calc(100dvh-2rem)] sm:max-w-[calc(100vw-2rem)] ${closing ? dialogExitAnimation : dialogAnimation} ${MODAL_WIDTHS[width]}`}
      >
        {/* Header */}
        <div className={`flex items-start justify-between gap-3 border-b border-black/5 dark:border-white/5 ${compact ? "px-3 pb-2 pt-2.5" : "px-4 pb-3 pt-4 sm:px-6 sm:pt-5"}`}>
          <div className="min-w-0">
            <h2 id={titleId} className={`${compact ? "text-sm" : "text-lg"} font-semibold tracking-tight text-gray-900 dark:text-gray-100`}>{title}</h2>
            {subtitle && (
              <p className="truncate text-sm text-gray-500 dark:text-gray-400">{subtitle}</p>
            )}
          </div>
          <button
            onClick={onClose}
            aria-label={t("ui.closeDialog")}
            className={`${compact ? "p-1" : "p-1.5"} rounded-lg text-gray-400 hover:text-gray-600 dark:hover:text-gray-300 hover:bg-gray-100 dark:hover:bg-gray-700 transition-colors`}
          >
            <CloseIcon size={compact ? 14 : 16} />
          </button>
        </div>

        {/* Body — scrolls internally so the header stays pinned across all dialogs */}
        <div className={`min-h-0 flex-1 overflow-y-auto${bodyClassName ? ` ${bodyClassName}` : ""}`}>{children}</div>
      </div>
    </div>,
    document.body
  );
});

// ── Tabs (for use inside modals) ──────────────────────────────────────────

export function Tabs<T extends string>({
  tabs,
  active,
  onChange,
  group,
}: {
  tabs: { value: T; label: string }[];
  active: T;
  onChange: (v: T) => void;
  // Id namespace shared with the matching <TabPanel>; defaults to a generated id.
  group?: string;
}) {
  const autoGroup = useId();
  const groupId = group ?? autoGroup;
  // Panels render in the calling component. Emit aria-controls only once the
  // matching <TabPanel> exists so the reference always resolves to an element.
  const [linkedPanels, setLinkedPanels] = useState<ReadonlySet<string>>(() => new Set());
  const tabValues = tabs.map((t) => t.value).join("\u0000");
  useEffect(() => {
    const next = new Set<string>();
    for (const value of tabValues.split("\u0000")) {
      if (document.getElementById(`${groupId}-panel-${value}`)) next.add(value);
    }
    setLinkedPanels(next);
  }, [groupId, tabValues, active]);
  const handleKeyDown = useCallback(
    (e: React.KeyboardEvent) => {
      const idx = tabs.findIndex((t) => t.value === active);
      if (idx < 0) return;
      let next = idx;
      if (e.key === "ArrowRight") {
        next = (idx + 1) % tabs.length;
      } else if (e.key === "ArrowLeft") {
        next = (idx - 1 + tabs.length) % tabs.length;
      } else {
        return;
      }
      e.preventDefault();
      onChange(tabs[next].value);
    },
    [tabs, active, onChange]
  );

  return (
    <div role="tablist" className="relative flex gap-1 overflow-x-auto border-b border-gray-200 px-3 [-webkit-overflow-scrolling:touch] sm:px-6 dark:border-gray-700" onKeyDown={handleKeyDown}>
      {tabs.map((tab) => (
        <button
          key={tab.value}
          id={`${groupId}-tab-${tab.value}`}
          role="tab"
          aria-selected={active === tab.value}
          aria-controls={linkedPanels.has(tab.value) ? `${groupId}-panel-${tab.value}` : undefined}
          tabIndex={active === tab.value ? 0 : -1}
          onClick={() => onChange(tab.value)}
          // Selected label cross-fades + rises 2px (spring 200ms) so the tab
          // switch reads as a lift, not a color snap. Border color rides the
          // same timing via transition-[border-color,...] — transform/opacity
          // now survive the global theme rule thanks to the @layer base fix.
          className={`press shrink-0 whitespace-nowrap px-4 py-2 text-sm font-medium border-b-2 transition-[border-color,color,transform,opacity] duration-200 ${
            active === tab.value
              ? "border-blue-500 text-blue-600 dark:text-blue-400 opacity-100"
              : "border-transparent text-gray-500 hover:text-gray-700 dark:hover:text-gray-300 opacity-80 hover:opacity-100 hover:-translate-y-px"
          }`}
        >
          {tab.label}
        </button>
      ))}
    </div>
  );
}

// ── Tab Panel (pairs with <Tabs group=...>) ───────────────────────────────
// Wrap the panel the calling component renders next to <Tabs>; the ids match
// the tab's aria-controls/aria-labelledby wiring.

export function TabPanel<T extends string>({
  group,
  value,
  children,
}: {
  group: string;
  value: T;
  children: React.ReactNode;
}) {
  return (
    <div
      role="tabpanel"
      id={`${group}-panel-${value}`}
      aria-labelledby={`${group}-tab-${value}`}
      tabIndex={0}
    >
      {children}
    </div>
  );
}

// ── Status Badge (unified across all view modes) ──────────────────────────

const STATUS_CONFIG = {
  modified: {
    pill: "bg-yellow-100 dark:bg-yellow-900/30 text-yellow-800 dark:text-yellow-300",
    text: "text-yellow-600 dark:text-yellow-400",
    dot: "bg-yellow-500",
    symbol: "M",
  },
  staged: {
    pill: "bg-green-100 dark:bg-green-900/30 text-green-800 dark:text-green-300",
    text: "text-green-600 dark:text-green-400",
    dot: "bg-green-500",
    symbol: "S",
  },
  untracked: {
    pill: "bg-gray-100 dark:bg-gray-700 text-gray-700 dark:text-gray-300",
    text: "text-gray-600 dark:text-gray-400",
    dot: "bg-gray-400",
    symbol: "U",
  },
  ahead: {
    pill: "bg-blue-100 dark:bg-blue-900/30 text-blue-800 dark:text-blue-300",
    text: "text-blue-600 dark:text-blue-400",
    dot: "bg-blue-500",
    symbol: "",
  },
  behind: {
    pill: "bg-purple-100 dark:bg-purple-900/30 text-purple-800 dark:text-purple-300",
    text: "text-purple-600 dark:text-purple-400",
    dot: "bg-purple-500",
    symbol: "",
  },
  stash: {
    pill: "bg-amber-100 dark:bg-amber-900/30 text-amber-800 dark:text-amber-300",
    text: "text-amber-600 dark:text-amber-400",
    dot: "bg-amber-500",
    symbol: "S",
  },
};

export const StatusBadge = memo(function StatusBadge({
  type,
  count,
  variant = "pill",
}: {
  type: "modified" | "staged" | "untracked" | "ahead" | "behind" | "stash";
  count: number;
  variant?: "pill" | "text" | "dot" | "compact";
}) {
  const { t } = useTranslation();
  if (count === 0) return null;

  const c = STATUS_CONFIG[type];
  const symbol = type === "ahead" ? `↑${count}` : type === "behind" ? `↓${count}` : c.symbol;
  const badgeLabel = t("status.badgeLabel", { count, type });

  if (variant === "dot") {
    return (
      <span
        className={`w-2 h-2 rounded-full ${c.dot}`}
        title={badgeLabel}
        aria-label={badgeLabel}
      />
    );
  }

  if (variant === "compact") {
    return (
      <span
        className={`select-none text-xs font-semibold tracking-wide tabular-nums px-1.5 py-0.5 rounded ${c.pill}`}
        title={badgeLabel}
        aria-label={badgeLabel}
      >
        {type === "ahead" ? `↑${count}` : type === "behind" ? `↓${count}` : `${count}${c.symbol}`}
      </span>
    );
  }

  if (variant === "text") {
    return (
      <span className={`select-none text-sm font-medium ${c.text}`} aria-label={badgeLabel}>
        {type === "ahead" || type === "behind" ? symbol : count}
      </span>
    );
  }

  // pill (default)
  return (
    <span
      className={`select-none inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-xs font-medium tracking-wide tabular-nums ${c.pill}`}
      aria-label={badgeLabel}
    >
      {type === "ahead" || type === "behind"
        ? symbol
        : type === "stash"
          ? t("status.stashBadge", { count })
          : type === "modified"
            ? t("status.modifiedBadge", { count })
            : type === "staged"
              ? t("status.stagedBadge", { count })
              : t("status.untrackedBadge", { count })}
    </span>
  );
});

// ── Keyboard Hint Badge ───────────────────────────────────────────────────

export function KbdBadge({
  label,
  size = "md",
  title,
}: {
  label: string;
  size?: "md" | "sm";
  title?: string;
}) {
  return (
    <kbd
      title={title}
      className={`inline-flex items-center justify-center font-medium bg-gray-100 dark:bg-gray-700 text-gray-700 dark:text-gray-300 border border-gray-300 dark:border-gray-600 rounded-md shadow-sm ${
        size === "sm" ? "min-w-[18px] h-4 px-1 text-[9px]" : "min-w-[24px] h-6 px-1.5 text-xs"
      }`}
    >
      {label}
    </kbd>
  );
}

// ── Group Dot (unified size across all components) ────────────────────────

export const GroupDot = memo(function GroupDot({
  color,
  name,
  size = "sm",
}: {
  color: string | null;
  name: string;
  size?: "xs" | "sm" | "md";
}) {
  const sizeClass = {
    xs: "w-1.5 h-1.5",
    sm: "w-2 h-2",
    md: "w-2.5 h-2.5",
  }[size];

  return (
    <span
      className={`${sizeClass} rounded-full shrink-0`}
      style={{ backgroundColor: color || "#6B7280" }}
      title={name}
    />
  );
});

// ── Primary Button ────────────────────────────────────────────────────────

export const PrimaryButton = memo(function PrimaryButton({
  children,
  onClick,
  disabled,
  variant = "primary",
}: {
  children: React.ReactNode;
  onClick?: () => void;
  disabled?: boolean;
  variant?: "primary" | "secondary" | "danger";
}) {
  const variants = {
    primary:
      "bg-[var(--accent)] hover:bg-[var(--accent-hover)] text-white shadow-sm shadow-blue-600/20",
    secondary:
      "bg-[var(--surface-2)] text-gray-700 dark:text-gray-300 border border-[var(--border-color)] hover:bg-gray-200 dark:hover:bg-gray-600",
    danger:
      "bg-red-600 hover:bg-red-700 text-white shadow-sm shadow-red-600/20",
  };

  return (
    <button
      onClick={onClick}
      disabled={disabled}
      className={`press h-8 px-3 rounded-lg text-sm font-medium transition-colors flex items-center gap-1.5 disabled:bg-gray-400 disabled:shadow-none ${variants[variant]}`}
    >
      {children}
    </button>
  );
});

/**
 * A macOS-styled push button for panels that adopted the `mac-*` control layer
 * (see src/styles/macos.css). Same visual contract as the panel-local buttons
 * in GitOpsPanel: no press motion, only a surface-colour step.
 *
 * `destructiveFill` is the red filled button — the one place a destructive
 * action is allowed to be loud, inside a confirmation where the user has
 * already read what it does.
 */
export const Button = memo(function Button({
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
  children?: React.ReactNode;
  onClick?: () => void;
  disabled?: boolean;
  title?: string;
  className?: string;
  size?: "sm" | "md";
  variant?: "default" | "accent" | "destructiveFill";
  destructive?: boolean;
  active?: boolean;
  icon?: React.ReactNode;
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
        variant === "destructiveFill" ? "mac-btn--danger" : "",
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

// ── Icon Button ───────────────────────────────────────────────────────────

export const IconButton = memo(function IconButton({
  children,
  onClick,
  disabled,
  title,
  hoverColor = "gray",
}: {
  children: React.ReactNode;
  onClick?: () => void;
  disabled?: boolean;
  title?: string;
  hoverColor?: "gray" | "red" | "blue" | "purple";
}) {
  const hover = {
    gray: "hover:text-gray-600 dark:hover:text-gray-300 hover:bg-[var(--surface-2)]",
    red: "hover:text-red-500 hover:bg-red-50 dark:hover:bg-red-900/20",
    blue: "hover:text-blue-500 hover:bg-blue-50 dark:hover:bg-blue-900/20",
    purple: "hover:text-purple-500 hover:bg-purple-50 dark:hover:bg-purple-900/20",
  };

  return (
    <button
      onClick={onClick}
      disabled={disabled}
      title={title}
      aria-label={title}
      className={`press p-1.5 rounded-lg text-gray-500 dark:text-gray-400 transition-colors disabled:opacity-50 ${hover[hoverColor]}`}
    >
      {children}
    </button>
  );
});
