# P0 Round 3 — Final Adversarial Merge Audit

Audit-only. No production source, test, report, or acceptance document was modified. Tests were run with
`CARGO_TARGET_DIR=/tmp/r3-audit-target`. Branch `p0-remediation-round2`, HEAD
`a1c1ebb5e5e57890f273075fb98ed152aa14271d`.

## Executive verdict

**NOT SAFE TO MERGE.**

The P0-1 (archive), P0-2 (index.lock), P0-3 (key rotation), P0-5 (terminal ownership) and P0-6 (cancellation)
core implementations are genuinely present in source and are backed by behavioral/integration tests that I
re-read and re-ran. However the audit found **one blocking data-loss path that the implementation report
presents as the opposite of what the code does**, plus one misleading security-disclosure defect in the same
area:

* **F-1 (BLOCKING).** Importing any settings backup silently discards the machine's previously stored LLM API
  key, and an unattended startup path deletes the Keychain item on the next launch. This happens even when the
  imported endpoint is identical to the current one (no dialog is shown at all). The report and the security
  inventory assert the opposite ("never deletes a Keychain item", "No destroyed previous LLM key").
* **F-2 (supporting).** The confirmation that *is* shown on an endpoint change says "Your stored API key will
  be sent to a new endpoint" — for the import path this is false: the key is cleared, not sent.

Under the audit rules an unacknowledged credential data-loss path and a false security claim about credential
handling block approval. Both are small, local fixes (see §7).

Everything else verified is recorded below with exact file/line and test evidence.

## Repository integrity

| Point | Value |
| --- | --- |
| Branch | `p0-remediation-round2` |
| HEAD | `a1c1ebb5e5e57890f273075fb98ed152aa14271d` |
| Before | 81 entries — 58 modified, 1 deleted (`src/lib/terminalDiag.ts`), 22 untracked; 14 `P0_*.md` present |
| After | Unchanged except the 3 new audit files created by this audit |
| Prohibited ops | none performed (no commit/merge/reset/checkout/stash/clean/restore) |

## Audit 1 — Imported endpoint and API-key binding

Source read: `src-tauri/src/commands/projects.rs` (`sanitize_imported_settings:1436`,
`carry_previous_key_reference:1487`, `import_all_settings_core:1576`), `src-tauri/src/commands/settings.rs`
(`referenced_account:32`, `migrate_llm_key:301`, `migrate_llm_key_with:315`, `set_llm_api_key_with:382`,
`commit_versioned_key:405`, `cleanup_orphaned_keychain_items_with:542`, `confirm_llm_network_change:633`,
`set_llm_api_key_guarded:748`), `src-tauri/src/lib.rs:77` (startup migration), `src-tauri/src/services/llm_service.rs`
(Bearer header `:1080/:1263`, `validate_endpoint:870+`), `src-tauri/src/commands/ai_review.rs:217-233`.

Explicit answers:

1. **Does endpoint-change confirmation tell the user the existing key will be reused with the new endpoint?**
   For `update_settings` / `update_settings_partial`: **yes** — the key is retained (`restore_secret_fields`)
   and `backend.ai.confirmNetworkChangeEndpoint` = "Your stored API key will be sent to a new endpoint:\n\n
   {{endpoint}}\n\nContinue?". For `import_all_settings`: **the same text is shown but it is false** — the
   import clears the key (`sanitize_imported_settings` sets `api_key=""`, `key_in_keychain=false`,
   `keychain_account=None`), so no key is sent; it is discarded (F-2).
2. **Is the key reference endpoint-bound or only globally associated with LLM settings?** Only globally
   associated: `referenced_account()` returns a single `keychain_account` (or the legacy `llm-api-key`). It is
   not bound to `llm.endpoint`. Endpoint safety rests on (a) `LlmService::validate_config` / `validate_endpoint`
   SSRF checks, (b) the confirmation, and (c) `list_llm_models` reusing the stored key only when the request
   endpoint equals the saved one (`ai_review.rs:217-233`) — a real mitigation, verified.
3. **Can a crafted backup change the endpoint and retain the old key?** **No.** After import
   `api_key` is empty, `key_in_keychain=false`, `keychain_account=None`; the previous account is only recorded
   in `orphaned_keychain_items`. A portable file therefore cannot redirect K to endpoint B. (It can cause K's
   deletion — F-1 — but not its disclosure.)
4. **Can the user accept the endpoint change without understanding that the old key will be sent to the new
   service?** For a retained key the dialog states it clearly. For import the user is actively **misinformed**:
   told the key will be sent, when in reality it will be discarded (F-2). Classify as a security issue.
5. **Does any failure or cancellation leave the old endpoint/key pair intact?** **Yes**, verified:
   `declined_endpoint_change_leaves_settings_and_key_reference_untouched`,
   `endpoint_change_that_fails_confirmation_rolls_back`, `settings_write_failure_leaves_the_previous_settings_intact`
   (`commands/projects.rs` tests), plus `commit_versioned_key` restores `original` if the pointer re-read fails.

Finding detail (F-1) — evidence chain:

* `carry_previous_key_reference` (`projects.rs:1487-1496`) **always** appends the account returned by
  `referenced_keychain_account(previous)` to `imported.llm.orphaned_keychain_items`.
* `import_all_settings_core` (`projects.rs:1576`) then persists that via a single `store.update_all(&imported)`.
* At the next launch `lib.rs:77` calls `settings_store.migrate_llm_key()` → `migrate_llm_key_with`
  (`settings.rs:315`) → first statement `self.cleanup_orphaned_keychain_items_with(store)`
  (`settings.rs:542`), which calls `store.delete_at(account)` for every orphan that is not the currently
  referenced item. The referenced account is now `None`, so the previously live key is deleted.
* This runs for **every** import, including same-endpoint imports, which skip the dialog entirely (proved by
  `unchanged_endpoint_import_orphans_the_previous_key_instead_of_deleting_it`, `projects.rs:2257`, and
  `legacy_keychain_reference_is_orphaned_on_import`, `projects.rs:2309` — both behavioral unit tests that
  assert the orphan ledger, not key survival).
* The source comment says cleanup happens "on a key operation the user initiated"; the startup call is
  unattended, so this is inaccurate. The implementation report (P0-4 bullet) and
  `P0_ROUND3_SECURITY_INVENTORY.md` gate row ("No destroyed previous LLM key") assert preservation, so the
  data loss is unacknowledged.

Reproduction (no real key needed): install a key (fake test store or real Keychain test entry), set
`key_in_keychain=true` with an account; run `import_all_settings_core` with any `ExportData` (same endpoint);
observe `after.llm.key_in_keychain==false` and `after.llm.orphaned_keychain_items` contains the old account;
then call `store.migrate_llm_key_with(&fake)` (what startup does) and observe the fake item removed. Existing
test `unchanged_endpoint_import_orphans_the_previous_key_instead_of_deleting_it` already demonstrates the first
half. Severity **High** — irreversible loss of the user's stored credential on a routine action.

## Audit 2 — Capability manifest arithmetic and runtime isolation

Independently extracted from source and generated artifacts:

| Source of truth | Result |
| --- | --- |
| `src-tauri/build.rs` `APP_COMMANDS` | 196 unique strings |
| `src-tauri/src/lib.rs` `generate_handler!` | 196 handlers; set-identical to `APP_COMMANDS` (python set diff = ∅ both ways; `terminal_open` present, its multi-line attribute defeated a naive regex only) |
| `#[tauri::command]` functions across `src-tauri/src/commands/*.rs` | 195 matched + `terminal_open` = 196 |
| `capabilities/default.json` | windows `["main"]`, **216** permissions = 20 non-app (core:default; 13 `core:window:allow-*`; `dialog:default`; `dialog:allow-open/ask/confirm/save/message`) + **196** `allow-*` (one per command) |
| `capabilities/terminal.json` | windows `["terminal"]`, **27** permissions = `core:default` + 3 `core:window` (start-dragging/is-focused/hide) + **23** `allow-*` |
| `gen/schemas/capabilities.json` | exactly two capabilities: `default`→`["main"]` 216, `terminal`→`["terminal"]` 27 |
| `gen/schemas/acl-manifests.json` `__app-acl__` | **392** permissions = 196 allow + 196 deny |
| `src-tauri/permissions/autogenerated/*.toml` | 196 files |
| gitignore | `src-tauri/gen/` and `src-tauri/permissions/` are gitignored (`.gitignore:9,12`) — build outputs |

Reconciliation of the four numbers the task cites:

* **196 registered commands** — confirmed (APP_COMMANDS = generate_handler = 196).
* **392 generated app ACL permissions** — actual (2 per command: `allow-<cmd>` + `deny-<cmd>`).
  The report/inventory figure **394 is wrong**: 394 = 2×197, a stale count left over from a build when a
  197th command (`git_clear_stale_index_lock`, since removed) still generated a permission. See F-5.
* **216 default capability permissions** — confirmed = 196 app + 20 core/plugin.
* **27 terminal capability permissions** — confirmed = 23 app + 4 core (default + 3 window).

Capability/window mapping verified: main window gets only `default`; terminal window gets only `terminal`.
The terminal capability grants only terminal I/O + the 4 ownership commands + a minimal read-only set
(`list-projects`, `list-project-scripts`, `list-custom-commands`, `list-run-presets`, `get-settings`) plus
`create-run-preset`, `delete-run-preset` (backend native-confirmed), `open-in-finder`, `open-in-terminal`.
It grants **no** settings-write (`set-llm-api-key`/`update-settings`/`import-all-settings`), **no**
credential mutation, **no** archive (`create-archive`), **no** Git mutation (`switch-branch`, `git-*`), and
**no** `fs:`/`shell:`/`dialog:` plugin permission. Command availability was verified statically
(manifest + generated schema) in a fresh build.

Session ownership is **independent of capability membership**: `terminal_write/resize/close` check the
backend `SessionMeta.owner` against the framework-injected `WebviewWindow` label (`terminal.rs:1088/1094/1106`,
`require_owner:1066`), not merely that the caller holds `allow-terminal-write`. So a window that holds the
permission still cannot drive another window's session.

**Runtime distinction (must not be overclaimed):** no GUI harness is available in this environment
(`G = none`). Actual denied-IPC invocation through a live webview was **not** performed. Therefore
"window-scoped runtime ACL" is at best **PARTIALLY_FIXED** (static/manifest proof only). The acceptance matrix
correctly marks the "verify availability in the running app" row PARTIALLY_FIXED (`P0_ROUND3_ACCEPTANCE_MATRIX.md:85`)
but its P2 row `:162` labels "Window-scoped runtime ACL" VERIFIED_FIXED — that label is unsupported (F-10).

## Audit 3 — Command inventory consistency

Re-parsed `P0_ROUND3_SECURITY_INVENTORY.md` per-command table and re-derived totals:

| Class | Count |
| --- | --- |
| GIT (OpManager-routed Git mutation) | 68 |
| RO (read-only) | 55 |
| RM (reversible metadata update) | 31 |
| PD (permanent metadata deletion, native confirm) | 6 |
| FS (filesystem read/write, validated path) | 8 |
| ARCH (native save + validated destination) | 2 |
| TC (terminal process control, per-session owner) | 12 |
| SM (secret mutation) | 2 |
| SC (security config change) | 4 |
| EP (external process launch) | 3 |
| NET (LLM network endpoint validation) | 4 |
| OPC (operation control, owner-checked) | 1 |
| **Total** | **196** |

Every command appears exactly once; 0 duplicates, 0 unclassified. Findings against the inventory's own
claims:

* **F-6 (Low, accuracy).** `refresh_project` (`git.rs:555`) and `git_create_patch` (`git.rs:2430`) are in the
  GIT (mutating/locked) bucket but are **read-only**: `create_patch` runs `git format-patch -1 <hash> --stdout`
  (`git_service.rs:3526-3532`) which writes nothing; `refresh_project` reads status and only updates a DB
  activity timestamp. Effective *mutating* GIT = 66. Both also accept a renderer `path` without
  `validate_repo_path`, unlike the hardened repo commands (a low-severity unregistered-repo read; not a write).
* **F-7 (Low, double-count).** The concept row (`P0_ROUND3_SECURITY_INVENTORY.md:20`) and line 178 list
  "68 GIT commands + `init_git_project`/`toggle_hook`/`save_gitignore`", but `toggle_hook` is already inside
  the GIT 68 (only `init_git_project` and `save_gitignore` are extra). True OpManager-routed count = **70**
  (68 + 2), not 71.
* **F-8 (Low, overstated claim).** "Targets from backend state, never renderer list" is only true for
  `OpKind::Clean` (`op_manager.rs:658` `derive_targets_from_repo`). `git_reset` passes the renderer's `target`
  (`git.rs:1399`); `delete_merged_branches` derives and *validates* against `merged_branch_targets`
  (`git.rs:2825-2843`); force-push derives `push_branch_target` (`git.rs:1454-1459`). No substitution bypass
  was found because the confirmation/ticket binds exactly the target set the worker later consumes.
* OpManager routing vs repository locking vs native confirmation are kept as separate columns — correct.
  Native file/folder selection is listed separately and is not treated as authorization — correct.

Routing spot checks (all pass): `pull_all/push_all/sync_all` → `run_batch_locked` (`git.rs:2057/2077/2197`);
`execute_task_workspace_plan` → `ops.run_multi_with_env(Batch(TaskWorkspaceExecute))` (`task_workspaces.rs:448-495`);
`delete_merged_branches` → `run_op_opts(OpKind::DeleteMergedBranches).non_cancellable()` (`git.rs:2846`);
`save_gitignore` → `OpKind::SaveGitignore` (`git.rs:3038`); `toggle_hook` → `OpKind::ToggleHook`
(`git.rs:3858`); `init_git_project` → `OpKind::InitProject` (`projects.rs:657`). No true mutation bypasses
OpManager; the only OpManager-external "GIT" entries are the two read-only commands in F-6.

## Audit 4 — Cancellation and timeout semantics

Source read: `src-tauri/src/services/op_manager.rs` (`CancelToken:79-126`, `cancellation_class:542`,
`requires_confirmation:469`, `execute` clamp `:1487`, gate `:1510-1530`, lock/join `:1596-1656`,
outcome classification `:1640-1665`, timeout `:1690-1705`, `cancel_owned`), `src-tauri/src/services/git_service.rs`
(`run_with_timeout:1621`, poll/kill `:1660-1672`, `kill_child_tree:1534-1541`, `kill_process_group`),
`src-tauri/src/commands/git.rs` (`git_push:1477`, `git_pull:1515`), `src-tauri/src/commands/task_workspaces.rs:480-492`.

* **Every cancellable op checks the token at a safe boundary.** Exactly five kinds are `Cancellable`
  (Push, ForcePush, Pull, Fetch, Sync). They forward `cancel.flag()` into `GitService::run_with_timeout`,
  which polls `try_wait` and, when the token is signalled, `kill_child_tree` (kill process group) and returns
  `Err(Cancelled)`. Verified in source, and by `cargo test` (op_manager + `cancellation` filters in the 430).
* **Every non-cancellable op is honestly reported.** `cancellation_class()` is an exhaustive match (no `_`
  arm) over 62 variants/67 instances: 5 Cancellable, 6 BatchFanOut(`NonCancellable`), 3 FastLocalWrite
  (`ToggleHook`,`SaveGitignore`,`InitProject`), 53 AtomicMutation. `execute` clamps
  `cancellable = cancellable && kind.is_cancellable()`, and `cancel_owned` returns `NotCancellable` for those
  kinds. `every_op_kind_has_an_explicit_cancellation_class` +
  `a_call_site_cannot_advertise_a_non_cancellable_kind_as_cancellable` guard it.
* **Cancellation cannot be requested by a different window.** `cancel_git_op` computes the owner from the
  injected `WebviewWindow` and calls `ops.cancel_owned(id, Some(&owner))`; `cancel_owned` order is
  NotFound → NotOwner → AlreadyTerminal → NotCancellable → AlreadySignalled → Signalled. Covered by
  `cancel_from_a_different_window_is_refused`. Residual: batch operations are started with `owner=None`
  (`run_multi_with_env`), so **any** window may cancel a batch; documented, not a safety hole (batches are
  non-cancellable at the worker level).
* **A timeout cannot release a lock while the worker still runs.** Locks are acquired (`acquire_many`, sorted)
  *before* the entry is registered and the `RepoLockGuard` is moved into the finisher task, dropped only after
  `joined.await` returns (worker thread finished). On timeout the state is `TimedOutStillRunning`
  (`may_still_mutate = true`), not terminal, and the guard stays alive. Comment at `:1600` matches the code.
* **A worker that ignores cancellation cannot produce a false `Cancelled`.** If the worker returns `Ok` after a
  cancel request the state is `SucceededDespiteCancel`; if it returns `Err`, `Failed` unless the error is
  `AppError::Cancelled` / legacy `"Operation cancelled"` prefix. Verified.
* **Batch cannot bypass the per-repo lock policy.** `run_multi_with_env` passes every repo to `execute`, which
  acquires all repo locks with the same sorted `acquire_many` before running the fan-out.
* No cancellation checkpoints were added to AtomicMutation kinds — they remain non-cancellable, which is the
  safe choice.

## Audit 5 — Native confirmation boundary

Source read: `src-tauri/src/commands/op_manager.rs` (`authorize_operation:64-110`, `build_confirm_body:23-37`,
`register_ticket`, `consume_ticket:1202-1226`), `src-tauri/src/services/op_manager.rs` (`AppEnv::confirm:984-989`
→ `show_native_confirm`), plus each confirmed command (`remove_project_core:445`, `delete_group_core`,
`delete_review_core`, `delete_git_credential:155`, `delete_custom_command:70`, `delete_run_preset:60`).

* **Dialog is backend-triggered, not a frontend modal.** `AppEnv::confirm` calls the native
  `show_native_confirm`; `execute` requires it for every `requires_confirmation()` kind; decline ⇒
  `AppError::Cancelled` before any mutation. The DB-deletion commands each look up the authoritative row and
  return `NotFound` without a dialog when absent.
* **Dialog content.** `build_confirm_body(title, description, targets)` shows operation title, a description
  ("This operation cannot be undone."), and up to 20 `Affected:` targets. **F-3 (Medium):** it does **not**
  show the canonical repository path, though §P1-§10 requires the dialog to display "the actual operation,
  repository, and relevant targets". A user mutating a Git repo therefore cannot confirm *which* repo. No test
  asserts repository text. Not a bypass, but an unmet explicit requirement.
* **Renderer cannot swap the target after consent.** `consume_ticket` requires operation ==, repo ==,
  `hash_targets(targets)` ==, unexpired, single-use. **F-4 (Low/Medium):** no command passes a ticket —
  `grep '.ticket(' src-tauri/src` outside `op_manager.rs` = 0 call sites — so the ticket machinery
  (`authorize_operation`/`register_ticket`/`consume_ticket`) is **inactive**. Every destructive op instead uses
  `execute`'s internal `env.confirm(...)` path with the same (repo-less) body. The binding code is correct but
  unexercised; documentation implying tickets gate operations is inaccurate. It is not a security bypass
  because the dialog is still mandatory and the target set it displays is the exact set the worker consumes.
* **No alternate/batch bypass.** All batch kinds carry `requires_confirmation()` and pass through `execute`'s
  dialog path; DB deletions are separate commands each with their own dialog.

`authorize_operation` verdict: **redundant/inactive, not a bypass.** It duplicates the confirmation `execute`
already performs and is never wired to a ticket; it should either be used by the mutation commands or removed
(together with the unused ticket store) to avoid a false impression of a ticket-bound authorization layer.

## Finding summary

| ID | Severity | Finding | New/Residual | Evidence (file:line) | Test (type) | Merge impact |
| --- | --- | --- | --- | --- | --- | --- |
| F-1 | High | Import silently discards the stored LLM key; startup deletes the Keychain item; same-endpoint import does it with no dialog; report claims the opposite | New | `projects.rs:1487-1496`, `:1576`; `lib.rs:77`; `settings.rs:315,542` | `unchanged_endpoint_import_orphans_the_previous_key_instead_of_deleting_it`, `legacy_keychain_reference_is_orphaned_on_import` (behavioral unit) — demonstrate the orphan, not survival | **BLOCKER** (unacknowledged data-loss of credential) |
| F-2 | Medium | Import-path confirmation says the key "will be sent to a new endpoint" but the import clears the key | New | `settings.rs:655-665`; `projects.rs:1436` | `accepted_endpoint_change_applies_only_after_native_consent` (behavioral unit; does not assert key retention) | Supporting blocker (false security disclosure) |
| F-3 | Medium | OpManager destructive dialog omits the repository path | Residual/New | `commands/op_manager.rs:23-37` | none asserts repo text (source inspection) | Non-blocking (§P1-§10 gap) |
| F-4 | Low/Med | Ticket mechanism inactive; `authorize_operation` never used | Residual | `commands/op_manager.rs:64-110,1202-1226`; `.ticket(` grep = 0 | none (source inspection) | Non-blocking (no bypass) |
| F-5 | Low | ACL count misreported 394 vs actual 392 | New (doc) | `gen/schemas/acl-manifests.json`; `build.rs` 196 | python reconciliation | Doc correction |
| F-6 | Low | `refresh_project`, `git_create_patch` misclassified as GIT; unvalidated `path` | New | `git.rs:555,2430`; `git_service.rs:3526` | source inspection | Doc + optional hardening |
| F-7 | Low | `toggle_hook` double-counted; routed total is 70 not 71 | New (doc) | `P0_ROUND3_SECURITY_INVENTORY.md:20,178` | source inspection | Doc correction |
| F-8 | Low | "Targets always backend-derived" overstated | New (doc) | `op_manager.rs:658`; `git.rs:1399,1454,2825` | source inspection | Doc correction |
| F-9 | Low | `export_all_settings` leaves `keychain_account`/orphan ledger in the backup JSON | New | `projects.rs:1395-1414` | source inspection | Minor info exposure |
| F-10 | Low | Matrix marks runtime ACL VERIFIED_FIXED with static-only proof | New (doc) | `P0_ROUND3_ACCEPTANCE_MATRIX.md:162` vs `:85` | — | Correct label to PARTIALLY_FIXED |

Positively verified (not findings): archive has no renderer destination and hard-refuses overwrite with real
`git archive` tests; index.lock removal is gone and a real external `GIT_DIR` lock is never touched; key
rotation is staged/verified/pointer-durable and has a real macOS Keychain test; terminal ownership is enforced
from `WebviewWindow` identity in session metadata; cancellation classification is exhaustive and honest;
timeout cannot drop a live lock; all destructive paths show a backend dialog; `read_repo_file_text` /
`write_repo_file` use `O_NOFOLLOW` + inode verification.

## Residual risks (accepted / documented)

* Runtime GUI IPC deny/allow and live multi-window focus handoff: **NOT_VERIFIABLE** here (no GUI harness;
  manager-level and mocked tests only, fail-closed).
* An already-authorized terminal renderer can execute commands as the user (inherent; documented).
* `Sync` cancellation may stop between fetch and pull; each step atomic, no corruption.
* Process cleanup cannot survive SIGKILL/host crash or a `setsid()` descendant (documented, not claimed).
* Batch operations are unowned → any window may cancel them (harmless, they are non-cancellable workers).
* Terminal popup may launch terminals/Finder (product feature, path-validated).

## Smallest corrective change for the blocker (not implemented — audit only)

In `src-tauri/src/commands/projects.rs` `import_all_settings_core`:

1. Replace the current unconditional `carry_previous_key_reference(...)` with: if the previous settings had a
   key reference (`referenced_account(previous).is_some()` or non-empty plaintext key) **and** the imported
   settings carry no key, then **retain** the previous reference
   (`imported.llm.key_in_keychain = true`, `imported.llm.keychain_account = previous.llm.keychain_account`,
   `imported.llm.api_key` kept only for the legacy plaintext case) instead of orphaning it. Do not add it to
   `orphaned_keychain_items`.
2. The existing endpoint-change dialog then becomes accurate ("your stored API key will be sent to the new
   endpoint"). If the product instead intends to discard the key, add a distinct confirmation stating the key
   will be permanently deleted and gate the orphan recording on that consent.
3. Never let startup cleanup delete an item that was live at the moment of import without explicit consent.

Regression tests required (fake store; one real-Keychain variant):

* `unchanged_endpoint_import_retains_the_previous_key_reference` — after import with same endpoint the
  `key_in_keychain`/`keychain_account` still point at the old item and `migrate_llm_key_with(&fake)` does **not**
  delete it (`fake.get(old) == Some(K)`).
* `endpoint_change_import_keeps_the_key_only_after_confirmation` — decline ⇒ old endpoint+key unchanged
  (extend existing declined test to assert key item still resolvable); accept ⇒ key retained and dialog body
  states the key will be used with the new endpoint.
* `import_that_discards_a_key_requires_explicit_deletion_consent` (only if the discard design is chosen).

## Final merge recommendation

**NOT SAFE TO MERGE.** Drive F-1 (and its disclosure F-2) to zero with the small change above plus the
regression tests, and correct the documentation findings (F-5, F-7, F-8, F-10). F-3/F-4 should be fixed or
explicitly documented as accepted residuals. The remaining P0 implementations are sound and independently
reproduced.
