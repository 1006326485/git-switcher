import { act, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { ProjectDetail } from "../lib/types";
import { ProjectGrid } from "./ProjectGrid";
import { ProjectProvider, type ProjectActions } from "../context/ProjectContext";

// The grid's card-view layout is the unit under test; the card is stubbed so
// its Tauri-dependent internals don't need mocking here. ProjectGrid wraps
// every card in a grid item (the thing that carries the takeover span and the
// CSS order), so the wrapper is what these tests inspect.
vi.mock("./ProjectCard", () => ({
  ProjectCard: ({
    detail,
    gitOpsOpen,
    gitOpsClosing,
    gitOpsBodyOpen,
    onGitOpsBodyFolded,
    onToggleGitOps,
  }: {
    detail: ProjectDetail;
    gitOpsOpen?: boolean;
    gitOpsClosing?: boolean;
    gitOpsBodyOpen?: boolean;
    onGitOpsBodyFolded?: () => void;
    onToggleGitOps?: () => void;
  }) => (
    <div
      data-testid={`card-${detail.project.id}`}
      data-open={gitOpsOpen ? "1" : "0"}
      data-closing={gitOpsClosing ? "1" : "0"}
      // Staging lives in three values: "" = the grid is not staging (body
      // follows `open`), "0" = mounted but held folded, "1" = may unfold.
      data-body={gitOpsBodyOpen === undefined ? "" : gitOpsBodyOpen ? "1" : "0"}
    >
      <button aria-label={`toggle-${detail.project.id}`} onClick={onToggleGitOps} />
      <button
        aria-label={`folded-${detail.project.id}`}
        onClick={() => onGitOpsBodyFolded?.()}
      />
    </div>
  ),
}));

vi.mock("../lib/tauri", () => ({
  gitGetFiles: vi.fn().mockResolvedValue([]),
  gitStashList: vi.fn().mockResolvedValue([]),
  gitGetStagedDiff: vi.fn().mockResolvedValue(""),
}));

const group = {
  id: "default",
  name: "Default",
  color: null,
  sort_order: 0,
  created_at: "2026-01-01T00:00:00Z",
};

function makeProject(id: string): ProjectDetail {
  return {
    project: {
      id,
      name: id,
      path: `/repos/${id}`,
      alias: null,
      sort_order: 0,
      group_id: group.id,
      last_active_at: null,
      last_commit_hash: null,
      created_at: "2026-01-01T00:00:00Z",
      updated_at: "2026-01-01T00:00:00Z",
    },
    current_branch: "main",
    branches: [],
    status: { modified: 0, staged: 0, untracked: 0, ahead: 0, behind: 0 },
    group,
    stash_count: 0,
  };
}

const projects = [makeProject("a"), makeProject("b"), makeProject("c"), makeProject("d")];

const actions = {
  onSwitchBranch: vi.fn(),
  onRefresh: vi.fn(async () => projects[0]),
  onRemove: vi.fn(),
  onSuccess: vi.fn(),
  onError: vi.fn(),
  onInfo: vi.fn(),
} as unknown as ProjectActions;

/** Sets the viewport the grid reads to pick its column count. */
function setViewportWidth(width: number) {
  Object.defineProperty(window, "innerWidth", { value: width, configurable: true, writable: true });
}

function renderGrid() {
  return render(
    <ProjectProvider value={actions}>
      <ProjectGrid projects={projects} loading={false} viewMode="card" isFiltered={false} />
    </ProjectProvider>
  );
}

/** The grid item wrapping a card: it owns `col-span-full` and `order`. */
function slot(id: string) {
  return screen.getByTestId(`card-${id}`).parentElement as HTMLElement;
}

/** CSS orders of the given ids, in the order they were listed. */
function sortOrder(ids: string[]) {
  return ids.map((id) => orderOf(id));
}

/**
 * Grid order in effect for a card: its CSS `order` when the layout moved it,
 * otherwise its DOM index (ProjectGrid only writes `order` when it differs).
 */
function orderOf(id: string) {
  const el = slot(id);
  const domIndex = Array.from(el.parentElement!.children).indexOf(el);
  return el.style.order === "" ? domIndex : Number(el.style.order);
}

function expand(id: string) {
  fireEvent.click(screen.getByLabelText(`toggle-${id}`));
}

/**
 * Expanding and collapsing both go through a view transition when the browser
 * has one, so the layout expectations below assume the smooth path. jsdom has
 * no startViewTransition; this stub runs the update synchronously and counts
 * calls. The fallback path is exercised by tests that delete it again.
 */
function installViewTransition() {
  const pending: Array<() => void> = [];
  const startViewTransition = vi.fn((update: () => void) => {
    update();
    return {
      finished: new Promise<void>((resolve) => {
        pending.push(resolve);
      }),
    };
  });
  Object.defineProperty(document, "startViewTransition", {
    configurable: true,
    value: startViewTransition,
  });
  /**
   * Lands the transitions started so far, oldest first. The grid chains phase
   * two of an expand onto `finished`, so an expand is only complete once its
   * transition has ended — every assertion about the unfolded state follows
   * this call.
   */
  const land = async () => {
    while (pending.length) {
      const resolve = pending.shift()!;
      await act(async () => {
        resolve();
      });
    }
  };
  return Object.assign(startViewTransition, { land });
}

afterEach(() => {
  vi.useRealTimers();
  setViewportWidth(1024);
  Reflect.deleteProperty(document, "startViewTransition");
  Reflect.deleteProperty(Element.prototype, "animate");
  // Reduced-motion tests install their own matchMedia and delete it again.
  Reflect.deleteProperty(window, "matchMedia");
});

describe("ProjectGrid card view layout", () => {
  it("keeps grid rows unstretched so an expanding card does not resize its neighbours", () => {
    // Regression: the expanded GitOps content used to render inline inside a
    // card. With the default `align-items: stretch`, CSS Grid grew every card
    // in the same row to the tallest one. `items-start` pins each card to its
    // own content height.
    renderGrid();

    const grid = slot("a").parentElement as HTMLElement;
    expect(grid?.className).toContain("grid");
    expect(grid?.className).toContain("items-start");
  });

  it("expands Git Operations into the trigger card itself — one row, one card, no side row", async () => {
    installViewTransition();
    setViewportWidth(1400); // xl: three columns
    renderGrid();

    const grid = slot("a").parentElement!;
    expect(grid.querySelectorAll("[data-testid^='card-']")).toHaveLength(projects.length);

    await act(async () => expand("b"));

    // Still exactly one card per project: the panel lives inside the card
    // rather than being appended as a separate full-width row beside it.
    expect(grid.querySelectorAll("[data-testid^='card-']")).toHaveLength(projects.length);
    expect(slot("b").className).toContain("col-span-full");
    // The wrapper holds only the card — no extra child row.
    expect(slot("b").children).toHaveLength(1);
    // The card opens and its body is open in the same commit — the card's
    // own grow reveals the body, so there is no separate fold/unfold beat.
    expect(screen.getByTestId("card-b").dataset.open).toBe("1");
    expect(screen.getByTestId("card-b").dataset.body).toBe("1");
    // Its neighbours keep their own height and are not expanded.
    expect(slot("a").className).not.toContain("col-span-full");
    expect(screen.getByTestId("card-a").dataset.open).toBe("0");
    expect(screen.getByTestId("card-a").dataset.body).toBe("");
  });

  it("moves the expanded card to its row's start and pushes the row's other cards to the next rows", () => {
    installViewTransition();
    setViewportWidth(1400); // three columns
    renderGrid();

    // b sits at index 1 → row start 0, so it takes the whole first row and
    // a (displaced) slides one slot later while c and d keep their places.
    expand("b");

    expect(orderOf("b")).toBe(0);
    expect(orderOf("a")).toBe(1);
    expect(orderOf("c")).toBe(2);
    expect(orderOf("d")).toBe(3);
    // DOM order is untouched: drag sorting still follows the project list.
    expect(gridCardIds()).toEqual(["a", "b", "c", "d"]);
  });

  it("leaves order untouched when the expansion is already at its row's start", () => {
    installViewTransition();
    setViewportWidth(1400); // three columns
    renderGrid();

    expand("a"); // index 0 → row start 0

    // Nothing moved: no inline order was written at all.
    expect(slot("a").style.order).toBe("");
    expect(orderOf("a")).toBe(0);
    expect(orderOf("b")).toBe(1);
    expect(orderOf("c")).toBe(2);
    expect(orderOf("d")).toBe(3);
  });

});

describe("ProjectGrid card view expand/collapse", () => {
  it("opens the card and its body in a single commit", async () => {
    // One motion: the card takes the row and the body is already open; the
    // card's FLIP grow reveals the body as its height opens. The old
    // two-phase "wide but short, then tall" seam is gone.
    setViewportWidth(1400);
    renderGrid();

    await act(async () => expand("b"));

    expect(slot("b").className).toContain("col-span-full");
    expect(orderOf("b")).toBe(0);
    expect(screen.getByTestId("card-b").dataset.open).toBe("1");
    expect(screen.getByTestId("card-b").dataset.body).toBe("1");
    expect(screen.getByTestId("card-b").dataset.closing).toBe("0");
    expect(screen.getByTestId("card-a").dataset.open).toBe("0");
    expect(slot("a").className).not.toContain("col-span-full");
  });

  it("collapses back in a single commit", async () => {
    setViewportWidth(1400);
    renderGrid();

    await act(async () => expand("b"));
    await act(async () => expand("b"));

    expect(slot("b").className).not.toContain("col-span-full");
    expect(slot("b").style.order).toBe("");
    expect(slot("a").style.order).toBe("");
    expect(screen.getByTestId("card-b").dataset.open).toBe("0");
  });

  it("switches cards in one pass — the new card takes the row and the old collapses", async () => {
    setViewportWidth(1400);
    renderGrid();

    await act(async () => expand("b"));
    await act(async () => expand("c"));

    expect(slot("c").className).toContain("col-span-full");
    expect(sortOrder(["c", "a", "b", "d"])).toEqual([0, 1, 2, 3]);
    expect(screen.getByTestId("card-c").dataset.open).toBe("1");
    expect(screen.getByTestId("card-b").dataset.open).toBe("0");
  });
});

describe("ProjectGrid card view FLIP morph", () => {
  it("drives the boxes with Element.animate and leaves no overlay behind", async () => {
    // With WAAPI present the grid morphs by hand instead of a view transition.
    const animate = vi.fn(() => ({ finished: Promise.resolve(), cancel: vi.fn() } as unknown as Animation));
    Object.defineProperty(Element.prototype, "animate", {
      configurable: true,
      writable: true,
      value: animate,
    });
    setViewportWidth(1400);
    renderGrid();

    await act(async () => expand("b"));

    expect(animate).toHaveBeenCalled();

    // Let the finished promises settle; every clone overlay must be removed.
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(document.body.querySelectorAll("div[style*='z-index:80']").length).toBe(0);

    Reflect.deleteProperty(Element.prototype, "animate");
  });
});

describe("ProjectGrid card view fallback", () => {
  it("opens in place without a view transition", async () => {
    // Older WebKit: no staged reflow exists, so unfolding in the same frame
    // is the whole animation rather than a half-finished choreography.
    setViewportWidth(1400);
    renderGrid();

    await act(async () => expand("a"));

    expect(screen.getByTestId("card-a").dataset.open).toBe("1");
    expect(screen.getByTestId("card-a").dataset.body).toBe("1");
    expect(slot("a").className).toContain("col-span-full");
  });

  it("collapses without a fold wait when reduced motion is requested", async () => {
    // Reduced motion skips both phases: no transition, no fold to wait for.
    const startViewTransition = installViewTransition();
    Object.defineProperty(window, "matchMedia", {
      configurable: true,
      writable: true,
      value: vi.fn().mockImplementation((query: string) => ({
        matches: query.includes("prefers-reduced-motion"),
        media: query,
      })),
    });
    setViewportWidth(1400);
    renderGrid();

    await act(async () => expand("b"));
    await act(async () => expand("b"));

    expect(startViewTransition).not.toHaveBeenCalled();
    expect(slot("b").className).not.toContain("col-span-full");
  });
});

/** Logical card ids in DOM order (grid item wrappers stripped). */
function gridCardIds() {
  return Array.from(
    document.querySelectorAll("[data-testid^='card-']")
  ).map((el) => (el.getAttribute("data-testid") ?? "").replace("card-", ""));
}
