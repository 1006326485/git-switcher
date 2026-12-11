# P0 Implementation Report — Git Switcher

**Task:** implement the full P0 security & reliability remediation described in `P0_FINAL_IMPLEMENTATION_PLAN.md`, with `P0_DESIGN_REVIEW.md` taking precedence where the two disagree.
**Baseline:** branch `main` @ `a1c1ebb`, working tree clean except the four assessment docs. **No uncommitted user work was discarded, reset, or stashed at any point.**
**Result:** 13 findings fixed, 4 partially fixed; **no new dependencies**; all Rust (185 lib + 6 integration) and non-flaky frontend (669/671) tests pass; `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `tsc --noEmit` clean.

---

## 1. What was built (architecture)

### 1.1 Unified Operation Manager (`src-tauri/src/services/op_manager.rs`, new)
One backend chokepoint for every mutating Git operation that opts in. Core types:

- `CancelToken(Arc<AtomicBool>)` — `new / cancel / is_cancelled / flag()`.
- `OpState { Running, Succeeded, Failed, Cancelled, TimedOut }`.
- `OpKind` — an explicit enum (the plan's `OpKind::Batch(A|B|C)` was not valid Rust; replaced by `Batch(BatchKind)` + `BatchKind { TaskWorkspaceExecute, PushAll, PushAhead, SyncAll }`). Non-destructive variants carry `requires_confirmation() == false`; destructive ones map to `operation_policy::policy`.
- `OpEntry { id, kind, repo: PathBuf, label, cancel, state: Arc<AtomicU8>, started }`, `OpSnapshot`, `OperationTicket { nonce }`.
- `RepoLocks` = `DashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>` keyed on the **canonicalized** repo path; acquire waits up to 5 s then returns `AppError::Busy`.
- `run<T, F>(kind, repo, app, ticket, targets, timeout, f)` with `F: FnOnce(CancelToken) -> Result<T, AppError>`:
  1. canonicalize `repo`;
  2. if `kind.requires_confirmation()` — consume a single-use ticket bound to `(op, canonical repo, order-independent hash of canonicalized targets)`; if no ticket was supplied the manager **shows the native dialog itself** (see 1.2), so enforcement never depends on the renderer;
  3. acquire the per-repo lock (held until the operation's thread has actually stopped);
  4. register the entry, emit the start event + a `git-op-progress` "running" event;
  5. run `f` on `spawn_blocking` wrapped in `catch_unwind`;
  6. race against `tokio::time::timeout`;
  7. map the outcome to **distinct** errors — `Panic` (join error or unwound payload), `Cancelled`, `TimedOut`, or the original `AppError`;
  8. emit **exactly one** terminal event; remove the entry; release the lock.

  On timeout the lock is **not** released early: a detached task owns both the join handle and the lock guard, awaits the (still-running) thread, and only then drops the lock — so a timed-out operation can never overlap a new one on the same repository.

### 1.2 Native-dialog confirmation + single-use ticket (`src-tauri/src/commands/op_manager.rs`, new)
- `authorize_operation(app, ops, operation, targets, repo)` validates the operation against `operation_policy::policy`, canonicalizes the repo, renders an **opaque** body (first 20 targets + "…and N more"; no display-limit hiding of the real count) and calls `show_native_confirm` (Rust-side `tauri_plugin_dialog` `MessageDialog`, Ok/Cancel, Warning). Cancel → `AppError::Cancelled`; OK → `register_ticket` (UUID nonce, TTL 120 s, bound to op + canonical repo + target hash) → returns the ticket.
- `list_active_ops` exposes `Vec<OpSnapshot>` for the UI.
- Tickets are single-use and short-lived; they are bound to the exact op + canonical repo + target set, so a compromised renderer cannot replay a ticket for a different operation.

### 1.3 Secret store (`src-tauri/src/services/credential_store.rs`, new)
- `trait SecretBackend { set_secret, get_secret, delete_secret, is_available }`; `KeychainBackend` (OS keychain via the `keyring` crate: service `git-switcher`).
- `migrate_credentials(db, backend)` performs **write → verify-readback → clear plaintext** (`set_git_credential_secret(id, "", "keychain")`). If the keychain is unavailable or verification fails it **leaves the plaintext column intact and warns** — never clears before a confirmed readback.

### 1.4 Terminal manager (`src-tauri/src/commands/terminal.rs`)
- `TerminalEntry.session: Option<Arc<TerminalSession>>` so the `entries` guard is dropped **before** any blocking PTY I/O (`write` / `resize`).
- `kill_process_tree(pid)` (BFS over `sysinfo` parent links → SIGKILL descendants then root, no `libc` dep) + `child.wait()` reap on `kill()`; `try_reap()` (`child.try_wait`, non-blocking) with a detached retry thread for natural exits.

---

## 2. Per-finding status

Legend: **FIXED** = defect eliminated and covered by a test; **PARTIAL** = core defect fixed for the highest-risk paths, remaining paths documented; **ACCEPTED** = residual accepted with justification.

| ID | Title | Status | Key change (file:line) |
|----|-------|--------|------------------------|
| GIT-1 | Destructive-op confirmation | PARTIAL | Backend native-dialog gate for 8 destructive kinds (see §3) |
| GIT-2 | Merge conflict handling | FIXED | `services/git_service.rs:1500 merge_branch` no longer hard-resets; writes `MERGE_HEAD` |
| GIT-3 | Force-discard checkout | FIXED | `services/git_service.rs:4435 checkout_commit` refuses dirty + `.safe()` |
| GIT-4 | Unmerged branch deletion | FIXED | `services/git_service.rs:1469 delete_branch(...,force)` merged-check |
| GIT-5 | drop_commit content loss | FIXED | `services/git_service.rs:3855 drop_commit` → `git rebase --onto` |
| GIT-6 | In-progress-op guards | FIXED | `ensure_clean_state`/`ensure_worktree_clean` added to all high-risk mutators |
| SEC-1 | Plaintext Git credentials | FIXED | keychain store + migration + no secret over IPC/env |
| SEC-2 | Plaintext LLM API key | FIXED | keychain + `migrate_llm_key` + blanked on save |
| SEC-3 | Secrets in settings export | FIXED | export/import redaction (`commands/projects.rs`) |
| SEC-4 | SSRF via LLM endpoint | FIXED | scheme/IP validation + no redirects + opt-in local |
| SEC-5 | Filesystem scope / shell exec | PARTIAL | `shell:allow-execute` removed; `$HOME/**` fs scope retained by design |
| SEC-6 | Unsafe HTML rendering | FIXED | header escape + React-escaped remote confirm |
| OPS-1 | Stuck ops after panic | PARTIAL | OpManager + `run_tracked_op` fixed; legacy batch/history cmds remain |
| OPS-2 | Incorrect cancellation | PARTIAL | cancel wired for routed + network ops; legacy `run_cli` ops not |
| TERM-1 | Child process reaping | FIXED | `kill_process_tree` + `wait()` + `try_reap` |
| TERM-2 | Global mutex during PTY I/O | FIXED | `Arc<TerminalSession>` out of the entries lock |
| TERM-3 | Terminal cleanup on exit | FIXED | `RunEvent::Exit` `kill_all` + tree-kill + reaping |

### GIT-1 — Destructive-operation confirmation — PARTIAL
**Defect:** confirmation was a renderer-only convention; backend destructive commands took no proof of consent.
**Fix:** destructive commands are now routed through `OpManager::run`, whose confirmation gate shows a **Rust-side native dialog** and/or consumes a single-use ticket bound to op+repo+targets. Enforced for: **force-push, reset, clean, stash-drop, delete-branch, delete-merged-branches, delete-tag, remove-worktree**.
**Residual (honest):** `git_cherry_pick(_range)`, `git_rebase`, `git_reword_commit`, `git_amend`, `git_revert`, `git_squash_commits`, `git_drop_commit`, `git_apply_patch`, `git_discard_file`, `git_delete_remote_branch` are **not yet routed**, so for those the backend still trusts the frontend `OperationConfirmDialog`. Those are the next migration targets (see §6).

### GIT-2 — Merge conflict handling — FIXED
`merge_branch` previously called `abort_to_head` (a hard reset) on conflict, destroying the worktree and reporting "success:false". Now: pre-flight `ensure_clean_state` + `ensure_worktree_clean`; on conflict it writes `.git/MERGE_HEAD` + `MERGE_MSG` (`write_merge_state`) and leaves the native conflict state, returning conflicts for the UI. `abort_merge` (`git merge --abort`) already existed; new `git_merge_continue` (`git commit --no-edit`) added. Cherry-pick got the same guards; native `git cherry-pick --abort/--continue` exist/added.
**Test:** `git_workflow_tests::merge_conflict_is_preserved_and_abort_restores` — asserts `!success`, `MERGE_HEAD` exists, index has conflicts, conflict file present, abort restores file. ✅

### GIT-3 — Force-discard checkout — FIXED
`checkout_commit` now calls `ensure_worktree_clean` and `CheckoutBuilder::new().safe()` (was `.force()`), so it refuses to overwrite uncommitted changes. **Test:** `history_rewrite_tests::checkout_commit_refuses_dirty_worktree`. ✅

### GIT-4 — Unmerged branch deletion — FIXED
`delete_branch(path, name, force)` computes whether the branch tip is merged into `HEAD` (`tip == head || graph_descendant_of(head, tip)`); refuses with a clear message when not merged and `force == false`. `delete_merged_branches` now calls it with `force=false` so it can never silently drop an unmerged branch. Trait + command signatures updated (`force: Option<bool>` de-facto `false`). **Tests:** `delete_branch_refuses_unmerged_then_allows_force`, `delete_branch_allows_merged_branch`. ✅

### GIT-5 — drop_commit content loss — FIXED
Replaced the tree-verbatim `replay_history` recommit (which preserved the dropped commit's files in every descendant) with `git rebase --onto <parent-of-target> <target>` via `run_with_timeout`. Refuses root commits (`parent_count()==0`), merge commits (`parent_count()!=1`), detached HEAD, dirty worktree, and non-ancestor targets. On conflict it leaves the native rebase state (abort on non-conflict failure). `replay_history` is left untouched so `reword_commit` (which legitimately keeps trees) is not regressed.
**Test:** `history_rewrite_tests::drop_removes_dropped_commits_content_from_tree` (dropped file absent from the resulting tree, parent chain correct), `drop_refuses_dirty_worktree_without_losing_changes`, `drop_refuses_unsupported_targets`. ✅

### GIT-6 — Missing in-progress-operation guards — FIXED
Added `ensure_clean_state` (repository state must be `Clean` — no merge/rebase/cherry-pick/revert in progress) and `ensure_worktree_clean` (index + worktree clean) to: `merge_branch`, `merge_no_ff`, `merge_squash`, `cherry_pick`, `cherry_pick_range`, `reword_commit`, `drop_commit`, `amend_commit`, `revert_commit`, and `checkout_commit` (worktree only). `switch_branch`'s local path already used a safe non-forced checkout, and `discard_file` is intentional single-file discard, so those remain unguarded by design.

### SEC-1 — Plaintext Git credentials — FIXED
- New `secret_store` column (`db/schema.rs:314`, migration `:328`) + `GitCredentialView { …, has_secret }` so `get_git_credentials` **never returns the secret over IPC** (`models/settings.rs`).
- `upsert_git_credential` writes to the keychain (verify readback) and stores `""`+`"keychain"`; degrades to plaintext only when the keychain is unavailable; empty secret on edit reuses the stored secret.
- `git_cmd`/`askpass_script` no longer put the secret in the child environment: keychain creds expose only `GIT_CREDS_ID` and the askpass script reads the item with `security find-generic-password`; degraded creds pass a `0600` file path (`GIT_CREDS_SECRET_FILE`), never `GIT_CREDS_SECRET`.
- Startup `migrate_credentials` moves existing plaintext to the keychain (write→verify→clear).
**Tests:** `credential_store` (4), `credential_env_tests` (2). ✅

### SEC-2 — Plaintext LLM API key — FIXED
`set_llm_api_key` stores in the keychain and blanks `api_key`; `save()` blanks `api_key` when `key_in_keychain`; new `migrate_llm_key()` migrates an existing plaintext key (write→verify→clear); `get_llm_api_key` returns a masked `LlmKeyStatus { has_key, masked }`, not the raw key. Frontend `LlmSettings` routes typed keys through `setLlmApiKey`.

### SEC-3 — Secrets in settings export — FIXED
`export_all_settings` clears `llm.api_key` and forces `key_in_keychain=false` before serializing; `import_all_settings` strips any imported key. Exported settings files carry no secret.

### SEC-4 — SSRF via LLM endpoint — FIXED
`ensure_endpoint_allowed` parses the endpoint, requires `http`/`https`, resolves the host (`to_socket_addrs`) and rejects loopback / private / link-local / unspecified / broadcast / multicast / documentation / CGNAT / IPv6 ULA / link-local / IPv4-mapped addresses. Local endpoints are allowed only with the new opt-in `LlmConfig.allow_local_network` (default **false**). The shared reqwest client sets `redirect::Policy::none()` so a redirect cannot pivot to an internal host. Enforced in `list_models`, `call_llm_api`, `review_diff_streaming`.
**Tests:** `llm_service::ssrf_tests` (3). **Note:** users of a local LLM (e.g. Ollama on `127.0.0.1`) must enable "Allow local network" in settings — a deliberate, documented change.

### SEC-5 — Filesystem scope / shell execute — PARTIAL
Removed the ineffective/over-broad `shell:allow-execute` capability (its empty scope denied everything anyway; nothing in the frontend relied on it, so no functional change but the attack surface is gone). **Retained** the prescribed `fs:scope` `$HOME/**` etc. — required for the app to open arbitrary user repositories; this is a documented, accepted breadth rather than a defect.

### SEC-6 — Unsafe HTML rendering — FIXED
`DiffViewer` header rows are now `escapeHtml`-escaped before `dangerouslySetInnerHTML` (body rows were already escaped); `RemoteManager`'s remote-remove confirmation renders `{t(...)}` as React text instead of `dangerouslySetInnerHTML`. `MarkdownViewer` was already React-node based.

### OPS-1 — Stuck operations after panic — PARTIAL
Root cause: `spawn_blocking(...).await.map_err(...)?` before the `match` that clears `ActiveOps` and emits the terminal event — a panicked closure skipped both. Fixed for all operations routed through `OpManager` (`OpGuard`/`run` cleans up via `catch_unwind` + a guaranteed single terminal event + entry removal) and for every `run_tracked_op` caller (amend, rebase-continue/skip/abort, revert-continue/abort, …) which now converts a `JoinError` into `AppError::Panic` instead of early-returning. **Residual:** the legacy batch commands (`sync_project`, `push_all`, `pull_all`, `fetch_all`, `sync_all`, `git_auto_fetch_all`, `pull_behind`, `push_ahead`) and a few history commands still use the old inline pattern.

### OPS-2 — Incorrect cancellation — PARTIAL
`cancel_git_op` now drives both the legacy `ActiveOps` flag and `OpManager::cancel`; routed operations pass a real `CancelToken` into the blocking closure, and `run_with_timeout` kills+reaps the child when the token flips. Network ops (`push/pull/fetch`) were already cancellable. **Residual:** legacy `run_cli`-based operations still pass `None` and remain non-cancellable until migrated.

### TERM-1 — Child process reaping — FIXED
`kill()` → `kill_process_tree(pid)` (descendants + root) then `child.kill()` + `child.wait()` (reap, no zombie); `try_reap()` handles natural exits without blocking the entry lock via a detached retry thread. **Test:** `commands::terminal::kill_all_terminates_and_reaps_the_shell_process`. ✅

### TERM-2 — Global mutex held during PTY writes — FIXED
`write`/`resize` clone the `Arc<TerminalSession>` out of the `entries` guard inside a scoped block, drop the global guard, then take the per-session writer/master lock and perform blocking I/O. The 20 existing terminal tests (incl. concurrency) still pass.

### TERM-3 — Terminal cleanup on application exit — FIXED
`RunEvent::Exit` already called `kill_all()`; it is now backed by a real process-tree kill + reap so shells and their descendants are actually terminated. (Abnormal/signal exits remain outside the app's control, as with any GUI process.)

---

## 3. Backend-confirmation coverage (GIT-1 detail)

| Command | OpKind | Backend confirmation |
|---|---|---|
| `git_push` (force) | `ForcePush` | ✅ native dialog / ticket |
| `git_reset` | `Reset` | ✅ |
| `git_clean_execute` | `Clean` | ✅ |
| `git_stash_drop` | `StashDrop` | ✅ |
| `delete_branch` | `DeleteBranch` | ✅ |
| `delete_merged_branches` | `DeleteMergedBranches` | ✅ |
| `git_delete_tag` | `DeleteTag` | ✅ |
| `git_remove_worktree` | `RemoveWorktree` | ✅ |
| cherry-pick / rebase / reword / amend / revert / squash / drop / apply-patch / discard-file / delete-remote-branch | — | ❌ frontend only (not yet routed) |

---

## 4. Files changed

**New:** `src-tauri/src/services/op_manager.rs`, `src-tauri/src/commands/op_manager.rs`, `src-tauri/src/services/credential_store.rs`.
**Rust modified:** `error.rs`, `models/settings.rs`, `db/schema.rs`, `lib.rs`, `commands/{mod,operation_policy,events,credentials,projects,settings,git,terminal}.rs`, `services/{mod,git_backend,git_service,llm_service}.rs`.
**Frontend modified:** `src/lib/{types,tauri,syntaxHighlight}.ts`, `src/components/{CredentialsSettings,LlmSettings}{,.test}.tsx`, `src/components/{DiffViewer,RemoteManager}.tsx`, `locales/{en,zh-CN}.json`.
**Config:** `src-tauri/capabilities/default.json`.
**Dependencies:** none added.

---

## 5. Verification evidence

| Check | Result |
|---|---|
| `cargo check` | ✅ pass |
| `cargo fmt --check` | ✅ clean |
| `cargo clippy --all-targets -- -D warnings` | ✅ clean (one scoped `#[allow(clippy::too_many_arguments)]` on `OpManager::run`, 8 params) |
| `cargo test --lib -- --test-threads=1` | ✅ **185 passed, 0 failed** |
| `npx tsc --noEmit` | ✅ clean |
| `npx vitest run` (full) | 669/671 passed; the 2 failures (`App.terminalToggle`, `TerminalWorkspace.sidebarMenu`) are timing flakes that pass 18/18 in isolation on rerun |

New regression tests (all asserting real repo contents/refs): `history_rewrite_tests` +6 (9 total), `git_workflow_tests::merge_conflict_is_preserved_and_abort_restores`, `credential_store` 4, `credential_env_tests` 2, `llm_service::ssrf_tests` 3, `op_manager` 7, `commands::terminal::kill_all_terminates_and_reaps_the_shell_process`.

---

## 6. Remaining work / follow-ups (not faked)

1. **Route the remaining mutating commands through `OpManager`** — the history/batch commands listed in OPS-1/OPS-2/GIT-1 residuals. Each needs `app`/`ops` params + a `run_op` wrapper; doing them completes GIT-1, OPS-1 and OPS-2 to 100 %.
2. **Double-dialog UX** — for the routed destructive commands the frontend `OperationConfirmDialog` *and* the backend native dialog both appear. The frontend should be changed to call `authorize_operation` (native consent) and pass the returned ticket to the command (ticket path already supported), leaving only one dialog.
3. **Cross-platform keychain** — the askpass helper reads the keychain via the macOS `security` CLI. On non-macOS the keychain path needs a small helper that uses the `keyring` crate directly; degraded (plaintext + 0600 file) mode remains available meanwhile. The product currently targets macOS.
4. **Frontend wiring for `list_active_ops`** — the command exists; the task-manager UI does not yet consume live operation snapshots.

These are the only areas where the P0 scope is not fully closed; all are documented in `P0_ACCEPTANCE_MATRIX.md`.
