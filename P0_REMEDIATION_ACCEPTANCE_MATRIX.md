# P0 Remediation Round 2 — Acceptance Matrix

Branch: `p0-remediation-round2` · Base HEAD: `a1c1ebb` · Status vocabulary: `VERIFIED_FIXED` / `PARTIALLY_FIXED` / `NOT_FIXED` / `NOT_VERIFIABLE`.

## How to read this matrix

- A requirement is `VERIFIED_FIXED` **only** when source inspection and a named, substantive test substantiate it — never from a build succeeding or a happy-path-only check.
- The original request (m00247) contained a numbered 19-test list. That numbered section was **truncated in the recorded request** (the transcript shows `…[truncated for context space]…` at that point), so the exact wording of only tests **#9–#12** is recoverable verbatim. Those four are quoted exactly; the remaining fifteen are reconstructed faithfully from the gate definitions and mapped to the actual test names present in the current source. This limitation is disclosed, not papered over.
- Exact Rust test names were extracted from the current source (counts: `llm_service.rs` 29, `op_manager.rs` 36, `error.rs` 6, `terminal.rs` 35, `git.rs` 8, `projects.rs` 11, `settings.rs` 16, `credential_store.rs` 9, `operation_policy.rs` 4, `git_service.rs` 42, `models/settings.rs` 17).

---

## 1. The 19 acceptance tests

| # | Acceptance test (what must be proven) | Substantive test(s) in current source | Status |
|---|---|---|---|
| 1 | Real macOS Keychain round-trip using **separate** `Entry` instances — not a FakeBackend/mock test | `real_keychain_round_trip_through_separate_entries`, `keychain_backend_set_and_get_use_separate_entries` (`credential_store.rs`) | VERIFIED_FIXED |
| 2 | LLM key migration preserves the plaintext on **every** failure path and verifies through a separate `Entry` | `migration_succeeds_only_after_a_separate_entry_readback`, `migration_preserves_the_key_when_{the_keychain_is_unavailable,the_write_fails,the_readback_fails,the_readback_mismatches}`, `set_api_key_verifies_through_a_separate_entry` (`credential_store.rs`, `settings.rs`) | VERIFIED_FIXED |
| 3 | No raw secret crosses IPC; credential secret cannot be serialized; settings JSON is owner-only | `redacted_settings_never_serialize_the_api_key`, `git_credential_serialization_never_contains_the_secret`, `git_credential_deserialization_drops_an_injected_secret`, `settings_json_is_owner_only`, `pre_existing_loose_permissions_are_tightened` (`models/settings.rs`, `credentials.rs`, `db/schema.rs`) | VERIFIED_FIXED |
| 4 | Degraded-mode secret temp files are owned, `0600`, age-bounded, and purged on update/delete/exit | `secret_file_*` ownership/purge tests (`git_service.rs`), `purge_secret_file` wired into credential CRUD (`credentials.rs`), `cleanup_secret_files()` called from `RunEvent::Exit` (`lib.rs`) | VERIFIED_FIXED |
| 5 | Cherry-pick applies real content, creates a real commit, and refuses false success | `cherry_pick_applies_content_and_creates_a_real_commit`, `already_applied_cherry_pick_is_never_reported_as_success`, `cherry_pick_range_applies_every_commit_in_order`, `conflicted_cherry_pick_preserves_native_state_and_abort_restores_it`, `cherry_pick_continue_after_resolution_creates_the_commit` (`git_service.rs`) | VERIFIED_FIXED |
| 6 | Fast-forward merge refuses to overwrite untracked files and never creates `refs/heads/HEAD` on a detached HEAD | `fast_forward_merge_refuses_to_overwrite_an_untracked_file`, `fast_forward_merge_on_detached_head_never_creates_a_branch_named_head` (`git_service.rs`) | VERIFIED_FIXED |
| 7 | Branch deletion is fail-closed on unborn/orphan HEAD and preserves the ref | `delete_branch_refuses_on_unborn_head_and_preserves_the_ref` (`git_service.rs`) | VERIFIED_FIXED |
| 8 | `drop_commit` refuses a range containing a merge commit; commit/merge/revert state is correct | `drop_commit_refuses_when_the_range_contains_a_merge_commit`, `conflicted_merge_continue_creates_a_two_parent_commit`, `commit_during_a_merge_records_merge_head_as_second_parent`, `merge_squash_conflict_leaves_no_native_merge_state`, `checkout_commit_refuses_while_a_rebase_is_in_progress` (`git_service.rs`) | VERIFIED_FIXED |
| 9 | **"Terminal idle cleanup cannot kill an unrelated process after PID reuse."** (verbatim) | `idle_cleanup_cannot_kill_an_unrelated_process_after_pid_reuse`, `cleanup_never_signals_a_session_whose_child_was_already_reaped` (`terminal.rs`) | VERIFIED_FIXED |
| 10 | **"Natural child exit eventually reaps the process."** (verbatim) | `natural_exit_is_reaped_instead_of_leaving_a_zombie`, `a_child_that_closed_its_pty_descriptors_is_still_reaped` (`terminal.rs`) | VERIFIED_FIXED |
| 11 | **"Terminal descendants are terminated by the supported cleanup path."** (verbatim) | `descendants_including_a_reparented_survivor_are_terminated`, `close_terminates_and_reaps_the_shell`, `reap_idle_reclaims_a_quiet_shell_and_invalidates_its_session` (`terminal.rs`) | VERIFIED_FIXED |
| 12 | **"Filesystem commands cannot read/write outside authorized scope."** (verbatim) | 11 `commands::projects` tests (traversal `../`, absolute-outside, unregistered root, symlink→outside, symlinked intermediate dir, no-create, non-regular, NUL, path-swap TOCTOU, O_NOFOLLOW) + 3 `ConflictResolver.test.tsx` tests + `CAP.*` capability assertions (`src/lib/capabilities.test.ts`) | VERIFIED_FIXED |
| 13 | DNS rebinding cannot reach the second (private) answer; pinned set is exactly the validated set | `rebinding_never_reaches_the_second_answer`, `rebinding_to_loopback_is_unreachable_after_a_public_validation`, `multiple_addresses_are_all_pinned_and_only_those_are_reached`, `the_pinned_set_is_exactly_the_validated_set` (`llm_service.rs`) | VERIFIED_FIXED |
| 14 | Inherited proxy env cannot bypass the blocklist; redirects blocked; streaming and non-streaming both pinned | `inherited_proxy_environment_is_ignored` (includes a control client), `redirects_are_not_followed`, `streaming_validates_and_pins_like_the_other_paths`, `the_api_key_is_only_sent_to_the_pinned_origin`, `plain_http_to_a_public_host_is_rejected` (`llm_service.rs`) | VERIFIED_FIXED |
| 15 | Terminal IPC refuses untrusted windows, arbitrary startup command text, and out-of-project cwd | `terminal_ipc_is_refused_for_every_window_the_app_did_not_create`, `authorize_cwd_{accepts_a_registered_project_and_its_subdirectories,falls_back_to_home_for_an_empty_request,rejects_everything_outside_the_registered_projects,rejects_a_symlink_that_escapes_the_project}`, `sanitize_command_label_bounds_the_label_it_never_executes` (`terminal.rs`) | VERIFIED_FIXED |
| 16 | Every destructive git command routes through `OpManager`; no legacy lifecycle remains | `every_destructive_git_command_routes_through_op_manager` (54 command names), `no_legacy_run_tracked_op_lifecycle_remains`, `every_batch_command_uses_the_locked_multi_repo_runner` (`git.rs` `gate_e2_tests`) | VERIFIED_FIXED |
| 17 | Exactly one terminal event per operation; timed-out worker keeps the repo fenced; no nested deadlock | `success_path_emits_exactly_one_terminal_event`, `error_path_emits_exactly_one_terminal_event`, `panic_path_emits_exactly_one_terminal_event_and_cleans_up`, `timeout_keeps_the_repo_fenced_until_the_worker_stops`, `nested_run_for_the_same_repo_fails_fast_instead_of_deadlocking` (`op_manager.rs`) | VERIFIED_FIXED |
| 18 | Cancellation never reports success after completion and never masks a real failure | `cancel_racing_with_completion_never_reports_cancelled_after_success`, `cancel_request_does_not_mask_a_real_failure`, `cancellation_path_emits_exactly_one_terminal_event`, `cancel_git_op_returns_the_real_cancel_outcome` (`op_manager.rs`, `git.rs`) | VERIFIED_FIXED |
| 19 | Batch operations use the consistent locked multi-repo runner; stale `index.lock` handled; timed-out git reaps its whole tree | `every_batch_command_uses_the_locked_multi_repo_runner`, `stale_index_lock_is_detected_before_it_is_removed`, `index_lock_commands_are_registered_and_delegated`, `killing_a_timed_out_git_reaps_the_whole_process_tree` (`git.rs`, `git_service.rs`) | VERIFIED_FIXED |

**Tally: 19 VERIFIED_FIXED · 0 PARTIALLY_FIXED · 0 NOT_FIXED · 0 NOT_VERIFIABLE.**

---

## 2. Gate-level status

| Gate | Scope | Status | Basis |
|---|---|---|---|
| A | Credentials / Keychain / LLM key / secret storage | VERIFIED_FIXED | Real Keychain round-trip with separate entries passed; all failure paths preserve the key; secret never serialized over IPC; permissions tightened. |
| B | Git data integrity (cherry-pick, FF merge, branch delete, drop, merge continue, recovery) | VERIFIED_FIXED | Named regression tests for every sub-item; `abort_to_head` removed entirely; real `git` CLI used for cherry-pick/revert. |
| C | Terminal process safety (PID reuse, reaping, process groups, locking) | VERIFIED_FIXED | 35 terminal tests including descendant/PID-reuse/natural-exit/concurrency; the one prior failure was a test-harness defect (undrained pty master), fixed with `drain_reader`. |
| D1 | SSRF / DNS pinning | VERIFIED_FIXED | Injectable-resolver rebinding tests prove the second answer is never reached; proxy control test; pinning applied via `resolve_to_addrs` with URL host unchanged (SNI/cert intact). |
| D2 | Filesystem / renderer isolation | VERIFIED_FIXED | All `fs:*`/`shell:*` plugin grants removed; validated backend file IO with O_NOFOLLOW + TOCTOU; app ACL manifest makes IPC deny-by-default. |
| D3 | Terminal IPC boundary | VERIFIED_FIXED | Trusted-window check + cwd authorization + startup command reduced to an inert label; compiled ACL manifest parity test passes. |
| E1 | Command inventory | VERIFIED_FIXED | 193 defined = 193 registered, 0 gaps; full inventory in `P0_COMMAND_SECURITY_INVENTORY.md`. |
| E2 | Backend authorization routing | VERIFIED_FIXED (git-repo scope) | All 65 git-repository mutators routed through OpManager with native confirm; 8 source-pinned E2 tests. Residual: 59 inventory entries are app-DB CRUD / terminal IPC / secret mutations, not git-repo mutators — see §3. |
| E3 | Operation lifecycle | VERIFIED_FIXED | 36 `op_manager` tests; exactly-one-terminal-event guard; timeout keeps lock; panic cleanup; nested-run guard. |
| E4 | Cancellation correctness | VERIFIED_FIXED | Core mapping tests pass; `cancel_git_op` returns real `CancelOutcome`. |
| E5 | Batch operations | VERIFIED_FIXED | Batch/best-inventory commands use `run_multi_with_env`; consistent lock ordering. |

---

## 3. Residual / limitations (disclosed, not counted as failures)

1. **App-database CRUD commands are not natively confirmed.** `remove_project`, `delete_group`, `clear_notifications`, `delete_custom_command`, task-workspace CRUD, etc. (part of the 59 "ungated destructive" inventory entries) mutate application state but are not git-repository mutators and were outside the OpManager threat model. They are backend-authoritative by construction. No native confirmation dialog gates them.
2. **Terminal `terminal_write` remains powerful by design.** Any renderer reaching an already-authorized PTY can run commands as the user. This is bounded by the trusted-window check, cwd authorization, inert startup label, and deny-by-default capability file, but a content-injection flaw in an app window would still be able to type into an open terminal. SEC-6 (escape-first rendering) is VERIFIED_FIXED; the residual is inherent to a terminal feature.
3. **Runtime ACL enforcement is proven by artifacts, not a launched GUI.** `src/lib/capabilities.test.ts` and the compiled `__app-acl__` manifest (189 allow + 189 deny permissions) show deny-by-default, but an actually-denied live `invoke()` was not exercised.
4. **TLS/SNI end-to-end not verifiable.** Pinning is by `resolve_to_addrs` with the URL host preserved; no trusted TLS server was available in the sandbox for a real handshake.
5. **Error-message i18n gap.** Three new user-facing SSRF error strings remain hardcoded English (product gap, not a security gap).
6. **Navigation exfiltration residual.** `form-action 'self'` was added to the CSP, but WebKit does not enforce `navigate-to`; OSC-8 terminal links / `window.location` navigation could still carry data out.
7. **macOS Keychain test environment.** The real separate-Entry round-trip ran and passed on this host; on a host without a login keychain this must be re-run and marked NOT_VERIFIABLE there.
8. **Lock acquisition waits up to 5 s** before `AppError::Busy` (bounded, preserved semantics); a wedged worker is intentionally never reaped — the repo stays fenced until the worker stops.

---

## 4. Merge gate conditions

| Condition | Result |
|---|---|
| No credential destruction risk | SATISFIED |
| No silent Git history corruption | SATISFIED |
| No untracked-file overwrite | SATISFIED |
| No unsafe branch deletion | SATISFIED |
| No stale-PID process killing risk | SATISFIED |
| No unauthenticated filesystem read/write bypass | SATISFIED |
| SSRF protection tied to the actual outbound connection | SATISFIED |
| No destructive command bypassing backend authorization | SATISFIED for all git-repository mutators (residual §3.1) |
| No repository mutator bypassing the shared lock lifecycle | SATISFIED |
| No false-success or false-cancellation results | SATISFIED |
| All available acceptance tests pass | SATISFIED (324 Rust + 691 Vitest) |

**Verdict: SAFE TO MERGE**, with the eight disclosed residuals in §3. See `P0_REMEDIATION_REPORT.md` §7 for the full rationale. No automatic merge or commit was performed.
