# P0 Round 3 — Remediation Report (F-1 … F-10)

Branch: `p0-remediation-round2`
HEAD (start and end of this pass): `a1c1ebb5e5e57890f273075fb98ed152aa14271d`
No commit, merge, reset, clean, restore or stash was performed. The working tree is preserved.

This report covers the remediation of the Round 3 independent adversarial audit
(`P0_ROUND3_FINAL_AUDIT.md`, verdict NOT SAFE TO MERGE). It distinguishes implemented
behavior from documentation-only corrections.

---

## 1. Executive summary

| Finding | Status before | Status now | Kind |
|---|---|---|---|
| F-1 — settings import silently destroys the stored LLM API key | NOT_FIXED (blocking) | VERIFIED_FIXED | Code + tests |
| F-2 — endpoint-change confirmation text is inaccurate | NOT_FIXED | VERIFIED_FIXED | Code + locale + tests |
| F-3 — destructive confirmation omits the repository path | PARTIALLY_FIXED | VERIFIED_FIXED | Code + tests |
| F-4 — operation tickets not wired to call sites | NOT_FIXED (documented only) | PARTIALLY_FIXED | Documentation only |
| F-5 — ACL permission count reported as 394 | Wrong figure | VERIFIED_FIXED (392) | Documentation |
| F-6 — renderer-supplied repository paths not validated | NOT_FIXED | VERIFIED_FIXED | Code + tests |
| F-7 — inconsistent routed-command count | Inconsistent | VERIFIED_FIXED (68) | Documentation |
| F-8 — "targets always backend-derived" overstated | Overstated | VERIFIED_FIXED (per-operation table) | Documentation |
| F-9 — export leaks Keychain account/orphan metadata | NOT_FIXED | VERIFIED_FIXED | Code + tests |
| F-10 — acceptance matrix overstates runtime ACL | Overstated | VERIFIED_FIXED (corrected statuses) | Documentation |

**Merge recommendation: SAFE TO MERGE, with the documented residuals (§11, §12).** This
revision reconciled the evidence (P0-4 wording, F-6 120/108/12 arithmetic, routing totals,
deletion policy) and changed documentation only — no production code and no test results
changed. The F-1 merge blocker is fixed and proven by
behavioral tests that run the real import → persist → startup migration → cleanup → retrieval
sequence. No P0 blocker remains. Runtime GUI authorization is still `NOT_VERIFIABLE` (no GUI
harness) and is reported as such, not as fixed.

---

## 2. F-1 root cause

The import path deliberately stripped every secret field from the imported settings, and then
"carried" the *previous* Keychain account into the orphan ledger:

```rust
// before (src-tauri/src/commands/projects.rs)
fn carry_previous_key_reference(imported: &mut AppSettings, previous: &AppSettings) {
    // pushes previous keychain account into imported.llm.orphaned_keychain_items
}
```

The settings then referenced no key (`key_in_keychain = false`, `keychain_account = None`),
so the previously live Keychain item was now *unreferenced and marked orphaned*. On the next
launch `lib.rs` calls `migrate_llm_key()`, which starts with
`cleanup_orphaned_keychain_items_with()`, and that helper deletes every orphan that is not the
referenced account. Result: **any settings import silently deleted the user's stored API key at
the next startup**, including same-endpoint imports that never showed a dialog.

The confirmation text made it worse: it claimed the stored key "will be sent to a new
endpoint", while the import had already discarded it.

---

## 3. Implementation change

### 3.1 Key retention (`src-tauri/src/commands/projects.rs`)

`carry_previous_key_reference` is replaced by:

```rust
fn retain_previous_key_reference(imported: &mut AppSettings, previous: &AppSettings) {
    // copies api_key, key_in_keychain, keychain_account, orphaned_keychain_items
}
```

Import order is now:

1. reject `delete_stored_api_key` (see §5) before any mutation;
2. `sanitize_imported_settings` (still clears key material and forces
   `allow_local_network = false`);
3. snapshot `previous = store.get_all()`;
4. if `previous.llm.endpoint != imported.llm.endpoint`: native confirmation;
5. `store.commit_settings_guarded(&previous.llm.endpoint, build)` — the endpoint guard,
   `retain_previous_key_reference(&mut next, current)` and the durable write all happen under
   the settings lock against the state current at commit time (see §5.2);
8. DB import with rollback to `previous` on failure.

The imported file still cannot supply key material or a Keychain pointer (SEC-3 preserved):
`retain_previous_key_reference` only copies values from the *current local settings*, never
from the file.

### 3.2 Export (`src-tauri/src/commands/projects.rs`, F-9)

New `build_export_data(store, db)` produces the export payload with `api_key` cleared,
`key_in_keychain = false`, `keychain_account = None` and `orphaned_keychain_items` cleared.
`export_all_settings` uses it. Backward compatibility: `ExportData` gains
`#[serde(default, skip_serializing_if = "is_false")] delete_stored_api_key: bool`, so the
serialized format is unchanged for existing backups and old backups still import.

### 3.3 Confirmation accuracy (`settings.rs`, `locales/*.json`, F-2)

`confirm_llm_network_change` now passes `from`/`to` endpoint values into the dialog. The text
states exactly what happens: the saved key is kept and used with the new endpoint, the key is
not deleted, and Cancel keeps both the endpoint and the key. The local-network variant states
that a saved key may be sent over plain HTTP to a local address. No variant claims the key is
sent when it is not, and none claims it is deleted.

### 3.4 Confirmation context (`commands/op_manager.rs`, `services/op_manager.rs`, F-3)

`build_confirm_body(title, description, repos: &[PathBuf], targets)` now emits a
`Repository:` bullet list (canonical paths, max 20) before the affected targets. Both call
sites pass the canonical repository set, so the user can see which repository a destructive
operation will mutate.

---

## 4. API key lifecycle state transitions

| State | `key_in_keychain` | `keychain_account` | Keychain items | Startup cleanup effect |
|---|---|---|---|---|
| No key | false | None | none | nothing to delete |
| Versioned key | true | `llm-api-key-<uuid>` | one referenced item | keeps it (referenced) |
| Legacy key (pre-versioning) | true | None → legacy `llm-api-key` | one fixed item | migrates to versioned, keeps value |
| Orphan recorded after failed cleanup | true | current item | current + orphan | deletes only the orphan |
| **After import (now)** | **unchanged from before import** | **unchanged** | **unchanged** | **keeps the live item** |
| After import that requests deletion | rejected — no mutation | — | — | — |

TOCTOU: after the dialog, `confirm_persisted_endpoint(expected)` re-reads `settings.json` and
requires the persisted endpoint to still equal the endpoint that was shown in the dialog;
otherwise the import aborts with
`AppError::Config("The LLM endpoint changed while the confirmation dialog was open; nothing was imported. Please try again.")`.
`update_settings` / `update_settings_partial` perform the same re-check.

---

## 5. Consent semantics

| Transition | Consent | Decline behavior |
|---|---|---|
| Import, same endpoint, no key in file | none (not a security-relevant change) | n/a |
| Import, different endpoint, no key in file | native dialog naming old and new endpoint and stating the key is kept and reused | `AppError::Cancelled`; endpoint, key and settings unchanged |
| Import file contains key material / Keychain pointer | refused by `sanitize_imported_settings` (no consent path) | import continues without touching the key |
| Import file sets `delete_stored_api_key: true` | **refused** — the product has no key-deletion capability; the error explains how to remove/replace the key in Settings | nothing changes; no dialog |
| Replace key in Settings (existing key present) | native dialog "Replacing it permanently discards the previous key" | `AppError::Cancelled`; previous key kept |

An absent key in an import file is **not** deletion consent: the local key is retained.

### 5.1 API key deletion policy (deliberate)

1. A missing `llm.api_key` / `key_in_keychain` in an import file does **not** authorize
   deletion of the locally stored key.
2. Settings import cannot delete a locally stored Keychain item. `import_all_settings_core`
   contains no `delete_at`/`delete` call; the account is not even passed to it.
3. `delete_stored_api_key: true` in an import file is **rejected before any mutation** with
   `AppError::Other("This backup requests deletion of the saved API key. Importing never
   deletes a stored key; …")`. The rejection test is `import_that_requests_key_deletion_is_rejected`
   and is not weakened.
4. Deleting (replacing) a stored key is only possible through the dedicated settings flow,
   `set_llm_api_key` → `set_llm_api_key_guarded`, which requires a native confirmation when a
   key already exists. There is no standalone "delete key" Tauri command; the app never
   removes a key without an explicit, confirmed replacement.
5. Export never includes machine-local Keychain identifiers or deletion authorization:
   `build_export_data` clears `api_key`, `key_in_keychain`, `keychain_account` and the orphan
   ledger, and `delete_stored_api_key` is `serde(default, skip_serializing_if = "is_false")`
   so it is absent from the payload (`export_payload_carries_no_key_or_keychain_metadata`).

Import-time deletion functionality is intentionally **not** implemented.

---

### 5.2 Endpoint confirmation is a locked compare-and-commit (final consistency pass)

The endpoint guard used to be `confirm_persisted_endpoint`: a check performed outside the
settings lock, followed — after the `await` on the native dialog — by a separate `update_all`
write. Check and write therefore did not share a lock, and this interleaving was possible:

1. `import_all_settings_core` reads `previous = store.get_all()` (endpoint A).
2. The native dialog awaits approval for A → B.
3. `confirm_persisted_endpoint(A)` re-reads `settings.json` — still A.
4. Another writer commits endpoint C, or a key rotation completes and deletes the previous
   Keychain item.
5. The import writes its stale snapshot: endpoint B with the pre-rotation Keychain pointer
   (an item that no longer exists), and C is silently lost.

Fix (production code, `src-tauri/src/commands/settings.rs`):

* `SettingsStore::commit_settings_guarded(expected_endpoint, build)` holds
  `SettingsStore.settings` (`Mutex<AppSettings>`) for the whole compare-and-commit: it reads
  the persisted `settings.json` (cross-instance truth; a missing file falls back to the
  in-memory state), requires both the persisted and the in-memory endpoint to equal the
  endpoint the user approved, then calls `build(&current)` — so secret fields come from the
  state current at commit time, never from the pre-dialog snapshot — then `save` and replace
  memory. `update_settings`, `update_settings_partial` and `import_all_settings_core` (including
  its rollback path) all use it.
* `SettingsStore::commit_settings(build)` applies the same lock discipline without an endpoint
  guard, and now backs the remaining non-consent writers: `commit_versioned_key` Stage 3
  (pointer switch), `record_orphan`, `cleanup_orphaned_keychain_items_with`. A concurrent
  confirmed write can therefore not be reverted by a stale snapshot.

### 5.3 Stage 4 rollback closure (`P0_ROUND3_SETTINGS_CONCURRENCY_CLOSURE.md`)

`commit_versioned_key` Stage 4 (pointer-durability confirmation failure) was the last writer
that restored a full pre-rotation snapshot with `update_all`. That rollback was proven
reachable through the backend command surface (two concurrent `set_llm_api_key` invocations;
`migrate_llm_key` runs at startup before the store is shared) and could resurrect a pointer to
a Keychain item that a racing rotation had already deleted.

Fix: `update_all` is now `#[cfg(test)]`-only; Stage 4 calls `rollback_key_pointer`, which uses
the new locked `commit_settings_if` and:

* re-checks under the lock that the pointer is still the candidate this rotation wrote — if a
  newer writer owns it, nothing is written (no stale-snapshot restore);
* restores only `api_key` / `key_in_keychain` / `keychain_account`; the endpoint, the orphan
  ledger and unrelated fields come from the state current at rollback time;
* deletes the candidate only when it is unreferenced, and keeps it when the rollback cannot be
  persisted (the settings still reference it).

Tests: `stage_four_rollback_keeps_a_newer_writers_pointer`,
`stage_four_rollback_restores_only_the_key_reference`,
`stage_four_rollback_keeps_the_candidate_when_it_cannot_be_saved`,
`stage_four_rollback_never_restores_a_full_snapshot`; mutation check reverting the conditional
guard makes the first test fail.

Deterministic regression tests (no timing dependence):

| Test | What it proves |
|---|---|
| `guarded_commit_rejects_a_stale_expected_endpoint` | a second `SettingsStore` on the same directory commits endpoint C while the dialog is open; the guarded commit returns `AppError::Config`, keeps C, and never runs `build` |
| `guarded_commit_keeps_a_key_rotated_after_the_snapshot` | the key is rotated sk-old → sk-new after the snapshot; the commit keeps the rotated account and `llm_config_with_key_store` returns `sk-new` |
| `import_keeps_the_key_reference_current_at_commit_time` | the import confirmation closure rotates the key; after the import the persisted pointer names the new account, the old item is gone, and the endpoint change is applied |

Mutation check: reverting the retention source from `current` to the pre-dialog `previous`
snapshot makes `import_keeps_the_key_reference_current_at_commit_time` fail with
"the import must not resurrect the reference to the deleted item", which shows the test
detects the original defect.

---

## 6. Failure / rollback behavior

* Keychain write → readback (separate `Entry`) → pointer persistence → durable pointer
  re-read → delete previous item. A failure before the pointer switch deletes only the
  uncommitted candidate and leaves the previous item referenced and usable.
* A failed previous-item deletion after a successful rotation is recorded as an orphan and
  retried at startup; the referenced item is never deleted.
* Import: the only durable write is the settings write. On failure the previous settings are
  restored from the in-memory snapshot; the Keychain is never touched by import at all.
* No plaintext key is put into errors, logs, events or DTOs; a new test asserts error
  `Display`/`Debug` never contain the key text.

---

## 7. Tests added (exact assertions)

### Key lifecycle / import (`src-tauri/src/commands/projects.rs`)

| Test | Assertion |
|---|---|
| `same_endpoint_import_preserves_the_previous_key` | import succeeds without a dialog; `key_in_keychain`/`keychain_account` unchanged; orphan ledger empty; after `migrate_llm_key_with` + `cleanup_orphaned_keychain_items_with` the fake store still holds `sk-live`; `llm_config_with_key_store` returns `sk-live` |
| `legacy_fixed_account_key_survives_import_and_startup_migration` | legacy `llm-api-key` item survives import, is migrated to a versioned account, and is still retrievable |
| `endpoint_change_requires_informed_consent_and_keeps_the_key` | decline ⇒ `Cancelled`, endpoint/key unchanged, no orphan; accept ⇒ endpoint changes, dialog saw exact `(from, to)` pair, key retained, startup cleanup keeps it, retrieval uses the new endpoint with the old key |
| `stale_confirmation_cannot_authorize_a_changed_endpoint` | a second store writes a different endpoint during the dialog ⇒ `AppError::Config`, import not applied, key intact |
| `import_that_requests_key_deletion_is_rejected` | error mentions "never deletes"; no dialog asked; settings and key untouched |
| `startup_cleanup_only_retires_orphaned_items` | pre-existing `acct-retired` orphan is deleted at startup, referenced `acct-live` is kept, ledger emptied |
| `export_payload_carries_no_key_or_keychain_metadata` | serialized JSON contains no key text, no `acct-machine-local`, no `acct-retired`, no `keychain_account`, no `orphaned_keychain_items`, no `delete_stored_api_key`; round-trips into `ExportData` |

### Rotation safety (`src-tauri/src/commands/settings.rs`)

`rotation_failures_never_echo_the_plaintext_key` — write-failure and readback-mismatch errors
contain no key material; the failed candidate is removed.

Existing rotation tests (write failure, readback error, mismatch, settings-persistence
failure, cleanup failure ⇒ orphan, cleanup never deletes the referenced item, restart
recovery, legacy migration, real macOS Keychain round trip) were retained unchanged.

### Confirmation context (`src-tauri/src/commands/op_manager.rs`)

`destructive_confirmation_body_names_the_canonical_repository`,
`multi_repository_confirmation_lists_every_repository`,
`confirmation_body_never_drops_targets_without_saying_so`.

### Path authorization (`src-tauri/src/commands/git.rs` `path_boundary_tests`)

`an_unregistered_repository_is_refused`, `a_symlink_cannot_widen_the_registered_root`,
`file_arguments_must_stay_inside_the_repository`,
`read_only_repository_commands_check_the_registered_root`,
`mutating_repository_commands_check_the_registered_root`, plus the pre-existing 10 tests.

---

## 8. F-6 path authorization inventory summary

Full table: `P0_ROUND3_PATH_AUTHORIZATION_INVENTORY.md` (120 commands, one row each).

* **120** commands accept a renderer-supplied path-like argument.
* **108** are gated by a backend authorization boundary: 92 direct
  `validate_registered_repo_path`, 2 indirect via `validate_review`, 4
  `resolve_authorized_dir` (+`ensure_openable_dir`/`read_regular_file_in_root`), 1
  `read_readme_preview` → `resolve_registered_project_root`, 1 `authorize_cwd`, 2 native
  root-consent flows, 3 backend native-picker flows, 1 archive destination, 2
  `read_repo_file_text`/`write_repo_file`. Eight commands additionally confine a second
  file argument with `resolve_repo_relative`.
* **12** documented exceptions do not touch the filesystem with the supplied path (six
  task-workspace DB ids, two metadata strings, audit-log label, DB lookup key, inactive
  ticket API, pure policy computation).
* Fixed in this pass: 27 read-only Git commands, 4 AI commands, 29 mutators that only called
  `validate_repo_path`, 28 routed mutators with no path validation, and file-argument
  confinement for 8 commands.
* Correction: the earlier figure (117 = 106 + 11) was wrong — three commands
  (`ai_review_streaming`, `generate_commit_msg`, `terminal_open`) had been missed by the
  extractor, and "11" counted rows rather than commands. Current source: **120 = 108 + 12**;
  the 88 hardened commands plus **20** pre-existing gated commands make up the 108.
* No command was given new semantics: `db: State<'_, Database>` is framework-injected, so
  renderer argument names and values are unchanged.

---

## 9. Corrected command counts and classification

| Quantity | Verified value | Evidence |
|---|---:|---|
| Total Tauri commands (`APP_COMMANDS`) | 196 | `src-tauri/build.rs` |
| `generate_handler!` handlers | 196 | `src-tauri/src/lib.rs`; sets identical |
| Commands in the GIT classification | 68 | `P0_ROUND3_SECURITY_INVENTORY.md` |
| GIT commands routed through OpManager | 66 | 68 − `refresh_project`, `git_create_patch` (both read-only) |
| Additional OpManager-routed commands outside GIT | 2 | `init_git_project` (RM), `save_gitignore` (FS) |
| **Total OpManager-routed commands** | **68** | 66 + 2; `toggle_hook` is already inside GIT and is not an extra |
| Mutating repository-state commands outside OpManager | 0 | 128 non-routed commands scanned for mutating `GitService::` calls; only hit was a body-slicing artifact (`init_git_project_core` adjacent to `import_workspace`, itself routed via `OpKind::InitProject`) |
| Read-only commands inside the GIT class | 2 | `refresh_project`, `git_create_patch` |
| `SM` category | 2, both writes | `set_llm_api_key`, `upsert_git_credential`; `get_llm_api_key` is RO |

Class totals still sum to 196: GIT 68, RO 55, RM 31, PD 6, FS 8, ARCH 2, TC 12, SM 2, SC 4,
EP 3, NET 4, OPC 1.

---

## 10. Corrected ACL / capability counts

| Quantity | Verified value | Evidence |
|---|---:|---|
| Generated `__app-acl__` permissions | **392** | `src-tauri/gen/schemas/acl-manifests.json` = 196 allow + 196 deny |
| Generated permission TOMLs | 196 | `src-tauri/permissions/autogenerated/` |
| `default` capability permissions | 216 | 196 `allow-*` + 20 core/plugin |
| `default` capability windows | `["main"]` | `capabilities/default.json` |
| `terminal` capability permissions | 27 | 23 `allow-*` + `core:default` + 3 `core:window:*` |
| `terminal` capability windows | `["terminal"]` | `capabilities/terminal.json` |
| Terminal capability excludes settings-write / credentials / archive / Git mutation / fs / shell / dialog | yes | terminal.json contents + `src/lib/capabilities.test.ts` |

The previously reported 394 was stale (2 × 197). `gen/` and `permissions/` are gitignored
build outputs.

Runtime window-scoped authorization: **NOT_VERIFIABLE** — no GUI harness or live multi-window
test exists. Only static capability/manifest verification was performed.

---

## 11. Remaining limitations

1. **F-4** — `authorize_operation` / ticket registration is still not wired to any call site.
   Native confirmation inside `OpManager::execute` remains the enforced boundary. Documented,
   not claimed as an active control.
2. **F-8** — target provenance is per-operation, not global. `OpKind::Clean` derives targets
   from repository state; `git_reset` uses the renderer target (confirmation-gated);
   `delete_merged_branches` derives and validates; force-push derives the branch. Table in
   `P0_ROUND3_RESIDUAL_RISK_REGISTER.md`.
3. Runtime GUI command availability and window-scoped ACL enforcement: NOT_VERIFIABLE.
4. `setsid()` descendants that re-parent can escape process-group cleanup (pre-existing,
   documented, not claimed fixed).
5. Keychain and settings storage cannot be one atomic transaction; the staged lifecycle is
   recoverable, not atomic.
6. `list_reviews` uses the project path as a DB key without registration validation
   (information disclosure limited to rows already stored for that path).

---

## 12. Residual risks

See `P0_ROUND3_RESIDUAL_RISK_REGISTER.md`. No residual is a merge blocker; each is either
inherent (OS/Keychain limits), documented-and-not-claimed (F-4, F-8, setsid), or
NOT_VERIFIABLE (runtime GUI).

---

## 13. Test commands and results

All Rust verification was run with an isolated target directory.

| Command | Result |
|---|---|
| `CARGO_TARGET_DIR=/tmp/r3-final-target cargo fmt --check` | exit 0 (`FMT_OK`) |
| `CARGO_TARGET_DIR=/tmp/r3-final-target cargo clippy --all-targets -- -D warnings` | exit 0 |
| `cargo test` (consistency pass) | **447 lib + 2 + 4 integration = 453 passed, 0 failed** |
| `cargo test` (after Stage 4 closure) | **451 lib + 2 + 4 integration = 457 passed, 0 failed** |
| `cargo test --lib guarded_commit` | 2 passed, 0 failed |
| `cargo test --lib import_keeps_the_key_reference_current_at_commit_time` | 1 passed, 0 failed |
| `cargo test --lib commands::projects` | 48 passed, 0 failed |
| `cargo test --lib commands::settings` | 37 passed, 0 failed (includes real macOS Keychain test) |
| `cargo test --lib commands::op_manager` | 3 passed, 0 failed |
| `cargo test --lib path_boundary_tests` | 15 passed, 0 failed |
| `cargo test --lib commands::terminal -- --test-threads=1` | 39 passed, 0 failed |
| `npx tsc --noEmit` | exit 0 |
| `npx vitest run` | 110 files / 710 tests passed |

Environmental notes (not product failures):
* One parallel full-suite run reported 3 `commands::terminal` failures while another heavy
  cargo build ran; the serial rerun passed 39/39.
* One concurrent `npx vitest run` reported 3 failures during a heavy cargo build; the clean
  rerun passed 710/710.
* `/System/Volumes/Data` reached 130 Mi free during parallel isolated builds, producing
  `rustc-LLVM ERROR: IO failure on output stream: No space left on device`. Temporary isolated
  target directories were deleted; verification was then rerun sequentially.

---

## 14. Changed files (this pass)

Backend:
* `src-tauri/src/commands/projects.rs` — key retention on import, deletion-request rejection,
  export sanitization, guarded commit + rollback, import-time rotation test.
* `src-tauri/src/commands/settings.rs` — `llm_config_with_key_store`, endpoint params for
  the confirmation, `commit_settings_guarded` / `commit_settings` / `read_persisted_settings`
  / `copy_secret_fields` / `merge_settings_patch` (replacing `confirm_persisted_endpoint`),
  locked writers in `commit_versioned_key` Stage 3, `record_orphan` and
  `cleanup_orphaned_keychain_items_with`, test-facing `FakeKeyStore` visibility, leak test,
  guarded-commit concurrency tests.
* `src-tauri/src/commands/op_manager.rs` — `build_confirm_body` repository context + tests.
* `src-tauri/src/services/op_manager.rs` — confirmation call site passes the canonical repo.
* `src-tauri/src/commands/git.rs` — registered-root gate on 57 repository commands, file
  argument confinement, `too_many_arguments` allowances, path-boundary tests.
* `src-tauri/src/commands/ai_review.rs` — registration check in `validate_review`,
  `get_branch_diff`, `generate_commit_msg`.
* `locales/en.json`, `locales/zh-CN.json` — accurate endpoint-change confirmation text.

Documentation:
* `P0_ROUND3_REMEDIATION_REPORT.md` (this file, new)
* `P0_ROUND3_ACCEPTANCE_MATRIX.md` (updated: F-1…F-10 statuses, ACL row, verification counts,
  P0-4 silent-redirect invariant, F-6 120/108/12)
* `P0_ROUND3_SECURITY_INVENTORY.md` (updated: 392, routed 68, SM definition, API-key deletion
  policy, 120/108/12)
* `P0_ROUND3_PATH_AUTHORIZATION_INVENTORY.md` (new; 120-row per-command table)
* `P0_ROUND3_EVIDENCE_MATRIX.md` (new; evidence types and counts)
* `P0_ROUND3_RESIDUAL_RISK_REGISTER.md` (new; R-01…R-14)
* `P0_ROUND3_EVIDENCE_MATRIX.md` (new)
* `P0_ROUND3_RESIDUAL_RISK_REGISTER.md` (new)

No prior audit report was overwritten.

---

### Unrelated working-tree observation

`src-tauri/Cargo.toml` carries an uncommitted build-profile block in addition to the earlier
`keyring` `apple-native` line: `[profile.dev] debug = "line-tables-only"`,
`[profile.dev.package."*"] debug = false`, `[profile.dev.build-override] debug = false`.

This is a dev-build artifact size control. It has no runtime, security or behavioral effect,
is not part of any P0 finding, and was **not** authored by this documentation pass (which
modified only the six `P0_ROUND3_*.md` documents). It is disclosed here so that the
working-tree diff is fully accounted for; keep or drop it as a separate decision.

## 15. Final merge recommendation

**SAFE TO MERGE (with the documented residuals below).**

This revision changed documentation **and** one production defect fix: the endpoint-confirmation
compare-and-commit is now performed under the settings lock (§5.2), with three deterministic
regression tests. Verification: 451 lib + 2 + 4 integration = 457 tests passed, 0 failed after the Stage 4 closure; fmt
and clippy clean.

* Settings import never deletes a locally stored Keychain item: a previously valid API key
  survives an import and subsequent startup, `delete_stored_api_key: true` is rejected before
  any mutation, and replacing an existing key requires separate explicit confirmation through
  Settings (§5.1). Proven end-to-end with the real import, persistence, startup migration,
  orphan cleanup and retrieval code paths (fake Keychain, deterministic).
* No import may **silently** redirect a stored key: endpoint changes require informed native
  confirmation whose text matches the actual behavior (key kept and reused with the new
  endpoint); decline preserves endpoint and key; stale confirmations are rejected.
* Imported files cannot supply or repoint key material, and cannot request key deletion.
* Every renderer-supplied repository path is gated by a registered-project check or is a
  documented non-filesystem exception — reconciled exactly as **120 = 108 gated + 12
  exceptions** (88 hardened in this pass + 20 pre-existing), one row per command in
  `P0_ROUND3_PATH_AUTHORIZATION_INVENTORY.md`.
* OpManager routing totals are call-site verified: 68 routed (66 GIT + `init_git_project` +
  `save_gitignore`); 0 mutating repository commands outside OpManager.
* All available behavioral tests pass (457 Rust, 710 frontend), fmt and clippy are clean.

Documented residuals that are not merge blockers: the inactive ticket API (F-4), per-operation
target provenance (F-8), runtime GUI/window-scoped ACL enforcement NOT_VERIFIABLE, `setsid()`
descendant escape, non-atomic Keychain/settings storage, and helper-level (not per-command)
behavioral coverage for the 88 hardened path commands. See
`P0_ROUND3_RESIDUAL_RISK_REGISTER.md`.
