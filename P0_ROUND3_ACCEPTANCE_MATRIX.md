# P0 Round 3 — Acceptance Matrix

Branch `p0-remediation-round2`, HEAD `a1c1ebb5e5e57890f273075fb98ed152aa14271d`.
No commit/merge performed. Verdicts: VERIFIED_FIXED / PARTIALLY_FIXED / NOT_FIXED / NOT_VERIFIABLE.

Legend for "Proof": U = unit, I = integration (real FS/Keychain/process), S = source
inspection, G = runtime GUI (none available), N = NOT_VERIFIABLE.

## P0-1 — Secure archive creation

| Requirement | Verdict | Proof | Evidence |
| --- | --- | --- | --- |
| Renderer must not supply destination | VERIFIED_FIXED | U+S | `create_archive(app,path,format,ref_name)` (`git.rs:3305`); `gate_e2_tests::create_archive_cannot_receive_a_renderer_destination`; `ExportArchiveDialog.test.tsx` asserts 2-arg call |
| Destination selected via native dialog | VERIFIED_FIXED | I+S | `pick_archive_destination` (`git.rs:3376`) |
| Backend validates selected destination | VERIFIED_FIXED | I | `validate_archive_destination` (`git.rs:3448`); `archive_tests` |
| Reject symlink targets | VERIFIED_FIXED | I | `symlink_destination_is_refused` |
| Canonicalize/validate parent dir | VERIFIED_FIXED | I | `parent_directory_symlink_escape_is_refused`; `destination_with_missing_parent_is_rejected` |
| Explicit overwrite consent | VERIFIED_FIXED | I | `existing_destination_is_not_silently_overwritten`; consent in `create_archive` |
| Do not overwrite if selection changed | VERIFIED_FIXED | I | `destination_changed_after_selection_is_not_overwritten` |
| Generate to temp in destination dir | VERIFIED_FIXED | I | `generate_and_publish_archive` (`git.rs:3592`) `tempdir_in(parent)` |
| Publish only after success | VERIFIED_FIXED | I | hard_link/rename after `sync_all`; `invalid_archive_generation_leaves_existing_destination_untouched` |
| Clean temp on every failure | VERIFIED_FIXED | I | `staging_leftovers()` assertions in `archive_tests` |
| Valid external destination works | VERIFIED_FIXED | I | `exports_zip_to_an_external_destination`, `exports_tar_gz_to_an_external_destination` |
| Renderer cannot bypass selection flow | VERIFIED_FIXED | U+S | frontend test + source gate |
| Preserve export UX | VERIFIED_FIXED | I | dialog cancel = silent no-op; success reports backend path |

## P0-2 — Index.lock safety

| Requirement | Verdict | Proof | Evidence |
| --- | --- | --- | --- |
| `git_index_lock_status` read-only | VERIFIED_FIXED | I | `index_lock_status` (`git_service.rs:1580`) |
| Automatic deletion removed | VERIFIED_FIXED | S+I | no `clear_stale_index_lock`/`git_process_active`; `no_automatic_index_lock_removal_api_exists` |
| Clear command read-only or removed | VERIFIED_FIXED | S | `git_clear_stale_index_lock` removed from registry/ACL/frontend |
| Explain recovery to user | VERIFIED_FIXED | U | `backend.indexLock.recovery` in `IndexLockDiagnostic` |
| Explain all Git clients must close | VERIFIED_FIXED | U | same recovery text ("close every Git client") |
| Never delete based on age | VERIFIED_FIXED | I | `index_lock_diagnostic_never_removes_an_old_lock` |
| Never rename/truncate/replace | VERIFIED_FIXED | S | no such call exists |
| External `GIT_DIR` live process refused | VERIFIED_FIXED | I | `index_lock_held_by_external_git_dir_process_is_never_removed` |

## P0-3 — Transactional key rotation

| Requirement | Verdict | Proof | Evidence |
| --- | --- | --- | --- |
| Preserve existing reference | VERIFIED_FIXED | U | `referenced_account` (`settings.rs:32`) |
| Unique new item id | VERIFIED_FIXED | U | `new_account_id` UUIDv4 |
| Write to separate item | VERIFIED_FIXED | U+I | `commit_versioned_key` (`settings.rs:405`) |
| Separate Entry readback | VERIFIED_FIXED | U+I | verify step |
| Verify exact value | VERIFIED_FIXED | U | mismatch ⇒ restore |
| Update durable reference | VERIFIED_FIXED | U | `commit_versioned_key` Stage 3 via the locked `commit_settings` pointer switch |
| Confirm persistence | VERIFIED_FIXED | U | `confirm_pointer_durable` (`settings.rs:473`) |
| Only then delete previous | VERIFIED_FIXED | U+I | real-Keychain test asserts old `NoEntry` after |
| Failure ⇒ old untouched, candidate cleaned | VERIFIED_FIXED | U | `declining_a_replacement_keeps_the_previous_key` etc. |
| Cleanup failure ⇒ orphan, never delete referenced | VERIFIED_FIXED | U | `record_orphan` (`settings.rs:495`) |
| Backward compatible legacy account | VERIFIED_FIXED | U | `referenced_account` legacy branch |
| Migration write→verify→switch→clear | VERIFIED_FIXED | U | `migrate_llm_key_with` (`settings.rs:315`) |
| Never clear plaintext before durable | VERIFIED_FIXED | U | order enforced in `commit_versioned_key` |
| UI not updated until committed | VERIFIED_FIXED | U | `set_llm_api_key` returns Ok after pointer durable |
| Tests: create/replace/write-fail/readback-fail/mismatch/persist-fail/old-key/restart/cleanup/migration | VERIFIED_FIXED | U | 34 `commands::settings` tests incl. 4 guarded + 15 versioned |
| ≥1 real macOS Keychain integration test, separate Entries | VERIFIED_FIXED | I | `macos_keychain::real_keychain_versioned_rotation_round_trips_and_deletes_old` (19 keychain tests) |

## P0-4 — Import endpoint confirmation

| Requirement | Verdict | Proof | Evidence |
| --- | --- | --- | --- |
| Compare trusted vs imported endpoint | VERIFIED_FIXED | U | `import_all_settings_core` (`projects.rs:1576`) |
| Detect before any mutation | VERIFIED_FIXED | U | confirm precedes the locked `commit_settings_guarded` write |
| Validate proposed endpoint | VERIFIED_FIXED | U | `LlmService::validate_config` |
| Native confirmation on change | VERIFIED_FIXED | U | `confirm_llm_network_change` (`settings.rs:633`) |
| Decline ⇒ no settings/Keychain change | VERIFIED_FIXED | U | `declined_endpoint_change_leaves_settings_and_key_reference_untouched` |
| Always force `allow_local_network=false` | VERIFIED_FIXED | U | `sanitize_imported_settings` (`projects.rs:1436`) |
| Only dedicated flow may enable local network | VERIFIED_FIXED | U | security-config path only |
| Preserve previous key+endpoint on failure | VERIFIED_FIXED | U | restore `previous` |
| No import may **silently** redirect a stored API key | VERIFIED_FIXED | U | Invariant: a stored key may be reused with a different endpoint only after explicit backend-enforced confirmation for that exact endpoint transition. `import_all_settings_core` (`projects.rs:1576`) confirms only on a real endpoint change and re-checks the persisted endpoint (`confirm_persisted_endpoint`); tests `endpoint_change_requires_informed_consent_and_keeps_the_key`, `stale_confirmation_cannot_authorize_a_changed_endpoint` |
| Import cannot delete a stored key (policy) | VERIFIED_FIXED | U | `delete_stored_api_key: true` is rejected before any mutation (`import_that_requests_key_deletion_is_rejected`); missing key ≠ deletion consent; no Keychain deletion call exists in the import path |

## P0-5 — Terminal IPC trust boundary

| Requirement | Verdict | Proof | Evidence |
| --- | --- | --- | --- |
| Bind session to creator window | VERIFIED_FIXED | U+I | `owner` set at `terminal_open:1800` |
| Store owner in metadata | VERIFIED_FIXED | U | `SessionMeta.owner` |
| write/resize/close verify ownership | VERIFIED_FIXED | U | `write_authorized:1088`, `resize_authorized:1094`, `close_authorized:1106` |
| No trust in renderer label/owner | VERIFIED_FIXED | U | identity from injected `WebviewWindow` |
| Deny other windows | VERIFIED_FIXED | U | `owner_window_can_write_but_another_trusted_window_cannot` |
| Restrict IPC per terminal context | VERIFIED_FIXED | S | `terminal.json` scoped `["terminal"]` |
| Verify availability in running app | PARTIALLY_FIXED | S | ACL/capabilities verified statically + manifest-level; no live GUI harness (G unavailable) |
| Session id alone insufficient | VERIFIED_FIXED | U | `forged_session_id_and_untrusted_caller_are_rejected` |
| Preserve intended UI | VERIFIED_FIXED | I | 39 terminal tests; both windows share sessions via claim/release |
| Explicit transfer only if designed/authorized | VERIFIED_FIXED | U | `claim_is_denied_until_the_owner_releases`; `ownership_transfers_between_windows_and_keeps_the_pty_usable` |
| Renderer cannot obtain ownership via args | VERIFIED_FIXED | U | command signature has no owner param |
| Document residual RCE-as-user | VERIFIED_FIXED | S | §5 of implementation report |

## P0-6 — Cancellation honesty

| Requirement | Verdict | Proof | Evidence |
| --- | --- | --- | --- |
| Source-generated inventory of all workers | VERIFIED_FIXED | S | `cancellation_class()` exhaustive match (`op_manager.rs:542`); `every_op_kind_has_an_explicit_cancellation_class` |
| Classify each (cooperative/non-cancellable/misadvertised) | VERIFIED_FIXED | U | 5 Cancellable / 6 BatchFanOut / 3 FastLocalWrite / 53 AtomicMutation |
| Non-cancellable ⇒ `.non_cancellable()` + `NotCancellable` | VERIFIED_FIXED | U | `cancel_owned` order; `cancel_outcome_names_are_stable_for_the_ui` |
| UI no false cancelled state | VERIFIED_FIXED | U | `useGitOpTracker.test.tsx` (8) |
| Cooperative checkpoints at safe boundaries | VERIFIED_FIXED | U | `cooperative_cancellation_stops_a_cancellable_kind_at_a_checkpoint` |
| Never corrupt repo mid multi-step | VERIFIED_FIXED | U | only network ops cancellable; each step atomic |
| Terminate + reap subprocess trees | VERIFIED_FIXED | I | process-group kill in `git_service.rs:1132/1146/1152/1661` |
| Distinguish success/failure/cancel/timeout | VERIFIED_FIXED | U | `OpState` + `CancelOutcome` |
| Bind cancel to ownership; reject unauthorized | VERIFIED_FIXED | U | `cancel_from_a_different_window_is_refused`; `cancel_git_op` uses `cancel_owned` |
| Acceptance: nothing advertised cancellable if it ignores cancel | VERIFIED_FIXED | U | `a_call_site_cannot_advertise_a_non_cancellable_kind_as_cancellable` |

## P1 §8 — Mutation routing

| Requirement | Verdict | Proof | Evidence |
| --- | --- | --- | --- |
| `git_clear_stale_index_lock` diagnostic-only | VERIFIED_FIXED | S | command removed |
| `toggle_hook` path validation + repo lock | VERIFIED_FIXED | U | `run_op(OpKind::ToggleHook)` + `validate_registered_repo_path` |
| `init_git_project` lock | VERIFIED_FIXED | S | `ops.run(OpKind::InitProject)` (`projects.rs:629`) |
| `save_gitignore` path validation + lock | VERIFIED_FIXED | U | `run_op(OpKind::SaveGitignore)` + `write_file_atomically_no_follow` |
| `create_archive` native flow | VERIFIED_FIXED | I | §P0-1 |
| Re-scan every registered command | VERIFIED_FIXED | S | 196 classified, 0 unclassified (`P0_ROUND3_SECURITY_INVENTORY.md`) |
| Separate the five concepts | VERIFIED_FIXED | S | inventory concept table |
| Review `OpKind::requires_confirmation()` | VERIFIED_FIXED | S | `op_manager.rs:469`; explicit 39 destructive kinds + `Batch` |
| Targets from backend state | VERIFIED_FIXED | U | confirmations derive target from DB row |
| Don't inflate confirmations | VERIFIED_FIXED | S | reversible updates stay validation-only |

## P1 §9 — Filesystem boundaries

| Command family | Verdict | Proof | Evidence |
| --- | --- | --- | --- |
| `get_hook_content` / `toggle_hook` / `list_hooks` | VERIFIED_FIXED | U | `read_regular_file_no_follow`, `reject_symlink_final_component`; `hook_reads_refuse_a_symlinked_hook`, `hook_resolution_refuses_a_symlinked_hooks_directory` |
| `get_gitignore` / `save_gitignore` | VERIFIED_FIXED | U | `gitignore_read_refuses_a_symlink`, `gitignore_write_refuses_a_symlink_and_leaves_the_target_untouched` |
| `get_readme_preview` | VERIFIED_FIXED | U | `readme_preview_refuses_a_symlinked_readme` |
| `list_project_scripts` | VERIFIED_FIXED | U | `commands::scripts` (9) |
| `scan_directory_for_repos` | VERIFIED_FIXED | U | backend native pick; `scan_never_follows_symlinks_out_of_the_selected_root` |
| `import_workspace` | VERIFIED_FIXED | U | native file pick; `importWorkspace(null)` on cancel |
| `init_git_project` | VERIFIED_FIXED | U | `add_project_requires_explicit_authorization` + root confirm |
| `create_archive` | VERIFIED_FIXED | I | §P0-1 |
| `open_in_terminal`/`open_in_finder`/`open_in_vscode` | VERIFIED_FIXED | U | `open_targets_refuse_a_symlink_that_escapes_the_project`, `opening_a_path_never_executes_a_file_inside_it` |
| Registered root canonicalization/reject traversal/final symlink | VERIFIED_FIXED | U | `path_boundary_tests` (10) |

## P1 §10 — DB / process authorization

| Area | Verdict | Proof | Evidence |
| --- | --- | --- | --- |
| `remove_project` native confirm, DB target | VERIFIED_FIXED | U | `remove_project_core` (`projects.rs:445`) |
| `delete_group` native confirm, DB target | VERIFIED_FIXED | U | `commands::groups` (3) |
| `delete_review` native confirm, DB target | VERIFIED_FIXED | U | `delete_review_core` (`ai_review.rs`); 3 tests |
| `clear_notifications` policy | VERIFIED_FIXED | S | backend validation only (ephemeral, justified) |
| credential create/update/delete | VERIFIED_FIXED | U | `delete_git_credential` confirm (`credentials.rs:155`); 13 tests |
| custom-command CRUD | VERIFIED_FIXED | U | `custom_commands.rs:70`; 5 tests |
| run-preset CRUD | VERIFIED_FIXED | U | `run_presets.rs:60`; 5 tests |
| external process launch | VERIFIED_FIXED | U | §P1-§9 open_* |
| project registration / bulk import | VERIFIED_FIXED | U | `confirm_project_roots` native dialog |
| settings security fields | VERIFIED_FIXED | U | `set_llm_api_key_guarded`; endpoint confirm |
| Explicit policy documented | VERIFIED_FIXED | S | `P0_ROUND3_SECURITY_INVENTORY.md` |

## P2 §11 — Residuals

| Item | Verdict | Evidence |
| --- | --- | --- |
| `get_hook_content` final-component symlink | VERIFIED_FIXED | `read_regular_file_no_follow` |
| Root widening `add_project`/`bulk_import` | VERIFIED_FIXED | `confirm_project_roots`, `plan_import_targets` |
| Empty terminal CWD → home authorized | VERIFIED_FIXED | `authorize_cwd:1220` + test |
| Descendant `setsid()` escape | PARTIALLY_FIXED | group kill only; documented, not claimed |
| `has_api_key` real Keychain | VERIFIED_FIXED | `key_present`/`redacted` (`settings.rs:264/285`) |
| Window-scoped runtime ACL | PARTIALLY_FIXED | Static ACL/manifest verified (`default.json` 216 / `terminal.json` 27 / `acl-manifests.json` 392); no GUI harness or live multi-window runtime test exists, so runtime window-scoped authorization is NOT_VERIFIABLE |
| Stale comments/docs | VERIFIED_FIXED | updated in edited modules; `git_clear_stale_index_lock` refs gone from source |
| Keychain orphan cleanup | VERIFIED_FIXED | `record_orphan` + startup retry |
| Do not claim SIGKILL/crash survival | VERIFIED_FIXED | documented residual |

## Verification requirements (§13)

| Gate | Result |
| --- | --- |
| `cargo fmt --check` | FMT_OK |
| `cargo clippy --all-targets -- -D warnings` | exit 0 |
| `cargo test` | previous revision: 444 lib + 2 + 4 integration = 450 passed; consistency pass: 447 + 2 + 4 = 453 passed; **after the Stage 4 closure: 451 lib + 2 + 4 = 457 passed, 0 failed** |
| `npx tsc --noEmit` | clean |
| `npx vitest run` | 110 files / 710 tests passed |
| Isolated Cargo target | `CARGO_TARGET_DIR=/tmp/r3-final-target` |
| Real macOS Keychain tests | run and passed (19) |
| Real process-level Git lock test | `index_lock_held_by_external_git_dir_process_is_never_removed` |
| Real archive integration tests | `archive_tests` (9) on real temp filesystems |

## Deliverables (§14)

| File | Status |
| --- | --- |
| `P0_ROUND3_IMPLEMENTATION_REPORT.md` | Created |
| `P0_ROUND3_ACCEPTANCE_MATRIX.md` | Created (this file) |
| `P0_ROUND3_SECURITY_INVENTORY.md` | Created |
| Prior reports overwritten | No |

## Final gate (§15)

**SAFE TO MERGE (after the Round 3 remediation pass documented below).** The original
Round 3 gate was wrong: the F-1 key-destruction path was a merge blocker. It is now fixed and
covered by behavioral tests. Remaining PARTIALLY_FIXED items are (a) runtime GUI
command-availability/window-scoped ACL verification (no GUI harness; static verification only)
and (b) `setsid()` descendant cleanup (inherent, documented, not claimed).

---

## Round 3 remediation pass — audit findings F-1 … F-10

This section supersedes the earlier gate verdict. It records the implementation and evidence
produced after `P0_ROUND3_FINAL_AUDIT.md` (which was NOT SAFE TO MERGE).

| ID | Requirement | Implementation | Evidence | Test name(s) | Status | Remaining limitation |
|---|---|---|---|---|---|---|
| F-1 | Settings import must never silently destroy a previously valid API key | `carry_previous_key_reference` replaced by `retain_previous_key_reference`; import no longer touches the Keychain and never orphans the live account; startup cleanup keeps the referenced item | `src-tauri/src/commands/projects.rs`; U | `same_endpoint_import_preserves_the_previous_key`, `legacy_fixed_account_key_survives_import_and_startup_migration`, `startup_cleanup_only_retires_orphaned_items` | VERIFIED_FIXED | Keychain/settings update is staged, not atomic (R-07) |
| F-2 | Endpoint-change confirmation must match actual behavior | `confirm_llm_network_change` passes `from`/`to`; locale text says the key is kept and reused, not deleted; local-network variant discloses plain-HTTP reuse | `settings.rs`, `locales/en.json`, `locales/zh-CN.json`; U | `endpoint_change_requires_informed_consent_and_keeps_the_key`, `declined_endpoint_change_leaves_settings_and_key_reference_untouched` | VERIFIED_FIXED | Dialog rendering itself NOT_VERIFIABLE (R-11) |
| F-3 | Destructive confirmation must name the canonical repository | `build_confirm_body(title, description, repos, targets)` emits a `Repository:` list; both call sites pass canonical paths | `commands/op_manager.rs`, `services/op_manager.rs`; U | `destructive_confirmation_body_names_the_canonical_repository`, `multi_repository_confirmation_lists_every_repository`, `confirmation_body_never_drops_targets_without_saying_so` | VERIFIED_FIXED | — |
| F-4 | Ticket registration/consumption must be honest | No call site consumes a ticket; native confirmation inside `execute` is the enforced boundary | S | — | PARTIALLY_FIXED | Ticket API still inactive (R-01); documented, not claimed |
| F-5 | ACL permission count must be accurate | Documentation corrected to 392 (196 allow + 196 deny) | S | — | VERIFIED_FIXED | — |
| F-6 | Renderer-supplied repository paths must be validated | 27 read-only Git commands, 4 AI commands, 29 previously `validate_repo_path`-only mutators and 28 routed mutators now require a registered project; file arguments confined with `resolve_repo_relative`. Inventory reconciled against source: **120** path-argument commands = **108 gated** (88 hardened here + 20 pre-existing) + **12 documented exceptions** | `commands/git.rs`, `commands/ai_review.rs`; I+S | `an_unregistered_repository_is_refused`, `a_symlink_cannot_widen_the_registered_root`, `file_arguments_must_stay_inside_the_repository`, `read_only_repository_commands_check_the_registered_root`, `mutating_repository_commands_check_the_registered_root` | VERIFIED_FIXED | 12 documented non-filesystem exceptions (R-09/R-10/R-12); per-command table in `P0_ROUND3_PATH_AUTHORIZATION_INVENTORY.md` |
| F-7 | Command/classification counts must be consistent | Verified from call sites: 196 commands; GIT class 68; routed GIT 66; +2 outside GIT (`init_git_project`, `save_gitignore`) = **68 routed**; 0 mutating repository commands outside OpManager; SM is write-only | S | `P0_ROUND3_PATH_AUTHORIZATION_INVENTORY.md` §"OpManager routing totals" | VERIFIED_FIXED | — |
| F-8 | Target provenance claims must be per-operation | Per-operation table; no global claim | S | — | VERIFIED_FIXED | Some targets are renderer-supplied but confirmation-gated (R-02) |
| F-9 | Export must not leak Keychain internals | `build_export_data` clears `api_key`, `key_in_keychain`, `keychain_account`, orphan ledger; `delete_stored_api_key` is default/skipped so the format is unchanged | `commands/projects.rs`; U | `export_payload_carries_no_key_or_keychain_metadata` | VERIFIED_FIXED | — |
| F-10 | Acceptance matrix must not overstate runtime ACL | Window-scoped runtime ACL row changed to PARTIALLY_FIXED with the runtime part NOT_VERIFIABLE; verification numbers updated | this file | — | VERIFIED_FIXED | Runtime GUI verification unavailable (R-03) |
| F-11 | Endpoint confirmation must be a locked compare-and-commit (final consistency pass) | `commit_settings_guarded(expected_endpoint, build)` holds `Mutex<AppSettings>` across persisted-read → endpoint compare → `build(&current)` → `save` → memory replace; used by `update_settings`, `update_settings_partial`, `import_all_settings_core` (+rollback). `commit_settings` backs `commit_versioned_key` Stage 3, `record_orphan`, orphan cleanup | `src-tauri/src/commands/settings.rs`, `commands/projects.rs`; U+S | `guarded_commit_rejects_a_stale_expected_endpoint`, `guarded_commit_keeps_a_key_rotated_after_the_snapshot`, `import_keeps_the_key_reference_current_at_commit_time` (+ mutation check) | VERIFIED_FIXED | `commit_versioned_key` Stage 4 storage-failure rollback still uses `update_all` (R-15) |
| F-12 | Stage 4 rollback must not restore a stale full snapshot over newer state (SettingsStore concurrency closure) | `update_all` is `#[cfg(test)]`-only; Stage 4 calls `rollback_key_pointer` → `commit_settings_if`, which re-checks under the lock that the pointer is still the candidate, restores only `api_key`/`key_in_keychain`/`keychain_account`, keeps the newer endpoint/ledger, and keeps the candidate when the rollback cannot persist | `src-tauri/src/commands/settings.rs`; U+S | `stage_four_rollback_keeps_a_newer_writers_pointer`, `stage_four_rollback_restores_only_the_key_reference`, `stage_four_rollback_keeps_the_candidate_when_it_cannot_be_saved`, `stage_four_rollback_never_restores_a_full_snapshot` (+ mutation check) | VERIFIED_FIXED | cross-process writes and the racing-rotation item leak remain documented residuals |

### Evidence reconciliation (documentation-only revision)

* **P0-4 invariant restated:** no settings import may *silently* redirect a stored API key; a
  stored key may be reused with a different endpoint only after explicit backend-enforced
  confirmation for that exact endpoint transition. Deletion policy: a missing key in an
  import is not deletion consent, import cannot delete a Keychain item,
  `delete_stored_api_key: true` is rejected before mutation, and deletion/replacement is only
  possible through the dedicated confirmed settings flow.
* **F-6 arithmetic corrected to 120 = 108 + 12** (88 hardened in this pass + 20 pre-existing
  gated + 12 documented exceptions). The earlier "117 = 106 + 11" is withdrawn: three gated
  commands (`ai_review_streaming`, `generate_commit_msg`, `terminal_open`) had been missed by
  the extractor and "11" counted rows rather than commands. The former 18-command gap was an
  artifact of subtracting the 88 from the wrong gated total; the correct remainder is 20, and
  every one of those commands is listed in `P0_ROUND3_PATH_AUTHORIZATION_INVENTORY.md`.
* **Routing totals verified from call sites:** 196 registered; 68 GIT-class entries; 66 routed
  GIT; +2 outside GIT (`init_git_project` via direct `ops.run`, `save_gitignore` via `run_op`)
  = 68 routed; 0 mutating repository commands outside OpManager (128 non-routed commands
  scanned).
* **F-11 (new, final consistency pass):** the endpoint confirmation was a check outside the
  settings lock followed by a separate `update_all` write after an `await`, so a concurrent
  writer could lose a completed key rotation (pointer to a deleted Keychain item) or have its
  endpoint silently reverted. Fixed with a single-lock compare-and-commit; three deterministic
  regression tests added and a mutation check confirms they catch the pre-fix behaviour. This
  plus the Stage 4 closure (`commit_settings_if` / `rollback_key_pointer`) are the production
  changes; the Rust suite was re-run (457 passed).

### Round 3 remediation gate

| Gate item | Result |
|---|---|
| `cargo fmt --check` | exit 0 |
| `cargo clippy --all-targets -- -D warnings` | exit 0 |
| `cargo test` | 451 lib + 2 + 4 integration = 457 passed, 0 failed (after the Stage 4 closure) |
| `cargo test --lib guarded_commit` | 2 passed, 0 failed |
| `cargo test --lib import_keeps_the_key_reference_current_at_commit_time` | 1 passed, 0 failed |
| `npx tsc --noEmit` | exit 0 (no frontend change this revision; previous pass) |
| `npx vitest run` | 110 files / 710 tests passed (no frontend change this revision; previous pass) |
| Live GUI / multi-window runtime authorization | NOT_VERIFIABLE |

**Final recommendation: SAFE TO MERGE, with the documented residuals above (F-4 ticket API
inactive, runtime GUI NOT_VERIFIABLE, helper-level behavioral coverage for the 88 hardened
path commands, `commit_versioned_key` Stage 4 rollback outside the locked commit).**
