# P0 Round 3 — Final Evidence Matrix

Branch `p0-remediation-round2`, HEAD `a1c1ebb5e5e57890f273075fb98ed152aa14271d`. Audit-only; no source or test
modified. Evidence types: **U** unit (behavioral, in-process), **I** integration (real FS / real subprocess /
real macOS Keychain), **S** static/source inspection, **G** runtime GUI (none available → any G claim is
NOT_VERIFIABLE), **N** not verifiable here.

Verification commands re-run by this audit with `CARGO_TARGET_DIR=/tmp/r3-audit-target`:
`cargo fmt --check` → exit 0; `cargo clippy --all-targets -- -D warnings` → exit 0; `cargo test` → lib
**430 passed / 0 failed** + 2 + 4 integration passed; `npx tsc --noEmit` → clean; `npx vitest run` → **110 files /
710 tests passed**.

## §15 merge gates

| # | Merge gate | Verdict | Evidence type | Exact evidence / tests |
| --- | --- | --- | --- | --- |
| 1 | No arbitrary renderer-directed archive overwrite | VERIFIED_FIXED | I + S | `create_archive(app,db,path,format,ref_name)` no output path (`git.rs:3305-3311`); `validate_archive_destination` (`git.rs:3448`); I: `exports_zip_to_an_external_destination`, `exports_tar_gz_to_an_external_destination`, `existing_destination_is_not_silently_overwritten` (asserts file bytes unchanged), `symlink_destination_is_refused`, `parent_directory_symlink_escape_is_refused`, `destination_changed_after_selection_is_not_overwritten`, `invalid_archive_generation_leaves_existing_destination_untouched` |
| 2 | No automated deletion of a possibly-active external Git index.lock | VERIFIED_FIXED | I + S | removal command + `git_process_active` + age constant absent from `src-tauri/src`; S: `no_automatic_index_lock_removal_api_exists`; I: `index_lock_held_by_external_git_dir_process_is_never_removed` (spawns `sh -c 'touch "$GIT_DIR/index.lock"; while :; do sleep 1; done'`, asserts `state=="present"`, lock exists, inode unchanged), `index_lock_diagnostic_never_removes_an_old_lock` |
| 3 | No failure path destroys the previous valid LLM API key | VERIFIED_FIXED (failure paths only) | U + I | `commit_versioned_key` stages/verifies/pointer/durable/delete (`settings.rs:405`); U: `candidate_write_failure_preserves_the_old_key`, `readback_error_preserves_the_old_key`, `readback_mismatch_preserves_the_old_key`, `settings_persistence_failure_preserves_the_old_key`, `declining_a_replacement_keeps_the_previous_key`; I: `macos_keychain::real_keychain_versioned_rotation_round_trips_and_deletes_old`. **Note: the success path of settings import destroys the key — see gate 4a / F-1.** |
| 4 | Settings import cannot silently repoint a stored API key | VERIFIED_FIXED | U | `sanitize_imported_settings` clears `api_key`/`key_in_keychain`/`keychain_account`/ledger (`projects.rs:1436`); `carry_previous_key_reference` only orphans (`:1487`); tests `imported_settings_never_carry_secrets_or_network_opt_ins`, `legacy_keychain_reference_is_orphaned_on_import`, `an_inbound_settings_object_cannot_touch_the_keychain_pointer` |
| 4a | Import must not destroy the user's stored key without consent | **NOT_FIXED** | U + S | F-1: `carry_previous_key_reference` always orphans (`projects.rs:1487-1496`); `lib.rs:77` → `settings.rs:315` → `cleanup_orphaned_keychain_items_with:542` deletes it at startup; tests `unchanged_endpoint_import_orphans_the_previous_key_instead_of_deleting_it`, `legacy_keychain_reference_is_orphaned_on_import` codify the orphan. **BLOCKER.** |
| 4b | Endpoint-change confirmation describes what happens to the stored key | **PARTIALLY_FIXED** | S | F-2: retained-key flows are accurate (`backend.ai.confirmNetworkChangeEndpoint`), but import clears the key while the same text says it "will be sent to a new endpoint" (`settings.rs:655-665`, `projects.rs:1436`). |
| 5 | Terminal ownership is enforced, not merely a trusted-window allowlist | VERIFIED_FIXED | U + I + S | `SessionMeta.owner` set from injected `WebviewWindow` in `terminal_open` (`terminal.rs:1800`); `require_owner:1066`, `write_authorized:1088`, `resize_authorized:1094`, `close_authorized:1106`; U/I: `owner_window_can_write_but_another_trusted_window_cannot` (real PTY, denies window `terminal` on A's session), `forged_session_id_and_untrusted_caller_are_rejected`, `claim_is_denied_until_the_owner_releases`, `ownership_transfers_between_windows_and_keeps_the_pty_usable` |
| 5a | Window-scoped runtime ACL (live IPC deny/allow) | PARTIALLY_FIXED | S (G unavailable) | `capabilities/default.json` `["main"]` 216; `capabilities/terminal.json` `["terminal"]` 27; `gen/schemas/capabilities.json` two caps. Static/manifest only — **runtime G not performed** |
| 6 | Every cancellation status is honest | VERIFIED_FIXED | U + S | exhaustive `cancellation_class()` (`op_manager.rs:542`); `execute` clamp `:1487`; U: `every_op_kind_has_an_explicit_cancellation_class`, `a_call_site_cannot_advertise_a_non_cancellable_kind_as_cancellable`, `cooperative_cancellation_stops_a_cancellable_kind_at_a_checkpoint`, `timeout_on_a_cancellable_kind_signals_the_token`, `cancel_outcome_names_are_stable_for_the_ui`, `cancel_from_a_different_window_is_refused`, `an_unowned_operation_stays_cancellable_by_any_window` |
| 7 | Every repository mutation follows the appropriate lock policy | PARTIALLY_FIXED | S + U | All mutating commands route through OpManager (spot-checked); timeout cannot drop a live lock (`op_manager.rs:1596-1656`). **But** F-6: `refresh_project`/`git_create_patch` are in the GIT bucket while read-only; `git_create_patch`/`git_check_patch` accept an unvalidated `path`. No mutating bypass found. |
| 8 | Every remaining filesystem operation has a validated authorization boundary | PARTIALLY_FIXED | U + S | Repo file I/O hardened (`projects.rs:1776-1826` `open_repo_file` O_NOFOLLOW + `verify_opened_file` dev/ino); hook/gitignore/readme/scripts/scan/import validated (`path_boundary_tests`, `commands::scripts`). **Gap:** `git_create_patch`/`git_check_patch` and the read-only `git_get_*` family take renderer `path` without `validate_repo_path` (unregistered-repo read). |
| 9 | No destructive command relies exclusively on a frontend modal | VERIFIED_FIXED | U + S | Backend native dialog via `AppEnv::confirm` (`services/op_manager.rs:984-989`) and `show_native_confirm`; decline ⇒ `Cancelled`; DB deletions `remove_project_core`, `delete_group_core`, `delete_review_core`, `delete_git_credential`, `delete_custom_command`, `delete_run_preset` derive target from the DB row. **Gap F-3:** dialog omits repository path. |
| 10 | All available behavioral regression tests pass | VERIFIED_FIXED | I | fmt 0; clippy 0; `cargo test` 430 lib + 6 integration, 0 failed; tsc clean; vitest 110/710 |

## Audit-specific checks

| Check | Verdict | Evidence |
| --- | --- | --- |
| Import cannot disclose K to endpoint B | VERIFIED_FIXED | `sanitize_imported_settings` clears key/pointer; `list_llm_models` binds key to saved endpoint (`ai_review.rs:217-233`); S |
| Import cannot destroy K without consent | NOT_FIXED (F-1) | chain above; S + U |
| Endpoint confirmation text accurate for import | PARTIALLY_FIXED (F-2) | S |
| Failure/cancel preserves old endpoint+key | VERIFIED_FIXED | `declined_endpoint_change_leaves_settings_and_key_reference_untouched`, `endpoint_change_that_fails_confirmation_rolls_back`, `settings_write_failure_leaves_the_previous_settings_intact`; U |
| 196 commands = APP_COMMANDS = generate_handler | VERIFIED_FIXED | python set-diff ∅; S |
| Generated app ACL = 2 × command count (392) | VERIFIED_FIXED (report says 394 — wrong) | `gen/schemas/acl-manifests.json`; F-5 |
| default cap = 196 app + 20 core = 216 | VERIFIED_FIXED | `capabilities/default.json`; S |
| terminal cap = 23 app + 4 core = 27 | VERIFIED_FIXED | `capabilities/terminal.json`; S |
| terminal cap cannot reach settings-write / credential / archive / git-mutation / fs / shell | VERIFIED_FIXED | permission list enumerated; S |
| session ownership independent of capability membership | VERIFIED_FIXED | `require_owner` uses `SessionMeta.owner`; U |
| 196-command partition exact, no dup/missing | VERIFIED_FIXED | re-parse of inventory = 68/55/31/6/8/2/12/2/4/3/4/1 |
| toggle_hook double-count resolved | VERIFIED_FIXED (doc defect) | routed total = 70 (68 GIT + init_git_project + save_gitignore); F-7 |
| Every cancellable op checks token | VERIFIED_FIXED | five kinds forward `cancel.flag()`; `run_with_timeout:1660-1672`; S |
| Timeout cannot release a live repo lock | VERIFIED_FIXED | guard dropped after `joined.await` (`op_manager.rs:1596-1656`); S |
| No false `Cancelled` from a non-observing worker | VERIFIED_FIXED | `SucceededDespiteCancel` path (`op_manager.rs:1640-1665`); S |
| Batch cannot bypass per-repo locks | VERIFIED_FIXED | `run_multi_with_env` → `execute` locks all repos; S |
| Confirmation dialog is backend-triggered | VERIFIED_FIXED | `AppEnv::confirm:984-989`; S |
| Confirmation shows repo path | NOT_FIXED (F-3) | `build_confirm_body:23-37` has no repo; S |
| Tickets bound to op/repo/targets | NOT_VERIFIABLE / inactive (F-4) | `consume_ticket:1202-1226` correct but `.ticket(` call sites = 0; S |
| Real macOS Keychain rotation with separate Entries | VERIFIED_FIXED | `macos_keychain::real_keychain_versioned_rotation_round_trips_and_deletes_old` (I; ran) |
| Real process-level Git lock | VERIFIED_FIXED | `index_lock_held_by_external_git_dir_process_is_never_removed` (I; ran) |
| Real archive integration on temp FS | VERIFIED_FIXED | `archive_tests` (I; 9 pass) |
| Live GUI deny/allow IPC | NOT_VERIFIABLE | no harness (G) |

## Unsupported "VERIFIED_FIXED" labels that must be corrected in existing documents

| Document / row | Current label | Correct label | Reason |
| --- | --- | --- | --- |
| `P0_ROUND3_ACCEPTANCE_MATRIX.md:162` "Window-scoped runtime ACL" | VERIFIED_FIXED | PARTIALLY_FIXED | Static/manifest proof only; no runtime GUI (row `:85` already says PARTIALLY_FIXED) |
| `P0_ROUND3_ACCEPTANCE_MATRIX.md:73` "No import may redirect stored key" + report P0-4 bullet "never deletes a Keychain item" | VERIFIED_FIXED / implied safe | PARTIALLY_FIXED / documented residual | True for redirect, false for destruction (F-1) |
| `P0_ROUND3_SECURITY_INVENTORY.md:166` "394 generated permissions" | stated as fact | 392 | F-5 |
| `P0_ROUND3_SECURITY_INVENTORY.md:20,178` routed total | "68 + toggle_hook + …" | 70 | F-7 |
| `P0_ROUND3_SECURITY_INVENTORY.md` merge-gate row "No destroyed previous LLM key" | asserted | NOT_FIXED for import path | F-1 |

Note: this audit does not modify those documents; the corrections are listed for the remediation owner.
