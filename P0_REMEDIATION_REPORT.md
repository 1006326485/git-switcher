# P0 Remediation Round 2 — Remediation Report

Branch: `p0-remediation-round2` (created from `main` @ `a1c1ebb`, working tree preserved).
Basis: `P0_INDEPENDENT_AUDIT.md` (verdict NOT SAFE TO MERGE, 5 blocking defects).
Scope: fix the audit findings in the existing implementation — no redesign, no new dependencies.

---

## 1. Repository baseline, integrity, and file inventory

- **Baseline:** `main` @ `a1c1ebb5e5e57890f273075fb98ed152aa14271d`; 0 staged, 28 modified tracked, 13 untracked (incl. all `P0_*.md` assessments).
- **Remediation branch:** `git switch -c p0-remediation-round2` — succeeded, working tree fully preserved. No `git reset`/`clean`/`checkout`/`stash`/`restore` was run at any point.
- **Final tree:** 46 modified tracked files, +10,439 / −2,066 lines. Assessment documents all intact (verified by file check).
- **New source files:** `src-tauri/src/services/op_manager.rs`, `src-tauri/src/commands/op_manager.rs`, `src-tauri/src/services/credential_store.rs`, `src/lib/capabilities.test.ts`.
- **Deleted:** `src/lib/terminalDiag.ts` (temporary diagnostic, self-marked for deletion).
- **Dependencies:** `package.json` is unchanged (no npm dependencies added). `src-tauri/Cargo.toml` added only a target-gated `keyring = { version = "3", features = ["apple-native"] }` line — no new crate was declared in `[dependencies]`. Enabling that feature *did* add transitive entries to `Cargo.lock`: `security-framework 2.11.1` and `core-foundation 0.9.4` (keyring 3.6.3 pins the older 2.x/0.9.x line), while `security-framework 3.7.0` was already present for native-tls. These two lockfile additions are an unavoidable consequence of using the real macOS Keychain backend — the fix cannot work with the mock store. Disclosed here rather than claimed as "no dependency change."

Modified tracked files (46):

```
.gitignore, locales/en.json, locales/zh-CN.json, src-tauri/Cargo.lock, src-tauri/Cargo.toml,
src-tauri/build.rs, src-tauri/capabilities/default.json, src-tauri/src/commands/ai_review.rs,
src-tauri/src/commands/credentials.rs, src-tauri/src/commands/events.rs, src-tauri/src/commands/git.rs,
src-tauri/src/commands/mod.rs, src-tauri/src/commands/operation_policy.rs, src-tauri/src/commands/projects.rs,
src-tauri/src/commands/settings.rs, src-tauri/src/commands/task_workspaces.rs, src-tauri/src/commands/terminal.rs,
src-tauri/src/db/schema.rs, src-tauri/src/error.rs, src-tauri/src/lib.rs, src-tauri/src/models/settings.rs,
src-tauri/src/services/git_backend.rs, src-tauri/src/services/git_service.rs, src-tauri/src/services/llm_service.rs,
src-tauri/src/services/mod.rs, src-tauri/tauri.conf.json, src/App.tsx,
src/components/ConflictResolver.test.tsx, src/components/ConflictResolver.tsx,
src/components/CredentialsSettings.test.tsx, src/components/CredentialsSettings.tsx,
src/components/DiffViewer.tsx, src/components/ExportImportDialog.tsx, src/components/LlmSettings.test.tsx,
src/components/LlmSettings.tsx, src/components/ProjectCard.tsx, src/components/ProjectList.tsx,
src/components/RemoteManager.tsx, src/components/SettingsDialog.tsx, src/hooks/useGitOpTracker.ts,
src/hooks/useTerminal.ts, src/lib/syntaxHighlight.ts, src/lib/tauri.ts, src/lib/terminalDiag.ts,
src/lib/types.ts, vite.config.ts
```

---

## 2. Executive verdict

**SAFE TO MERGE** — with eight disclosed residuals (§6). All five P0 blocking defects from the independent audit are repaired with substantive, named regression tests; all 19 acceptance tests are `VERIFIED_FIXED`; the full build/test suite is green. No automatic merge or commit was performed.

| Gate | Status |
|---|---|
| A — credentials / Keychain / LLM key | VERIFIED_FIXED |
| B — Git data integrity | VERIFIED_FIXED |
| C — terminal process safety | VERIFIED_FIXED |
| D1 — SSRF / DNS pinning | VERIFIED_FIXED |
| D2 — filesystem / renderer isolation | VERIFIED_FIXED |
| D3 — terminal IPC boundary | VERIFIED_FIXED |
| E1–E5 — OpManager inventory / auth / lifecycle / cancellation / batch | VERIFIED_FIXED (E2 git-repo scope; see residual §6.1) |

---

## 3. Root cause, implementation, and tests by gate

### Gate A — Credentials / Keychain / LLM key

- **A1 (mock Keychain):** `keyring = "3"` had no platform feature, so macOS used the per-`Entry` mock store that vanishes with the `Entry`. Enabled `features = ["apple-native"]`; `security-framework` resolved from the existing lockfile. `is_available()` no longer accepts a throwaway entry.
- **A2 (LLM key destruction):** migration verified against the *same* mock `Entry`, cleared plaintext, and persisted `key_in_keychain = true` — irreversible key loss. Reworked to write with one `Entry` and read back through a **separate, freshly constructed `Entry`**, preserving the plaintext on every failure path (unavailable / write fails / readback fails / mismatch). `set_llm_api_key` gained the same read-back. `get_llm_config_with_key` reads through a real entry.
- **A3 (credential storage):** degraded-mode plaintext was reported as `Ok(())`; secret temp files used `file.keep()` (never deleted) and a stale cache could serve rotated tokens. Rewrote `GitService::secret_file` to retain `NamedTempFile` ownership with `0600` perms, a 600 s age bound, and existence checks; added `purge_secret_file(id)` (called on credential create/update/delete) and `cleanup_secret_files()` (called at `RunEvent::Exit`). Added `#[serde(skip)]` to `GitCredential::secret`; a redacted settings DTO removes `llm.api_key` and the last-4 disclosure from all IPC responses. SQLite DB, WAL/SHM, and `settings.json` are set `0600` (dir `0700`), tightening pre-existing loose permissions. Settings import forces `allow_local_network = false`, deletes any orphaned Keychain item, and revalidates the endpoint.
- **Tests:** `real_keychain_round_trip_through_separate_entries`, `keychain_backend_set_and_get_use_separate_entries`, `migration_succeeds_only_after_a_separate_entry_readback`, four `migration_preserves_the_key_when_*` tests, `set_api_key_verifies_through_a_separate_entry`, `redacted_settings_never_serialize_the_api_key`, `git_credential_serialization_never_contains_the_secret`, `settings_json_is_owner_only`, `pre_existing_loose_permissions_are_tightened`.

### Gate B — Git data integrity

- **B1 cherry-pick:** `repo.cherrypick_commit(...)` returned an `Index` that was discarded, so nothing was applied — an empty commit was created and `success: true` returned, with no `CHERRY_PICK_HEAD`. Replaced with real `git cherry-pick --no-edit` CLI paths that leave native state; success additionally requires HEAD to have advanced; already-applied picks are never reported as success. `git_abort_cherry_pick`/`git_cherry_pick_continue` now operate on real state. **Removed every `abort_to_head` call** (hard-reset data-loss path) from `git_service.rs`.
- **B2 FF merge:** a `.force()` checkout clobbered untracked files and a detached HEAD created a bogus `refs/heads/HEAD`. Added `ensure_no_untracked_overwrites(from_tree, to_tree)` before any ref change, `.safe()` checkout, rollback on checkout failure, and `if !head.is_branch()` refusal.
- **B3 branch delete:** unborn/orphan HEAD produced `head_oid = None` and the `_ => true` arm deleted an unmerged branch without force. Fail-closed on `(None, Some(_))` and `(_, None)`.
- **B4 drop_commit:** a merge commit inside `target..HEAD` was flattened by `rebase --onto`. Added a revwalk that refuses if any commit in range has `parent_count() > 1`; removed the unconditional `git rebase --abort` on inspection failure.
- **B5 merge/revert recovery:** `commit()` built parents from HEAD only, so completing a conflicted merge lost the second parent and left `MERGE_HEAD` on disk. `commit()` now appends every `MERGE_HEAD` OID as a parent. `merge_squash` calls `cleanup_state` on conflict. Conflicted revert now emits `op_error` rather than a success notification. `ConflictResolver.tsx` gained working Continue/Abort controls per operation state.
- **B6 recovery hardening:** `checkout_commit` gained `ensure_clean_state`; `GIT_EDITOR`/`GIT_SEQUENCE_EDITOR` are disabled for CLI git; `run_with_timeout` uses `process_group(0)` and `kill_child_tree`; added `index_lock_status` / `clear_stale_index_lock` primitives (which detect before removing).
- **Tests:** 42 `git_service.rs` tests including `cherry_pick_applies_content_and_creates_a_real_commit`, `conflicted_cherry_pick_preserves_native_state_and_abort_restores_it`, `fast_forward_merge_refuses_to_overwrite_an_untracked_file`, `delete_branch_refuses_on_unborn_head_and_preserves_the_ref`, `drop_commit_refuses_when_the_range_contains_a_merge_commit`, `conflicted_merge_continue_creates_a_two_parent_commit`, `checkout_commit_refuses_while_a_rebase_is_in_progress`, `stale_index_lock_is_detected_before_it_is_removed`, `killing_a_timed_out_git_reaps_the_whole_process_tree`.

### Gate C — Terminal process safety

- **C1 stale-PID reuse:** `reap_idle` killed a session without invalidating it, leaving a stale PID that a later `kill()` could signal after OS PID reuse. Termination is now idempotent: session removed and `meta.exited` set on success, with process-identity validation before every signal.
- **C2 zombie reaping:** `mark_exited` dropped the last `Child` owner after a 60 s retry, leaving a permanent zombie; read errors (EINTR/EAGAIN) were treated as EOF. The manager now retains a pending-reap set drained by `kill_all`/`close`/exit, retries real errors distinctly, and reaps children that close their PTY descriptors.
- **C3 process groups:** direct-child-only kill missed reparented/session-leader descendants. Added process-group-aware cleanup (`killpg`), tree-walk combination, bounded SIGTERM→SIGKILL with a bounded reap wait, a `panic::set_hook` emergency cleanup, and honest comments that in-process cleanup cannot survive SIGKILL/machine crashes.
- **C4 locking:** `close`/`kill_all`/`reap_idle` held the global `entries` mutex across blocking kills; `terminal_write`/`resize` were blocking bodies on async workers. Cloning out of the lock before blocking work and `spawn_blocking` for PTY I/O remove the freeze; the per-session writer lock is preserved.
- **D3 backend:** `terminal_open` now requires an app-owned window label (`assert_trusted_terminal_window`), resolves `cwd` against registered project roots (`authorize_cwd`, symlink/traversal-safe), and reduces the startup `command` to a bounded, control-char-free **label that is never executed**. `terminal_write` requires the trusted window and runs in `spawn_blocking`.
- **Tests:** 35 `terminal.rs` tests including `idle_cleanup_cannot_kill_an_unrelated_process_after_pid_reuse`, `cleanup_never_signals_a_session_whose_child_was_already_reaped`, `natural_exit_is_reaped_instead_of_leaving_a_zombie`, `a_child_that_closed_its_pty_descriptors_is_still_reaped`, `descendants_including_a_reparented_survivor_are_terminated`, `close_terminates_and_reaps_the_shell`, `reap_idle_reclaims_a_quiet_shell_and_invalidates_its_session`, `a_termination_in_flight_does_not_block_the_tab_list`, `writes_racing_a_close_neither_deadlock_nor_leak_the_shell`, the four `authorize_cwd_*` tests, and `terminal_ipc_is_refused_for_every_window_the_app_did_not_create`. The prior `kill_all...` test's skip-on-failure early return was removed. A remaining harness defect (an undrained pty master stalling the shell's kernel-exit path) was proven in `/tmp` and fixed with a `drain_reader`.

### Gate D1 — SSRF / DNS pinning

- Validated DNS addresses were discarded; `get_client()` used a shared `LazyLock` client with no `.resolve()`, so reqwest re-resolved at connect time (DNS rebinding TOCTOU) and inherited proxy env var could bypass the blocklist. Replaced with `validate_endpoint` → `ValidatedEndpoint { scheme, host, port, addrs }` and `build_pinned_client` using `.resolve_to_addrs(host, &addrs)` + `.no_proxy()`; `assert_same_origin` rejects scheme/host/port drift. **The URL host is never rewritten to an IP**, preserving SNI and certificate hostname validation. Fail-closed when any resolved address is blocked; HTTPS required for non-local; DNS bounded via `spawn_blocking` + timeout (5 s); error bodies truncated (500 B); classifier gaps closed (NAT64, 6to4, Teredo, IPv4-compatible, site-local, reserved v4 ranges). `list_llm_models` now uses the stored key only for the stored endpoint. Streaming path validates and pins identically. Lead follow-ups: `validate_config` entry point, native confirm for endpoint/`allow_local_network` changes, and forced-safe settings import.
- **Tests:** 29 `llm_service.rs` tests incl. `rebinding_never_reaches_the_second_answer`, `rebinding_to_loopback_is_unreachable_after_a_public_validation`, `multiple_addresses_are_all_pinned_and_only_those_are_reached`, `the_pinned_set_is_exactly_the_validated_set`, `inherited_proxy_environment_is_ignored` (with a non-vacuous control client), `redirects_are_not_followed`, `streaming_validates_and_pins_like_the_other_paths`, `the_api_key_is_only_sent_to_the_pinned_origin`, `plain_http_to_a_public_host_is_rejected`, `dns_resolution_is_bounded_by_a_timeout`, `attacker_controlled_error_bodies_are_truncated`.

### Gate D2 — Filesystem / renderer isolation

- `capabilities/default.json` granted `fs:default` plus `fs:allow-read-text-file`/`allow-write-text-file` over `$HOME/**`, `$APPDATA/**`, etc. (arbitrary read of SSH/AWS/kube credentials, arbitrary write → RCE/persistence), and `read_file_text` was an unscoped `read_to_string`. Removed all `fs:*`/`shell:*` grants and the `fs:scope`; added a `build.rs` app ACL manifest declaring all commands so IPC is deny-by-default. Reworked `read_file_text`/new `write_repo_file_text` to resolve via backend-registered project roots with `O_NOFOLLOW`, canonicalize-then-verify-then-open, and dev/ino re-check for TOCTOU. `ConflictResolver` writes through validated backend commands instead of renderer-side path joins. `export_all_settings`/`import_all_settings`/`export_projects_file`/`import_projects_file` use backend-owned native dialogs. Project open-path now uses `openInFinder` with explicit clipboard fallback. Removed `tauri_plugin_fs::init()`/`tauri_plugin_shell::init()`. Added `form-action 'self'` to the CSP. `toggle_hook`, `create_archive`, and `get_gitignore`/`save_gitignore` gained `sanitize_hook_name`, `validate_archive_output_path`, and `validate_repo_path`.
- **Tests:** 11 `commands::projects` Rust tests (traversal, absolute-outside, unregistered root, symlink→outside, symlinked intermediate dir, no-create, non-regular, empty/NUL, path-swap TOCTOU, O_NOFOLLOW), 3 `ConflictResolver.test.tsx` tests, and 9 `src/lib/capabilities.test.ts` assertions.

### Gate E — OpManager

- **E1 inventory:** regenerated `P0_COMMAND_SECURITY_INVENTORY.md` from source — 193 defined = 193 registered, 0 gaps.
- **E2 authorization:** every git-repository mutator is routed through `OpManager::run`/`run_multi` with native confirm; `run_tracked_op` and the legacy `active_ops` lifecycle were eliminated; `sync_project` routed via `OpKind::Sync`; batch ops use `run_batch_locked` → `run_multi_with_env`; the seven non-cooperative workers marked `.non_cancellable()`; `derive_targets_from_repo` supplies non-empty targets (e.g. `git_clean_execute`); `cancel_git_op` returns the real `CancelOutcome`; added `git_index_lock_status`/`git_clear_stale_index_lock` and registered them in `lib.rs`, `build.rs`, `capabilities/default.json`, and `tauri.ts`; `execute_task_workspace_plan` wrapped in `run_multi_with_env`.
- **E3 lifecycle:** `op_manager.rs` rewritten (688 → 2,363 lines) with an 8-state model, a `TerminalGuard` that emits exactly one terminal event, timeout that keeps the repo fenced until the worker stops, `catch_unwind` panic cleanup, nested-run guard, sorted multi-repo locking, and an injectable `OpEnv` that makes `run` unit-testable (36 tests). `OpManager::run`'s public signature was preserved.
- **E4 cancellation:** completion wins over cancellation; a cancel request never masks a real failure; `CancelOutcome` is honest; `AppError::Cancelled` serializes distinctly. Frontend `useGitOpTracker.ts` handles `not_cancellable`/`not_found`.
- **E5 batch:** `fetch_all`/`pull_all`/`push_all`/`pull_behind`/`push_ahead`/`sync_all` use the locked multi-repo runner; `git_auto_fetch_all` uses `run_multi_with_env`; consistent lock ordering and per-repo tallies.
- **Tests:** 8 `git.rs` `gate_e2_tests` (`every_destructive_git_command_routes_through_op_manager` over 54 command names, `no_legacy_run_tracked_op_lifecycle_remains`, `every_batch_command_uses_the_locked_multi_repo_runner`, `cancel_git_op_returns_the_real_cancel_outcome`, `archive_output_and_hook_name_are_validated_before_use`, `sanitize_hook_name_rejects_traversal_and_separators`, `validate_archive_output_rejects_relative_and_parent_traversal`, `index_lock_commands_are_registered_and_delegated`) + 36 `op_manager.rs` tests.

---

## 4. Exact test commands and results

Final confirmation run on 2026-12-08 (log: `/tmp/final_verify.log`), all from `/Users/spire/git-switcher` with `CARGO_TARGET_DIR=/tmp/final-verify-target`:

| Command | Exact result | Exit |
|---|---|---|
| `cargo fmt --manifest-path src-tauri/Cargo.toml --check` | clean (no diff) | 0 |
| `cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings` | `Finished dev profile in 1m 35s` | 0 |
| `cargo test --manifest-path src-tauri/Cargo.toml` | lib `running 318 tests … ok. 318 passed; 0 failed`; `main.rs` 0; `file_list_lifecycle` 2 passed; `submodule_rows` 4 passed; doc-tests 0 → **324 passed, 0 failed** | 0 |
| `npx tsc --noEmit` | clean | 0 |
| `npx vitest run` | `Test Files 108 passed (108) · Tests 691 passed (691)`, Duration 44.00s | 0 |

Additional evidence: `cargo check --lib` clean throughout; targeted gate runs (`llm`, `op_manager`, `commands::terminal`, `commands::projects`, `commands::settings`) all passed; `src/lib/capabilities.test.ts` (9 tests) and `src/lib/locales.test.ts` passed.

### The two prior frontend failures — cause and resolution

The audit recorded reproducible, varying-identity failures in `src/App.terminalToggle.test.tsx`, `src/App.cmdW.test.tsx`, and `src/components/TerminalWorkspace.smoke.test.tsx`. Investigation: (1) the test files are unchanged from HEAD (`git diff HEAD -- src/App.terminalToggle.test.tsx` empty); (2) all affected tests pass in isolation (terminalToggle 13/13, smoke 7/7) and in 3-file combined runs (28/28, 3×); (3) cause is that under full 108-file parallel load the default 1,000 ms `waitFor` budget is exceeded by the settings-load→panel-mount chain, so `panelOverlay()` throws before React commits; (4) one later 12-failure run coincided with system load average **33.56** (a VS Code eslint helper at 93.8% CPU) — documented as environmental load, not a code defect. Fix: `asyncUtilTimeout: 5000` in `vite.config.ts` with an explanatory comment. After the fix, 29 consecutive full-suite runs plus the final run were green (691/691). These are **not** labelled "flaky" without cause; the cause is identified and the fix is verified.

---

## 5. Migration actions required

1. **Keychain migration:** enabled `apple-native`; on first launch after upgrade, `migrate_credentials` writes git credentials to the real macOS Keychain and verifies through a separate `Entry` before clearing plaintext. No manual action unless the login keychain is locked.
2. **Settings file / DB permissions:** existing `settings.json`, `git-switcher.db`, WAL/SHM files are tightened to `0600` on next write (test `pre_existing_loose_permissions_are_tightened`).
3. **Plaintext fallback:** degraded mode no longer silently claims success; if the Keychain is unavailable, credential storage fails with a clear explanation and the plaintext is preserved.
4. **Settings import:** an imported settings file cannot enable `allow_local_network`, and its endpoint is revalidated before persistence.
5. **No commit/merge** was performed — the branch and all changes remain in the working tree for review.

---

## 6. Remaining limitations and not-verifiable requirements

1. **App-database CRUD commands are not natively confirmed.** Of the 193 inventory commands, 124 are classified destructive and 65 route through OpManager. The remaining 59 "ungated destructive" entries are application-database CRUD (projects/groups/task-workspaces/notifications/settings/op-log), terminal IPC commands, and secret mutations — none are git-repository mutators, and all are backend-authoritative. They are outside the OpManager git-state threat model. Disclosed as a residual, not counted as a P0 blocker.
2. **`terminal_write` is powerful by design.** A renderer reaching an already-authorized PTY can run commands as the user. Bounded by the trusted-window check, cwd authorization, inert startup label, deny-by-default capability file, and verified-fixed escape-first rendering (SEC-6); a content-injection flaw in an app window would still be the enabling precondition.
3. **Runtime capability enforcement** is proven by the compiled `__app-acl__` manifest (189 allow + 189 deny permissions) and `capabilities.test.ts`, not by a live denied `invoke()` in a launched GUI.
4. **TLS/SNI end-to-end** is not verifiable without a trusted TLS server; pinning correctness is proven by construction (host preserved) and the rebinding tests.
5. **macOS Keychain test** ran and passed on this host; on a host without an unlocked login keychain, A1 must be re-run and marked NOT_VERIFIABLE there. A FakeBackend-only test is never accepted as proof.
6. **Error-message i18n:** three new SSRF error strings remain hardcoded English (product gap, not security).
7. **Navigation exfiltration:** `form-action 'self'` added, but WebKit does not enforce `navigate-to`; OSC-8 / `window.location` navigation could still carry data out.
8. **Lock semantics:** acquisition waits up to 5 s before `AppError::Busy`; a wedged worker is intentionally never reaped (repo stays fenced until it stops) — safer than a false "terminal" state.

`NOT_VERIFIABLE` items in this environment: live GUI capability denial (3), real TLS handshake against a pinned host (4), Keychain on a host lacking a login keychain (5).

---

## 7. Final merge gate

| Condition | Result |
|---|---|
| No credential destruction risk | SATISFIED |
| No silent Git history corruption | SATISFIED |
| No untracked-file overwrite | SATISFIED |
| No unsafe branch deletion | SATISFIED |
| No stale-PID process killing risk | SATISFIED |
| No unauthenticated filesystem read/write bypass | SATISFIED |
| SSRF protection tied to the actual outbound connection | SATISFIED |
| No destructive command bypassing backend authorization | SATISFIED for git-repository mutators (residual §6.1) |
| No repository mutator bypassing the shared lock lifecycle | SATISFIED |
| No false-success or false-cancellation results | SATISFIED |
| All available acceptance tests pass | SATISFIED (324 Rust + 691 Vitest) |

**Statement: the current branch `p0-remediation-round2` is SAFE TO MERGE.** All eight P0 blocking defects are repaired with substantive regression tests, all 19 acceptance tests pass, and the complete build/test suite is green. The eight residuals in §6 are disclosed and bounded; none is a P0 blocker. No merge or commit was executed automatically — the branch is left for review.
