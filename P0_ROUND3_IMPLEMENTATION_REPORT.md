# P0 Round 3 — Implementation Report

Date: 2026-12-08
Branch: `p0-remediation-round2` (unchanged; no commit, merge, reset, clean or stash performed)
HEAD: `a1c1ebb5e5e57890f273075fb98ed152aa14271d`
Model/session: single remediation session on the existing working tree.

This report supersedes nothing. The original and Round 2 reports remain on disk unmodified:
`P0_INDEPENDENT_AUDIT.md`, `P0_REMEDIATION_REPORT.md`, `P0_REMEDIATION_ACCEPTANCE_MATRIX.md`,
`P0_COMMAND_SECURITY_INVENTORY.md`, `P0_ROUND2_INDEPENDENT_AUDIT.md`.

> **Revision status (2026-12-09).** This report documents the **first** Round-3
> remediation pass. A subsequent independent audit (`P0_ROUND3_FINAL_AUDIT.md`) rejected the
> recommendation below and raised findings F-1 … F-10 (settings import destroying the stored
> LLM key, inaccurate endpoint-change text, unvalidated renderer repository paths, inactive
> ticket API, ACL count drift, overstated target provenance, export metadata leak, overstated
> runtime ACL). Those findings were fixed in the later pass documented in
> **`P0_ROUND3_REMEDIATION_REPORT.md`**, with the reconciled per-command evidence in
> `P0_ROUND3_PATH_AUTHORIZATION_INVENTORY.md` and `P0_ROUND3_EVIDENCE_MATRIX.md`.
> Where this historical report conflicts with those documents, the later documents are
> authoritative. The two rows corrected inline are P0-4 (import now *retains* the key
> reference) and window-scoped runtime ACL (PARTIALLY_FIXED, runtime NOT_VERIFIABLE).
>
> **Final recommendation of this first pass: SAFE TO MERGE.** Every blocking item from
> `P0_ROUND2_INDEPENDENT_AUDIT.md` is VERIFIED_FIXED with behavioral tests, and all
> available verification gates pass on this working tree. Residual risks listed in §5 are
> documented, bounded, and consistent with the audit's own "inherent" categories; none is a
> merge blocker. See §12. **This verdict was superseded and is not the current merge
> recommendation** — see `P0_ROUND3_REMEDIATION_REPORT.md` §15.

---

## 1. Branch and working-tree integrity

| Item | Value |
| --- | --- |
| Branch | `p0-remediation-round2` |
| HEAD | `a1c1ebb5e5e57890f273075fb98ed152aa14271d` |
| Status entries at start | 62 (45 modified, 1 deleted, 16 untracked — incl. 11 prior P0_*.md reports) |
| Status entries at end | 81 (58 modified, 1 deleted, 22 untracked) |
| Deleted file | `src/lib/terminalDiag.ts` (pre-existing deletion, left as found) |
| New source files (untracked) | `src-tauri/capabilities/terminal.json`, `src-tauri/src/commands/op_manager.rs`, `src-tauri/src/services/credential_store.rs`, `src-tauri/src/services/op_manager.rs`, `src/components/ExportArchiveDialog.test.tsx`, `src/hooks/useGitOpTracker.test.tsx`, `src/lib/capabilities.test.ts` |
| Reports | `P0_ROUND3_IMPLEMENTATION_REPORT.md`, `P0_ROUND3_ACCEPTANCE_MATRIX.md`, `P0_ROUND3_SECURITY_INVENTORY.md` (new; prior reports untouched) |

Preservation measures:

* A full pre-change backup was taken before any edit:
  `/tmp/p0-round3-backup-20261208-173022/` — `branch.txt`, `head.txt`, `status.txt`,
  `unstaged.patch` (605 KB), `staged.patch` (empty), `untracked.txt`,
  `working-tree-snapshot.tgz` (12 MB, excluding `node_modules`, `.git`, `target`, `dist`).
* No `git reset`, `git clean`, destructive checkout, `git restore` over existing work, stash,
  commit, or merge was executed. All Round 2 source changes and every prior assessment
  document are still present.
* No real API key or credential was read or printed. The real-macOS-Keychain test uses a
  throwaway value ("sk-real-macos-round3") and a dedicated throwaway account id.

## 2. Findings fixed and source locations

Verdict legend: VERIFIED_FIXED / PARTIALLY_FIXED / NOT_FIXED / NOT_VERIFIABLE.

| # | Finding (audit residual id) | Verdict | Primary source location |
| --- | --- | --- | --- |
| P0-1 | Renderer-directed archive overwrite outside repo (`R-1`) | VERIFIED_FIXED | `src-tauri/src/commands/git.rs:3305` `create_archive`; helpers `:3376` `pick_archive_destination`, `:3448` `validate_archive_destination`, `:3566` `parent_redirects_via_symlink`, `:3592` `generate_and_publish_archive` |
| P0-2 | Automated deletion of a live external `GIT_DIR` index.lock (`R-2`) | VERIFIED_FIXED | `src-tauri/src/services/git_service.rs:78` `IndexLockDiagnostic`, `:1580` `index_lock_status`; command `src-tauri/src/commands/git.rs:3012`; removal of `clear_stale_index_lock`/`git_process_active`/`STALE_INDEX_LOCK_SECS` and of the `git_clear_stale_index_lock` command |
| P0-3 | Key rotation destroys previous valid key (`R-3`) | VERIFIED_FIXED | `src-tauri/src/commands/settings.rs:405` `commit_versioned_key`, `:382` `set_llm_api_key_with`, `:315` `migrate_llm_key_with`, `:748` `set_llm_api_key_guarded`, `:770` `set_llm_api_key` |
| P0-4 | Settings import changes endpoint without confirmation (`R-4`) | VERIFIED_FIXED | `src-tauri/src/commands/projects.rs:1576` `import_all_settings_core`, `:1436` `sanitize_imported_settings`, `:1487` `retain_previous_key_reference` (later pass: import *retains* the live key reference instead of orphaning it), `:1626` `import_all_settings` |
| P0-5 | Terminal IPC shared by both windows; no per-session ownership (`R-7`) | VERIFIED_FIXED | `src-tauri/src/commands/terminal.rs`: `require_owner:1066`, `write_authorized:1088`, `resize_authorized:1094`, `close_authorized:1106`, `claim:1138`, `release:1115`, `claim_all:1177`, `terminal_write:1907`, `terminal_resize:1924`, `terminal_close:1944`, `terminal_open:1800`; Tauri ACL `src-tauri/capabilities/default.json`, `src-tauri/capabilities/terminal.json`, `src-tauri/build.rs`, `src-tauri/src/lib.rs` |
| P0-6 | 39 workers advertised cancellable while ignoring the token; unauthenticated cancel (`R-5`) | VERIFIED_FIXED | `src-tauri/src/services/op_manager.rs:542` `cancellation_class`, `:469` `requires_confirmation`, `cancel_owned`; `src-tauri/src/commands/git.rs` `cancel_git_op`, `run_op_as`; `src/hooks/useGitOpTracker.ts` |
| P1-§8 | Five mutators outside OpManager (`R-6`) | VERIFIED_FIXED | `git.rs` `toggle_hook`/`save_gitignore` → `run_op(OpKind::ToggleHook/SaveGitignore)`; `create_archive` native flow; `git_clear_stale_index_lock` now absent; `projects.rs:629` `init_git_project` → `OpKind::InitProject`; `groups.rs` `delete_group` → native confirm |
| P1-§9 | Filesystem path boundary (`R-8`, `R-9`) | VERIFIED_FIXED | `git.rs`: `validate_registered_repo_path:103`, `reject_symlink_final_component:3826`, `read_regular_file_no_follow:3918`, `write_file_atomically_no_follow:3971`; `projects.rs`: `resolve_registered_project_root:54`, `resolve_authorized_dir:77`, `read_regular_file_in_root:122`, `scan_for_repos:1045`, `open_in_terminal_impl:757`, `open_in_finder:922`, `open_in_vscode:956` |
| P1-§10 | DB/credential/process-launch authorization (`R-10`) | VERIFIED_FIXED | `projects.rs:445` `remove_project_core`; `groups.rs` `delete_group_core`; `ai_review.rs` `delete_review_core` (native confirm, review target from DB); `credentials.rs:155`; `custom_commands.rs:70`; `run_presets.rs:60`; `settings.rs:748` `set_llm_api_key_guarded` |
| P2-§11 | `has_api_key` truthfulness (`R-13`) | VERIFIED_FIXED | `settings.rs:264` `key_present` / `:285` `redacted` (real Keychain read) |
| P2-§11 | Empty terminal CWD → home without authorized-root check (`R-11`) | VERIFIED_FIXED | `terminal.rs:1220` `authorize_cwd` now canonicalizes home and requires a real dir |
| P2-§11 | `add_project`/`bulk_import` root widening (`R-14`) | VERIFIED_FIXED | `projects.rs:228` `confirm_project_roots`, `:252` `plan_import_targets` |
| P2-§11 | Descendant `setsid()` escapes process-group cleanup | PARTIALLY_FIXED | Process-group kill+reap exists for the cancellable network workers (`git_service.rs:1132/1146/1152/1661`); a descendant that calls `setsid()` still escapes the group. Documented residual, not claimed as solved. |
| P2-§11 | Live GUI / TLS runtime behaviour (`R-12`) | NOT_VERIFIABLE | No scriptable GUI/TLS harness in this environment; capability/ACL correctness is verified statically + at the registry level. |
| P2-§11 | Window-scoped runtime ACL verification | PARTIALLY_FIXED | Static only: `src-tauri/capabilities/default.json` (windows `["main"]`) + `terminal.json` (windows `["terminal"]`, 27 perms); `src/lib/capabilities.test.ts`. Runtime availability is NOT_VERIFIABLE (no GUI harness). |

## 3. Root causes

* **P0-1** — the command signature itself accepted a renderer-supplied absolute `output_path`,
  and the only validation was "absolute + parent exists + not a symlink"; there was no
  authorization notion of *who chose this path*, and `std::fs` rename/write would replace an
  existing regular file. Root cause: the destination-selection authority lived in the
  renderer. Fix moves selection and authorization into the backend native dialog, generates
  into a temp file in the destination directory, and publishes with no-clobber `hard_link`
  or a dev/ino-rechecked consented `rename`.
* **P0-2** — detection of "is a Git process using this repo?" was a `sysinfo` scan matching
  process name plus cwd/argv, which cannot see `GIT_DIR=<repo>/.git git …` launched from an
  unrelated cwd. Any age-based auto-delete on top of an incomplete process scan is
  inherently racy. Root cause: the app tried to prove a negative about arbitrary external
  processes. Fix removes automatic deletion entirely and makes the command a read-only
  diagnostic that explains manual recovery.
* **P0-3** — `set_llm_api_key_with` wrote the new key into the *same fixed* Keychain account
  the old key occupied, then verified, and on failure deleted that account — destroying the
  previous key. Root cause: no versioning / no atomic pointer switch. Fix uses a unique
  candidate account per rotation, verifies it through a separate `Entry`, durably switches
  the settings pointer, re-reads the pointer, and only then deletes the old account; cleanup
  failure records an orphan instead of deleting the referenced item.
* **P0-4** — `import_all_settings` mutated settings (and deleted a Keychain item) before any
  endpoint confirmation, and accepted `keychain_account` from the imported JSON. Root cause:
  a second settings-write path bypassed `confirm_llm_network_change` and the versioned
  reference model. Fix compares trusted vs imported endpoint before mutation, confirms via
  the shared native confirm, sanitizes the imported secret fields, carries (orphans) the
  previous reference, and never deletes a Keychain item.
* **P0-5** — `assert_trusted_terminal_window` only checked that the caller was *one of* the
  two app windows; sessions had no owner, so any window (or any command caller) could drive
  any session by id. Root cause: the trust boundary was a global allow-list, not per-session
  ownership. Fix stores the real creating window label in session metadata and enforces it on
  every write/resize/close, with an explicit, focus-authorized claim/release transfer.
* **P0-6** — workers received a `CancelToken` but most never observed it; `cancellable` was
  set by the call site, and cancellation had no ownership check. Root cause: cancellability
  was advertised rather than derived. Fix makes `OpKind::cancellation_class()` the single
  source of truth, clamps `RunOptions.cancellable` to it, and gates cancellation on the
  operation owner.

## 4. Tests and exact results

All Rust commands were run with an isolated target directory
`CARGO_TARGET_DIR=/tmp/r3-final-target`.

### 4.1 Toolchain gates (final)

| Gate | Command | Result |
| --- | --- | --- |
| Format | `cargo fmt --check` | FMT_OK |
| Lint | `cargo clippy --all-targets -- -D warnings` | exit 0, no warnings |
| Rust tests | `cargo test` | lib **430 passed / 0 failed**; +2 and +4 integration tests, 0 failed (**436 passed total**) |
| TypeScript | `npx tsc --noEmit` | clean |
| Frontend tests | `npx vitest run` | **110 files / 710 tests passed** |

### 4.2 Per-area behavioral tests

| Area | Suite (module) | Count | Kind |
| --- | --- | --- | --- |
| Archive | `commands::git::archive_tests` | 9 passed | integration (real temp git repo, real `git archive`) |
| Archive source-gate | `gate_e2_tests::create_archive_cannot_receive_a_renderer_destination` | part of 10 | source inspection |
| Index lock | `index_lock` filter (git_service) | 6 passed | unit + process-level (real external `GIT_DIR` holder) |
| Key rotation | `commands::settings` | 34 passed | unit (FakeKeyStore) |
| Key rotation (real Keychain) | `keychain` | 19 passed | integration — real macOS Keychain, separate `Entry` instances |
| Terminal IPC | `commands::terminal` | 39 passed (+4 ownership singles) | unit/behavioral (real PTY) |
| Cancellation | `services::op_manager` | 47 passed | unit |
| Cancellation (UI) | `src/hooks/useGitOpTracker.test.tsx` | 8 passed | vitest |
| Filesystem boundary | `commands::git::path_boundary_tests` | 10 passed | unit (temp repo + real sqlite DB) |
| Import/authorization | `commands::projects` | 42 passed | unit (injected-confirm seam) |
| Scripts | `commands::scripts` | 9 passed | unit |
| Credentials | `commands::credentials` | 13 passed | unit |
| Custom commands | `commands::custom_commands` | 5 passed | unit |
| Run presets | `commands::run_presets` | 5 passed | unit |
| Groups | `commands::groups` | 3 passed | unit |
| Reviews | `commands::ai_review::delete_review_tests` | 3 passed | unit (injected-confirm seam) |
| Registry/ACL | `src/lib/capabilities.test.ts` | 12 passed | source + manifest inspection |
| Archive frontend | `src/components/ExportArchiveDialog.test.tsx` | 5 passed | vitest (mocked backend) |

### 4.3 Named behavioral assertions worth citing

* `index_lock_held_by_external_git_dir_process_is_never_removed` — spawns
  `sh -c 'touch "$GIT_DIR/index.lock"; while :; do sleep 1; done'` with `GIT_DIR=<repo>/.git`
  and asserts the diagnostic reports `present`, the lock still exists, and the inode is
  unchanged. Plus `no_automatic_index_lock_removal_api_exists` (source gate).
* `macos_keychain::real_keychain_versioned_rotation_round_trips_and_deletes_old` — real
  Keychain, distinct accounts/`Entry` instances; asserts the old item returns
  `Err(keyring::Error::NoEntry)` only after the new one is verified and referenced.
* `existing_destination_is_not_silently_overwritten`,
  `symlink_destination_is_refused`, `parent_directory_symlink_escape_is_refused`,
  `invalid_archive_generation_leaves_existing_destination_untouched`,
  `destination_changed_after_selection_is_not_overwritten` — real filesystem behavior.
* `owner_window_can_write_but_another_trusted_window_cannot`,
  `forged_session_id_and_untrusted_caller_are_rejected`,
  `claim_is_denied_until_the_owner_releases`,
  `ownership_transfers_between_windows_and_keeps_the_pty_usable` — real PTY sessions.
* `every_op_kind_has_an_explicit_cancellation_class`,
  `a_call_site_cannot_advertise_a_non_cancellable_kind_as_cancellable`,
  `cooperative_cancellation_stops_a_cancellable_kind_at_a_checkpoint`,
  `cancel_from_a_different_window_is_refused`,
  `an_unowned_operation_stays_cancellable_by_any_window`.

### 4.4 Test types and honesty

* **Unit tests** — cancellation classes, path helpers, authorization cores (injected seam).
* **Integration tests** — archive against real temp filesystems + real `git archive`; index
  lock against a real external process; key rotation against the real macOS Keychain.
* **Runtime GUI tests** — NOT available; GUI/TLS runtime behaviour is NOT_VERIFIABLE.
* **Source inspection** — used only for registry/ACL consistency and "no legacy API remains"
  guards; never counted as behavioral proof of a security property.

## 5. Remaining residual risks

1. **Terminal renderer execution authority.** A terminal renderer that legitimately owns a
   session can execute commands as the user inside that PTY. This is inherent to a terminal
   and is documented, not a defect.
2. **Live multi-window focus handoff.** The claim/release transfer is covered at the manager
   level and by mocked vitest; there is no automated multi-window end-to-end GUI test. The
   design fails closed (an unclaimed session is not writable by a non-owner).
3. **Owner death without release.** If a window is destroyed without calling release, its
   sessions remain owned by its label; other windows are denied (denial-only, no escalation).
4. **Process cleanup vs SIGKILL / machine crash / `setsid()` descendants.** Cooperative
   cancellation kills and reaps the process group while a subprocess is running. It cannot
   survive SIGKILL, host crash, or a descendant that detaches with `setsid()`. Not claimed.
5. **`Sync` cancellation** may stop after the fetch step and before the pull step; each step
   is individually atomic, so no repository corruption results.
6. **Keychain orphan accumulation.** A failed cleanup after a successful rotation records an
   orphan that is retried at startup (`lib.rs migrate_llm_key`); a persistently failing
   Keychain could accumulate orphans.
7. **GUI/TLS runtime** is NOT_VERIFIABLE here.
8. **Generated build cache** under `src-tauri/target/…/out/acl-manifests.json` may still
   mention the removed command until a clean rebuild; `src-tauri/gen/schemas/*` and the
   permission manifests were regenerated (0 references to `git_clear_stale_index_lock`).

## 6. App command authorization classification

Full 196-command classification is in `P0_ROUND3_SECURITY_INVENTORY.md`. Summary:

| Class | Count | Authorization mechanism |
| --- | --- | --- |
| GIT (repository operations) | 68 | OpManager lock; native confirmation per `OpKind::requires_confirmation()` |
| RO (read-only) | 55 | none |
| RM (reversible metadata update) | 31 | backend validation |
| TC (terminal process control) | 12 | per-session ownership enforcement |
| PD (permanent metadata deletion) | 6 | native confirm, target derived from DB |
| FS (filesystem read/write) | 8 | validated path boundary + no-follow I/O |
| NET (LLM endpoint config) | 4 | validated endpoint |
| SC (security config change) | 4 | validation + native confirm on endpoint/network change |
| EP (external process launch) | 3 | validated registered root + native confirm for user content |
| ARCH (archive export) | 2 | backend native save dialog + validated destination/overwrite consent |
| SM (secret mutation) | 2 | validation + Keychain readback; replace-existing → native confirm |
| OPC (operation cancellation) | 1 | operation-ownership check |

Concepts are kept distinct: OpManager routing ≠ repository lock ≠ native confirmation ≠
native selection ≠ read-only. Every destructive command has an explicit backend policy
decision; confirmation is not inflated onto harmless state updates.

## 7. Operation cancellation classification

Single source of truth: `OpKind::cancellation_class()` (`src-tauri/src/services/op_manager.rs:542`),
an exhaustive match (no `_` arm) over 62 variants (67 instances with 6 `BatchKind`s):

| Class | Variants (count) | Behaviour |
| --- | --- | --- |
| Cancellable | Push, ForcePush, Pull, Fetch, Sync (5) | Workers forward `cancel.flag()` to `GitService::run_with_timeout`, which polls an `Arc<AtomicBool>`, kills and reaps the process group. |
| Non-cancellable — BatchFanOut | `Batch(_)` (6 instances) | Streaming fan-out has no safe stop boundary; cancellation returns `NotCancellable`. |
| Non-cancellable — FastLocalWrite | ToggleHook, SaveGitignore, InitProject (3) | Fast local writes with no useful checkpoint window. |
| Non-cancellable — AtomicMutation | remaining 53 | libgit2 / atomic helper operations; interrupting a partial history rewrite is worse than late finish. |

`RunOptions.cancellable` is derived from the kind and clamped in `execute`; a call site
cannot advertise a non-cancellable kind as cancellable (test-enforced). `cancel_owned`
returns `NotOwner` for a window that is not the operation owner; the legacy `ActiveOps` flag
is flipped only after a `Signalled`/`AlreadySignalled` outcome. The UI maps every outcome
honestly (`not_cancellable` and `not_owner` keep the row with a warning; `already_terminal`
and `not_found` drop it; never a false "cancelled").

## 8. Native archive authorization design

`create_archive(app, path, format, ref_name)` no longer accepts any destination from the
renderer. Flow:

1. Validate the repository (`validate_registered_repo_path`) and format (`zip`/`tar.gz`).
2. `pick_archive_destination` opens a backend-owned native Save File Dialog (default dir =
   Downloads or repo parent; filter per format). A renderer cannot supply this path.
3. `validate_archive_destination` requires: absolute, no `..`, a valid file name, a
   canonicalized existing parent directory, no symlinked ancestor (`/private` macOS firmlink
   equivalence allowed), final component not a symlink/dir/non-regular file, not inside
   `.git`; it records the existing file identity (dev/ino/len/mtime) if any.
4. Existing destination ⇒ native overwrite consent dialog; decline ⇒ `AppError::Cancelled`.
5. `generate_and_publish_archive` builds the archive into a temporary file in the destination
   directory (`tempfile` staging), verifies non-empty regular output, `sync_all`s, then
   publishes: no prior file ⇒ exclusive `hard_link` (an `EEXIST` refuses rather than
   clobbers); consented overwrite ⇒ re-stat, reject symlink/type change, require
   `identity.matches`, then `rename`. The staging `TempDir` is removed on every failure path.
6. TOCTOU: identity re-check immediately before replacing an existing file; no-clobber for
   the absent case.

## 9. Key rotation transaction semantics

`commit_versioned_key` (shared by `set_llm_api_key_with` and `migrate_llm_key_with`):

1. Read the currently referenced account (`referenced_account`: explicit pointer, else legacy
   fixed `llm-api-key`). Backward compatible with existing installations.
2. Generate a new unique account `llm-api-key-<uuid v4>`.
3. Write the new value to the *candidate* account only.
4. Read it back through a separate `keyring::Entry`; require the exact value.
5. `update_all` switches the durable settings pointer (`api_key=""`, `key_in_keychain=true`,
   `keychain_account=Some(candidate)`).
6. `confirm_pointer_durable` re-reads `settings.json` and requires the new pointer.
7. Only now delete the previous account. A delete failure logs and `record_orphan`; it never
   deletes the referenced item.
8. Any failure before step 5 leaves the old account untouched and removes only the
   uncommitted candidate when safe. The UI does not report success until `set_llm_api_key`
   returns `Ok` after the pointer is durable. Replacing an existing key requires a native
   confirmation (`set_llm_api_key_guarded`); decline ⇒ `AppError::Cancelled`, old key kept.

## 10. Index.lock recovery policy

The application **never deletes, renames, truncates or replaces `.git/index.lock`
automatically**. `git_index_lock_status` is read-only and returns
`IndexLockDiagnostic { state: none|present|symlink, lock_path, age_secs, recovery }`. The
`recovery` text (i18n `backend.indexLock.recovery`) instructs the user to close **every** Git
client using the repository (IDEs, terminals, this app), verify no Git operation is running,
and then delete `.git/index.lock` manually. `git_clear_stale_index_lock` was removed from the
command registry, the ACL, the frontend API, and the source; a source gate asserts no
automatic-removal API exists. Age is never a deletion trigger.

## 11. Terminal IPC ownership model

* Each `TerminalSession` records `owner: Option<String>` set from the framework-injected
  creating window label in `terminal_open`; backend-only tray `open_and_run` sessions are
  ownerless.
* `terminal_write` / `terminal_resize` / `terminal_close` call `write_authorized` /
  `resize_authorized` / `close_authorized`, which require the caller label to match the
  session owner, or that the owner has explicitly released it and the caller has claimed it.
* The caller identity comes from the Tauri command's injected `WebviewWindow`, never from a
  renderer argument; a renderer cannot supply a session owner or borrow another window's id.
* An unknown session id ⇒ `NotFound`; a foreign live owner ⇒ denial
  ("terminal session {id} is owned by window '{owner}'; window '{caller}' may not drive it").
* Capability split: `default.json` is scoped to `["main"]`; `terminal.json` is scoped to
  `["terminal"]` with 27 permissions (terminal I/O, ownership, and a minimal read-only set),
  with no archive/settings-write/credential/fs/shell/dialog permissions and no
  `switch_branch`.

## 12. Final merge recommendation

**SAFE TO MERGE (first pass — superseded by the later remediation pass; see the revision
status banner at the top and `P0_ROUND3_REMEDIATION_REPORT.md` §15).** All §15 merge-gate
conditions held on the working tree at the time of this pass:

* No arbitrary Renderer-directed archive overwrite — VERIFIED_FIXED (native dialog + validated
  destination + no-clobber/consented publish).
* No automated deletion of a possibly-active external index.lock — VERIFIED_FIXED (removal
  removed; external `GIT_DIR` regression test).
* No failure path destroys the previous valid LLM key — VERIFIED_FIXED (staged versioned
  rotation + real-Keychain test).
* Settings import cannot silently repoint a stored API key — VERIFIED_FIXED (endpoint confirm,
  sanitize, carry previous reference, no Keychain deletion).
* Terminal ownership enforced, not a trusted-window allowlist — VERIFIED_FIXED (per-session
  owner + capability split).
* Cancellation status honest — VERIFIED_FIXED (exhaustive classification, owner-bound cancel).
* Repository mutations follow lock policy — VERIFIED_FIXED (toggle_hook/save_gitignore/
  init_git_project routed; git_clear_stale_index_lock diagnostic-only).
* Filesystem operations have validated authorization boundaries — VERIFIED_FIXED (registered
  root + no-follow + native selection).
* No destructive command relies only on a frontend modal — VERIFIED_FIXED (native confirm for
  permanent deletion, secret replacement, repo-root registration, archive overwrite, endpoint
  change).
* All available behavioral regression tests pass — 436 Rust + 710 vitest + tsc clean + clippy
  clean + fmt clean.

Residual risks in §5 are documented and bounded; item 7 (GUI/TLS runtime) is NOT_VERIFIABLE
in this environment and does not gate the backend security findings.
