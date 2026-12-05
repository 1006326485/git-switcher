import { useEffect, useRef } from "react";
import { createPortal } from "react-dom";
import { useTranslation } from "react-i18next";
import { usePresence } from "./primitives";

interface SheetProps {
  open: boolean;
  onClose: () => void;
  title: string;
  subtitle?: string;
  /** Width class for the panel; the page behind stays visible. */
  widthClassName?: string;
  children: React.ReactNode;
}

/**
 * A trailing-edge drawer — the macOS "sheet" shape rather than a centred
 * dialog. Surfaces that stay open while the user works (task workspaces) need
 * the window behind them to remain visible and reachable; a modal scrim would
 * claim the whole screen for something the user is only glancing at.
 *
 * Portalled to body for the same reason as Modal: host containers apply
 * transforms, which would otherwise become the containing block for a fixed
 * child. Escape closes, focus moves in on open and returns to the opener on
 * close, but Tab is deliberately NOT trapped — dismissing is a deliberate act
 * (Escape, the close button, or a press outside the panel).
 */
export function Sheet({ open, onClose, title, subtitle, widthClassName, children }: SheetProps) {
  const { t } = useTranslation();
  const { present, closing } = usePresence(open, 180);
  const panelRef = useRef<HTMLDivElement>(null);
  const openerRef = useRef<HTMLElement | null>(null);

  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;

  useEffect(() => {
    if (!present) return;
    openerRef.current = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    const handleKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      // A nested layer (dropdown, popover) that consumed Escape already knows
      // better; closing here too would throw away the user's open menu.
      if (e.defaultPrevented) return;
      e.preventDefault();
      onCloseRef.current();
    };
    document.addEventListener("keydown", handleKey);
    // Autofocus lands on the panel itself, not its first control: focusing a
    // Commit button on open would make a stray Space press destructive.
    const raf = requestAnimationFrame(() => panelRef.current?.focus());
    return () => {
      cancelAnimationFrame(raf);
      document.removeEventListener("keydown", handleKey);
      if (openerRef.current?.isConnected) openerRef.current.focus();
    };
  }, [present]);

  if (!present) return null;

  return createPortal(
    <div className="fixed inset-0 z-50">
      {/* No scrim: the page behind stays legible and clickable-looking; a press
          outside is what dismisses the sheet. */}
      <div className="absolute inset-0" onClick={onClose} aria-hidden="true" />
      <div
        ref={panelRef}
        role="dialog"
        aria-label={title}
        aria-modal="false"
        tabIndex={-1}
        data-testid="taskws-sheet"
        className={`mac-sheet absolute inset-y-0 right-0 flex w-full flex-col outline-none ${widthClassName ?? "max-w-[440px]"}${closing ? " mac-sheet--closing" : ""}`}
      >
        <div className="flex items-start gap-2 border-b border-[var(--mac-separator)] px-4 pb-2.5 pt-3.5">
          <div className="min-w-0 flex-1">
            <h2 className="truncate text-[13.5px] font-semibold tracking-[-0.01em] text-[var(--mac-text-primary)]">
              {title}
            </h2>
            {subtitle && (
              <p className="truncate text-[11.5px] text-[var(--mac-text-secondary)]">{subtitle}</p>
            )}
          </div>
          <button
            type="button"
            onClick={onClose}
            aria-label={t("ui.closeDialog")}
            className="mac-btn !h-6 !w-6 shrink-0 !px-0 text-[var(--mac-text-secondary)]"
          >
            <svg aria-hidden="true" width="11" height="11" viewBox="0 0 16 16" fill="currentColor">
              <path d="M3.72 3.72a.75.75 0 0 1 1.06 0L8 6.94l3.22-3.22a.75.75 0 1 1 1.06 1.06L9.06 8l3.22 3.22a.75.75 0 1 1-1.06 1.06L8 9.06l-3.22 3.22a.75.75 0 0 1-1.06-1.06L6.94 8 3.72 4.78a.75.75 0 0 1 0-1.06Z" />
            </svg>
          </button>
        </div>
        <div className="min-h-0 flex-1 overflow-y-auto overscroll-contain">{children}</div>
      </div>
    </div>,
    document.body
  );
}
