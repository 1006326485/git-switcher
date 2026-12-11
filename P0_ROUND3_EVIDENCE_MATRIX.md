# P0 Round 3 — Evidence Matrix (remediation pass)

Branch `p0-remediation-round2`, HEAD `a1c1ebb5e5e57890f273075fb98ed152aa14271d`.
No commit/merge. Evidence is separated by type so static inspection is never presented as
runtime proof.

Legend — evidence types:
* **S** static source/config inspection
* **U** Rust unit/behavioral test (in-process, deterministic fake backends)
* **I** Rust integration-style test on real temp filesystems / real OS facilities
* **F** frontend test (vitest/jsdom)
* **G** live GUI / multi-window runtime — **none available in this environment**
* **N** NOT_VERIFIABLE

## 1. F-1 — import must not destroy the stored key

| Evidence | Type | Exact result |
|---|---|---|
| `projects::tests::same_endpoint_import_preserves_the_previous_key` | U | import returns Ok without a dialog; `key_in_keychain=true`, `keychain_account` unchanged, orphan ledger empty; `migrate_llm_key_with` + `cleanup_orphaned_keychain_items_with` leave `sk-live` in the fake store; `llm_config_with_key_store` returns `sk-live` |
| `projects::tests::legacy_fixed_account_key_survives_import_and_startup_migration` | U | legacy `llm-api-key` item still readable after import; startup migration moves it to a versioned account; retrieval still returns the value |
| `projects::tests::endpoint_change_requires_informed_consent_and_keeps_the_key` | U | decline ⇒ `AppError::Cancelled`, endpoint/key/orphan ledger unchanged; accept ⇒ endpoint updated, dialog received exact `(from,to)`, key retained, startup cleanup keeps it |
| `projects::tests::stale_confirmation_cannot_authorize_a_changed_endpoint` | U | endpoint rewritten during the dialog ⇒ `AppError::Config`, no mutation, key intact |
| `projects::tests::import_that_requests_key_deletion_is_rejected` | U | `delete_stored_api_key: true` ⇒ error contains "never deletes", zero dialogs, settings/key untouched |
| `projects::tests::startup_cleanup_only_retires_orphaned_items` | U | startup deletes `acct-retired` only; `acct-live` (referenced) survives; ledger cleared |
| `projects.rs` `retain_previous_key_reference` | S | copies the local reference; never reads the file's secret fields |

### 1b. API key deletion policy (deliberate)

Invariant: **no settings import may silently redirect a stored API key**; a stored key may be
reused with a different endpoint only after explicit backend-enforced confirmation for that
exact endpoint transition.

| Rule | Evidence | Type |
|---|---|---|
| A missing key in an import file is not deletion consent | `retain_previous_key_reference` copies the reference; `same_endpoint_import_preserves_the_previous_key` | U+S |
| Import cannot delete a Keychain item | no `delete_at`/`delete` call in `import_all_settings_core`; account not passed in | S |
| `delete_stored_api_key: true` is rejected before any mutation | `import_that_requests_key_deletion_is_rejected` | U |
| Deletion/replacement only via the dedicated confirmed settings flow | `set_llm_api_key` → `set_llm_api_key_guarded`; `declining_a_replacement_keeps_the_previous_key` | U |
| Export carries no machine-local Keychain identifiers or deletion authorization | `export_payload_carries_no_key_or_keychain_metadata` | U |

### 1c. Endpoint confirmation concurrency (final consistency pass)

Race under test: import reads endpoint A → user approves A→B → import re-checks A → another
writer commits C (or rotates the key, deleting the previous item) → import writes its stale
snapshot (B + dead Keychain pointer) and C is lost. The pre-fix `confirm_persisted_endpoint`
checked outside the settings lock and wrote later via `update_all`, so this interleaving was
reachable.

| Evidence | Type | Exact result |
|---|---|---|
| `settings::tests::guarded_commit_rejects_a_stale_expected_endpoint` | U | a second `SettingsStore` on the same directory commits endpoint C while the dialog is open; `commit_settings_guarded` returns `AppError::Config`, C is kept, `build` never runs |
| `settings::tests::guarded_commit_keeps_a_key_rotated_after_the_snapshot` | U | key rotated sk-old → sk-new after the snapshot; the commit keeps the rotated account; `llm_config_with_key_store` returns `sk-new` |
| `projects::tests::import_keeps_the_key_reference_current_at_commit_time` | U | import confirmation rotates the key; after import the pointer names the new account, the old item is gone, endpoint change applied |
| `commit_settings_guarded` / `commit_settings` / `read_persisted_settings` | S | `Mutex<AppSettings>` is held across persisted read → endpoint compare → `build(&current)` → `save` → memory replace; `update_settings`, `update_settings_partial`, `import_all_settings_core` (+rollback), `commit_versioned_key` Stage 3, `record_orphan`, `cleanup_orphaned_keychain_items_with` all use it |
| Mutation check (`retain_previous_key_reference(…, &previous)`) | U | `import_keeps_the_key_reference_current_at_commit_time` fails with "the import must not resurrect the reference to the deleted item" ⇒ the test detects the original defect |

### 1d. Stage 4 rollback concurrency (SettingsStore concurrency closure)

`commit_versioned_key` Stage 4 (pointer-durability confirmation failure) used to restore the
full pre-rotation snapshot with `update_all`. Reachable through two concurrent
`set_llm_api_key` invokes; it could resurrect a pointer to a Keychain item a racing rotation
had deleted, and it reverted a newer endpoint.

| Evidence | Type | Exact result |
|---|---|---|
| `settings::tests::stage_four_rollback_keeps_a_newer_writers_pointer` | U | pointer owned by a newer writer survives in memory and on disk; the candidate is reported deletable |
| `settings::tests::stage_four_rollback_restores_only_the_key_reference` | U | pointer returns to the verified previous item; the newer endpoint and the newer orphan ledger are preserved |
| `settings::tests::stage_four_rollback_keeps_the_candidate_when_it_cannot_be_saved` | U | failed rollback write ⇒ candidate kept (still referenced) |
| `settings::tests::stage_four_rollback_never_restores_a_full_snapshot` | S | Stage 4 uses `rollback_key_pointer` and contains no `update_all` |
| `commit_settings_if` / `rollback_key_pointer` | S | conditional write under `Mutex<AppSettings>`; `update_all` is `#[cfg(test)]`-only |
| Mutation check (unconditional restore) | U | `stage_four_rollback_keeps_a_newer_writers_pointer` fails with the newer pointer overwritten ⇒ the test detects the original defect |

## 2. F-2 — confirmation text matches behavior

Invariant restated: the confirmation discloses that the key is **kept and reused** with the
new endpoint; decline preserves both. There is no path that silently repoints the key.

| Evidence | Type | Exact result |
|---|---|---|
| `locales/en.json` `backend.ai.confirmNetworkChangeEndpoint` | S | "This changes the LLM endpoint. Any saved API key is kept and will be used with the new endpoint. From: {{from}} To: {{to}} The key is not deleted. Cancel keeps the current endpoint and the saved key." |
| `locales/en.json` `...Local` | S | states a saved key may be sent over plain HTTP to a local address and that the key is kept |
| `projects::tests::endpoint_change_requires_informed_consent_and_keeps_the_key` | U | the dialog body received by the injected confirm closure contains the old and new endpoints |
| `projects::tests::declined_endpoint_change_leaves_settings_and_key_reference_untouched`, `accepted_endpoint_change_applies_only_after_native_consent` | U | decline ⇒ `Cancelled`, settings and key reference unchanged; accept applies only after consent |

## 3. F-3 — destructive confirmation names the repository

| Evidence | Type | Exact result |
|---|---|---|
| `op_manager::tests::destructive_confirmation_body_names_the_canonical_repository` | U | body contains `Repository:` and the canonical path |
| `op_manager::tests::multi_repository_confirmation_lists_every_repository` | U | every canonical repo appears |
| `op_manager::tests::confirmation_body_never_drops_targets_without_saying_so` | U | truncation emits "…and N more" |

## 4. F-4 — operation tickets

| Evidence | Type | Exact result |
|---|---|---|
| `grep -rn "\.ticket(" src-tauri/src --include=*.rs \| grep -v "services/op_manager.rs"` | S | 0 call sites: no command registers/consumes a ticket |
| `authorize_operation` body | S | canonicalizes and confirms, then registers a ticket no operation consumes |
| `OpManager::execute` | S | destructive kinds confirm via `env.confirm(build_confirm_body(...))` — the enforced boundary |

Documented as an inactive API; **not** claimed as an active security control (PARTIALLY_FIXED).

## 5. F-5 / F-7 — counts

| Evidence | Type | Exact result |
|---|---|---|
| `build.rs` `APP_COMMANDS` parse | S | 196 unique command strings |
| `lib.rs` `generate_handler!` parse | S | 196 handlers, identical set |
| `gen/schemas/acl-manifests.json` `__app-acl__` | S | `len(permissions) == 392` (196 allow + 196 deny) |
| `permissions/autogenerated/*.toml` | S | 196 files |
| `capabilities/default.json` | S | windows `["main"]`, 216 permissions |
| `capabilities/terminal.json` | S | windows `["terminal"]`, 27 permissions |
| Inventory classification parse | S | GIT 68, RO 55, RM 31, PD 6, FS 8, ARCH 2, TC 12, SM 2, SC 4, EP 3, NET 4, OPC 1 = 196 |
| Routed count (from call sites) | S | 66 routed GIT (68 − 2 read-only) + `init_git_project` (`ops.run` at `projects.rs:656`) + `save_gitignore` (`run_op` at `git.rs:3038`) = **68**; split per command body: `run_op` 40 (39 GIT + `save_gitignore`), `run_op_as` 4, `run_op_opts` 6, `run_repo_scoped_op` 9, `run_batch_locked` 6, `run_multi_with_env` 2, direct `ops.run` 1 (`init_git_project`, multi-line call at `projects.rs:652-666`); `run_batch_sync` (`git.rs:2146`) is a 7th `run_batch_locked` call site but not a command |
| Mutating repo commands outside OpManager | S | 128 non-routed commands scanned for mutating `GitService::` calls; only hit was a body-slicing artifact (`import_workspace` window included `init_git_project_core`, which runs inside `OpKind::InitProject`). Result: 0 |

## 6. F-6 — renderer path authorization

| Evidence | Type | Exact result |
|---|---|---|
| `P0_ROUND3_PATH_AUTHORIZATION_INVENTORY.md` | S | **120** path-argument commands enumerated; **108** gated (88 hardened + 20 pre-existing); **12** documented exceptions. The previous 117/106/11 figure was withdrawn: 3 commands (`ai_review_streaming`, `generate_commit_msg`, `terminal_open`) had been missed by the extractor and "11" was a row count that merged two task-workspace commands |
| Per-command inventory table | S | one row per command: path argument, provenance, gate, effect, category, evidence (120 rows) |
| `path_boundary_tests::an_unregistered_repository_is_refused` | I | real temp git repo not in DB ⇒ error "not a registered project" |
| `path_boundary_tests::a_symlink_cannot_widen_the_registered_root` | I | symlink inside a registered repo pointing outside ⇒ refused |
| `path_boundary_tests::file_arguments_must_stay_inside_the_repository` | I | `/etc/passwd`, `../outside.txt`, `nested/../../outside.txt` refused; `tracked.txt` accepted |
| `path_boundary_tests::read_only_repository_commands_check_the_registered_root` | S | 27 read-only commands each contain `validate_registered_repo_path(` |
| `path_boundary_tests::mutating_repository_commands_check_the_registered_root` | S | 57 mutating commands each contain the gate and `db: State<'_, Database>` |
| `git.rs`/`ai_review.rs` bodies | S | gate is the first statement of each command, before any `git2::Repository::open` |

## 7. F-8 — target provenance

| Operation | Target source | Constraint | Evidence |
|---|---|---|---|
| `OpKind::Clean` | backend-derived from repository state | confirmation | `services/op_manager.rs:derive_targets_from_repo` |
| `OpKind::Reset` | renderer `target` argument | native confirmation | `git_reset` body |
| `OpKind::DeleteMergedBranches` | derived from merged branch list and validated | confirmation | `merged_branch_targets` |
| Force push | derived `push_branch_target` | confirmation | `git_push` |
| `Batch(TaskWorkspaceExecute)` | renderer plan entries | multi-repo confirmation listing every repo | `execute_task_workspace_plan` |

No global claim is made; the report states this per operation.

## 8. F-9 — export payload

| Evidence | Type | Exact result |
|---|---|---|
| `projects::tests::export_payload_carries_no_key_or_keychain_metadata` | U | serialized JSON contains none of: plaintext key, `keychain_account`, `orphaned_keychain_items`, `delete_stored_api_key`, machine-local account ids; deserializes back into `ExportData` |
| `ExportData` serde attributes | S | `delete_stored_api_key` has `default` + `skip_serializing_if = "is_false"` ⇒ format unchanged for existing backups |

## 9. F-10 — acceptance matrix

| Evidence | Type | Exact result |
|---|---|---|
| `P0_ROUND3_ACCEPTANCE_MATRIX.md` window-scoped ACL row | S | changed to PARTIALLY_FIXED with the runtime part marked NOT_VERIFIABLE |
| Verification rows | S | updated to the current isolated results (450 Rust / 710 frontend) |

## 10. Verification commands (isolated target)

| Command | Type | Result |
|---|---|---|
| `cargo fmt --check` | static gate | exit 0 |
| `cargo clippy --all-targets -- -D warnings` | static gate | exit 0 |
| `CARGO_TARGET_DIR=/tmp/r3-consistency-target cargo test` | behavioral | 447 lib + 2 + 4 integration = 453 passed, 0 failed |
| `npx tsc --noEmit` | static gate | exit 0 |
| `npx vitest run` | frontend behavioral | 110 files / 710 tests passed |
| Real macOS Keychain test (`macos_keychain::real_keychain_versioned_rotation_round_trips_and_deletes_old`) | I | passed |
| Real external `GIT_DIR` lock test (`index_lock_held_by_external_git_dir_process_is_never_removed`) | I | passed (inode unchanged) |
| Real archive integration (`archive_tests`) | I | 9 passed |

## 11. Not verifiable here

| Requirement | Status | Missing evidence |
|---|---|---|
| Live multi-window terminal ownership enforcement | NOT_VERIFIABLE | no GUI harness / two live webviews |
| Runtime command availability per window (ACL enforced at runtime) | NOT_VERIFIABLE | no GUI harness |
| Native dialog rendering (text/targets as seen by the user) | NOT_VERIFIABLE | dialog payload asserted at the Rust seam only |
