import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import {
  parseConflictSections,
  resolveConflictSections,
  countConflicts,
  ConflictResolver,
  type ConflictChoice,
} from "./ConflictResolver";
import * as api from "../lib/tauri";

const writeTextFileMock = vi.fn();
vi.mock("@tauri-apps/plugin-fs", () => ({ writeTextFile: writeTextFileMock }));

vi.mock("../lib/tauri", () => ({
  gitListConflicts: vi.fn().mockResolvedValue([]),
  gitOperationState: vi.fn().mockResolvedValue("merge"),
  gitResolveConflict: vi.fn().mockResolvedValue(undefined),
  gitAbortMerge: vi.fn().mockResolvedValue(undefined),
  gitAbortCherryPick: vi.fn().mockResolvedValue(undefined),
  gitRevertAbort: vi.fn().mockResolvedValue(undefined),
  gitRebaseAbort: vi.fn().mockResolvedValue(undefined),
  gitMergeContinue: vi.fn().mockResolvedValue(undefined),
  gitCherryPickContinue: vi.fn().mockResolvedValue(undefined),
  gitRevertContinue: vi.fn().mockResolvedValue(undefined),
  gitRebaseContinue: vi.fn().mockResolvedValue(undefined),
  gitStageFile: vi.fn().mockResolvedValue(undefined),
  readRepoFileText: vi.fn().mockResolvedValue(""),
  writeRepoFileText: vi.fn().mockResolvedValue(undefined),
}));

const CONFLICT_FILE = [
  "line one",
  "<<<<<<< HEAD",
  "ours version",
  "=======",
  "theirs version",
  ">>>>>>> feature",
  "line two",
].join("\n");

describe("parseConflictSections", () => {
  it("splits a conflicted file into text and conflict sections", () => {
    const sections = parseConflictSections(CONFLICT_FILE);
    expect(sections).toHaveLength(3);
    expect(sections[0]).toMatchObject({ kind: "text", lines: ["line one"] });
    expect(sections[1]).toMatchObject({
      kind: "conflict",
      ours: ["ours version"],
      theirs: ["theirs version"],
    });
    expect(sections[2]).toMatchObject({ kind: "text", lines: ["line two"] });
    expect(countConflicts(sections)).toBe(1);
  });

  it("captures the diff3 base block when present", () => {
    const diff3 = [
      "<<<<<<< HEAD",
      "ours",
      "||||||| base",
      "ancestor",
      "=======",
      "theirs",
      ">>>>>>> feature",
    ].join("\n");
    const [section] = parseConflictSections(diff3);
    expect(section).toMatchObject({ kind: "conflict", ours: ["ours"], base: ["ancestor"], theirs: ["theirs"] });
  });

  it("round-trips an unresolved file", () => {
    const sections = parseConflictSections(CONFLICT_FILE);
    const choices: ConflictChoice[] = sections.map(() => "both");
    // "both" keeps both blocks; markers are re-added by the editor, so the
    // marker-free merge output must contain both sides in order.
    expect(resolveConflictSections(sections, choices)).toBe(
      ["line one", "ours version", "theirs version", "line two"].join("\n")
    );
  });
});

describe("resolveConflictSections", () => {
  it("selects ours/theirs per hunk", () => {
    const sections = parseConflictSections(CONFLICT_FILE);
    expect(resolveConflictSections(sections, ["ours"])).toBe(
      ["line one", "ours version", "line two"].join("\n")
    );
    expect(resolveConflictSections(sections, ["theirs"])).toBe(
      ["line one", "theirs version", "line two"].join("\n")
    );
  });
});

// ── GATE D2: a malicious repository must not be able to write outside itself ──
//
// A crafted repository can make `git diff --name-only --diff-filter=U` report a
// conflicted entry that is a symlink to ~/.zshrc. The renderer used to join the
// repo path with that entry itself and hand the result to plugin-fs
// `writeTextFile`, which follows symlinks — one "Apply hunks" click overwrote
// the victim's shell profile. The renderer now cannot build a filesystem path at
// all: it forwards (repoPath, repoRelativeName) and the backend resolves and
// validates the target (see projects.rs::resolve_repo_file / write_repo_file).

describe("ConflictResolver — no renderer-side path construction (GATE D2)", () => {
  const REPO = "/Users/victim/repos/evil";
  const MALICIOUS_ENTRY = "config/zshrc-link";

  beforeEach(() => {
    vi.clearAllMocks();
    writeTextFileMock.mockClear();
    vi.mocked(api.gitListConflicts).mockResolvedValue([MALICIOUS_ENTRY]);
    vi.mocked(api.gitOperationState).mockResolvedValue("merge");
    vi.mocked(api.readRepoFileText).mockResolvedValue(CONFLICT_FILE);
    vi.mocked(api.writeRepoFileText).mockResolvedValue(undefined);
  });

  it("never calls the filesystem plugin when applying a resolution", async () => {
    render(
      <ConflictResolver path={REPO} onSuccess={() => {}} onError={() => {}} onRefresh={() => {}} />
    );

    fireEvent.click(await screen.findByText("Resolve hunks…"));
    await waitFor(() => expect(api.readRepoFileText).toHaveBeenCalled());
    fireEvent.click(screen.getByText("Apply hunks & stage"));

    await waitFor(() => expect(api.writeRepoFileText).toHaveBeenCalledTimes(1));
    // The renderer performed no filesystem write of its own.
    expect(writeTextFileMock).not.toHaveBeenCalled();
  });

  it("forwards the repo root and the repo-relative name, never a joined path", async () => {
    render(
      <ConflictResolver path={REPO} onSuccess={() => {}} onError={() => {}} onRefresh={() => {}} />
    );

    fireEvent.click(await screen.findByText("Resolve hunks…"));
    await waitFor(() => expect(api.readRepoFileText).toHaveBeenCalled());
    expect(api.readRepoFileText).toHaveBeenCalledWith(REPO, MALICIOUS_ENTRY);

    fireEvent.click(screen.getByText("Apply hunks & stage"));
    await waitFor(() => expect(api.writeRepoFileText).toHaveBeenCalledTimes(1));

    const [projectPath, file, content] = vi.mocked(api.writeRepoFileText).mock.calls[0];
    expect(projectPath).toBe(REPO);
    expect(file).toBe(MALICIOUS_ENTRY);
    // No argument may be a filesystem path the renderer assembled itself.
    for (const arg of [projectPath, file, content]) {
      expect(String(arg)).not.toContain(`${REPO}/`);
    }
    expect(content).toBe(resolveConflictSections(parseConflictSections(CONFLICT_FILE), ["both"]));
  });

  it("does not stage the file when the backend refuses the write", async () => {
    const onError = vi.fn();
    vi.mocked(api.writeRepoFileText).mockRejectedValue(
      new Error("refusing to write through a symlink")
    );

    render(
      <ConflictResolver path={REPO} onSuccess={() => {}} onError={onError} onRefresh={() => {}} />
    );

    fireEvent.click(await screen.findByText("Resolve hunks…"));
    await waitFor(() => expect(api.readRepoFileText).toHaveBeenCalled());
    fireEvent.click(screen.getByText("Apply hunks & stage"));

    await waitFor(() => expect(onError).toHaveBeenCalled());
    expect(api.gitStageFile).not.toHaveBeenCalled();
  });
});
