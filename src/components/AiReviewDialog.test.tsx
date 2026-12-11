import { act, fireEvent, render, screen } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { AiReviewDialog } from "./AiReviewDialog";
import * as api from "../lib/tauri";
import type { BranchInfo, ReviewResult } from "../lib/types";

vi.mock("../lib/tauri", () => ({
  aiReviewStreaming: vi.fn(),
  listReviews: vi.fn(),
  deleteReview: vi.fn(),
}));

vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async () => () => {}),
}));

const branches: BranchInfo[] = [
  { name: "main", is_current: false, is_remote: false, is_merged: false, is_tag: false },
  { name: "feature", is_current: true, is_remote: false, is_merged: false, is_tag: false },
];

const review: ReviewResult = {
  id: "review-1",
  base_branch: "main",
  head_branch: "feature",
  summary: "## Summary\nThe change is small.",
  findings: [],
  stats: { files_changed: 2, total_additions: 10, total_deletions: 3 },
  model: "gpt-4o-mini",
  created_at: "2026-01-01T00:00:00Z",
};

/** Let effects/promises settle outside React's act queue. */
function tick(ms = 0) {
  return new Promise<void>((resolve) => setTimeout(resolve, ms));
}

function renderDialog() {
  return render(
    <AiReviewDialog
      open
      onClose={() => {}}
      projectPath="/tmp/repo"
      projectName="repo"
      branches={branches}
      currentBranch="feature"
      onSuccess={() => {}}
      onError={() => {}}
    />
  );
}

describe("AiReviewDialog", () => {
  beforeEach(() => {
    vi.mocked(api.listReviews).mockResolvedValue([]);
    vi.mocked(api.aiReviewStreaming).mockReset();
  });

  it("shows the completed review instead of leaving the analyzing screen up", async () => {
    vi.mocked(api.aiReviewStreaming).mockResolvedValue(review);

    renderDialog();
    // Let the open-logic effects commit first, so the click handler closes over
    // the state values that a real click would see.
    await act(tick);
    fireEvent.click(screen.getByRole("button", { name: "Review" }));
    // Resolve outside act so React queues the success setState the way a real
    // promise resolution does; a first sample proves the analyze screen really
    // was up, so the assertion below cannot pass on the pre-click render.
    expect(screen.getByText("Analyzing code with AI…")).toBeInTheDocument();
    await act(async () => {
      await tick(200);
    });

    // The progress screen must give way to the Markdown the user asked for.
    expect(screen.queryByText("Analyzing code with AI…")).not.toBeInTheDocument();
    expect(screen.getByText(/The change is small\./)).toBeInTheDocument();
    // And the action must be available again — "Reviewing…" means still in flight.
    expect(screen.getByRole("button", { name: /Review$/ })).toBeEnabled();
  });

  it("treats a declined delete confirmation as a no-op", async () => {
    vi.mocked(api.listReviews).mockResolvedValue([review]);
    vi.mocked(api.deleteReview).mockRejectedValue(new Error("operation cancelled"));

    renderDialog();
    await act(tick);
    // Switch to the history tab, where stored reviews are listed.
    fireEvent.click(screen.getByRole("tab", { name: "History" }));
    await act(async () => {
      await tick(50);
    });

    const deleteButtons = screen.getAllByTitle("Delete review");
    await act(async () => {
      fireEvent.click(deleteButtons[0]);
      await tick(0);
    });

    // The row must survive a declined dialog and no error toast may fire.
    expect(screen.getAllByTitle("Delete review")).toHaveLength(1);
    expect(api.deleteReview).toHaveBeenCalledWith("review-1");
  });

  it("explains a blank review instead of showing an empty area", async () => {
    // Rows saved before empty responses were rejected carry summary: "".
    vi.mocked(api.aiReviewStreaming).mockResolvedValue({ ...review, summary: "  \n " });

    renderDialog();
    await act(tick);
    fireEvent.click(screen.getByRole("button", { name: "Review" }));
    await act(async () => {
      await tick(200);
    });

    expect(screen.queryByText("Analyzing code with AI…")).not.toBeInTheDocument();
    expect(screen.getByText(/the model returned nothing/i)).toBeInTheDocument();
  });
});
