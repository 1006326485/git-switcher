import { useTranslation } from "react-i18next";
import { ContextMenu } from "./ContextMenu";
import { Button } from "./primitives";
import { WarningIcon } from "./icons";

/**
 * Confirm a destructive, single-entry operation in a popover anchored to the
 * row that owns it, instead of a modal.
 *
 * Why a popover: dropping one stash entry is a two-second decision about one
 * row. A modal dims the panel, steals focus and forces a dismissal before the
 * user can look at the thing they were reading (the rest of the stash list, the
 * file list they were comparing against). Anchoring the question to the row
 * keeps that context on screen and makes "which entry am I dropping" impossible
 * to lose.
 *
 * What it shows, and what it deliberately does not:
 *   - the entry's identity (`stash@{0}`) and its message, because two stashes on
 *     the same branch are otherwise indistinguishable;
 *   - one line of consequence, and one line of recovery advice — that is the
 *     whole of the risk model. No operation policy dump, no target path, no
 *     risk taxonomy: the `OperationPreview` vocabulary belongs to flows that can
 *     touch history across several refs, not to "delete this row".
 *
 * Everything is laid out so the destructive button is the last, right-aligned
 * thing in the panel and the safe way out (Cancel / Esc / click outside) is
 * always available.
 */
export interface ConfirmPopoverItem {
  /** Short monospace identity, e.g. `stash@{2}`. */
  headline: string;
  /** Human summary of what is about to disappear. */
  detail?: string;
  /** One-line consequence. */
  consequence: string;
  /** How to get it back, or that it is gone for good. */
  recovery?: string;
}

export interface ConfirmPopoverProps {
  open: boolean;
  /** Where to anchor; typically the pressed button's viewport rect. */
  anchor: { x: number; y: number };
  title: string;
  item: ConfirmPopoverItem;
  confirmLabel: string;
  onConfirm: () => void;
  onCancel: () => void;
  pending?: boolean;
}

export function ConfirmPopover({
  open,
  anchor,
  title,
  item,
  confirmLabel,
  onConfirm,
  onCancel,
  pending = false,
}: ConfirmPopoverProps) {
  const { t } = useTranslation();
  return (
    <ContextMenu
      open={open}
      anchor={anchor}
      onClose={onCancel}
      role="dialog"
      ariaLabel={title}
      align="end"
      gap={8}
      minWidth={248}
      panelClassName="max-w-[280px]"
      restoreFocus
    >
      <div className="min-w-0">
        <h3 className="flex items-center gap-1.5 text-[12px] font-semibold text-[var(--mac-text-primary)]">
          <WarningIcon size={12} className="shrink-0 text-[#d70015] dark:text-[#ff453a]" />
          <span className="truncate">{title}</span>
        </h3>

        {/* Identity first: the reader's question is "which one", not "what
            happens". A quiet inset well so it never looks editable. */}
        <div className="mt-2 rounded-[5px] bg-[var(--mac-control-bg)] shadow-[inset_0_0_0_1px_var(--mac-separator)] px-2 py-1.5 min-w-0">
          <p className="font-mono text-[11.5px] leading-[15px] font-semibold text-[var(--mac-text-primary)] truncate">
            {item.headline}
          </p>
          {item.detail && (
            <p
              className="mt-0.5 font-mono text-[11px] leading-[15px] text-[var(--mac-text-secondary)] truncate"
              title={item.detail}
            >
              {item.detail}
            </p>
          )}
        </div>

        <p className="mt-2 text-[11.5px] leading-[16px] text-[var(--mac-text-primary)]">
          {item.consequence}
        </p>
        {item.recovery && (
          <p className="mt-1 text-[11px] leading-[15px] text-[var(--mac-text-tertiary)]">
            {item.recovery}
          </p>
        )}

        <div className="mt-2.5 flex items-center justify-end gap-1.5">
          <Button size="sm" onClick={onCancel} disabled={pending}>
            {t("common.cancel")}
          </Button>
          <Button
            size="sm"
            variant="destructiveFill"
            onClick={onConfirm}
            disabled={pending}
            aria-busy={pending || undefined}
          >
            {pending ? t("common.loading") : confirmLabel}
          </Button>
        </div>
      </div>
    </ContextMenu>
  );
}
