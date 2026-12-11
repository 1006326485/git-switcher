import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import ExportArchiveDialog from "./ExportArchiveDialog";
import * as api from "../lib/tauri";

vi.mock("../lib/tauri", () => ({ createArchive: vi.fn() }));

const createArchive = api.createArchive as unknown as ReturnType<typeof vi.fn>;

function renderDialog() {
  const onClose = vi.fn();
  const onSuccess = vi.fn();
  const onError = vi.fn();
  render(
    <ExportArchiveDialog
      open
      onClose={onClose}
      repoPath="/Users/me/projects/example-repo"
      onSuccess={onSuccess}
      onError={onError}
    />,
  );
  return { onClose, onSuccess, onError };
}

function clickExport() {
  fireEvent.click(screen.getByRole("button", { name: "Export" }));
}

beforeEach(() => {
  vi.clearAllMocks();
});

describe("ExportArchiveDialog — P0-1 native destination flow", () => {
  it("passes only the repository and format to the backend (no renderer destination)", async () => {
    createArchive.mockResolvedValue("/Users/me/Downloads/example-repo.zip");
    renderDialog();
    clickExport();

    await waitFor(() => expect(createArchive).toHaveBeenCalledTimes(1));
    const call = createArchive.mock.calls[0];
    expect(call).toEqual(["/Users/me/projects/example-repo", "zip"]);
    // Exactly two arguments: a third (path) argument would be the P0-1 bypass.
    expect(call).toHaveLength(2);
    expect(call.some((arg: unknown) => typeof arg === "string" && arg.endsWith(".zip"))).toBe(false);
  });

  it("reports the destination the backend selected on success", async () => {
    createArchive.mockResolvedValue("/Volumes/Backup/example-repo.zip");
    const { onSuccess, onError, onClose } = renderDialog();
    clickExport();

    await waitFor(() => expect(onSuccess).toHaveBeenCalledTimes(1));
    expect(onSuccess.mock.calls[0][0]).toContain("/Volumes/Backup/example-repo.zip");
    expect(onClose).toHaveBeenCalledTimes(1);
    expect(onError).not.toHaveBeenCalled();
  });

  it("treats a cancelled native dialog as a silent no-op", async () => {
    createArchive.mockResolvedValue(null);
    const { onSuccess, onError, onClose } = renderDialog();
    clickExport();

    await waitFor(() => expect(createArchive).toHaveBeenCalledTimes(1));
    await waitFor(() => expect(screen.getByRole("button", { name: "Export" })).toBeEnabled());
    expect(onSuccess).not.toHaveBeenCalled();
    expect(onError).not.toHaveBeenCalled();
    expect(onClose).not.toHaveBeenCalled();
  });

  it("treats a declined overwrite as a deliberate user decision, not an error", async () => {
    createArchive.mockRejectedValue(new Error("Operation cancelled"));
    const { onSuccess, onError } = renderDialog();
    clickExport();

    await waitFor(() => expect(createArchive).toHaveBeenCalledTimes(1));
    await waitFor(() => expect(screen.getByRole("button", { name: "Export" })).toBeEnabled());
    expect(onError).not.toHaveBeenCalled();
    expect(onSuccess).not.toHaveBeenCalled();
  });

  it("surfaces real archive generation failures", async () => {
    createArchive.mockRejectedValue(new Error("git archive failed: fatal: not a valid object name"));
    const { onError } = renderDialog();
    clickExport();

    await waitFor(() => expect(onError).toHaveBeenCalledTimes(1));
    expect(onError.mock.calls[0][0]).toContain("git archive failed");
  });

});
