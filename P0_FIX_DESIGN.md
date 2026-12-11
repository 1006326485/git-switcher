# P0 Fix Design — Git Switcher

**Repository:** `/Users/spire/git-switcher` · **Baseline:** `main` @ `a1c1ebb`
**Scope:** implementation-ready remediation for every CONFIRMED / PARTIALLY_FIXED finding in `P0_REVALIDATION_REPORT.md`.
**Status:** design only — no production code is changed by this document. No new crates are introduced; everything builds on crates already in `src-tauri/Cargo.toml` (`git2`, `tokio`, `dashmap`, `keyring`, `portable-pty`, `serde`, `reqwest`).

---

## 0. Principles

1. **Fix the actual product.** Git Switcher is a desktop Git client; the remediation must make Git operations reliable and safe, not introduce a task-orchestration platform.
2. **Smallest correct change.** Prefer a small, central operation layer plus one-line call-site changes over per-command ad-hoc patches.
3. **No new abstractions beyond what the failures demand.** One `OpManager`, one `RepoLocks`, one `ConfirmationRegistry`. No DAG scheduler, no plugin system, no microservices, no generic workflow engine.
4. **Defence at the boundary.** Destructive confirmation, cancellation, and locking are enforced in Rust (the trust boundary), not only in the renderer.
5. **Preserve existing good assets.** Keep the `OperationPolicy` catalogue, the `git-op-*` event names, and the `keyring` plumbing; wire them together rather than rewriting.

---

## 1. Operation Manager — minimal design (Tauri + Rust)

A single new module, `src-tauri/src/services/op_manager.rs`, plus a thin `commands/op_manager.rs` if command exposure is desired. It replaces the ad-hoc use of `op_tracker::ActiveOps` and the scattered `emit_op_*`/`active_ops.remove` sequences. State is `tauri::State<OpManager>` registered once in `lib.rs`.

### 1.1 Goals (and explicit non-goals)

Goals: operation lifecycle, per-repository locks, cancellation, timeouts, error propagation, confirmation enforcement, progress, panic cleanup, background/foreground coordination, multi-window state sync.

**Non-goals:** cross-process/distributed execution, a workflow/DAG engine, dynamic plugin loading, a general job queue for arbitrary tasks, persistence of operation history beyond an in-memory registry.

### 1.2 Data model

```rust
pub struct OpManager {
    next_id:  AtomicU64,
    ops:      DashMap<OpId, Arc<OpEntry>>,   // live registry (replaces ActiveOps)
    repos:    RepoLocks,                     // per-repo serialization
    tickets:  ConfirmationRegistry,          // one-time destructive confirmations
}

pub struct OpEntry {
    pub id:        OpId,               // = u64 from next_id
    pub kind:      OpKind,             // Push, Pull, Fetch, Merge, Rebase, Reset, Drop, Clean, …
    pub repo:      PathBuf,            // canonicalized repo root
    pub cancel:    CancelToken,        // Arc<AtomicBool>, true = running
    pub state:     AtomicU8,           // Queued/Running/Succeeded/Failed/Cancelled
    pub started:   Instant,
}

pub struct CancelToken(pub Arc<AtomicBool>);      // existing flag type
pub struct RepoLocks(DashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>);
```

Keep `op_tracker::next_op_id` semantics (`AtomicU64`); `ActiveOps` becomes a view over `OpManager.ops` so existing `cancel_git_op` keeps working during migration.

### 1.3 Lifecycle (state machine)

`Queued → Running → {Succeeded | Failed | Cancelled}`; every terminal transition emits exactly one `git-op-*` event and removes the entry.

Central entry point used by every mutating command:

```rust
impl OpManager {
    pub async fn run<T, F>(&self, kind: OpKind, repo: &Path, app: &AppHandle,
                           confirm: Option<&OperationTicket>, f: F) -> Result<T, AppError>
    where F: FnOnce(CancelToken) -> Result<T, AppError> + Send + 'static, T: Send + 'static;
}
```

`run` performs, in order: `tickets.consume(confirm, kind, repo, targets)?` (see 1.8) → acquire per-repo lock (1.4) → allocate `OpEntry`, insert, `emit_op_start` → `spawn_blocking(catch_unwind(f))` (1.7) → on any outcome, run the RAII guard's cleanup (1.10) → return result. This single wrapper removes the `active_ops.insert / remove / emit` duplication currently repeated per command.

### 1.4 Per-repository locks

```rust
impl RepoLocks {
    pub async fn lock(&self, repo: PathBuf) -> tokio::sync::OwnedMutexGuard<()>;
    pub fn try_lock(&self, repo: &Path) -> Option<tokio::sync::OwnedMutexGuard<()>>; // background
}
```
- Key on the **canonicalized** repo root (`validate_repo_path` already exists in `commands/git.rs`).
- Every mutating op (`run`) holds this lock for its duration, so two invocations against the same repo serialize instead of racing on `.git/index.lock`.
- Read-only commands (`get_status`, `git_get_log`, `get_file_diff`) may take the lock in `try_lock` mode or skip it (they are satisfied with the last committed state); use `try_lock` and fall back to a short retry to avoid blocking the UI.
- This closes the "per-repo locking: NONE" gap recorded in the inventory (only the credential `RwLock` exists today).

### 1.5 Cancellation

- Every op obtains a `CancelToken` from `run`; the token is threaded into **all** service work, not just network ops:
  - `run_with_timeout` (already polls) — keep.
  - `run_cli` gains `cancel: Option<&CancelToken>` and polls the flag with the existing 100 ms `try_wait` loop.
  - Long local loops (`replay_history`, `git_clean`, batch loops) check `token.is_cancelled()` between iterations and return `AppError::Cancelled`.
- `cancel_git_op(id)` (existing `commands/git.rs:1607`) validates the entry is `Running` and belongs to a cancellable op before flipping the flag; unknown/finished ids return `NotFound` instead of silently doing nothing.
- A cancelled op still runs the RAII cleanup (1.10) so no half state is reported as success. Where partial on-disk state is possible (`pull --rebase`), the command reports `Cancelled` and leaves the repo for the user, mirroring plain `git`.

### 1.6 Timeouts

- Per-`OpKind` default (`OpKind::timeout()`): local mutating ops 60 s, batch 300 s, network 120 s (current value). `run_with_timeout` already kills+waits on expiry; extend the same treatment to local CLI-backed ops.
- On timeout, return `AppError::Timeout` and emit `git-op-error` — never leave the entry `Running`.

### 1.7 Error propagation & panic safety

- Wrap the blocking closure with `std::panic::catch_unwind(AssertUnwindSafe(...))` so a panic inside a service function is converted to `Err(AppError::Internal("operation panicked"))` instead of a `JoinError`. This is what lets the terminal event fire and the guard run even on panic.
- Register `std::panic::set_hook` in `lib.rs` that logs the panic with `op_id` context (currently there is none). This does not replace `catch_unwind`; it improves diagnosability.
- Error types: keep the existing `AppError`; add `Cancelled`, `Timeout`, `Internal` variants if not already present so the frontend can distinguish them.

### 1.8 Confirmation enforcement (backend)

Backend-enforced confirmation is what turns GIT-1 from a UI convention into a guarantee.

```rust
pub struct OperationTicket { nonce: Uuid }        // opaque to the frontend

// New command; the only source of tickets:
pub fn authorize_operation(operation: String, targets: Vec<OperationTarget>, repo: String)
    -> Result<AuthorizedPreview, AppError>;       // runs policy() + validates non-empty targets,
                                                  // mints nonce bound to (op, canonical targets, repo, expiry)
pub struct ConfirmationRegistry { /* DashMap<Uuid, TicketRecord{op, targets_hash, repo, expires: Instant}> */ }
impl ConfirmationRegistry { pub fn consume(&self, t: Option<&OperationTicket>, kind: OpKind, repo: &Path, targets: &[OperationTarget]) -> Result<(), AppError>; }
```
- Every destructive command signature gains a trailing `ticket: Option<OperationTicket>` and passes it to `OpManager::run`, which calls `tickets.consume(...)` before executing. Missing/expired/reused/mismatched ticket → `AppError::ConfirmationRequired`, nothing runs.
- Non-destructive commands ignore the ticket.
- The UI keeps `get_operation_preview` for copy; `authorize_operation` is called when the user confirms, and its nonce is forwarded on the destructive invoke. The two currently-bypassing sites (`GitOpsPanel.tsx:698` force push, `useProjects.ts:163` switch) must be routed through this flow.
- This is minimal (one registry, one new command, one param) and does **not** require signing infrastructure — an in-memory, single-process, short-TTL nonce is sufficient for a desktop app.

### 1.9 Progress

- Emit `git-op-progress { op_id, kind, phase, done, total }` from long loops (batch, clean, replay, multi-branch delete). The frontend listens alongside the existing `git-op-start/done/error` (already broadcast to every window in `commands/events.rs`).
- No new transport: reuse `app.emit`.

### 1.10 Cleanup after panic

- `OpGuard { id, repo_lock, manager, app, completed: bool }` is created right after acquiring the lock and inserting the entry. Its `Drop`:
  - if `!completed`, emits `git-op-error { reason: "cancelled"/"panicked" }`,
  - removes the entry from `ops`,
  - releases the repo lock (guard drop),
  - marks the frontend spinner resolved.
- Because `Drop` runs on the normal, error, panic (`catch_unwind`), and cancellation paths alike, an entry can never leak — this is the direct fix for OPS-1.
- At startup, `OpManager::recover()` clears any entries left from a previous process (registry is in-memory, so this is a defensive no-op but documents intent).

### 1.11 Background / foreground coordination

- `services/background.rs` currently fires silent fetches; route those through `OpManager` with `try_lock`: if a foreground op already holds the repo lock, the background fetch is **skipped** for this tick (never queued behind a long op, never cancels the foreground).
- Background ops do not raise the same UI spinner; they emit a lightweight `background-refresh-done` (already present) and a `git-op-progress` only if a window is showing that repo.

### 1.12 Multi-window state synchronization

- The `OpManager.ops` registry is the single source of truth. Add one read command `list_active_ops() -> Vec<OpView>` so a newly-opened window can render in-flight spinners immediately instead of waiting for the next event.
- All state transitions broadcast `git-op-start/done/error/progress`; every window re-renders from these (the existing pattern). No per-window state.
- Confirmation tickets are process-global (one window's confirmation is valid app-wide) — acceptable because they bind to a specific op+repo+targets and expire quickly.

### 1.13 What to reuse vs replace

| Concern | Today | Action |
|---|---|---|
| Op id/cancel | `op_tracker::{next_op_id, ActiveOps}` | Keep `next_op_id`; back `ActiveOps` by `OpManager.ops` |
| Confirmation copy | `operation_policy::{policy, get_operation_preview}` | Keep; add `authorize_operation` + ticket consume |
| Events | `commands/events::emit_op_*` | Keep; add `emit_op_progress` |
| Per-repo lock | none | Add `RepoLocks` |
| Panic | ad-hoc `catch_unwind` in batch only | Central `catch_unwind` + `set_hook` + `OpGuard` |
| Terminal locking | single global `entries` mutex | Split locks (TERM-2) — see §2-TERM-2 |

---

## 2. Per-finding remediation design

Each block gives: **Smallest fix**, **Related paths**, **Regressions**, **Regression test**, **Dependencies**, **Acceptance criteria**. Test repos are throwaway (`GitFixture`/`tempfile`), never user repos.

### GIT-1 — Enforce destructive confirmation in the backend
- **Smallest fix:** §1.8 — `authorize_operation` + `OperationTicket`; thread `ticket` through every destructive command into `OpManager::run`. Route the two bypass sites through `OperationConfirmDialog`.
- **Related paths:** `commands/operation_policy.rs` (reuse `policy`), all destructive command signatures in `commands/git.rs`, `OpManager` (§1.8), `src/components/GitOpsPanel.tsx:698`, `src/hooks/useProjects.ts:163`, `src/lib/tauri.ts`.
- **Regressions:** non-destructive commands must not start requiring tickets; add a ticket only where `policy().requires_confirmation`.
- **Regression test:** call `delete_branch`/`git_reset --hard`/`git_push --force` with `ticket=None` → expect `ConfirmationRequired` and **no** repo mutation; with a valid fresh ticket → succeeds; with a reused/expired ticket → rejected.
- **Dependencies:** foundation for GIT-3/GIT-4 (their force paths stay gated).
- **Acceptance:** no destructive service function is reachable from IPC without a consumed ticket; existing UI flows still work (ticket minted on confirm).

### GIT-2 — Non-destructive conflict handling (preserve worktree, keep mergeable state)
- **Smallest fix:** In `merge_branch`/`cherry_pick`/`cherry_pick_range`/`rebase`, replace the conflict path's `abort_to_head` (`git_service.rs:94-103`, called at `:1490/:1533/:1592/:1634/:1681/:1781/:1868/:1917`) with: (a) a pre-flight `ensure_clean_state`-style dirty check that **refuses** to start when the worktree/index is dirty (return `AppError::DirtyWorktree`), and (b) on conflict, **leave** `MERGE_HEAD`/`REBASE_HEAD`/index conflict entries in place and return `MergeResult{ success:false, conflicts }` so the existing resolve/abort UI (`git_list_conflicts`, `git_resolve_conflict`, `git_operation_state`) works. Provide an explicit `abort_*` command for the user to discard.
- **Related paths:** `git_service.rs` merge/cherry-pick/rebase functions + `abort_to_head` helper; `commands/git.rs` merge/cherry-pick/rebase commands; frontend merge UI.
- **Regressions:** users who relied on auto-abort must now click Abort; ensure `git_rebase_abort`/`revert_abort` cover every state. A dirty tree now blocks merge (intended) — surface a clear message.
- **Regression test:** (1) dirty worktree + merge → `DirtyWorktree`, file untouched; (2) conflicting merge in a clean repo → returns conflicts with `MERGE_HEAD` present and the user's uncommitted files untouched; (3) `abort` restores `HEAD` cleanly.
- **Acceptance:** a conflicting merge never performs a hard reset; uncommitted unrelated files survive; resolve/abort works end-to-end.

### GIT-3 — Guard `checkout_commit` force-discard
- **Smallest fix:** In `checkout_commit` (`git_service.rs:4242-4253`), before `checkout_tree(force)`: if the worktree/index is dirty and the target tree would overwrite changes, either (a) refuse with `AppError::DirtyWorktree` unless an explicit `discard=true` flag is passed, or (b) auto-stash (reuse `switch_branch`'s remote-branch stash behaviour) and report the stash. Confirm via the GIT-1 ticket when `discard=true`.
- **Related paths:** `checkout_commit` service + its command; `discard_file` (`:813`) is intentional and stays; `merge_branch` fast-forward `checkout_head(force)` (`:1467`) is safe because that path has no local edits to lose, but add the same pre-check for defence.
- **Regressions:** detached-HEAD checkout from a clean tree must behave identically (no prompt).
- **Regression test:** dirty tracked file + `checkout_commit` → refused (or stashed, file preserved); clean tree → succeeds and HEAD detached.
- **Dependencies:** uses GIT-1 ticket for the explicit-discard variant.
- **Acceptance:** `checkout_commit` never silently destroys uncommitted changes.

### GIT-4 — Unmerged branch delete must be explicit
- **Smallest fix:** In `delete_branch` (`git_service.rs:1411-1423`), compute merge status before `branch.delete()` (e.g. `repo.graph_descendant_of`/merge-base check against HEAD or configured upstream). If unmerged, require an explicit `force=true` (gated by GIT-1 ticket); otherwise refuse with `AppError::BranchNotMerged`. `delete_merged_branches` (`:4093-4104`) must re-verify each branch and skip unmerged ones (that is what its name promises) unless the caller passed force.
- **Related paths:** `delete_branch`, `delete_merged_branches`, `commands/git.rs:389`, frontend delete-branch dialog.
- **Regressions:** `delete_merged_branches` semantics become stricter (correct); batch UI must report skipped branches.
- **Regression test:** unmerged branch delete without force → refused; with force+ticket → deleted; merged branch → deleted regardless; batch skips unmerged.
- **Dependencies:** GIT-1 ticket for force deletes.
- **Acceptance:** no unreachable commits are created by an accidental delete; `-d` vs `-D` distinction restored.

### GIT-5 — Correct `drop_commit` (re-apply patches, not raw trees)
- **Smallest fix:** Rewrite `replay_history` (`git_service.rs:3533-3630`) so dropping a commit re-applies each descendant's **diff** on top of the rewritten parent (three-way merge via `git2::Merge`/`Diff`), rather than re-committing the descendant's original full tree. This matches `git rebase --onto` and removes the dropped commit's content changes. Handle merge commits by preserving all surviving parents; refuse to drop a commit that is a merge commit's only tether if it would corrupt the graph, or drop only the first-parent lineage deliberately and document it. Update other refs? — explicitly out of scope, but write a reflog entry (`repo.reflog`/`reference_matching`) and report to the user which other branches were not rewritten.
- **Related paths:** `replay_history`, `drop_commit` (`:3700`), `reword_commit`/`amend_commit` (they share `replay_history` and inherit the fix).
- **Regressions:** reword/amend also switch to patch replay — verify messages/author/tree of *unchanged* commits are preserved; conflicts during replay must be surfaced (not silently overwritten).
- **Regression test:** the exact `a→b(added b.txt)→c` fixture: after `drop_commit(b)`, `git ls-tree HEAD` must **not** contain `b.txt` (currently it does); assert log messages **and** tree contents; merge-commit drop case; initial-commit drop case.
- **Dependencies:** benefits from GIT-6 guard (clean state) and §1.5 cancellation in the replay loop.
- **Acceptance:** dropped commit's file changes absent from all descendants; existing reword/amend tests still green; the existing `drop_removes_the_commit_and_keeps_descendants` test is extended to assert tree contents.

### GIT-6 — In-progress guard for all mutating ops
- **Smallest fix:** Apply `ensure_clean_state` (extend it to also reject a dirty index/worktree where appropriate) at the **start of every mutating op** — `switch_branch`, `merge_branch`, `delete_branch`, `cherry_pick`, `cherry_pick_range`, `rebase`, `git_reset`, `discard_file`, `commit`, `stage_file`/`unstage_file`, `checkout_commit` — plus enforce the same check centrally in `OpManager::run` for `OpKind` in the mutating set. Keep the existing four call sites; add the rest.
- **Related paths:** `git_service.rs` `ensure_clean_state` (`:3497`) + all listed functions; `OpManager::run`.
- **Regressions:** staging/committing *during* a conflict resolution is legitimate — `stage_file`/`commit` must allow `Merge`/`Rebase` states when resolving; use a narrower check (dirty allowed for stage/commit, but a different op already in progress blocks starting a *new* merge/rebase/switch).
- **Regression test:** start a merge (conflict), then attempt `switch_branch`/`rebase` → refused with `AppError::Git(operation in progress)`; `stage_file`+`commit` during conflict still allowed.
- **Acceptance:** no mutating op can start while another incompatible op is mid-flight; conflict resolution flow unbroken.

### SEC-1 — Move Git credential secrets to the OS keychain
- **Smallest fix:** Keep `username`/`remote_url` in SQLite; store the secret in `keyring` (service `git-switcher-gitcreds`, account = credential `id`). Add a startup migration in `db/schema.rs` (idempotent): for each row with non-empty `secret`, `entry.set_password(secret)` then blank the column. `get_git_credentials` returns a redacted marker (`"__STORED__"`), never the secret. Resolve into the in-memory credential cache from keychain. Also `chmod 0600` the DB/settings on create and `0700` the app data dir.
- **Related paths:** `db/schema.rs` (DDL `:304-323`, `upsert_git_credential :1316`, `get_git_credentials :1341`, add migration), `models/settings.rs:543-556`, `commands/credentials.rs:7-36`, `services/git_service.rs:1160-1253` (cache resolves secret from keyring, injected to askpass env in-memory only), frontend credential editor (handle redacted marker).
- **Regressions:** keychain prompts/failures on headless/CI — degrade to "no stored credential", never crash git. Migration must be idempotent and crash-safe.
- **Regression test:** save credential → keychain contains secret, DB `secret == ''`; `get_git_credentials` returns `__STORED__`; a git invocation against a temp remote uses the secret without writing it to any file; migration run twice is stable.
- **Dependencies:** none; independent.

### SEC-2 — Persist LLM key only in the keychain
- **Smallest fix:** In `LlmSettings.tsx handleSave`, call `setLlmApiKey(config.api_key)` when the field changed, then persist `llm` with `api_key: ""` and `key_in_keychain: true`. Backend `update_settings`/`update_settings_partial` must **reject/clear** any incoming `llm.api_key` when `key_in_keychain` is true and never write a plaintext key when false unless explicitly permitted by a migration flag. Tighten `LlmConfig` so the plaintext field is not the default store.
- **Related paths:** `src/components/LlmSettings.tsx:101-112,179-180`, `commands/settings.rs:121-189`, `models/settings.rs:25-46`.
- **Regressions:** users with an already-plaintext key need a one-time migration: on load, if `!key_in_keychain && !api_key.is_empty()`, move to keychain and clear. Local endpoints without a key must still save with an empty key.
- **Regression test:** saving a key writes nothing to `settings.json` and sets `key_in_keychain=true`; a legacy plaintext settings.json is migrated on startup; `get_llm_config_with_key` returns the key from keyring.
- **Dependencies:** shrinks SEC-3.

### SEC-3 — Do not serialize secrets into exports
- **Smallest fix:** In `export_all_settings` (`commands/projects.rs:731-768`), build a redacted copy of `AppSettings` with `llm.api_key = ""` and `llm.key_in_keychain = false` (and any other secret field cleared) before serializing; optionally add a `"contains_secrets": false` marker. `import_all_settings` must not accept/trust an incoming `api_key`; it always clears it.
- **Related paths:** `commands/projects.rs:731-787`, `ExportData`.
- **Regressions:** export→import round-trip must still restore non-secret settings; the user must re-enter the LLM key after import (documented).
- **Regression test:** export a config with a set key → JSON contains no secret; import such a file → key remains empty / key_in_keychain false.
- **Dependencies:** SEC-2 (root cause); SEC-4 (breaks the exfil chain).

### SEC-4 — Constrain LLM endpoint targets
- **Smallest fix:** In `build_models_url`/`build_chat_url` (`llm_service.rs:584,738`) after scheme validation, resolve the host and reject loopback, link-local (169.254.0.0/16), link-local IPv6 (`::1`, `fe80::/10`), and RFC1918/CGNAT ranges **unless** the user has explicitly enabled "allow local endpoints" (needed for local Ollama). Disable automatic cross-host redirects (`ClientBuilder::redirect(Policy::none())` or a redirect validator). Keep the Bearer key attached only to the validated host.
- **Related paths:** `llm_service.rs` URL builders, `get_client :633-645`, any settings toggle for local endpoints.
- **Regressions:** legitimate localhost/self-hosted endpoints must be allowed via the explicit opt-in; blocked targets must return a clear error.
- **Regression test:** endpoint `http://169.254.169.254/...` and `http://127.0.0.1` (default) → rejected; with local-opt-in, `127.0.0.1` allowed; a redirect to an internal host is refused.
- **Dependencies:** hardens SEC-3 exfil chain.

### SEC-5 — Narrow filesystem scope (shell-execute already safe)
- **Smallest fix:** Replace `$HOME/**` in `capabilities/default.json` with the specific directories the app actually uses (project roots chosen by the user + `$APPDATA/git-switcher/**`), and drop blanket `fs write` where only read is needed. Leave `shell:allow-execute` as-is (empty scope already denies execution); optionally remove it entirely to prevent future misconfiguration.
- **Related paths:** `src-tauri/capabilities/default.json:29-41`; frontend `@tauri-apps/plugin-fs` call sites.
- **Regressions:** file dialogs must still grant per-path access (Tauri runtime scope) — verify opening a repo outside the previous allow-list still works via dialog-granted scope.
- **Regression test:** capability config test asserting no `$HOME/**` entry; a manual/automated check that `shell.execute` with any program is denied.
- **Dependencies:** reduces SEC-6 escalation surface.

### SEC-6 — Escape every HTML sink
- **Smallest fix:**
  - `RemoteManager.tsx:249`: stop using `dangerouslySetInnerHTML` with `escapeValue:false`; render the message as plain React text (`t(...)` without HTML), or escape `name`/`url` with a shared `escapeHtml` before interpolation.
  - `DiffViewer.tsx SplitRow`: escape `stripped` for header rows (`row.type === "header" ? escapeHtml(stripped) : rowHtml(...)`).
  - Keep `MarkdownViewer` as-is (safe). Add a lint/grep guard that forbids new `dangerouslySetInnerHTML` outside an allow-list.
- **Related paths:** `src/components/RemoteManager.tsx:249`, `src/components/DiffViewer.tsx:238-242`, `src/lib/syntaxHighlight.ts` (reuse `escapeHtml`), `src/lib/i18n.ts:153` (reconsider `escapeValue:false`).
- **Regressions:** RemoteManager message must still show the name/url (escaped text); diff headers still display markers/icons.
- **Regression test:** remote named `<img src=x onerror=alert(1)>` renders as literal text; diff header `+++ b/<b>x` renders escaped.
- **Dependencies:** SEC-5 limits blast radius.

### OPS-1 — Never leak a stuck operation (covered by §1.3/§1.7/§1.10)
- **Smallest fix:** Route all ops through `OpManager::run` with the RAII `OpGuard` and `catch_unwind`, so the terminal event and registry cleanup run on success, error, **panic**, and cancel.
- **Related paths:** `commands/git.rs` (all `emit_op_start...match` blocks, `:945,:992,:1033,:1528,:398,:645,:902`), `op_tracker.rs`, new `op_manager.rs`.
- **Regressions:** event ordering unchanged; `ActiveOps` compat preserved.
- **Regression test:** inject a service closure that panics → assert `git-op-error` emitted, `ops` empty, repo lock released, a subsequent op on the same repo proceeds.
- **Acceptance:** no code path leaves a `Running` entry after any outcome.

### OPS-2 — Cancellation wired to every op
- **Smallest fix:** §1.5 — thread `CancelToken` through `run_cli` and local loops; validate `cancel_git_op` against running ops; on cancel return `Cancelled` and clean up via `OpGuard`.
- **Related paths:** `services/git_service.rs run_cli :1368` + loops, `commands/git.rs cancel_git_op :1607`, all commands.
- **Regressions:** non-cancellable ops (very fast) must not accidentally report `Cancelled`.
- **Regression test:** start a long local replay on a large temp repo, cancel by id → returns `Cancelled`, entry removed, repo state consistent; cancel an unknown id → `NotFound`.
- **Dependencies:** §1.

### TERM-1 — Reap terminal children
- **Smallest fix:** In `TerminalSession::kill` (`terminal.rs:99-104`) call `child.kill()` **then `child.wait()`** (in a short timeout/deferred thread to avoid blocking the manager lock). Ensure `mark_exited`/`close`/`kill_all`/`reap_idle` all lead to a `wait()` exactly once. The reader thread already detects EOF; on EOF, spawn the wait.
- **Related paths:** `terminal.rs` `kill :99`, `kill_all :282`, `close :296`, `mark_exited :318`, `reap_idle :337`, `spawn_reader_thread :727`.
- **Regressions:** `wait()` must not deadlock the global `entries` lock (call it after releasing, or on a detached thread); avoid double-wait (guard with a `reaped: AtomicBool`).
- **Regression test:** spawn a shell, close it, assert `wait()` reaps it (no `defunct` in `ps`); kill_all reaps all.
- **Acceptance:** no zombies accumulate across open/close cycles.

### TERM-2 — Don't hold the global lock across PTY I/O
- **Smallest fix:** In `write` (`terminal.rs:253-265`) and `resize` (`:267-280`), clone the `Arc` handles needed (`Arc<Mutex<Box<dyn Write>>>`, `Arc<Mutex<Box<dyn MasterPty>>>`) under a **short** `entries` lock, release the guard, then perform the blocking `write_all`/`flush`/`resize` while holding only the per-session lock. Change `TerminalEntry.session` access so the session's write/master handles are cloneable or the entry is an `Arc<Session>`.
- **Related paths:** `terminal.rs` `write`, `resize`, `TerminalEntry`/`TerminalSession` interior types.
- **Regressions:** lifetime of the pty must outlive the write — keep the `session: Arc<...>` alive by cloning the Arc before releasing `entries`; otherwise a concurrent close could drop the writer mid-write.
- **Regression test:** two sessions in two "windows"; a back-pressured write on session A must not block `terminal_resize`/`terminal_write` on session B (measure latency under a blocked reader).
- **Acceptance:** no terminal command blocks another session's I/O.

### TERM-3 — Complete exit cleanup
- **Smallest fix:** Keep `RunEvent::Exit → kill_all` (`lib.rs:546-557`); (a) make `kill_all` also `wait()` (TERM-1 fix), (b) kill the **process group** of each shell (spawn with `setsid`/`process_group`) so background children die, and (c) add `ExitRequested`/signal handling if the platform delivers abnormal exits. The existing graceful path is retained.
- **Related paths:** `lib.rs:546-557`, `terminal.rs` spawn (`command_group`/`process_group`), `kill_all`.
- **Regressions:** killing the process group must not kill the app itself (app is not in the shell's group).
- **Regression test:** spawn a shell + a long child (`sleep 1000`), quit the app → both are gone; simulate abnormal exit path where feasible.
- **Acceptance:** app exit (graceful) leaves no shell or descendant processes.

---

## 3. Implementation order (dependency-aware)

1. **Foundation:** `OpManager` + `RepoLocks` + `OpGuard` + `catch_unwind`/`set_hook` (§1.3–1.11), and route existing commands through `OpManager::run`. Fixes **OPS-1**, provides infrastructure for **OPS-2**.
2. **Confirmation boundary:** `authorize_operation` + ticket consume (§1.8), wire destructive commands and the two bypass sites. Fixes **GIT-1**; enables force gates for GIT-3/GIT-4.
3. **Cancellation everywhere** (§1.5) — completes **OPS-2**.
4. **Git worktree-safety cluster:** GIT-6 guard first (cheap), then GIT-2 (stop hard-reset, preserve state), then GIT-3 (guard checkout_commit), then GIT-4 (merge-status delete). These share the "preserve worktree" helper.
5. **GIT-5** `replay_history` patch-replay rewrite (depends on GIT-6 guard + cancellation).
6. **Terminal:** TERM-2 (lock split) → TERM-1 (reap) → TERM-3 (group kill/exit).
7. **Security:** SEC-1 (keychain migration) and SEC-2 (keychain LLM) in parallel; then SEC-3 (redact export), SEC-4 (SSRF), SEC-5 (scope), SEC-6 (escape sinks).

Independent tracks (can run any time): SEC-1..6 mostly independent of the OpManager; GIT-1 gates the force paths.

---

## 4. Global acceptance criteria

1. No destructive Git operation reachable from IPC without a consumed `OperationTicket` (GIT-1/GIT-3/GIT-4).
2. Conflicting merge/rebase/cherry-pick never hard-resets the worktree; unrelated uncommitted files survive; resolve/abort works (GIT-2/GIT-6).
3. `drop_commit` removes the commit's **content** from descendants (verified by `ls-tree`, not just log) (GIT-5).
4. Deleting an unmerged branch requires explicit force+ticket (GIT-4).
5. No plaintext git-credential secret in SQLite; no plaintext LLM key in `settings.json` or exports; both live in the OS keychain (SEC-1/SEC-2/SEC-3).
6. LLM endpoint rejects loopback/link-local/private targets unless explicitly opted in; redirects cannot cross to internal hosts (SEC-4).
7. Capabilities contain no `$HOME/**`; all HTML sinks escape attacker-controlled data (SEC-5/SEC-6).
8. After a panic/timeout/cancel, `OpManager` holds no `Running` entry, the repo lock is free, and a terminal `git-op-*` event was emitted (OPS-1/OPS-2).
9. No terminal zombies across open/close cycles; no global-lock stall across sessions; app exit leaves no shell/descendant processes (TERM-1/2/3).
10. All existing tests remain green; each finding ships with the regression test named above; no new crate dependencies.

---

## 5. Explicit non-goals

- No distributed or multi-process operation execution.
- No workflow/DAG engine, plugin system, or generic job scheduler.
- No refactor of unrelated modules (watcher, hotkeys, i18n) beyond the minimal call-site wiring listed.
- No change to the on-disk repo format or to how Git Switcher performs Git commands beyond the safety guards above.

---

## 6. Deliverable map

- This design → `P0_FIX_DESIGN.md`
- Current-state evidence and per-finding verdicts → `P0_REVALIDATION_REPORT.md`
- Per-finding deep dives (verbatim code, call chains, repro transcripts) → `.revalidation/git-findings.md`, `.revalidation/sec-findings.md`, `.revalidation/ops-term-infra.md`
