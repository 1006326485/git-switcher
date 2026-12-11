# P0 Round 3 — Final Consistency & Concurrency Audit

Scope: narrow adversarial verification of the latest Round 3 remediation. This pass was
authorised to change production code only if a real defect was established; one was (endpoint
confirmation concurrency), and it was fixed with focused regression tests. Everything else in
this document is source inspection, reconciliation, or documentation correction.

---

## 1. Actual branch, HEAD, and working-tree state

Verified before any edit (not assumed from the reports):

| Item | Value |
|---|---|
| Branch | `p0-remediation-round2` |
| HEAD | `a1c1ebb5e5e57890f273075fb98ed152aa14271d` (unchanged, expected value) |
| Working-tree entries | 88 before this document was written (58 modified, 1 deleted `src/lib/terminalDiag.ts`, 29 untracked); 89 including this file |
| Staged changes | none (nothing was staged or committed at any point) |
| Git operations performed | none — no reset, clean, restore, stash, commit, merge, or branch switch |

All pre-existing uncommitted work is preserved. Historical audit reports
(`P0_ROUND3_FINAL_AUDIT.md`, `P0_ROUND3_FINAL_EVIDENCE_MATRIX.md`,
`P0_ROUND3_FINAL_COMMAND_RECONCILIATION.md`) were **not** modified; discrepancies found in
their text are recorded in §4.3 below instead.

---

## 2. Endpoint concurrency analysis (exact source references)

### 2.1 Mechanism before this pass

* `SettingsStore { path: PathBuf, settings: Mutex<AppSettings> }` —
  `src-tauri/src/commands/settings.rs:156`.
* `get_all` cloned the mutex contents; `with_settings` held the lock for its closure.
* `confirm_persisted_endpoint` read `settings.json` **without** holding the mutex
  (it took no lock at all) and only compared the endpoint string.
* `update_all` wrote to disk **before** taking the lock, then replaced the in-memory value:
  `save(new_settings)` → `self.settings.lock()` → `*settings = new_settings.clone()`
  (`settings.rs:618` before this pass). `save` strips `api_key` when `key_in_keychain`,
  serialises pretty JSON, writes, then `harden_private_file`.

So the check and the write were **separate critical sections**, with an `await` on the native
dialog between the read that produced the snapshot and the write that consumed it.

### 2.2 The interleaving was reachable

Pre-fix `import_all_settings_core` (`src-tauri/src/commands/projects.rs`):

1. `let previous = store.get_all()?` — endpoint A (line 1605 pre-fix).
2. `confirm(previous.clone(), imported.clone()).await?` — native dialog for A → B.
3. `store.confirm_persisted_endpoint(&previous.llm.endpoint)` — re-reads the file, still A.
4. `retain_previous_key_reference(&mut imported, &previous)` — copies the **pre-dialog**
   Keychain pointer into the imported settings.
5. `store.update_all(&imported)` — writes endpoint B with the pre-dialog pointer.

Between (3) and (5) another writer could commit endpoint C (`update_settings`,
`update_settings_partial`, another import), or `set_llm_api_key` could complete a rotation
(write a new versioned item, switch the pointer, delete the previous item). The import then
wrote its stale snapshot: **endpoint B with a pointer to an item the rotation had just
deleted** (key loss), and C was silently overwritten. `update_settings` and
`update_settings_partial` had the same shape: `restore_secret_fields` snapshot → `await`
confirm → `confirm_persisted_endpoint` → `update_all`.

### 2.3 Synchronisation mechanism after the fix

`SettingsStore::commit_settings_guarded(expected_endpoint, build)` —
`src-tauri/src/commands/settings.rs:291`:

1. Locks `self.settings` (`Mutex<AppSettings>`) for the whole operation.
2. Reads the persisted `settings.json` via `read_persisted_settings`
   (`settings.rs:344`; cross-instance truth; a missing file falls back to memory for a fresh
   install).
3. Requires **both** the persisted and the in-memory endpoint to equal the endpoint the user
   approved; otherwise returns
   `AppError::Config("The LLM endpoint changed while this settings change was being applied; nothing was saved. Please try again.")`.
4. Calls `build(&current)` — secret fields are taken from the state **current at commit time**,
   never from the pre-dialog snapshot.
5. `save`, then replaces memory.

`SettingsStore::commit_settings(build)` (`settings.rs:328`) applies the same lock discipline
without the endpoint guard and now backs the remaining non-consent writers:
`commit_versioned_key` Stage 3 (pointer switch), `record_orphan`,
`cleanup_orphaned_keychain_items_with`.

Writers that participate:

| Entry point | Mechanism |
|---|---|
| `update_settings` (`settings.rs:784`) | `commit_settings_guarded` |
| `update_settings_partial` (`settings.rs:829`) | `commit_settings_guarded` |
| `import_all_settings_core` (`projects.rs:1573`) + its rollback | `commit_settings_guarded` |
| `commit_versioned_key` Stage 3 (`settings.rs:550`) | `commit_settings` |
| `record_orphan` (`settings.rs:614`) | `commit_settings` |
| `cleanup_orphaned_keychain_items_with` (`settings.rs:669`) | `commit_settings` |
| `commit_versioned_key` Stage 4 (rare storage-failure rollback) | `commit_settings_if` via `rollback_key_pointer` — conditional, restores only the key reference; closed in the Stage 4 closure audit (`P0_ROUND3_SETTINGS_CONCURRENCY_CLOSURE.md`) |
| `SettingsStore::new` legacy migrations | direct write at startup, no concurrency |

---

## 3. Does a race exist, and how was it tested?

**Yes — the race existed in the pre-fix code and is now closed.** Evidence:

| Test | Type | Result |
|---|---|---|
| `settings::tests::guarded_commit_rejects_a_stale_expected_endpoint` | U (deterministic) | A second `SettingsStore` on the same directory commits endpoint C while the dialog is open. `commit_settings_guarded` returns `AppError::Config`, C remains, `build` never runs. **passed** |
| `settings::tests::guarded_commit_keeps_a_key_rotated_after_the_snapshot` | U | Key rotated sk-old → sk-new after the snapshot; the commit keeps the rotated account; `llm_config_with_key_store` returns `sk-new`. **passed** |
| `projects::tests::import_keeps_the_key_reference_current_at_commit_time` | U | The import confirmation closure rotates the key; after the import the persisted pointer names the new account, the old item is gone, and the endpoint change is applied. **passed** |
| Mutation check | U | Reverting the retention source from `current` to the pre-dialog `previous` snapshot makes the import test fail with "the import must not resurrect the reference to the deleted item" — the test detects the original defect. Fix restored afterwards. **fail-on-mutation confirmed** |

No timing dependence: the tests drive the concurrent writer from inside the confirmation
closure (the exact window the bug needed), so they are deterministic.

---

## 4. Corrected documentation terminology

### 4.1 `P0_ROUND3_SECURITY_INVENTORY.md`

* Class label renamed `GIT — repository mutation via OpManager` → **`GIT — repository
  operations`** (totals table and section heading), because the class contains two read-only
  commands (`refresh_project`, `git_create_patch`).
* Routing figures kept unchanged and call-site based: 68 GIT-class commands, 66 GIT commands
  routed through OpManager, 2 additional routed commands outside GIT (`init_git_project`,
  `save_gitignore`), **68 routed total**.
* Stale `save_gitignore` reference corrected: `git.rs:3038` → `git.rs:3354`.

### 4.2 `P0_ROUND3_REMEDIATION_REPORT.md`

* §15 no longer implies import can authorise key deletion. It now states: settings import
  never deletes a locally stored Keychain item; a previously valid key survives import and
  startup; `delete_stored_api_key: true` is rejected before mutation; replacing an existing
  key requires separate explicit confirmation through Settings (§5.1).
* §5.2 added: the concurrency defect, the locked compare-and-commit design, the three tests and
  the mutation check.
* §13/§14/§15 counts updated to the actual final run (453 Rust tests at the time of this audit; 457 after the Stage 4 closure, fmt/clippy clean).

### 4.3 Discrepancies recorded in historical audit documents (not edited)

These live in `P0_ROUND3_FINAL_AUDIT.md`, `P0_ROUND3_FINAL_COMMAND_RECONCILIATION.md` and
`P0_ROUND3_FINAL_EVIDENCE_MATRIX.md`; the task forbids overwriting historical reports, so they
are recorded here:

* **D1** — those files claim a "true routed total = 70" (`FINAL_AUDIT:171-174`,
  `FINAL_COMMAND_RECONCILIATION:90/136`, `FINAL_EVIDENCE_MATRIX:46/66`). Measured total is
  **68**: F-7 added `init_git_project` + `save_gitignore` to the 68-command GIT class without
  subtracting the 2 unrouted read-only members. `SECURITY_INVENTORY:20/:194` state 66 + 2 = 68
  correctly.
* **D2** — stale call-site line numbers: `save_gitignore` `run_op` is at `git.rs:3354` (not
  3038); `toggle_hook` `OpKind` at `git.rs:4183` (not 3858); `refresh_project` at
  `git.rs:566` (not 555); `git_create_patch` at `git.rs:2643` (not 2430). The two remediation
  docs were corrected; the historical audit text was left as written.
* **D3** — those files say the two read-only GIT commands "accept a renderer path without
  `validate_repo_path`". That describes the pre-fix state; both now call
  `validate_registered_repo_path` (`git.rs:570`, `git.rs:2648`).

---

## 5. Reconciled F-6 inventory counts

Independent re-derivation (separate read-only agent, plus lead verification against source):

| Quantity | Value | How verified |
|---|---:|---|
| Registered commands | 196 | `src-tauri/build.rs:15-212` `APP_COMMANDS`, 196 unique |
| Path-argument commands | **120** | signature extraction over all `#[tauri::command]` bodies; 196 − 76 |
| Gated | **108** | each body contains a backend authorization boundary before path use |
| Documented exceptions | **12** | no filesystem use of the argument (or stat-only) |
| Sum | **120 = 108 + 12** | mutually exclusive; every command appears exactly once |

Mechanism breakdown (exclusive, sums to 108):

```
92  validate_registered_repo_path (direct)
 2  validate_review (ai_review, ai_review_streaming)
 4  resolve_authorized_dir (+ ensure_openable_dir / read_regular_file_in_root)
 1  read_readme_preview → resolve_registered_project_root
 1  authorize_cwd (terminal_open)
 2  native root consent (confirm_project_roots)
 3  backend native picker (pick_directory / pick_workspace_file)
 1  validate_archive_destination + backend save dialog (create_archive)
 2  read_repo_file_text / write_repo_file
---
108
```

* `108 = 88 hardened this pass (27 read-only Git + 4 AI + 29 previously `validate_repo_path`-only
  + 28 routed-without-validation) + 20 gated before this pass.`
* **Eight second-file-argument restrictions** confirmed: `resolve_repo_relative` (`git.rs:175`)
  directly in `blame_file`, `get_file_diff`, `get_file_diff_stats`, `git_file_history`,
  `git_stage_file`, `git_unstage_file`; via `dirty_file_target` (`git.rs:371`) in
  `git_discard_file`; via `conflict_file_target` (`git.rs:385`) in `git_resolve_conflict` — each
  after `validate_registered_repo_path` on the repository path.
* Scope caveats now documented in the inventory itself: the six `workspace_id` commands match
  the token set but are DB ids (strict path-only reading would be 114 = 108 + 6);
  `authorize_operation` performs `std::fs::canonicalize` (stat/readlink only) and its ticket is
  consumed by no command; payload-embedded paths in `import_projects` are outside the
  signature-level definition but are authorized by `plan_import_targets` +
  `confirm_project_roots`.
* An automated scan for path use **before** the gate in every gated body (`validate_repo_path(`,
  `Repository::open`, `GitService::`, `std::fs`, `Command::new`, `open(`) returned zero hits.

---

## 6. Final command / ACL / routing counts

| Claim | Measured | Status |
|---|---:|---|
| `APP_COMMANDS` vs `generate_handler!` | 196 / 196, symmetric difference ∅ | consistent |
| Classification sum | 68+55+31+6+8+2+12+2+4+3+4+1 = **196**, 0 cross-class duplicates, 0 unclassified | consistent |
| GIT class | 68 (includes the read-only `refresh_project`, `git_create_patch`) | consistent |
| GIT routed through OpManager | 66 | consistent |
| Routed outside GIT | 2 (`init_git_project` direct `ops.run` at `projects.rs:655-656`; `save_gitignore` `run_op` at `git.rs:3354`) | consistent |
| Routed total | **68** = `run_op` 40 + `run_op_as` 4 + `run_op_opts` 6 + `run_repo_scoped_op` 9 + `run_batch_locked` 6 + `run_multi_with_env` 2 + direct `ops.run` 1 | consistent (call-site based) |
| Mutating repository operations outside OpManager | **0** (128 non-routed commands scanned; the single apparent hit was a body-slicing artifact — `init_repo` belongs to `init_git_project_core`, which runs inside `OpKind::InitProject`) | consistent |
| `get_llm_api_key` classification | RO only; SM = `{set_llm_api_key, upsert_git_credential}` | consistent |
| Generated ACL permissions | **392** = 196 allow + 196 deny (`gen/schemas/acl-manifests.json` `__app-acl__`); not to be confused with capability permission counts | consistent |
| Capability permissions | `default` → `["main"]` 216 = 196 app + 20 core/plugin; `terminal` → `["terminal"]` 27 = 23 app + 4 core | consistent |
| Runtime GUI / window-scoped ACL | **NOT_VERIFIABLE** (no GUI harness; static + manager-level tests only) | stated, not claimed |
| Inactive ticket API | documented as inactive everywhere; native confirmation inside `OpManager::execute` is the enforced boundary | consistent |

---

## 7. Tests run and exact results

All Rust verification used an isolated target directory (`CARGO_TARGET_DIR=/tmp/r3-consistency-target`):

| Command | Result |
|---|---|
| `cargo fmt --check` | exit 0 (`FMT_OK`) |
| `cargo clippy --all-targets -- -D warnings` | exit 0, no warnings |
| `cargo test` | **447 lib + 2 + 4 integration = 453 passed, 0 failed** (457 after the Stage 4 closure: 451 lib + 6 integration) |
| `cargo test --lib guarded_commit` | 2 passed, 0 failed |
| `cargo test --lib import_keeps_the_key_reference_current_at_commit_time` | 1 passed, 0 failed |
| `cargo test --lib commands::settings` | 37 passed, 0 failed (includes the real macOS Keychain test) |
| `cargo test --lib commands::projects` | 48 passed, 0 failed |

Frontend: **no frontend source changed in this pass**, so `npx tsc --noEmit` / `npx vitest run`
were not re-run; the previous pass recorded exit 0 and 110 files / 710 tests passed. That is
prior evidence, not a result of this pass.

---

## 8. Remaining limitations

* **F-4** — the `authorize_operation` ticket API remains inactive (no command consumes a
  ticket). Native confirmation inside `OpManager::execute` is the enforced boundary; no
  document claims otherwise.
* **Runtime GUI / multi-window ACL** — NOT_VERIFIABLE in this environment (no GUI harness).
  Static capability configuration and manager-level tests only.
* **`commit_versioned_key` Stage 4** — *closed after this audit*: the rollback now uses the
  locked conditional `commit_settings_if` (`rollback_key_pointer`) and never restores a stale
  full snapshot. See `P0_ROUND3_SETTINGS_CONCURRENCY_CLOSURE.md`. Remaining settings
  limitations are cross-process writes (no single-instance guard) and a possible unreferenced
  Keychain item after two racing rotations.
* **Path authorization depth** — the 88 hardened commands are proven by a shared-helper
  behavioral test plus source-level inventory assertions, not 88 independent fixtures; the 12
  exceptions are source-inspection only.
* **Historical audit text** — D1/D2/D3 above remain in the historical audit documents by
  design (not overwritten).
* **Unrelated working-tree observation** — `src-tauri/Cargo.toml` carries an uncommitted
  `[profile.dev]` build-profile block not authored by these passes; build-profile only, no
  runtime/security effect.
* **Inherent** — an already-authorized terminal renderer can execute commands as the user;
  process cleanup cannot survive SIGKILL or machine crashes.

---

## 9. Verdict

**SAFE TO MERGE (with the documented residuals).**

This verdict is not based on documentation consistency alone:

* A **real race existed** in the endpoint-confirmation path (check outside the lock, write
  after an `await` via `update_all`), and it could both lose a completed key rotation and
  silently revert a concurrent endpoint change. It is now closed by a single-lock
  compare-and-commit used by every consent-gated writer (plus the remaining non-consent
  writers), with three deterministic regression tests and a mutation check proving the tests
  catch the original behaviour.
* The documentation corrections (terminology, §15 wording, F-6 arithmetic, stale line
  references) were made against actual source, not by bending numbers; the independent
  re-derivations agree with the shipped inventory.

**Post-audit closure.** The Stage 4 residual named above was audited separately and fixed:
`update_all` is now `#[cfg(test)]`-only, and the rollback is a locked conditional commit that
restores only the key reference (`P0_ROUND3_SETTINGS_CONCURRENCY_CLOSURE.md`). The verdict
above stands with that residual resolved.
* No unresolved blocker was found: no arbitrary renderer archive overwrite, no automated
  `index.lock` deletion, no import path that deletes or silently redirects a stored key, no
  mutating repository operation outside OpManager, and no destructive command that relies only
  on a frontend modal.

The residuals in §8 are documented limitations, not unverified security claims.
