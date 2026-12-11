# P0 Remediation Design Review — Git Switcher

**Reviewer:** lead (engineering review)
**Baseline reviewed:** branch `main` @ `a1c1ebb`, working tree clean
**Inputs:** `P0_REVALIDATION_REPORT.md`, `P0_FIX_DESIGN.md`, and direct source inspection of `src-tauri/src`
**Scope:** critical review of `P0_FIX_DESIGN.md`. No production code was modified. No runtime reproduction was performed for this document — all statements below are **source-inspected** unless explicitly labelled "runtime". Where a fix proposed by `P0_FIX_DESIGN.md` is wrong or incomplete, the correct behaviour is derived from the installed crate source and from real Git semantics, not assumed.

---

## 1. Executive verdict

`P0_FIX_DESIGN.md` gets the **shape** of the remediation right (a small in-process Operation Manager, backend-owned confirmation, per-repo locking, keychain migration), but it contains **three decisions that would, if implemented as written, introduce new data-loss or false-security risks**:

1. **GIT-5 is architecturally wrong.** The plan proposes rewriting the *shared* `replay_history` (`services/git_service.rs:3533-3628`) into a "patch-diff replay". `replay_history` is also used by `reword_commit` (`:3689`) and `amend_commit` (`:3746`) where replaying each descendant with its own `commit.tree()` is **correct**. Rewriting it globally risks silently corrupting reword/amend history. `drop_commit` should instead be delegated to system git `rebase --onto` — correct content semantics, native reflog, native conflict state. **Verdict: REJECT the replay_history rewrite; replace with `git rebase --onto`.**

2. **GIT-2's safety claim about the merge fast-forward path is false.** The plan treats `repo.checkout_head(CheckoutBuilder::new().force())` at `services/git_service.rs:1467` as safe. It is not: there is **no dirty-worktree check anywhere in `merge_branch`**, so a fast-forward merge force-checks-out over uncommitted changes. The plan's "replace `abort_to_head` with leave-state" is also incomplete because `merge`/`cherry_pick`/`revert` are libgit2 paths with **no matching continue/abort commands** (only rebase/revert have them, `commands/git.rs:796-872`). **Verdict: ACCEPT_WITH_CHANGES — move all conflict-capable merges to the system-`git` CLI leave-state model that `rebase` already uses (`:1935-1972`).**

3. **The `OperationTicket` is not backend-enforced confirmation.** `authorize_operation` is itself a renderer-callable Tauri command; a compromised renderer can call it and then call the destructive command with the returned ticket. The ticket therefore only protects against **accidental call-site omissions**, not against a compromised renderer. Real enforcement requires a **Rust-driven native dialog** (`tauri-plugin-dialog 2.7.1` is already a dependency — `Cargo.toml:15`). **Verdict: REJECT as "backend-enforced confirmation"; ACCEPT_WITH_CHANGES with a native dialog as the authority.**

Everything else is salvageable with bounded changes. The plan is **over-abstracted in a few places** (a full `OperationEventEmitter` type, a `ConfirmationRegistry` type, a separate `OperationRegistry` type) where a single `OpManager` holding a `DashMap` + a couple of small structs is enough, but it is **not** a workflow engine and does not violate the product constraints. No new dependencies are required for any recommended change (verified against the actual `Cargo.toml`).

**Overall design quality: B−.** Correct instincts, three critical corrections required before implementation.

---

## 2. Overall design quality assessment

| Dimension | Assessment |
|---|---|
| Fits existing Tauri + Rust architecture | Good — in-process state, `DashMap`, `tokio::sync`, `AppHandle::emit`, matches existing `op_tracker.rs`/`operation_policy.rs`/`events.rs`. |
| Unnecessary abstraction | Mild over-use of named types (`OperationRegistry`, `ConfirmationRegistry`, `OperationEventEmitter`). Collapse into `OpManager` fields. |
| Git correctness | **Weak** — GIT-2 (merge FF force-checkout, no dirty check), GIT-5 (shared `replay_history` rewrite), and missing continue/abort plumbing for merge/cherry are real defects in the plan. |
| Security model | **Weak** — ticket model confuses omission-guard with renderer-compromise protection; SEC-1 plan leaves secrets in IPC (`commands/credentials.rs:10-15`), child-process env (`services/git_service.rs:1248-1252`), and does not specify crash ordering. |
| Concurrency correctness | Reasonable; needs canonical path keys, bounded lock acquisition, and an explicit batch-locking rule to avoid nested/double lock. |
| Terminal lifecycle | Conceptually right; must be reconciled with the *installed* `portable-pty 0.8.1` API (see §6) — some assumed APIs do not exist as described. |
| Testability | Plan mentions regression tests but does not commit to asserting **repository contents/refs**; must be made explicit (see §10). |

---

## 3. Findings grouped by severity

### 3.1 Critical (would cause data loss, history corruption, or false security)

- **C-1 — GIT-5 replay_history rewrite (REJECT).** `services/git_service.rs:3533-3628` recommits each descendant with `commit.tree()` verbatim; this is shared by `reword_commit` (`:3689`) and `amend_commit` (`:3746`) where identical-tree replay is intended. Rewriting it to apply the dropped commit's *diff removal* would make reword of a commit that touched a file "resurrect" or "drop" unrelated changes. Correct fix is isolated to `drop_commit` (`:3700-3729`) and done via `git rebase --onto`.
- **C-2 — GIT-2 merge fast-forward force-checkout (plan treats as safe; it is not).** `merge_branch` (`:1425`) has no dirty check and calls `checkout_head(...force())` at `:1467`. On a dirty tree this destroys uncommitted work. Replacing libgit2 merge with `git merge` CLI fixes both the force-checkout and the conflict-abort problem because `git merge` refuses to start on a dirty tree and leaves native conflict state.
- **C-3 — Confirmation is not backend-enforced (REJECT as stated).** `authorize_operation` minting a nonce is renderer-invocable. Only a Rust-driven native dialog is a genuine confirmation boundary against a compromised renderer.
- **C-4 — SEC-1 secrets leak through three channels the plan does not close.** (a) `get_git_credentials` returns `Vec<GitCredential>` **including `secret`** to the webview (`commands/credentials.rs:10-15`); (b) the askpass helper receives the secret via `GIT_CREDS_SECRET` in the **child process environment** (`services/git_service.rs:1248-1252`); (c) migration ordering is unspecified (see §4/§9). Keychain-at-rest alone does not fix a-c.

### 3.2 High

- **H-1 — GIT-2 abort_to_head wipes conflict workflows / loses user work.** `abort_to_head` (`:94-103`) is a **hard reset** (`ResetType::Hard`) + `cleanup_state`; called at 8 sites (`:1490,1533,1592,1634,1681,1781,1868,1917`). Every merge/cherry-pick/revert conflict silently discards the user's working tree and reports a misleading `success:false`.
- **H-2 — GIT-4 delete_branch is `-D`.** `services/git_service.rs:1411-1423` calls `branch.delete()`, which is `raw::git_branch_delete` with no merged check (verified in `git2-0.18.3/src/branch.rs:58-60`). `delete_merged_branches` (`:4093-4104`) compounds it by looping without a re-check.
- **H-3 — GIT-6 in-progress guard is state-only, not dirtiness.** `ensure_clean_state` (`:3497-3506`) checks only `repo.state()==Clean`; used at only four call sites (`:3643,3702,3746,3831`). Unguarded mutators exist (switch/merge/delete/cherry/rebase/reset/discard/commit/stage/unstage/checkout).
- **H-4 — SEC-2 the UI never uses the keychain path.** `set_llm_api_key`/`get_llm_api_key` exist (`commands/settings.rs:176-199`) but `LlmSettings.tsx:101-112` calls `updateSettings({...settings, llm})` with the raw `api_key`; the value is never moved to the Keychain and `settings.json` retains it (live inspection: `api_key` present, `key_in_keychain:false`).
- **H-5 — SEC-6 stored HTML injection.** `RemoteManager.tsx:249` renders `t("remote.removeMessage",{name,url})` through `dangerouslySetInnerHTML` while `i18n.ts:153` sets `interpolation:{escapeValue:false}` → remote name/URL HTML is injected. `DiffViewer.tsx:238-242` injects header rows unescaped (`row.type==="header" ? stripped : rowHtml(...)`).
- **H-6 — OPS-1 stuck indicator / leaked registry entry.** `git.rs:945-975` (and pull/fetch/sync) does `active_ops.remove(&op_id)` **after** `spawn_blocking(...).await.map_err(...)?`; a panic/`JoinError` returns before the `?`-gated cleanup and before the `match` that emits `emit_op_error`.

### 3.3 Medium

- **M-1 — GIT-3 checkout_commit force-discards.** `services/git_service.rs:4242-4254` uses `.force()` checkout + `set_head_detached`.
- **M-2 — SEC-4 SSRF surface.** `llm_service.rs:584-599` and `:738-745` validate only the `http(s)://` prefix; the shared client `get_client()` (`:634-645`) sets only a timeout (default redirect-follow, default proxy) and `call_llm_api` attaches `Authorization: Bearer <api_key>` (`:664-669`). No host/IP validation, no redirect policy, no DNS pinning.
- **M-3 — OPS-2 cancellation only for network ops.** Only push/pull/fetch/sync register a cancel flag and pass it to `run_with_timeout` (`:1299-1303`). `run_cli` (`:1368-1377`) takes `None`; libgit2 loops have no cancel. The plan's `CancelToken` must be threaded through `run_with_timeout` (and the new CLI merge/cherry/revert/drop paths get cancellation for free once they are CLI-based).
- **M-4 — TERM-2 global mutex held during PTY I/O.** `terminal.rs:253-265 write` holds the global `entries` guard across a blocking `write_all`+`flush`; `resize` (`:267-280`) does the same with the master lock. Structurally the session is borrowed from `entries`, so the fix requires `Arc<TerminalSession>` (see §6).
- **M-5 — TERM-1 no reaping.** `kill()` (`:99-104`) calls `child.kill()` with no `wait()`; `portable-pty 0.8.1` `impl ChildKiller for std::process::Child` (`lib.rs:329`) sends SIGHUP to a single pid, polls `try_wait` 5×50 ms, then SIGKILL — **no process-group kill and no reap** → zombies.
- **M-6 — SEC-3 export includes the LLM key.** `projects.rs:731-768 export_all_settings` serializes `store.get_all()` (which includes `llm.api_key`) unredacted.
- **M-7 — Batch operations and per-repo locking.** Batch commands (`push_all`/`sync_all`/`pull_all`/`task_workspace_execute`/`delete_merged_branches`) must not call `OpManager::run` per inner repo while already holding a lock — that is a self-deadlock. Needs an explicit batch rule.
- **M-8 — TERM-3 crash residual.** `RunEvent::Exit → kill_all()` exists (`lib.rs:547-548`), but `kill_all` (`terminal.rs:282`) SIGKILLs the shell only, does not reap, and does not kill descendants; on macOS there is no parent-death signal, so a hard crash can orphan grandchildren.

### 3.4 Low / informational

- **L-1 — Type proliferation.** `OperationRegistry` + `ConfirmationRegistry` + `OperationEventEmitter` + `RepoLocks` as separate types is more surface than needed; two of them are `DashMap`/`Mutex` fields on one `OpManager`.
- **L-2 — `repo: PathBuf` key must be canonicalized** (`fs::canonicalize`), else symlinked/spelled-differently paths bypass the per-repo lock.
- **L-3 — `OperationTicket{nonce:Uuid}` needs expiry + single-use + bind to `(op, repo, targets)`**, otherwise a ticket for "delete branch X" authorizes "force reset".

---

## 4. Incorrect or incomplete design decisions (item-by-item verdicts)

Legend: **ACCEPT** · **ACCEPT_WITH_CHANGES** · **REJECT** · **NEEDS_INVESTIGATION**

### 4.1 Operation Manager components

| Design item | Verdict | Reason / required change |
|---|---|---|
| `OpManager` (owns registry + locks) | **ACCEPT_WITH_CHANGES** | Keep one `OpManager`; fold `OperationRegistry`/`ConfirmationRegistry`/`OperationEventEmitter` into private fields rather than separate public types. `run()` signature is workable but must take a `timeout` and return a typed `OpOutcome`. |
| `OperationRegistry` | **ACCEPT** | Backing `DashMap<OpId, Arc<OpEntry>>` is right; add `state: Arc<AtomicU8>` for lock-free terminal-state reads by multi-window and by `list_active_ops`. |
| `RepoLocks` (canonical path → `tokio::sync::Mutex`) | **ACCEPT_WITH_CHANGES** | Canonicalize the repo path; bound acquisition (`try_lock` + short retry → `AppError::Busy`); prune entries when refcount drops; **batch commands must not re-enter `run()`** (see §6.4). Reads need not take the write lock for safety (the mutator re-validates under lock); document that reads are tolerant of transient state. |
| `CancellationToken` (`Arc<AtomicBool>`) | **ACCEPT_WITH_CHANGES** | Correct primitive but **cooperative only**. Must be threaded into `run_with_timeout` (`services/git_service.rs:1268-1363`) and into the new CLI-based merge/cherry/revert/drop paths. Pure single-call libgit2 ops are not preemptible — say so (they are sub-second). |
| `OpGuard::Drop` emitting terminal events | **ACCEPT_WITH_CHANGES** | `AppHandle` is `Send+Sync+Clone` and `emit` is thread-safe, so it *can* emit from `Drop`. But `Drop` must be a **backstop only**: normal/timeout/cancel paths emit explicitly; `Drop` sets `Failed`+emits a synthetic error **only if** a `terminal_emitted: AtomicBool` CAS succeeds and the emit is wrapped in `catch_unwind` (never panic while unwinding). Guarantee: registry removal + lock release in `Drop` is idempotent and leak-free. |
| `ConfirmationRegistry` | **ACCEPT_WITH_CHANGES** | Short-lived in-memory map of ticket→`{op,repo,targets_hash,expires}` with single-use consume; not a durable store. |
| `OperationEventEmitter` | **ACCEPT_WITH_CHANGES** | Reuse `commands/events.rs` (`GitOpEvent`, `emit_op_start/done/error`); add a `git-op-progress` event `{id,op,path,done,total,message}` and expose `list_active_ops`. No separate emitter type needed. |

### 4.2 Confirmation

| Design item | Verdict | Reason or change |
|---|---|---|
| `OperationTicket` minted by `authorize_operation` as "backend-enforced confirmation" | **REJECT** (as enforcement) / **NEEDS_INVESTIGATION** if any non-dialog mint path is used | Renderer can call `authorize_operation` itself. Ticket = guard against *call-site omission* only. |
| Rust native confirmation dialog (tauri-plugin-dialog) | **ACCEPT** (recommended) | Make `authorize_operation` show a **native OS dialog** and mint the ticket **only after the user clicks OK**. Bind ticket to `(op,repo,targets)` + 120 s expiry + single use. This is genuine enforcement against a compromised renderer. |

**Recommendation (practical):** keep `authorize_operation(op, targets, repo)` but move the *actual* confirmation into Rust:
- Build the prompt text from `operation_policy.rs` (`title`/`description`) and the target list; native dialog text is opaque (no HTML), which also neatly sidesteps the SEC-6 injection class for the confirm surface.
- Use the async `.show(cb)` form (never block the async runtime) and resolve a `oneshot`.
- Frontend may keep its rich preview, but the native dialog is authoritative; do **not** allow `allow_skip_confirmation` for `Destructive`/`HistoryRewrite`.

### 4.3 Git fixes

| Finding | Plan approach | Verdict | Corrected approach |
|---|---|---|---|
| GIT-1 | ticket + UI confirm | **ACCEPT_WITH_CHANGES** | Native dialog authority (§4.2); add ticket to every destructive command; close bypasses `GitOpsPanel.tsx:698` (force push) and `useProjects.ts:163` (switch). |
| GIT-2 | replace `abort_to_head` with leave-state; treats FF `:1467` force as safe | **ACCEPT_WITH_CHANGES** (plan's FF-safety claim is **wrong**) | Route `merge_branch`, `cherry_pick`, `cherry_pick_range`, `revert_commit` through system-`git` CLI (`git merge`, `git cherry-pick`, `git revert`) exactly like `rebase` (`:1935-1972`): on conflict leave native state, return `success:false`; add missing `git_merge_continue/abort` and `git_cherry_pick_continue/abort` commands. This also removes the `checkout_head(force())` data-loss path. |
| GIT-3 | guard `checkout_commit` | **ACCEPT_WITH_CHANGES** | Pre-check `repo.state()==Clean` **and** statuses; use `CheckoutBuilder::new().safe()` (fails instead of overwriting); force only when an explicit discard flag (ticket-gated) is set. |
| GIT-4 | add merged check | **ACCEPT_WITH_CHANGES** | Match `git branch -d`: merged if `repo.graph_descendant_of(head_oid, branch_oid)` **or** merged into configured upstream; add `force: bool`; `force=true` requires confirmation. `delete_merged_branches` must re-verify each candidate. |
| GIT-5 | REWRITE shared `replay_history` to patch-diff replay | **REJECT** | Isolate to `drop_commit`; implement as `git rebase --onto <target>^ <target>` via `run_cli` (system git): correct content removal, native reflog, native conflict state (reuse existing rebase continue/abort). Refuse: root commit, merge commit target, or any merge in `target..HEAD`; dirty worktree; non-clean state. Leave `replay_history` for reword/amend (tree-identical replay is correct there). |
| GIT-6 | add in-progress guards | **ACCEPT_WITH_CHANGES** | Add `ensure_no_operation_in_progress` (state check) to **all** start-new-operation mutators and a separate `ensure_worktree_clean` for ops needing it (merge/rebase/cherry/reset-hard/checkout/drop/amend/revert). Keep continue/abort exempt. |

### 4.4 Security

| Finding | Verdict | Required change |
|---|---|---|
| SEC-1 | **ACCEPT_WITH_CHANGES** | Keychain migration with write→verify→then-clear ordering; redact `get_git_credentials` (return `has_secret`, never `secret`); askpass fetches from Keychain by id (no `GIT_CREDS_SECRET` in env); delete/rotate semantics; single `CredentialStore` mutex. |
| SEC-2 | **ACCEPT_WITH_CHANGES** | Wire `LlmSettings.tsx` to `set_llm_api_key`; migrate existing plaintext `api_key` to Keychain at startup (same crash-safe pattern); `get_llm_api_key` should return masked/`has_key` to renderer, not the raw key; backend streaming reads Keychain directly. |
| SEC-3 | **ACCEPT_WITH_CHANGES** | Redact `llm.api_key` in the exported copy (blank it) and keep `git_credentials` out of exports (already true). |
| SEC-4 | **ACCEPT_WITH_CHANGES** | URL parse + resolve + IP blocklist (incl. IPv4-mapped IPv6) + DNS pinning via `ClientBuilder::resolve` + `redirect(Policy::none())` + `no_proxy()`; `llm.allow_local_network` opt-in for Ollama/self-hosted. |
| SEC-5 | **ACCEPT_WITH_CHANGES** | Already partially fixed; narrow `fs:scope` from `$HOME/**` to explicit app/project dirs; `shell:allow-execute` empty scope already denies arbitrary exec (false positive in the original report). |
| SEC-6 | **ACCEPT_WITH_CHANGES** | Stop `dangerouslySetInnerHTML` for text (`RemoteManager.tsx:249`) or set `escapeValue:true` for that key; escape `DiffViewer.tsx` header rows (`:238-242`); render via React text nodes where possible. |

### 4.5 Operations / Terminal

| Finding | Verdict | Required change |
|---|---|---|
| OPS-1 | **ACCEPT_WITH_CHANGES** | Route every emitting command through `OpManager::run` with `catch_unwind`; `OpGuard` guarantees `active_ops`/registry cleanup on panic; remove ad-hoc `active_ops` insert/remove after `await?`. |
| OPS-2 | **ACCEPT_WITH_CHANGES** | `CancelToken` threaded into `run_with_timeout`; once merge/cherry/revert/drop are CLI, they are cancellable. Document fast libgit2 ops as non-preemptible. |
| TERM-1 | **ACCEPT_WITH_CHANGES** | `Child::wait()` exists (`portable-pty lib.rs:126-142`) — valid. Use a **dedicated reaper thread per session** that owns the `Box<dyn Child>` and calls `wait()` exactly once; keep `clone_killer()` for signalling; never `wait()` twice. |
| TERM-2 | **ACCEPT_WITH_CHANGES** | Change `TerminalEntry.session: Option<TerminalSession>` → `Option<Arc<TerminalSession>>`; clone the `Arc` out under a **short** `entries` lock, drop the guard, then do blocking I/O under the per-session writer/master mutex in `spawn_blocking`. |
| TERM-3 | **ACCEPT_WITH_CHANGES** | `setsid` is **already** done by `portable-pty` (`unix.rs:220`) — the plan's "spawn with setsid" is redundant. Real gaps: no reap (TERM-1 fix covers it) and no descendant kill. Add `sysinfo`-based process-tree termination in `kill_all`/`close` (existing `sysinfo 0.40.5` dep; no new dep). Document macOS hard-crash residual (no PDEATHSIG). |

---

## 5. Missing edge cases

1. **Nested / double repo lock** — batch commands and any command that calls another command's logic. Rule: locks are acquired **once at the outbound `#[tauri::command]` boundary**; `GitService::*` never locks; batch operations acquire **per-repo sequentially**, releasing before the next, never holding two repo locks at once, and never call `run()` inside `run()`.
2. **Cancellation racing completion** — define terminal state precedence: `Ok → Succeeded` wins even if a late cancel arrives; `Err + cancel flag set → Cancelled`; `Err + deadline elapsed → TimedOut`; else `Failed`. Use `AtomicU8` CAS so the first writer wins.
3. **Timeout leaving Git inconsistent** — a killed `git rebase/merge/cherry-pick` legitimately leaves native in-progress state; that is *recoverable* (continue/abort), not corruption. A killed libgit2 loop must not have moved a ref yet: require a **single atomic ref update at the end** (see §7.5) so a cancel mid-loop leaves the branch unchanged and only dangling commits (GC-safe).
4. **Reads during a write** — reads bypass the write lock by design; the safety gate is the mutator's *own* re-check under lock, never a read result. Multi-window UI may briefly show mid-op state; the `git-op-*` events reconcile it.
5. **Multiple parents / merge commits** — `drop_commit` and `rebase --onto` must refuse when the dropped commit or any descendant is a merge (unless `--rebase-merges` is explicitly designed — out of scope). `graph_descendant_of` merged-check in GIT-4 must handle octopus merges.
6. **Detached HEAD** — checkout to a commit on a branch with uncommitted changes must be refused (GIT-3); `drop_commit` must refuse on detached HEAD.
7. **Ticket reuse / cross-op confusion** — ticket must bind op+repo+targets and be single-use/expiring (L-3).
8. **Keychain unavailable during migration** — must degrade to plaintext-with-warning and retry, never delete.
9. **IPv4-mapped IPv6 / redirect-to-private** — see §8.3.
10. **Process-tree orphaning on macOS** — no parent-death signal; tree-kill on normal exit; document crash residual.
11. **`repo.state()` not sufficient** — a rebase can be "clean" while `.git/rebase-merge` exists only during conflict; guard must cover both `state()` and `.git` marker files where relevant.

---

## 6. Architecture recommendations

### 6.1 Minimised type set (collapse the plan's types)

```
// src-tauri/src/services/op_manager.rs
pub type OpId = u64;

#[derive(Clone)]
pub struct CancelToken(Arc<AtomicBool>);          // true == may proceed

#[derive(Clone, Copy)] pub enum OpState { Running=0, Succeeded=1, Failed=2, Cancelled=3, TimedOut=4 }

pub struct OpEntry {
    pub id: OpId,
    pub kind: OpKind,              // maps 1:1 to operation_policy operation strings
    pub repo: PathBuf,             // canonicalized
    pub label: String,             // operation_policy title
    pub cancel: CancelToken,
    pub state: Arc<AtomicU8>,      // OpState
    pub started: Instant,
}

pub struct OpManager {
    entries: DashMap<OpId, Arc<OpEntry>>,
    locks: RepoLocks,                                  // DashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>
    confirmations: Mutex<HashMap<Uuid, TicketData>>,   // short-lived tickets
    // app handle supplied per-call (no global), or a OnceCell<AppHandle>
}
```

Do **not** introduce `OperationRegistry`, `ConfirmationRegistry`, `OperationEventEmitter` as separate public types — they are fields of `OpManager` / helpers in `commands/events.rs`.

### 6.2 `run` signature and lifecycle

```
impl OpManager {
    pub async fn run<T, F>(
        &self,
        kind: OpKind,
        repo: &Path,
        app: &AppHandle,
        ticket: Option<&OperationTicket>,
        timeout: Duration,
        f: F,
    ) -> Result<T, AppError>
    where
        F: FnOnce(&CancelToken) -> Result<T, AppError> + Send + 'static,
        T: Send + 'static;
}
```

Lifecycle inside `run` (all cleanup guaranteed by an `OpGuard` backstop):
1. `repo_canon = fs::canonicalize(repo)?`.
2. **Confirm gate**: if `OperationPolicy::policy(kind).requires_confirmation` → `self.confirmations.consume(ticket, kind, repo_canon)?` else `Err("confirmation required")`.
3. **Lock**: `locks.acquire(repo_canon, LOCK_WAIT).await?` (bounded, returns `Busy`).
4. `entry = registry.insert(OpEntry{...}); emit_op_start(app, entry)`.
5. `let outcome = tokio::task::spawn_blocking(move || catch_unwind(AssertUnwindSafe(|| f(&cancel)))).await;`
6. Watchdog: `tokio::time::timeout(timeout, handle)` — on elapsed `cancel.cancel()` (cooperative; CLI ops die via `run_with_timeout`), then await join with grace.
7. Map to `OpState` with CAS precedence (§5.2); `emit_op_done/error`; `guard.terminal_emitted=true`; `registry.remove`; release lock (drop guard).

`OpGuard` fields: `entry: Arc<OpEntry>`, `registry: DashMap<...>` clone, `lock: Option<OwnedMutexGuard<()>>`, `app: AppHandle`, `terminal_emitted: AtomicBool`, `cancel: CancelToken`.
`Drop`: if `!terminal_emitted.swap(true)` → `entry.state.store(Failed)`; `let _ = catch_unwind(|| emit_op_error(...))`; `registry.remove(id)`; drop lock. Idempotent, panic-safe, leak-free.

### 6.3 Where the manager lives

- `src-tauri/src/services/op_manager.rs` — types + `run`.
- `src-tauri/src/commands/op_manager.rs` — `#[tauri::command] authorize_operation`, `cancel_git_op` (moves from git.rs:1607), `list_active_ops`; registers `OpManager` via `app.manage(OpManager::new())`.
- Reuse `commands/operation_policy.rs` for titles/descriptions; extend `commands/events.rs` with the progress event.

### 6.4 Batch rule (avoids self-deadlock, M-7)

Batch commands iterate projects, and for **each** repo: `let _g = locks.acquire(repo, ...).await?; let r = GitService::op(repo, ...); drop(_g);` — one repo lock at a time, results aggregated, one `OpEntry{kind:Batch}` for progress. Never call `run()` from inside a batch loop.

### 6.5 Multi-window consistency

`OpManager` is process-global (`.manage()`). All windows subscribe to `git-op-*`; a late-joining window calls `list_active_ops()` on mount. `emit` already broadcasts to all windows (`commands/events.rs`). No per-window state.

---

## 7. Git correctness review

### 7.1 Conflict preservation (GIT-2)
Real Git preserves conflict state (`.git/MERGE_HEAD`, `CHERRY_PICK_HEAD`, `REVERT_HEAD`, `.git/rebase-merge`, `UU` entries in the index) and offers `--continue/--abort`. The app already implements this correctly **only for rebase** (`services/git_service.rs:1935-1972`, uses `git rebase`, leaves state on conflict). For merge/cherry-pick/revert it instead calls `abort_to_head` (hard reset) at `:1490,1533,1592,1634,1681,1781,1868,1917`, destroying the user's changes and lying about success. **Fix:** convert those three to system-git CLI (`git merge`, `git cherry-pick`, `git revert`), reusing the rebase pattern; add `git_merge_continue/abort` and `git_cherry_pick_continue/abort` commands (revert already has `git_revert_continue/abort`, `commands/git.rs:847-872`). `git merge` also refuses to run on a dirty tree, closing the `:1467` force-checkout hole.

### 7.2 Branch deletion `-d` vs `-D` (GIT-4)
`git branch -d` refuses if the branch is not fully merged into HEAD (or its configured upstream). libgit2 `Branch::delete` is unconditional `-D` (verified `git2-0.18.3/src/branch.rs:58-60`). **Fix:** implement `-d` semantics with `repo.graph_descendant_of(head_oid, branch_oid)` (and upstream when set); require an explicit `force` flag (ticket-gated) for `-D`. `delete_merged_branches` must re-verify each branch (today it loops `delete_branch` blindly at `:4093-4104`).

### 7.3 Detached HEAD checkout (GIT-3)
`checkout_commit` (`:4242-4254`) force-checks-out and detaches, discarding uncommitted work. Use `CheckoutBuilder::new().safe()` which returns an error if local changes would be overwritten; a separate explicit "discard" flag (ticket-gated) enables `.force()`. Pre-check `repo.state()==Clean`.

### 7.4 `drop_commit` (GIT-5) — `git rebase --onto` vs custom replay
Replaying descendant `commit.tree()` verbatim keeps the dropped commit's *content* in the surviving commits (confirmed at the source level: `replay_history:3596-3608` reuses `commit.tree()`), and this is exactly wrong for a **drop** because the dropped commit's changes are never removed. A hand-rolled libgit2 "patch-diff replay" must then re-implement rename detection, 3-way merge, conflict handling, author/committer/date preservation, and reflog — a large, risky surface. **System git `git rebase --onto <target>^ <target>` already does exactly this correctly**, writes reflog/ORIG_HEAD, and produces native conflict state the app already knows how to continue/abort. **Recommendation: `drop_commit` = `run_cli(["rebase","--onto", parent_hex, target_hex], ...)`.** Refuse when: target has no parent (root), target is a merge, any commit in `target..HEAD` is a merge, worktree dirty, state non-clean, HEAD not a descendant of target, or detached HEAD. Leave `replay_history` untouched for `reword_commit`/`amend_commit` (identical-tree replay is correct there).

### 7.5 `reword_commit` / `amend_commit` / references & reflog
- `amend_commit` (`:3739`) rewrites only HEAD — fine, but add dirty check + clean-state guard and preserve/refresh reflog.
- `reword_commit` (`:3633-3696`) replays descendants with identical trees — correct; keep, but ensure final ref update is a single atomic `reference_matching` update so an interruption cannot half-move the branch, and write a reflog entry (libgit2 `reference_matching` does not write reflog automatically; either set `log_message` or fall back to `git rebase -i`/`git commit --amend` for reword).
- For any custom history rewrite that keeps `replay_history`, add explicit reflog writing (`repo.reflog`/update ref with reflog) so users can recover.

### 7.6 Operations that must refuse rather than risk data loss
Merge/cherry/revert/rebase/reset-hard/checkout/drop when worktree dirty; drop on merges/root/detached; branch delete unmerged without force; hard reset with uncommitted changes (already refused at `:3173`); any operation while `repo.state()!=Clean` (except the matching continue/abort).

---

## 8. Security review

### 8.1 SEC-1 credential migration (see §9) + secret egress
Close all three channels (§3.1 C-4):
- **IPC:** `get_git_credentials` (`commands/credentials.rs:10-15`) returns `secret`. Replace with `GitCredentialInfo{id, project_path, remote_url, username, has_secret}`. The edit UI submits a *new* secret (write-only); it never reads it back.
- **Child env:** `git_cmd` (`services/git_service.rs:1248-1252`) sets `GIT_CREDS_SECRET`. Change the askpass helper to fetch from Keychain by `GIT_CREDS_ID` (e.g. `security find-generic-password -s git-switcher -a "$GIT_CREDS_ID" -w`), so no secret enters the environment (visible to same-user processes and `KERN_PROCARGS2`).
- **Logs/events:** audit for `log::` formatting of secrets; never include secrets in `AppError`/`GitOpEvent`.
- **At rest:** SQLite file mode `0600`; after migration the `secret` column holds `''` with `secret_store='keychain'`.

### 8.2 SEC-2 LLM key
Keychain commands exist and are correct (`commands/settings.rs:176-199`), but the UI bypasses them (`LlmSettings.tsx:101-112`) and `update_all` persists `api_key` verbatim (`:96-112`). Fix wiring + startup migration; make `get_llm_api_key` return masked; keep the raw key only server-side for the streaming call.

### 8.3 SEC-4 SSRF (robust design)
1. `reqwest::Url::parse(endpoint)`; require `http`/`https`.
2. Resolve host → all IPs (`tokio::net::lookup_host`); classify each: loopback (`127/8`,`::1`), private (`10/8`,`172.16/12`,`192.168/16`), link-local (`169.254/16`,`fe80::/10`), ULA (`fc00::/7`), unspecified/multicast/reserved, and **IPv4-mapped IPv6** (`::ffff:a.b.c.d` → unwrap and reclassify). If any resolved IP is blocked and `allow_local_network=false` → reject.
3. **DNS pinning:** build a per-request client with `ClientBuilder::resolve(host, SocketAddr::from((validated_ip, port)))` so the connection cannot be rebound to a different IP after validation (defeats DNS rebinding TOCTOU).
4. **Redirects:** `redirect(reqwest::redirect::Policy::none())` (OpenAI-compatible endpoints do not redirect for `/chat/completions`); if redirect support is required, use a custom policy that re-validates each hop's host+IP and refuses cross-host redirects of the Bearer token.
5. **Proxy:** `.no_proxy()` so an env proxy cannot smuggle the request to an internal host bypassing IP validation; document if proxy support is later required.
6. **Self-hosted / Ollama:** `llm.allow_local_network: bool` (default `false`) permits loopback/private ranges with a UI warning; this preserves local Ollama (`127.0.0.1:11434`) and custom endpoints without weakening the default.
7. Bearer attached only after validation; TLS verification stays on.

### 8.4 SEC-6 XSS
Two real sinks: `RemoteManager.tsx:249` (`escapeValue:false` + `dangerouslySetInnerHTML`) and `DiffViewer.tsx:238-242` (unescaped header rows; body rows are escaped via `syntaxHighlight.ts:211-215`). Fix by rendering text through React nodes or escaping; keep CSP. The native confirm dialog (§4.2) also removes the confirm-surface injection path.

---

## 9. Migration risks (SEC-1 / SEC-2) and the crash-safe procedure

**Requirement: never silently lose a credential.** Use a per-row, idempotent, write-then-verify-then-clear state machine. Because `git_credentials.id` is `TEXT PRIMARY KEY` (`db/schema.rs:309`), the Keychain account = `id` is collision-free (duplicate ids cannot exist — this resolves the "duplicate IDs" edge case).

Add `secret_store TEXT NOT NULL DEFAULT 'plaintext'` (`'plaintext'|'keychain'`). Startup migration (guarded by a `settings`/`meta` marker `credentials_migrated`), for each row with `secret_store='plaintext'`:
1. `entry = keyring::Entry::new(SERVICE, &row.id)` → `entry.set_password(&row.secret)`.
2. **Verify** `entry.get_password() == row.secret`; on mismatch/`Err` → **abort this row**, log a warning **without the secret**, leave the row plaintext, mark migration incomplete (retry next launch).
3. Only after verification: `UPDATE git_credentials SET secret='', secret_store='keychain', updated_at=... WHERE id=?` — committed immediately.
4. Idempotency: crash after (1) before (3) → next run re-runs `set_password` (overwrite, harmless) and clears. Crash after (3) → row is `keychain`, skipped. No loss window.
- Keychain unavailable/denied: keep plaintext, surface a non-fatal UI warning ("credentials remain in the local database"), retry next launch. Document residual (plaintext persists until Keychain available) rather than delete.
- `CredentialStore` (single `Mutex`) wraps all read/write/delete/rotate + migration to prevent concurrent keychain/DB races.
- Delete: `delete_git_credential` removes Keychain entry (ignore `NoEntry`) **and** DB row. Rotate: `set_password` overwrite.
- Export/import: never include `git_credentials`; never include plaintext `llm.api_key` (redact on export).

SEC-2 migration is the same shape for `settings.llm.api_key`: read plaintext → `set_llm_api_key`-equivalent `set_password` → verify → clear `api_key` + `key_in_keychain=true` → save.

---

## 10. Testing requirements

All tests use **temporary directories** (`tempfile`) and `git init` repositories; **never** the user's real repos/credentials. Assertions must read **repository contents and refs** (open with `git2`, `revparse_single`, `find_commit`, `tree.get_name`, file bytes) — **not** return strings or log lines. Required coverage per area:

- **OpManager lifecycle:** `run` success/failure/cancel/timeout; panic inside `f` → registry empty, lock released, exactly one terminal event (assert via a mock emitter/channel); panic outside `catch_unwind` → `OpGuard::Drop` backstop fires once.
- **Locks:** two concurrent `run` on same canonical repo serialize; symlinked path variant does **not** bypass (canonicalization); batch loop acquires one-at-a-time and does not deadlock.
- **Cancellation:** cancel → child killed and `wait`ed (`run_with_timeout`), state `Cancelled`; cancel after completion → `Succeeded`.
- **Confirmation:** command without valid ticket rejected; expired/reused ticket rejected; wrong-op ticket rejected; native-dialog approval path mints a usable single-use ticket (mock the dialog).
- **GIT-2:** temp repo, conflicting branch → `merge` leaves `MERGE_HEAD` + `UU f` and file with conflict markers, returns `success:false`; abort restores; the FF path on a **dirty** tree refuses (no silent overwrite) — assert the user's uncommitted line survives.
- **GIT-3:** dirty tree checkout_commit → error, working tree unchanged; with explicit discard → detached, changes gone (assert).
- **GIT-4:** unmerged branch delete refused (`-d`); merged branch deleted; `force` deletes (assert ref absence via `repo.find_branch`).
- **GIT-5:** repo A→B(adds `added_by_B`)→C; after drop B, assert `C'` **tree has no `added_by_B` file** in the replayed tree and log no longer contains B — this is the regression the original test (`drop_removes_the_commit_and_keeps_descendants`, `:4393`) missed. Refuse cases: drop root/merge/detached/dirty.
- **GIT-6:** each mutator refuses when `repo.state()!=Clean`; dirty-check ops refuse on dirtiness.
- **SEC-1:** migration: simulated Keychain write then "crash" before UPDATE → rerun migrates; Keychain unavailable → row stays plaintext, no data loss; `get_git_credentials` never yields `secret`; askpass path contains no secret in env (assert `git_cmd` env has `GIT_CREDS_ID` not `GIT_CREDS_SECRET`).
- **SEC-2/3:** `update_all` cannot persist `api_key` when keychain mode; export file text contains no key; import resets `key_in_keychain`.
- **SEC-4:** pure classifier unit tests (loopback/private/link-local/ULA/v4-mapped) block/allow matrix; a `TcpListener` on `127.0.0.1` is blocked by default and allowed with `allow_local_network`; redirect to private blocked; DNS-pin uses validated IP.
- **SEC-6:** render component with `<img src=x onerror=alert(1)>` in remote name → DOM shows escaped text, no `<img>`; DiffViewer header with HTML → escaped.
- **TERM-1/2/3:** spawn a short-lived child, `close` → `wait` invoked once, no zombie (assert `try_wait` returns `Some` after reaper); concurrent `write`+`close` do not hold the global entries lock across the write (assert a second manager op proceeds concurrently — e.g. timing/`try_lock` probe); `kill_all` on exit terminates a spawned background `sleep` descendant (assert PID gone).
- **Failure injection:** SIGKILL the app mid-op (documented residual) → assert no half-moved ref for libgit2 rewrites (single ref update).

---

## 11. Summary verdict table

| Item | Verdict |
|---|---|
| OpManager core | ACCEPT_WITH_CHANGES |
| OperationRegistry | ACCEPT |
| RepoLocks | ACCEPT_WITH_CHANGES |
| CancellationToken | ACCEPT_WITH_CHANGES |
| OpGuard::Drop | ACCEPT_WITH_CHANGES |
| ConfirmationRegistry | ACCEPT_WITH_CHANGES |
| OperationEventEmitter | ACCEPT_WITH_CHANGES |
| OperationTicket (as enforcement) | **REJECT** |
| Native Rust confirmation dialog | ACCEPT |
| GIT-1 | ACCEPT_WITH_CHANGES |
| GIT-2 | ACCEPT_WITH_CHANGES (plan's FF-safety claim **wrong**) |
| GIT-3 | ACCEPT_WITH_CHANGES |
| GIT-4 | ACCEPT_WITH_CHANGES |
| GIT-5 | **REJECT** (rewrite replay_history); replace with `git rebase --onto` |
| GIT-6 | ACCEPT_WITH_CHANGES |
| SEC-1 | ACCEPT_WITH_CHANGES |
| SEC-2 | ACCEPT_WITH_CHANGES |
| SEC-3 | ACCEPT_WITH_CHANGES |
| SEC-4 | ACCEPT_WITH_CHANGES |
| SEC-5 | ACCEPT_WITH_CHANGES |
| SEC-6 | ACCEPT_WITH_CHANGES |
| OPS-1 | ACCEPT_WITH_CHANGES |
| OPS-2 | ACCEPT_WITH_CHANGES |
| TERM-1 | ACCEPT_WITH_CHANGES |
| TERM-2 | ACCEPT_WITH_CHANGES |
| TERM-3 | ACCEPT_WITH_CHANGES |

See `P0_FINAL_IMPLEMENTATION_PLAN.md` for the corrected, implementation-ready plan.
