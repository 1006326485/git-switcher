import { useCallback, useState } from "react";
import { useTranslation } from "react-i18next";

const HINT_KEY = "git-switcher.taskws.hintDismissed";

function readDismissed(): boolean {
  try {
    return localStorage.getItem(HINT_KEY) === "1";
  } catch {
    return true; // No storage: do not nag on every open.
  }
}

/**
 * The explanation a first-time user needs, where they need it.
 *
 * Task workspaces answer a question the rest of the app never asks — "how do
 * these five repositories get set up for one ticket" — so an empty list with a
 * "New task" button explains nothing. This block states the purpose in three
 * sentences, names the one guarantee (branches and worktrees only) and then
 * gets out of the way: dismissing it is remembered, because a hint that returns
 * every time is a bug, not a feature.
 */
export function IntroHint({ onDismiss }: { onDismiss?: () => void }) {
  const { t } = useTranslation();
  const [dismissed, setDismissed] = useState(readDismissed);
  const [expanded, setExpanded] = useState(false);

  const dismiss = useCallback(() => {
    try {
      localStorage.setItem(HINT_KEY, "1");
    } catch {
      /* private mode: the hint just comes back next launch */
    }
    setDismissed(true);
    onDismiss?.();
  }, [onDismiss]);

  if (dismissed) return null;

  return (
    <section
      data-testid="taskws-intro"
      className="mx-1.5 mt-1 mb-2 rounded-[8px] bg-[var(--mac-control-bg)] px-2.5 py-2"
    >
      <div className="flex items-baseline gap-1.5">
        <h3 className="text-[11.5px] font-semibold text-[var(--mac-text-primary)]">
          {t("taskws.purposeTitle")}
        </h3>
        <button
          type="button"
          onClick={dismiss}
          className="ml-auto shrink-0 text-[10.5px] font-medium text-[var(--mac-tint)] hover:underline"
        >
          {t("taskws.dismissHint")}
        </button>
      </div>

      <p className="mt-1 text-[11.5px] leading-[1.45] text-[var(--mac-text-secondary)]">
        {t("taskws.purposeIntro")}
      </p>

      {expanded && (
        <p className="mt-1 text-[11.5px] leading-[1.45] text-[var(--mac-text-secondary)]">
          {t("taskws.emptyExample")}
        </p>
      )}

      <div className="mt-1.5 flex items-center gap-2">
        <p className="min-w-0 flex-1 text-[10.5px] leading-[1.4] text-[var(--mac-text-tertiary)]">
          {t("taskws.purposeThree")}
        </p>
        <button
          type="button"
          onClick={() => setExpanded((value) => !value)}
          aria-expanded={expanded}
          className="shrink-0 text-[10.5px] font-medium text-[var(--mac-tint)] hover:underline"
        >
          {t("taskws.learnMore")}
        </button>
      </div>
    </section>
  );
}
