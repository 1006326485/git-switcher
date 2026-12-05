import { act, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { GitOpsPanel } from "./GitOpsPanel";
import { fireAnimationEnd } from "../test/setup";

// The body is the unit under test; its contents fetch from Tauri, so the
// section renderer is stubbed out and the wrapper's grid rows are inspected.
vi.mock("../lib/tauri", () => ({
  onProjectsChanged: vi.fn(() => Promise.resolve(() => {})),
  gitGetFiles: vi.fn().mockResolvedValue([]),
  gitStashList: vi.fn().mockResolvedValue([]),
  gitGetStagedDiff: vi.fn().mockResolvedValue(""),
}));

/** The grid track the body animates: `0fr` while folded, a fold/expand keyframe otherwise. */
function bodyTrack() {
  const body = screen.queryByTestId("gitops-body-grid");
  return body?.parentElement?.parentElement;
}

function bodyTrackClass() {
  return bodyTrack()?.className ?? null;
}

/** Lets the panel's own effects run before the assertions read the DOM. */
async function settle() {
  await act(async () => {});
}

const path = "/repos/a";
// Never settles, so the panel's open-effect stops at the refresh it started
// instead of walking into Tauri calls this test does not stand up.
const noop = () => new Promise<void>(() => undefined);
/** Rendering the panel open requires the callbacks its effects drive. */
const openProps = {
  path,
  open: true,
  onRefresh: noop,
  onToggle: () => undefined,
  onSuccess: vi.fn(),
  onError: vi.fn(),
  onInfo: vi.fn(),
  showTrigger: false,
};

afterEach(() => {
  vi.useRealTimers();
});

describe("GitOpsPanel staged body", () => {
  it("waits folded at 0fr while the card takes its row", () => {
    // Phase one of the card expand: the grid wants the body mounted but shut,
    // so the browser snapshots the reflow with the panel folded.
    render(<GitOpsPanel {...openProps} bodyOpen={false} />);
    expect(screen.getByTestId("gitops-body-grid")).toBeTruthy();
    expect(bodyTrackClass()).toContain("grid-rows-[0fr]");
    expect(bodyTrackClass()).not.toContain("cardExpandIn");
  });

  it("unfolds once the grid says the reflow has landed", async () => {
    const { rerender } = render(<GitOpsPanel {...openProps} bodyOpen={false} />);
    rerender(<GitOpsPanel {...openProps} bodyOpen />);
    await settle();
    expect(bodyTrackClass()).toContain("cardExpandIn");
    expect(bodyTrackClass()).not.toContain("grid-rows-[0fr]");
  });

  it("keeps the staged body mounted no matter how long the wait is", async () => {
    // Regression: the body used to be unmounted by a presence timer while the
    // card was still taking its row, leaving an empty Git Operations area.
    vi.useFakeTimers();
    render(<GitOpsPanel {...openProps} bodyOpen={false} />);
    await act(async () => {
      vi.advanceTimersByTime(5000);
    });
    expect(screen.getByTestId("gitops-body-grid")).toBeTruthy();
    expect(bodyTrackClass()).toContain("grid-rows-[0fr]");
  });

  it("folds shut before reporting, so the grid can shrink the card after it", async () => {
    const onBodyFolded = vi.fn();
    const { rerender } = render(<GitOpsPanel {...openProps} bodyOpen onBodyFolded={onBodyFolded} />);
    rerender(<GitOpsPanel {...openProps} bodyOpen={false} open={false} onBodyFolded={onBodyFolded} />);
    expect(onBodyFolded).not.toHaveBeenCalled();
    expect(bodyTrackClass()).toContain("cardExpandOut");
    // The body must still be there to fold — an early unmount would cut it off.
    expect(screen.getByTestId("gitops-body-grid")).toBeTruthy();
    await act(async () => {});
  });

  it("starts the fold on its own when the card is still expanded", async () => {
    // The grid folds the body first and only shrinks the card afterwards, so
    // `open` stays true for the whole fold. Deriving the fold from `open`
    // instead of from the withdrawn `bodyOpen` made the body snap shut with no
    // animation at all — the card shrank around an already-empty panel.
    const onBodyFolded = vi.fn();
    const { rerender } = render(<GitOpsPanel {...openProps} bodyOpen onBodyFolded={onBodyFolded} />);
    rerender(<GitOpsPanel {...openProps} bodyOpen={false} onBodyFolded={onBodyFolded} />);
    expect(bodyTrackClass()).toContain("cardExpandOut");
    expect(onBodyFolded).not.toHaveBeenCalled();
    // Still mounted while it folds, and still reported as open by the trigger.
    expect(screen.getByTestId("gitops-body-grid")).toBeTruthy();
  });

  it("reports the fold from the animation, not only from a timer", async () => {
    // Real timers on purpose: with fake ones `fireEvent` is wrapped in act(),
    // which flushes the fallback timer first and masks the event path.
    const onBodyFolded = vi.fn();
    const { rerender } = render(<GitOpsPanel {...openProps} bodyOpen onBodyFolded={onBodyFolded} />);
    rerender(<GitOpsPanel {...openProps} bodyOpen={false} open={false} onBodyFolded={onBodyFolded} />);
    fireAnimationEnd(bodyTrack()!, "cardExpandOut");
    expect(onBodyFolded).toHaveBeenCalledTimes(1);
  });

  it("reports exactly once when the timer and the animation both land", async () => {
    vi.useFakeTimers();
    const onBodyFolded = vi.fn();
    const { rerender } = render(<GitOpsPanel {...openProps} bodyOpen onBodyFolded={onBodyFolded} />);
    rerender(<GitOpsPanel {...openProps} bodyOpen={false} open={false} onBodyFolded={onBodyFolded} />);
    fireAnimationEnd(bodyTrack()!, "cardExpandOut");
    await act(async () => {
      vi.advanceTimersByTime(1000);
    });
    expect(onBodyFolded).toHaveBeenCalledTimes(1);
  });

  it("ignores an animation end bubbling up from the panel content", async () => {
    vi.useFakeTimers();
    const onBodyFolded = vi.fn();
    const { rerender } = render(<GitOpsPanel {...openProps} bodyOpen onBodyFolded={onBodyFolded} />);
    rerender(<GitOpsPanel {...openProps} bodyOpen={false} open={false} onBodyFolded={onBodyFolded} />);
    // An inner section finishing its own entrance must not shrink the card.
    fireAnimationEnd(screen.getByTestId("gitops-body-grid"), "cardExpandIn");
    // Neither must the unfold itself: only the fold ends the wait.
    fireAnimationEnd(bodyTrack()!, "cardExpandIn");
    expect(onBodyFolded).not.toHaveBeenCalled();
  });

  it("says open on the trigger while the body is still folded", () => {
    render(<GitOpsPanel {...openProps} showTrigger bodyOpen={false} />);
    expect(screen.getByLabelText("Toggle git operations").getAttribute("aria-expanded")).toBe("true");
  });
});

describe("GitOpsPanel unstaged body", () => {
  it("unfolds immediately when the parent does not stage the open", () => {
    // List/compact/table views keep the plain contract: open means unfold.
    render(<GitOpsPanel {...openProps} />);
    expect(bodyTrackClass()).toContain("cardExpandIn");
    expect(bodyTrackClass()).not.toContain("grid-rows-[0fr]");
  });

  it("honours the instant enter mode", () => {
    render(<GitOpsPanel {...openProps} expandEnter="instant" />);
    expect(bodyTrackClass()).toContain("cardExpandIn");
  });
});
