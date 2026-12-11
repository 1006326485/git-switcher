import { describe, expect, it } from "vitest";
import buildRsSource from "../../src-tauri/build.rs?raw";
import libRsSource from "../../src-tauri/src/lib.rs?raw";

/**
 * GATE D2 / D3 — capability configuration assertions.
 *
 * These are configuration regressions, not logic regressions: a single stray
 * line in src-tauri/capabilities/*.json re-opens the whole renderer filesystem
 * surface, and a command that is registered in lib.rs but missing from the
 * build.rs app manifest silently becomes callable with no ACL check at all
 * (tauri only enforces the app ACL while `has_app_acl_manifest` is true).
 */

const capabilitySources = import.meta.glob("../../src-tauri/capabilities/*.json", {
  query: "?raw",
  import: "default",
  eager: true,
}) as Record<string, string>;

const capabilityFiles = Object.entries(capabilitySources);
const defaultCapabilitySource =
  capabilitySources["../../src-tauri/capabilities/default.json"];

function permissionsOf(source: string): string[] {
  const cap = JSON.parse(source);
  const list = Array.isArray(cap.permissions) ? cap.permissions : [];
  return list.map((p: unknown) =>
    typeof p === "string" ? p : String((p as { identifier?: string })?.identifier ?? ""),
  );
}

/** Commands registered with the IPC layer (the only ones that can be invoked). */
function registeredCommands(): string[] {
  const start = libRsSource.indexOf("generate_handler![");
  expect(start, "generate_handler! block not found in src/lib.rs").toBeGreaterThan(-1);
  const block = libRsSource.slice(start, libRsSource.indexOf("])", start));
  return [...block.matchAll(/commands::([a-z0-9_]+)/g)].map((m) => m[1]);
}

/** Commands declared to tauri-build's app manifest (the deny-by-default set). */
function manifestCommands(): string[] {
  const start = buildRsSource.indexOf("const APP_COMMANDS");
  expect(start, "APP_COMMANDS not found in build.rs").toBeGreaterThan(-1);
  const block = buildRsSource.slice(start, buildRsSource.indexOf("];", start));
  return [...block.matchAll(/"([a-z0-9_]+)"/g)].map((m) => m[1]);
}

describe("capabilities — renderer filesystem isolation (GATE D2)", () => {
  it("finds at least one capability file to assert on", () => {
    expect(capabilityFiles.length).toBeGreaterThan(0);
    expect(defaultCapabilitySource).toBeTypeOf("string");
  });

  it("grants no filesystem plugin permission at all", () => {
    for (const [name, source] of capabilityFiles) {
      const fsPerms = permissionsOf(source).filter((p) => p.startsWith("fs:"));
      expect(fsPerms, `${name} must not grant any fs:* permission`).toEqual([]);
    }
  });

  it("never grants text-file read/write over $HOME or $APPDATA", () => {
    for (const [name, source] of capabilityFiles) {
      expect(source, `${name} must not contain $HOME`).not.toContain("$HOME");
      expect(source, `${name} must not contain $APPDATA`).not.toContain("$APPDATA");
      expect(source, `${name} must not contain an fs:scope block`).not.toContain("fs:scope");
      expect(source).not.toContain("allow-read-text-file");
      expect(source).not.toContain("allow-write-text-file");
    }
  });

  it("grants no shell permission (execute / spawn / open)", () => {
    for (const [name, source] of capabilityFiles) {
      const perms = permissionsOf(source);
      expect(perms.filter((p) => p.startsWith("shell:")), name).toEqual([]);
      expect(perms).not.toContain("shell:allow-execute");
      expect(perms).not.toContain("shell:allow-spawn");
      expect(perms).not.toContain("shell:allow-open");
      expect(perms).not.toContain("shell:default");
    }
  });
});

describe("capabilities — deny-by-default app ACL manifest (GATE D3)", () => {
  it("declares an app manifest in build.rs", () => {
    expect(buildRsSource).toContain("AppManifest::new().commands(APP_COMMANDS)");
  });

  it("covers exactly the commands registered in generate_handler!", () => {
    const registered = new Set(registeredCommands());
    const declared = new Set(manifestCommands());
    // A registered-but-undeclared command is NOT ACL gated.
    expect(
      [...registered].filter((c) => !declared.has(c)),
      "commands registered in lib.rs but missing from build.rs APP_COMMANDS",
    ).toEqual([]);
    expect(
      [...declared].filter((c) => !registered.has(c)),
      "commands declared in build.rs but not registered",
    ).toEqual([]);
  });

  it("grants every declared command in the default capability", () => {
    const granted = new Set(permissionsOf(defaultCapabilitySource));
    const missing = manifestCommands()
      .map((c) => `allow-${c.replace(/_/g, "-")}`)
      .filter((p) => !granted.has(p));
    expect(missing, "declared commands with no allow-* grant").toEqual([]);
  });

  it("still exposes the terminal IPC and the validated file commands", () => {
    const declared = new Set(manifestCommands());
    for (const cmd of [
      "terminal_open",
      "terminal_write",
      "read_file_text",
      "write_repo_file_text",
      "export_all_settings",
      "import_all_settings",
    ]) {
      expect(declared.has(cmd), `${cmd} must be declared in build.rs`).toBe(true);
    }
  });
});

const terminalCapabilitySource =
  capabilitySources["../../src-tauri/capabilities/terminal.json"];

describe("capabilities — window scoping", () => {
  it("does not silently widen the default capability to every window", () => {
    // P0-5: the standalone terminal window is NOT granted the full command
    // surface; it has its own capability file (see below).
    expect(JSON.parse(defaultCapabilitySource).windows).toEqual(["main"]);
  });

  it("gives the terminal window its own capability, scoped to that window", () => {
    expect(terminalCapabilitySource, "terminal.json must exist").toBeTypeOf("string");
    const terminalCap = JSON.parse(terminalCapabilitySource);
    expect(terminalCap.windows).toEqual(["terminal"]);
    // Every permission must be an allow-* id for a command that is actually
    // declared in the app manifest (otherwise tauri-build cannot generate it).
    const declared = new Set(manifestCommands());
    for (const permission of permissionsOf(terminalCapSourceSafe())) {
      if (!permission.startsWith("allow-")) continue;
      const command = permission.slice("allow-".length).replace(/-/g, "_");
      expect(
        declared.has(command),
        `terminal.json grants ${permission} but ${command} is not declared`,
      ).toBe(true);
    }
  });

  it("does not give the terminal window any destructive or secret command", () => {
    const perms = permissionsOf(terminalCapSourceSafe());
    const forbidden = [
      "allow-create-archive",
      "allow-set-llm-api-key",
      "allow-update-settings",
      "allow-import-all-settings",
      "allow-export-all-settings",
      "allow-remove-project",
      "allow-delete-group",
      "allow-delete-branch",
      "allow-switch-branch",
      "allow-git-commit",
      "allow-git-push",
      "allow-git-reset",
      "allow-git-clean-execute",
      "allow-create-credential",
      "allow-delete-credential",
      "allow-open-in-vscode",
    ];
    for (const permission of forbidden) {
      expect(perms, `terminal window must not be granted ${permission}`).not.toContain(
        permission,
      );
    }
    expect(perms.filter((p) => p.startsWith("fs:"))).toEqual([]);
    expect(perms.filter((p) => p.startsWith("shell:"))).toEqual([]);
    expect(perms.filter((p) => p.startsWith("dialog:"))).toEqual([]);
  });

  it("keeps the terminal window able to drive the shared PTY sessions", () => {
    const perms = permissionsOf(terminalCapSourceSafe());
    for (const permission of [
      "allow-terminal-open",
      "allow-terminal-write",
      "allow-terminal-resize",
      "allow-terminal-close",
      "allow-terminal-claim-sessions",
      "allow-terminal-release-sessions",
    ]) {
      expect(perms, `terminal window needs ${permission}`).toContain(permission);
    }
  });
});

/** Parse terminal.json without tripping TS over a possibly-undefined glob hit. */
function terminalCapSourceSafe(): string {
  if (typeof terminalCapabilitySource !== "string") {
    throw new Error("terminal.json capability file is missing");
  }
  return terminalCapabilitySource;
}
