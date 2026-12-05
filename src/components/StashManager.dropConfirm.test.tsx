import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import { render, screen, fireEvent, waitFor, within } from "@testing-library/react";
import { StashManager } from "./StashManager";
import type { StashInfo } from "../lib/types";
import { gitStashList, gitStashDrop } from "../lib/tauri";

vi.mock("../lib/tauri", () => ({
  gitStashList: vi.fn(),
  gitStashShow: vi.fn(),
  gitStash: vi.fn(),
  gitStashApply: vi.fn(),
  gitStashPop: vi.fn(),
  gitStashDrop: vi.fn(),
}));

const STASHES: StashInfo[] = [
  { index: 0, message: "WIP: parser refactor", oid: "abc1234", timestamp: 1700000000, branch: "main" },
  { index: 1, message: "WIP: tests", oid: "def5678", timestamp: 1700000500, branch: "main" },
];

const onClose = vi.fn();

async function renderManager() {
  render(
    <StashManager
      path="/repo"
      open
      onClose={onClose}
      onRefresh={vi.fn(async () => {})}
      onSuccess={vi.fn()}
      onError={vi.fn()}
    />
  );
  await screen.findByRole("dialog", { name: "Stash Manager" });
}

/** The card holding one stash entry: its message row plus its action buttons. */
async function cardFor(message: string): Promise<HTMLElement> {
  const cell = await screen.findByText(message);
  return cell.closest(".rounded-lg") as HTMLElement;
}

async function pressDrop(message: string) {
  const card = await cardFor(message);
  const trigger = within(card).getByRole("button", { name: "Drop" });
  fireEvent.click(trigger);
  return trigger;
}

const dropDialog = () => screen.findByRole("dialog", { name: "Drop this stash?" });

describe("StashManager drop confirmation", () => {
  beforeEach(() => {
    vi.mocked(gitStashList).mockResolvedValue(STASHES);
    vi.mocked(gitStashDrop).mockResolvedValue(undefined as never);
  });

  afterEach(() => {
    vi.clearAllMocks();
  });

  it("asks in an anchored popover instead of a second modal", async () => {
    await renderManager();
    await pressDrop("WIP: parser refactor");

    const dialog = await dropDialog();
    // The manager stays the only modal: the popover adds no second scrim and
    // no second aria-modal layer over the list the user was reading.
    expect(document.querySelectorAll('[aria-modal="true"]')).toHaveLength(1);
    expect(screen.getByRole("dialog", { name: "Stash Manager" })).toBeInTheDocument();
    // Anchored, not centred by a dialog shell.
    expect(dialog.style.position).toBe("fixed");
  });

  it("names the entry so 'which one' is never ambiguous", async () => {
    await renderManager();
    await pressDrop("WIP: parser refactor");

    const dialog = await dropDialog();
    expect(within(dialog).getByText("stash@{0}")).toBeInTheDocument();
    expect(within(dialog).getByText("WIP: parser refactor")).toBeInTheDocument();
    // Consequence and recovery guidance, one line each, and no operation
    // policy dump for a row-level action.
    expect(within(dialog).getByText(/commits are not affected/i)).toBeInTheDocument();
    expect(within(dialog).getByText(/not undoable/i)).toBeInTheDocument();
    expect(within(dialog).getAllByRole("button")).toHaveLength(2);
    expect(within(dialog).queryByText(/destructive operation/i)).toBeNull();
    expect(within(dialog).queryByText("/repo")).toBeNull();
  });

  it("drops the anchored entry and closes on confirm", async () => {
    await renderManager();
    await pressDrop("WIP: parser refactor");
    const dialog = await dropDialog();

    fireEvent.click(within(dialog).getByRole("button", { name: "Drop stash" }));

    await waitFor(() => expect(gitStashDrop).toHaveBeenCalledWith("/repo", 0));
    await waitFor(() => expect(screen.queryByRole("dialog", { name: "Drop this stash?" })).toBeNull());
    // Only the question closes; the list stays open.
    expect(onClose).not.toHaveBeenCalled();
  });

  it("cancels with no side effect on Escape and leaves the manager open", async () => {
    await renderManager();
    await pressDrop("WIP: parser refactor");
    await dropDialog();

    fireEvent.keyDown(document, { key: "Escape" });

    await waitFor(() => expect(screen.queryByRole("dialog", { name: "Drop this stash?" })).toBeNull());
    expect(screen.getByRole("dialog", { name: "Stash Manager" })).toBeInTheDocument();
    expect(onClose).not.toHaveBeenCalled();
    expect(gitStashDrop).not.toHaveBeenCalled();
  });

  it("marks the trigger as opening a dialog and reflects its open state", async () => {
    await renderManager();
    const trigger = within(await cardFor("WIP: parser refactor")).getByRole("button", { name: "Drop" });
    expect(trigger).toHaveAttribute("aria-haspopup", "dialog");
    expect(trigger).toHaveAttribute("aria-expanded", "false");

    fireEvent.click(trigger);

    await dropDialog();
    expect(trigger).toHaveAttribute("aria-expanded", "true");
  });

  it("drops the row whose menu asked, not the first row", async () => {
    await renderManager();
    const card = await cardFor("WIP: tests");
    fireEvent.contextMenu(card.querySelector("div.flex.items-center") as HTMLElement, {
      button: 2,
      clientX: 40,
      clientY: 40,
    });
    fireEvent.click(await screen.findByRole("menuitem", { name: "Drop" }));

    const dialog = await dropDialog();
    expect(within(dialog).getByText("stash@{1}")).toBeInTheDocument();
    expect(gitStashDrop).not.toHaveBeenCalled();

    fireEvent.click(within(dialog).getByRole("button", { name: "Drop stash" }));

    await waitFor(() => expect(gitStashDrop).toHaveBeenCalledWith("/repo", 1));
  });
});
