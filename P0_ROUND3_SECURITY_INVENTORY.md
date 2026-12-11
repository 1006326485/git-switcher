# P0 Round 3 — Security & Command Inventory

Branch `p0-remediation-round2`, HEAD `a1c1ebb5e5e57890f273075fb98ed152aa14271d`.
Derived from `src-tauri/build.rs` `APP_COMMANDS` and `src-tauri/src/lib.rs` `generate_handler!`
(196 commands; the two lists match). No commit/merge performed.

## How this inventory was produced

1. Extracted the registered command names from `APP_COMMANDS` (source of truth for the ACL).
2. Confirmed `generate_handler!` registers the same 196 names.
3. Classified each command by reading its handler for the authorization mechanism it actually
   invokes (OpManager lock, native confirm, native selection, path validation, session
   ownership, Keychain readback) — not merely by the file it lives in.
4. Held the five §8/§10 concepts strictly apart (below).

## The five concepts are distinct (§8)

| Concept | Meaning | Where it applies |
| --- | --- | --- |
| OpManager-routed | Executes through `OpManager::run*/execute` (single mutation path, op log, panic boundary, terminal-state tracking) | 68 GIT-class entries minus the 2 read-only ones (`refresh_project`, `git_create_patch`) = **66 routed GIT**, plus `init_git_project` (RM, direct `ops.run` at `projects.rs:656`) and `save_gitignore` (FS, `run_op` at `git.rs:3354`) = **68 routed total**. Verified from call sites, not category membership. `toggle_hook` is already inside the GIT class and is not an extra count. |
| Repository lock | OpManager acquires per-repo locks (and a locked multi-repo batch runner) so two mutations cannot interleave | every OpManager-routed mutation |
| Native confirmation | Backend shows a native dialog and derives the target from backend state; decline ⇒ `Cancelled` | destructive Git ops (`OpKind::requires_confirmation`), permanent metadata deletion (PD), secret replacement (SM), endpoint/network change (SC), user-content launch (EP), repo-root registration, archive overwrite |
| Native file/folder selection | Backend owns the OS picker; renderer path is not consent | archive export (ARCH), import JSON, scan/import workspace, project registration |
| Read-only | No mutation | 55 RO commands |

An OpManager-routed operation is **not** automatically confirmed; confirmation is a separate
policy decision (`OpKind::requires_confirmation`). Conversely, some confirmations (permanent
metadata deletion, archive overwrite) are not OpManager Git ops.

## Classification totals (196 commands)

| Class | Count |
| --- | --- |
| GIT — repository operations | 68 |
| RO — read-only | 55 |
| RM — reversible metadata update (backend validation) | 31 |
| PD — permanent metadata deletion (native confirm) | 6 |
| FS — filesystem read/write (validated boundary) | 8 |
| ARCH — archive/export (native save dialog) | 2 |
| TC — terminal process control (ownership) | 12 |
| SM — secret mutation (write-only) | 2 |
| SC — security config change | 4 |
| EP — external process launch | 3 |
| NET — LLM endpoint config | 4 |
| OPC — operation cancellation (ownership) | 1 |
| **Total** | **196** |

## Per-command classification

### GIT — repository operations — 68 commands

*Gate: OpManager lock; native confirmation per OpKind::requires_confirmation().*

`create_branch`, `delete_branch`, `delete_merged_branches`, `execute_task_workspace_plan`, `fetch_all`, `git_abort_cherry_pick`, `git_abort_merge`, `git_add_remote`, `git_add_worktree`, `git_amend_commit`, `git_apply_patch`, `git_auto_fetch_all`, `git_bisect_bad`, `git_bisect_good`, `git_bisect_reset`, `git_bisect_start`, `git_checkout_commit`, `git_cherry_pick`, `git_cherry_pick_continue`, `git_cherry_pick_range`, `git_clean_execute`, `git_commit`, `git_create_patch`, `git_create_tag`, `git_delete_remote_branch`, `git_delete_tag`, `git_discard_file`, `git_drop_commit`, `git_fetch`, `git_init_submodules`, `git_merge_continue`, `git_prune_worktrees`, `git_pull`, `git_push`, `git_push_tag`, `git_rebase`, `git_rebase_abort`, `git_rebase_continue`, `git_rebase_skip`, `git_remove_remote`, `git_remove_worktree`, `git_reset`, `git_resolve_conflict`, `git_revert_abort`, `git_revert_commit`, `git_revert_continue`, `git_reword_commit`, `git_set_remote_url`, `git_squash_commits`, `git_stage_all`, `git_stage_file`, `git_stash`, `git_stash_apply`, `git_stash_drop`, `git_stash_pop`, `git_unstage_all`, `git_unstage_file`, `git_update_submodule`, `merge_branch`, `pull_all`, `pull_behind`, `push_ahead`, `push_all`, `refresh_project`, `switch_branch`, `sync_all`, `sync_project`, `toggle_hook`

### RO — 55 commands

*Gate: none (read-only).*

`analyze_branch_health`, `blame_file`, `export_projects`, `get_background_status`, `get_branch_diff`, `get_branches`, `get_file_diff`, `get_file_diff_stats`, `get_git_credentials`, `get_gitignore`, `get_gitignore_templates`, `get_llm_api_key`, `get_notifications`, `get_operation_log`, `get_operation_preview`, `get_project_stats`, `get_settings`, `get_status`, `get_task_workspace`, `get_unread_count`, `git_bisect_status`, `git_check_patch`, `git_clean_preview`, `git_compare_branches`, `git_file_history`, `git_get_files`, `git_get_log`, `git_get_reflog`, `git_get_staged_diff`, `git_index_lock_status`, `git_list_conflicts`, `git_list_remotes`, `git_list_submodules`, `git_list_tags`, `git_list_worktrees`, `git_log`, `git_operation_state`, `git_quick_diff_all`, `git_stash_list`, `git_stash_show`, `list_active_ops`, `list_custom_commands`, `list_groups`, `list_hooks`, `list_projects`, `list_projects_in_group`, `list_reviews`, `list_run_presets`, `list_task_workspace_outcomes`, `list_task_workspaces`, `preflight_task_workspace`, `search_content`, `task_manager_snapshot`, `terminal_get_active`, `terminal_list`

### RM — 31 commands

*Gate: backend validation.*

`add_project`, `add_task_workspace_project`, `archive_task_workspace`, `assign_to_group`, `authorize_operation`, `bulk_import_projects`, `clear_notifications`, `create_custom_command`, `create_group`, `create_run_preset`, `create_task_workspace`, `import_projects`, `import_workspace`, `init_git_project`, `log_operation`, `mark_notification_read`, `pause_background_refresh`, `rebuild_tray_menu`, `remove_task_workspace_project`, `reorder_projects`, `reorder_task_workspace_entries`, `resume_background_refresh`, `set_background_interval`, `set_project_alias`, `set_project_color`, `set_project_description`, `set_project_notes`, `unarchive_task_workspace`, `update_group`, `update_task_workspace`, `update_task_workspace_entry`

### PD — 6 commands

*Gate: native confirm (target derived from backend row).*

`delete_custom_command`, `delete_git_credential`, `delete_group`, `delete_review`, `delete_run_preset`, `remove_project`

### FS — 8 commands

*Gate: validated path boundary + no-follow I/O.*

`get_hook_content`, `get_readme_preview`, `import_projects_file`, `list_project_scripts`, `read_file_text`, `save_gitignore`, `scan_directory_for_repos`, `write_repo_file_text`

### ARCH — 2 commands

*Gate: backend native save dialog + validated destination/overwrite consent.*

`create_archive`, `export_projects_file`

### TC — 12 commands

*Gate: per-session ownership enforcement.*

`terminal_close`, `terminal_claim_session`, `terminal_claim_sessions`, `terminal_release_session`, `terminal_release_sessions`, `terminal_open`, `terminal_reorder`, `terminal_resize`, `terminal_set_active`, `terminal_set_title`, `terminal_window_dismiss`, `terminal_write`

### SM — 2 commands

*Gate: validation + Keychain readback; replace-existing → native confirm.*

`set_llm_api_key`, `upsert_git_credential`

Both are writes. `get_llm_api_key` is read-only and is classified under RO, so the category
name "secret mutation" is accurate as a write-only count (the earlier audit hypothesis that
`get_llm_api_key` was counted here is false).

### SC — 4 commands

*Gate: validation + native confirm on endpoint/network change.*

`export_all_settings`, `import_all_settings`, `update_settings`, `update_settings_partial`

### EP — 3 commands

*Gate: validated registered root + native confirm for user content.*

`open_in_finder`, `open_in_terminal`, `open_in_vscode`

### NET — 4 commands

*Gate: validated LLM endpoint (server-side config).*

`ai_review`, `ai_review_streaming`, `generate_commit_msg`, `list_llm_models`

### OPC — 1 commands

*Gate: operation-ownership check (no renderer-supplied owner).*

`cancel_git_op`

## Destructive-confirmation coverage (repository mutations)

`OpKind::requires_confirmation()` (`src-tauri/src/services/op_manager.rs:469`) is the single
policy for Git operations that destroy or rewrite state:
`Reset, Clean, StashDrop, DeleteBranch, DeleteMergedBranches, RemoveWorktree, DeleteTag,
ApplyPatch, Rebase, Squash, Drop, Reword, Amend, Revert, ForcePush, DeleteRemoteBranch,
CherryPick, CherryPickRange, DiscardFile, Switch, StashPop, RemoteRemove, RemoteSetUrl,
ResolveConflict, CheckoutCommit, AbortMerge, AbortCherryPick, RebaseAbort, RevertAbort,
MergeContinue, CherryPickContinue, RebaseContinue, RebaseSkip, RevertContinue, BisectStart,
BisectGood, BisectBad, BisectReset, PruneWorktrees, Batch(_)`.
`requires_targets()` is identical: an empty target list for a destructive kind is rejected
fail-closed (the dialog would otherwise authorise "nothing"). Targets are derived from
authoritative backend repository state, never from a renderer-provided list.

Operations that are NOT confirmed and why: `stage/unstage/commit/stash/create_branch/tag
create/remote add/merge/add worktree/update submodule` are additive or reversible and keep
usable UX; they still run through the OpManager lock.

## Operation cancellation classification

Single source of truth: `OpKind::cancellation_class()` (`src-tauri/src/services/op_manager.rs:542`),
an exhaustive match with no `_` arm over 62 variants (67 instances with 6 `BatchKind`s).

| Class | Variants | Behaviour |
| --- | --- | --- |
| Cancellable (5) | Push, ForcePush, Pull, Fetch, Sync | Worker forwards `cancel.flag()` to `GitService::run_with_timeout`, which polls an `Arc<AtomicBool>` and kills+reaps the process group (`git_service.rs:1132/1146/1152/1661`). |
| Non-cancellable — BatchFanOut (6 instances) | `Batch(_)` | Streaming fan-out has no safe stop boundary; `NotCancellable`. |
| Non-cancellable — FastLocalWrite (3) | ToggleHook, SaveGitignore, InitProject | Fast local write, no checkpoint window. |
| Non-cancellable — AtomicMutation (53) | all remaining variants | libgit2 / atomic helper mutations; interrupting a partial rewrite is worse than a late finish. |

`RunOptions.cancellable` is derived from the kind and clamped in `execute`, so no call site can
advertise a non-cancellable kind as cancellable (test:
`a_call_site_cannot_advertise_a_non_cancellable_kind_as_cancellable`). `cancel_owned(id,
requester)` returns `NotFound → NotOwner → AlreadyTerminal → NotCancellable → AlreadySignalled →
Signalled`; the UI never shows a false "cancelled" state.

## Terminal IPC permission surface

| Capability | Windows | Permissions |
| --- | --- | --- |
| `default` (`src-tauri/capabilities/default.json`) | `["main"]` | 216 — full app surface for the main window |
| `terminal` (`src-tauri/capabilities/terminal.json`) | `["terminal"]` | 27 — terminal I/O + ownership + minimal read-only (list projects/scripts/custom-commands/run-presets, get-settings, open-in-finder/terminal, create/delete run preset); NO archive, settings-write, credentials, `switch_branch`, `fs:`, `shell:`, `dialog:` |

Generated evidence: `src-tauri/gen/schemas/capabilities.json` shows exactly these two
capabilities; `acl-manifests.json` `__app-acl__` lists **392** generated permissions
(196 allow + 196 deny, one pair per registered command). The earlier 394 figure was stale
(2 × 197, from a build that still contained the removed `git_clear_stale_index_lock`).

## API key deletion policy (deliberate)

| Rule | Implementation | Evidence |
| --- | --- | --- |
| A missing key in an import file is **not** deletion consent | `retain_previous_key_reference` copies the existing reference | `same_endpoint_import_preserves_the_previous_key` |
| Import cannot delete a Keychain item | no `delete_at`/`delete` call in `import_all_settings_core`; the account is never passed in | source inspection |
| `delete_stored_api_key: true` is rejected | `import_all_settings_core` returns an error before any mutation | `import_that_requests_key_deletion_is_rejected` |
| Deletion/replacement only through the dedicated settings flow | `set_llm_api_key` → `set_llm_api_key_guarded` (native confirm when a key exists); no standalone delete command exists | `declining_a_replacement_keeps_the_previous_key`, `confirming_a_replacement_rotates_the_key` |
| Export carries no machine-local Keychain identifiers or deletion authorization | `build_export_data` clears `api_key`, `key_in_keychain`, `keychain_account`, orphan ledger; `delete_stored_api_key` is `skip_serializing_if` false | `export_payload_carries_no_key_or_keychain_metadata` |

## Merge-gate classification summary

| Gate item | Class evidence |
| --- | --- |
| No arbitrary archive overwrite | ARCH — 2 commands, native save dialog |
| No automated live index.lock deletion | `git_index_lock_status` is RO; removal command absent |
| No destroyed previous LLM key | SM — 2 commands, versioned transaction; settings import now *retains* the live key reference instead of orphaning it |
| No import may *silently* redirect a stored key | SC — `import_all_settings` confirm only on a real endpoint change, re-checks the persisted endpoint, and sanitizes/retains the reference (`retain_previous_key_reference`); imported files can never supply key material or a Keychain pointer. Consented reuse with a different endpoint is disclosed by the dialog text |
| Terminal ownership enforced | TC — 12 commands, per-session owner |
| Honest cancellation | exhaustive `cancellation_class` + owner-bound cancel |
| Repository mutation lock policy | 66 routed GIT + `init_git_project` + `save_gitignore` = 68 routed; 0 mutating repository commands outside OpManager |
| Filesystem authorization boundary | FS 8 + ARCH 2 + all **120** path-argument commands accounted for: **108 gated** (88 hardened in the F-6 pass + 20 pre-existing) and **12 documented exceptions** (`P0_ROUND3_PATH_AUTHORIZATION_INVENTORY.md`, 120-row table) |
| No destructive command on frontend modal alone | PD 6 + confirmed Git ops + SM/SC/EP/ARCH |
