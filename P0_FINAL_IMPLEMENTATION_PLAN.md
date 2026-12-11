# P0 Final Implementation Plan — Git Switcher

**Status:** implementation-ready plan (corrected from `P0_FIX_DESIGN.md` per `P0_DESIGN_REVIEW.md`).
**Baseline:** branch `main` @ `a1c1ebb`, working tree clean.
**Constraints honoured:** no production code changed by this document; no new dependencies; no agent orchestration/workflow engine/plugin platform; no weakening of Git safety; no silent discard of user changes; secrets never printed.

This plan is precise enough for a separate implementation task to execute without redesigning the architecture. It specifies modules, signatures, data structures, per-finding edits (with file:line anchors), Git state policies, migration procedures, regression tests, acceptance criteria, and a dependency-ordered sequence.

---

## 0. Guiding principles

1. **One process-global `OpManager`** owned by Tauri state. Every mutating `#[tauri::command]` runs through it. `GitService::*` never locks or manages lifecycle.
2. **System `git` CLI for multi-step/conflict-capable operations** (merge, cherry-pick, revert, rebase, drop, clean, worktree). libgit2 only for atomic, single-step operations (status/log/diff, single-file discard, branch create, commit).
3. **Confirmation is enforced in Rust** by a native dialog, not by a renderer-mintable ticket.
4. **Secrets live in the macOS Keychain**, never in SQLite plaintext, IPC responses, child-process env, or logs.
5. **Every history-rewrite does a single atomic final ref update** so interruption leaves the branch unchanged.
6. **Refuse rather than risk data loss** whenever the worktree is dirty, an operation is in progress, or a target is a merge/root.

---

## 1. Corrected architecture overview

```
React/TS frontend
   │  invoke("authorize_operation", …)  ── native dialog (Rust) ──► OperationTicket
   │  invoke("git_*", …, ticket)  ─────────────────────────────┐
   ▼                                                           ▼
commands/git.rs  ──►  OpManager::run(kind, repo, app, ticket, timeout, f)
                          │  confirm gate (ticket consume)          │
                          │  per-repo async lock (canonicalized)    │
                          │  OpEntry in DashMap + git-op-start      │
                          │  spawn_blocking(catch_unwind(f))        │
                          │  timeout/cancel watchdog               │
                          │  git-op-done/error + OpGuard cleanup    │
                          ▼
                    services/git_service.rs  (no locking; unchanged semantics except the Git fixes below)
                    system `git` CLI via run_with_timeout(cancel_flag)
                    libgit2 for atomic ops

macOS Keychain  ◄── CredentialStore (single mutex) ──►  git_credentials (secret_store column)
```

No workflow engine, no scheduler, no plugin bus. `OpManager` is ~300–400 lines.

---

## 2. Module map

### 2.1 Existing code to **reuse**

| Path | Reuse |
|---|---|
| `src-tauri/src/commands/operation_policy.rs` | `OperationPolicy{requires_confirmation,...}`, `policy(op)` for titles/descriptions. Add `OpKind→op-string` mapping only. |
| `src-tauri/src/commands/events.rs` | `GitOpEvent`, `emit_op_start/done/error`. Extend with `git-op-progress`. |
| `src-tauri/src/commands/op_tracker.rs` | `next_op_id()` (or fold `OP_COUNTER` into `OpManager`). `ActiveOps` type is superseded by the registry; `cancel_git_op` logic moves here. |
| `src-tauri/src/services/git_service.rs:1268-1363` `run_with_timeout` | Cancellation/timeout engine — extend to accept `CancelToken` everywhere. |
| `src-tauri/src/services/git_service.rs:1935-1972` `rebase` | Reference implementation of the CLI leave-state conflict pattern to replicate for merge/cherry/revert. |
| `src-tauri/src/db/schema.rs`, `commands/credentials.rs`, `models/settings.rs` | Credential/settings plumbing for the Keychain migration. |
| `sysinfo 0.40.5` | Process-tree termination for terminal cleanup (no new dep). |
| `tauri-plugin-dialog 2.7.1` (`Cargo.toml:15`) | Native confirmation dialog (no new dep). |
| `tempfile 3.27` | Test fixtures. |

### 2.2 Existing code to **modify** (with anchors)

| File | Change |
|---|---|
| `src-tauri/src/lib.rs:547-548` | Keep `RunEvent::Exit → kill_all`; add `ExitRequested`. Register `OpManager` state. |
| `src-tauri/src/commands/mod.rs` | `pub mod op_manager;` |
| `src-tauri/src/commands/git.rs` | Route every mutating command through `state.ops().run(...)` (see §8). Add `ticket: Option<String>` params to destructive commands. |
| `src-tauri/src/services/git_service.rs` | Merge/cherry/revert → CLI; GIT-3/4/5/6 fixes; `run_cli` gains cancel param. |
| `src-tauri/src/commands/terminal.rs` | `Arc<TerminalSession>`, reaper threads, `terminate_tree`. |
| `src-tauri/src/commands/credentials.rs` | Redacted DTO; `CredentialStore`; Keychain ops. |
| `src-tauri/src/services/llm_service.rs:584-700` | SSRF validation, pinned client, no-redirect. |
| `src-tauri/src/commands/projects.rs:731-768` | Redact export. |
| `src-tauri/src/models/settings.rs`, `db/schema.rs` | `secret_store` column; migration marker. |
| FRONTEND: `src/components/LlmSettings.tsx:101-112`, `src/components/RemoteManager.tsx:249`, `src/components/DiffViewer.tsx:238-242`, `src/components/OperationConfirmDialog.tsx`, `src/lib/tauri.ts`, `src/lib/types.ts`, `src/i18n.ts:153` | Wire keychain, escape HTML, add ticket param + native-confirm flow, add progress events. |

### 2.3 New code

- `src-tauri/src/services/op_manager.rs` — `OpManager`, `OpEntry`, `CancelToken`, `OpState`, `OpGuard`, `RepoLocks`, `OperationTicket`, `TicketData`, `OpKind`.
- `src-tauri/src/commands/op_manager.rs` — `authorize_operation`, `cancel_git_op`, `list_active_ops`, native-dialog helper.
- `src-tauri/src/services/credential_store.rs` — `CredentialStore` + migration.

---

## 3. `OpManager` — data structures and lifecycle

### 3.1 Types (`services/op_manager.rs`)

```rust
use dashmap::DashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, atomic::{AtomicBool, AtomicU8, Ordering}};
use std::time::{Duration, Instant};
use tauri::AppHandle;

pub type OpId = u64;

#[derive(Clone)]
pub struct CancelToken(Arc<AtomicBool>);            // true == may proceed
impl CancelToken {
    pub fn new() -> Self { Self(Arc::new(AtomicBool::new(true))) }
    pub fn cancel(&self) { self.0.store(false, Ordering::SeqCst); }
    pub fn is_cancelled(&self) -> bool { !self.0.load(Ordering::SeqCst) }
    pub fn flag(&self) -> Arc<AtomicBool> { self.0.clone() }
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum OpState { Running=0, Succeeded=1, Failed=2, Cancelled=3, TimedOut=4 }

#[derive(Clone, Copy)]
pub enum OpKind {
    // destructive / history-rewrite (require confirmation + lock)
    Reset, Clean, StashDrop, DeleteBranch, DeleteMergedBranches, RemoveWorktree,
    DeleteTag, ApplyPatch, Rebase, Squash, Drop, Reword, Amend, Revert,
    ForcePush, DeleteRemoteBranch, CherryPick, CherryPickRange,
    Batch(TaskWorkspaceExecute | PushAll | PushAhead | SyncAll),
    // mutating, lock only (no confirmation)
    Switch, Commit, Stash, StashApply, StashPop, Push, Pull, Fetch,
    CreateBranch, TagCreate, TagPush, RemoteAdd, RemoteRemove, RemoteSetUrl,
    StageFile, UnstageFile, StageAll, UnstageAll, DiscardFile, ResolveConflict,
}
impl OpKind { pub fn as_op(&self) -> &'static str { /* maps to operation_policy keys */ } }

pub struct OpEntry {
    pub id: OpId,
    pub kind: OpKind,
    pub repo: PathBuf,          // canonicalized
    pub label: String,          // operation_policy.title
    pub cancel: CancelToken,
    pub state: Arc<AtomicU8>,   // OpState
    pub started: Instant,
}

pub struct OpSnapshot {            // serialized to frontend by list_active_ops
    pub id: OpId, pub op: String, pub repo: String,
    pub state: u8, pub elapsed_ms: u64,
}

pub struct OperationTicket { pub nonce: uuid::Uuid }
pub struct TicketData {
    pub op: String, pub repo: PathBuf, pub targets_hash: u64,
    pub expires: Instant,         // minted + 120 s
}

pub struct RepoLocks { map: DashMap<PathBuf, Arc<tokio::sync::Mutex<()>>> }
impl RepoLocks {
    pub fn lock_for(&self, repo: &Path) -> Arc<tokio::sync::Mutex<()>> { /* get-or-insert */ }
    pub async fn acquire(&self, repo: &Path, wait: Duration)
        -> Result<tokio::sync::OwnedMutexGuard<()>, AppError>;   // try_lock + retry → AppError::Busy
}

pub struct OpManager {
    entries: DashMap<OpId, Arc<OpEntry>>,
    locks: RepoLocks,
    confirmations: std::sync::Mutex<std::collections::HashMap<uuid::Uuid, TicketData>>,
    counter: AtomicU64,
}
```

### 3.2 `run` (lifecycle — the heart)

```rust
impl OpManager {
    pub async fn run<T, F>(
        &self, kind: OpKind, repo: &Path, app: &AppHandle,
        ticket: Option<&str>, timeout: Duration, f: F,
    ) -> Result<T, AppError>
    where
        F: FnOnce(CancelToken) -> Result<T, AppError> + Send + 'static,
        T: Send + 'static,
    {
        // 1. canonicalize
        let repo_canon = std::fs::canonicalize(repo)
            .map_err(|e| AppError::Git(format!("invalid repository path: {e}")))?;

        // 2. confirmation gate (only when policy demands it)
        let pol = operation_policy::policy(kind.as_op());
        if pol.requires_confirmation {
            self.consume_ticket(ticket, kind.as_op(), &repo_canon)?;   // Err(ConfirmationRequired)
        }

        // 3. per-repo lock, bounded
        let lock_guard = self.locks.acquire(&repo_canon, Duration::from_secs(5)).await?;

        // 4. register + start event
        let id = self.counter.fetch_add(1, Ordering::SeqCst) + 1;
        let cancel = CancelToken::new();
        let entry = Arc::new(OpEntry {
            id, kind, repo: repo_canon.clone(), label: pol.title.clone(),
            cancel: cancel.clone(), state: Arc::new(AtomicU8::new(OpState::Running as u8)),
            started: Instant::now(),
        });
        self.entries.insert(id, entry.clone());
        events::emit_op_start(app, id, kind.as_op(), &repo_canon);

        // 5. guard (backstop) + spawn_blocking(catch_unwind)
        let mut guard = OpGuard::new(entry.clone(), self.entries.clone(), Some(lock_guard),
                                     app.clone(), cancel.clone());
        let c = cancel.clone();
        let joined = tokio::task::spawn_blocking(move || {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(c)))
        });

        // 6. timeout watchdog (cooperative)
        let outcome = match tokio::time::timeout(timeout, joined).await {
            Ok(Ok(Ok(inner))) => Outcome::Ok(inner),
            Ok(Ok(Err(_panic))) => Outcome::Panic,
            Ok(Err(_join)) => Outcome::Panic,          // join error ⇒ panic escaped
            Err(_elapsed) => { cancel.cancel();         // flip flag so run_with_timeout kills child
                              let _ = joined.await;     // brief settle; then mark timed out
                              Outcome::TimedOut }
        };

        // 7. terminal state + event (guard suppresses its own fallback)
        let (state, res) = match outcome {
            Outcome::Ok(v) if !cancel.is_cancelled() => (OpState::Succeeded, Ok(v)),
            Outcome::Ok(_) | Outcome::Cancelled => (OpState::Cancelled, Err(AppError::Cancelled)),
            Outcome::TimedOut => (OpState::TimedOut, Err(AppError::TimedOut)),
            Outcome::Panic | Outcome::Err(_) => (OpState::Failed, Err(AppError::Panic("operation panicked".into()))),
        };
        entry.state.store(state as u8, Ordering::SeqCst);
        match &res {
            Ok(_) => events::emit_op_done(app, id, kind.as_op(), &repo_canon),
            Err(e) => events::emit_op_error(app, id, kind.as_op(), &repo_canon, &e.to_string()),
        }
        guard.mark_terminal();   // disable Drop fallback emit
        drop(guard);             // removes entry + releases lock
        res
    }
}
```

`Outcome` is an internal enum (`Ok(T) | Err(AppError) | Cancelled | TimedOut | Panic`).

### 3.3 `OpGuard`

```rust
pub struct OpGuard {
    entry: Arc<OpEntry>,
    registry: DashMap<OpId, Arc<OpEntry>>,
    lock: Option<tokio::sync::OwnedMutexGuard<()>>,
    app: AppHandle,
    cancel: CancelToken,
    terminal: AtomicBool,
}
impl OpGuard {
    pub fn mark_terminal(&self) { self.terminal.store(true, Ordering::SeqCst); }
}
impl Drop for OpGuard {
    fn drop(&mut self) {
        if !self.terminal.swap(true, Ordering::SeqCst) {
            // backstop: never panic while unwinding
            self.entry.state.store(OpState::Failed as u8, Ordering::SeqCst);
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                events::emit_op_error(&self.app, self.entry.id, self.entry.kind.as_op(),
                                      &self.entry.repo, "operation aborted unexpectedly");
            }));
        }
        self.registry.remove(&self.entry.id);
        let _ = self.lock.take();   // release lock last
    }
}
```

**Guarantees:** registry entry always removed, lock always released, exactly one terminal event (explicit path sets `terminal`; panic path emits once from `Drop`). `Drop` is panic-safe.

### 3.4 Confirm-ticket helpers

```rust
impl OpManager {
    fn consume_ticket(&self, ticket: Option<&str>, op: &str, repo: &Path) -> Result<(), AppError> {
        let t = ticket.ok_or(AppError::ConfirmationRequired)?;
        let nonce = uuid::Uuid::parse_str(t).map_err(|_| AppError::ConfirmationRequired)?;
        let mut map = self.confirmations.lock().unwrap();
        match map.remove(&nonce) {                 // single-use
            Some(d) if d.op == op && d.repo == repo && Instant::now() <= d.expires => Ok(()),
            _ => Err(AppError::ConfirmationRequired),
        }
    }
}
```

`AppError` additions (in `src-tauri/src/error.rs` or wherever `AppError` is defined): `Busy(String)`, `Cancelled`, `TimedOut`, `ConfirmationRequired`, `Conflict(Vec<String>)`, `Panic(String)`. Serialize a stable `code` string per variant so the frontend can branch (e.g. `confirmation_required`, `busy`, `cancelled`, `timed_out`, `conflict`).

---

## 4. Backend-enforced confirmation (§ GIT-1)

**Design:** `authorize_operation` is the only mint path and it shows a **native OS dialog**; it mints the ticket only after the user clicks OK. A compromised renderer that calls `authorize_operation` triggers the native dialog, which the user can deny — this is genuine enforcement against a compromised renderer, unlike a renderer-side confirm.

```rust
// commands/op_manager.rs
#[tauri::command]
pub async fn authorize_operation(
    app: tauri::AppHandle,
    ops: tauri::State<'_, OpManager>,
    operation: String,
    targets: Vec<String>,
    repo: String,
) -> Result<OperationTicket, AppError> {
    let pol = operation_policy::policy(&operation);
    let repo_canon = std::fs::canonicalize(&repo).map_err(|e| AppError::Git(e.to_string()))?;

    // Native dialog text (opaque text — no HTML, safe for untrusted remote names).
    let mut body = format!("{}\n\n{}", pol.title, pol.description);
    if !targets.is_empty() {
        body.push_str("\n\nAffected:\n");
        for t in targets.iter().take(20) { body.push_str(&format!("• {t}\n")); }
    }
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .message(body)
        .title(format!("Confirm: {}", pol.title))
        .kind(tauri_plugin_dialog::MessageDialogKind::Warning)
        .buttons(tauri_plugin_dialog::MessageDialogButtons::OkCancel)
        .show(move |ok| { let _ = tx.send(ok); });
    let ok = rx.await.map_err(|_| AppError::Other("dialog closed".into()))?;
    if !ok { return Err(AppError::Cancelled); }

    let nonce = uuid::Uuid::new_v4();
    ops.register_ticket(nonce, &operation, &repo_canon, hash_targets(&targets), Duration::from_secs(120));
    Ok(OperationTicket { nonce })
}
```

Frontend: `OperationConfirmDialog.tsx` calls `authorize_operation`; on success passes the returned nonce as the `ticket` argument to the destructive command. Remove `allow_skip_confirmation` from Destructive/HistoryRewrite policies. Close bypass paths (`GitOpsPanel.tsx:698` force push, `useProjects.ts:163` switch) by routing through the same confirm + `run` path.

**Threat-model statement to keep in the code comment:** the ticket prevents *accidental call-site omission*; the **native dialog** is the actual user-consent boundary. Both are required.

---

## 5. Git correctness fixes

### 5.1 GIT-2 — merge / cherry-pick / revert → CLI leave-state (replace `abort_to_head`)

- **Delete the `abort_to_head` calls** at `services/git_service.rs:1490,1533,1592,1634,1681,1781,1868,1917`.
- **`merge_branch` (`:1425`):** replace the libgit2 merge + `checkout_head(force())` (`:1467`) + `abort_to_head` (`:1490`) with:

```rust
pub fn merge_branch(path: &str, branch: &str, cancel: Option<Arc<AtomicBool>>) -> Result<MergeResult, AppError> {
    Self::ensure_clean_state(path)?;          // refuse if any op in progress
    let mut cmd = Self::git_cmd(path);
    cmd.args(["merge", "--no-edit", branch]);
    match Self::run_with_timeout(path, "git merge", cmd, 120, cancel) {
        Ok(out) => Ok(MergeResult{ success:true, message: out.trim().into(), conflicts: vec![] }),
        Err(e) => {
            let conflicts = Self::collect_unmerged_files(path).unwrap_or_default();
            if conflicts.is_empty() {
                let mut abort = Self::git_cmd(path); abort.args(["merge","--abort"]);
                let _ = Self::run_with_timeout(path, "git merge --abort", abort, 30, None);
                return Ok(MergeResult{ success:false, message: format!("Merge failed: {e}"), conflicts });
            }
            // leave MERGE_HEAD + conflict index intact for continue/abort
            Ok(MergeResult{ success:false, message: format!("merge stopped at {} conflict(s); resolve then continue/abort", conflicts.len()), conflicts })
        }
    }
}
```

  `git merge` refuses to start on a dirty worktree → closes the `:1467` data-loss hole and the merge-path dirty check.

- **`cherry_pick` (`:1714`) / `cherry_pick_range` (`:1802`):** same pattern with `git cherry-pick <oid>` / `git cherry-pick <from>..<to>`; leave `CHERRY_PICK_HEAD` on conflict.
- **`revert_commit` (`:3828`):** same with `git revert --no-edit <oid>`; leave `REVERT_HEAD` on conflict.
- **Add missing commands** in `commands/git.rs` (mirror `git_revert_continue/abort` at `:847-872`): `git_merge_continue` (= `git merge --continue`), `git_merge_abort` (= `git merge --abort`), `git_cherry_pick_continue`, `git_cherry_pick_abort`.
- `git_operation_state` (`services/git_service.rs:3877-3891`) already reports `merge`/`cherry_pick`/`revert`/`rebase` — reuse for UI.
- **State policy:** merge/cherry/revert always leave native state on conflict; only abort on a non-conflict failure (matching `rebase`, `:1935-1972`).

### 5.2 GIT-3 — `checkout_commit` (`:4242-4254`)

```rust
pub fn checkout_commit(path: &str, oid_spec: &str, discard: bool) -> Result<String, AppError> {
    let repo = Self::open_repo(path)?;
    Self::ensure_no_operation_in_progress(&repo)?;
    let obj = repo.revparse_single(oid_spec)?;
    let mut co = git2::build::CheckoutBuilder::new();
    if discard { co.force(); } else { co.safe(); }     // safe(): errors instead of overwriting
    repo.checkout_tree(&obj, Some(&mut co))?;
    repo.set_head_detached(obj.id())?;
    Ok(format!("Checked out {}", obj.id()))
}
```
`discard=true` only from a ticket-gated UI action (Destructive). `safe()` returns an error if local changes would be overwritten — asserted by regression test.

### 5.3 GIT-4 — branch deletion (`:1411-1423`, `:4093-4104`)

```rust
pub fn delete_branch(path: &str, name: &str, force: bool) -> Result<String, AppError> {
    let repo = Self::open_repo(path)?;
    Self::ensure_no_operation_in_progress(&repo)?;
    let branch = repo.find_branch(name, git2::BranchType::Local)?;
    if !force {
        let target = branch.get().target().ok_or_else(|| AppError::Git("branch has no tip".into()))?;
        let head = repo.head()?.target().ok_or_else(|| AppError::Git("detached HEAD".into()))?;
        let merged_into_head = repo.graph_descendant_of(head, target)? || head == target;
        let merged_into_upstream = upstream_merged(&repo, name)?.unwrap_or(false);
        if !(merged_into_head || merged_into_upstream) {
            return Err(AppError::Git(format!(
                "branch '{name}' is not fully merged; use force to delete")));
        }
    }
    branch.delete()?;    // now only reached for -d-safe or explicit force
    Ok(format!("Deleted branch {name}"))
}
```
`delete_merged_branches` (`:4093-4104`): for each candidate branch, run the same merged check; delete only those `graph_descendant_of(head, tip)`; skip others (report). `force` requires a Destructive confirmation.

### 5.4 GIT-5 — `drop_commit` via `git rebase --onto` (replace replay usage)

```rust
pub fn drop_commit(path: &str, oid_spec: &str, cancel: Option<Arc<AtomicBool>>) -> Result<String, AppError> {
    let repo = Self::open_repo(path)?;
    Self::ensure_clean_state(path)?;                 // no in-progress op
    Self::ensure_worktree_clean(&repo)?;             // no uncommitted changes
    if repo.head_detached()? { return Err(AppError::Git("cannot drop on detached HEAD".into())); }
    let target = repo.revparse_single(oid_spec)?.peel_to_commit()?;
    let head = repo.head()?.peel_to_commit()?;
    if target.id() == head.id() { return Err(AppError::Git("cannot drop HEAD; use reset/amend".into())); }
    if target.parent_count() == 0 { return Err(AppError::Git("cannot drop the root commit".into())); }
    if target.parent_count() > 1 { return Err(AppError::Git("cannot drop a merge commit".into())); }
    if !repo.graph_descendant_of(head.id(), target.id())? { return Err(AppError::Git("commit is not on the current branch".into())); }
    if range_contains_merge(&repo, &target, &head)? { return Err(AppError::Git("range contains merge commits; refusing".into())); }

    let parent = target.parent(0).unwrap();
    let mut cmd = Self::git_cmd(path);
    cmd.args(["rebase", "--onto", &parent.id().to_string(), &target.id().to_string()]);
    match Self::run_with_timeout(path, "git rebase --onto (drop)", cmd, 120, cancel) {
        Ok(_) => Ok(format!("Dropped commit {}", target.id())),
        Err(e) => {
            let conflicts = Self::collect_unmerged_files(path).unwrap_or_default();
            if conflicts.is_empty() {
                let mut ab = Self::git_cmd(path); ab.args(["rebase","--abort"]);
                let _ = Self::run_with_timeout(path, "git rebase --abort", ab, 30, None);
                Err(AppError::Git(format!("drop failed: {e}")))
            } else {
                Err(AppError::Conflict(conflicts)) // leaves rebase state -> reuse continue/skip/abort
            }
        }
    }
}
```
Do **not** touch `replay_history` (`:3533-3628`); it stays for `reword_commit` (`:3689`) and `amend_commit` (`:3746`) where identical-tree replay is correct. (If reword/amend need reflog, add `reference_matching` with `log_message` or route them through `git commit --amend` / `git rebase -i`.)

### 5.5 GIT-6 — in-progress / dirty guards

Add two helpers and call them from the listed mutators:

```rust
fn ensure_no_operation_in_progress(repo: &Repository) -> Result<(), AppError> {
    match repo.state() {
        RepositoryState::Clean => Ok(()),
        s => Err(AppError::Git(format!("another git operation is in progress ({s:?}); finish or abort it first"))),
    }
}
fn ensure_worktree_clean(repo: &Repository) -> Result<(), AppError> {
    let mut opts = git2::StatusOptions::new();
    opts.include_untracked(true).include_ignored(false);
    let statuses = repo.statuses(Some(&mut opts))?;
    if !statuses.is_empty() {
        return Err(AppError::Git("working tree has uncommitted changes; commit or stash them first".into()));
    }
    Ok(())
}
```
Policy matrix (§9) defines which mutators call which helper. Continue/abort commands are exempt from `ensure_clean_state`.

---

## 6. Security fixes

### 6.1 SEC-1 — credential migration + egress (see §11 for procedure)

- Schema: add `secret_store TEXT NOT NULL DEFAULT 'plaintext'` to `git_credentials` (`db/schema.rs:308-316`); `PRAGMA`/file mode `0600`.
- `commands/credentials.rs`:
  - `get_git_credentials → Vec<GitCredentialInfo>` where `GitCredentialInfo{id, project_path, remote_url, username, has_secret}` (never `secret`).
  - `upsert_git_credential`: if `secret` is non-empty → `CredentialStore::set_secret(id, secret)` (Keychain) + store `secret_store='keychain'`, `secret=''`; then refresh cache (cache holds id/username only).
  - `delete_git_credential`: delete Keychain entry (ignore `NoEntry`) + row.
- `services/git_service.rs:1235-1255 git_cmd`: replace `GIT_CREDS_SECRET` with `GIT_CREDS_ID`; the askpass script (`:1203-1232`) reads the Keychain:
  ```sh
  #!/bin/sh
  case "$1" in
    *[Uu]sername*) printf '%s' "$GIT_CREDS_USERNAME" ;;
    *) exec security find-generic-password -s git-switcher -a "$GIT_CREDS_ID" -w ;;
  esac
  ```
  No secret in the environment; the helper is `0700`, kept in temp.
- `CredentialStore` (`services/credential_store.rs`): one `Mutex` guarding all Keychain + DB credential access; caches username per repo; resolves secret lazily at `git_cmd` time.

### 6.2 SEC-2 — LLM key wiring + migration

- `LlmSettings.tsx:101-112` → on save call `invoke("set_llm_api_key", { key })` (never put `api_key` in `updateSettings`); keep only non-secret fields in `update_all`.
- `commands/settings.rs:96-112 update_all`: reject/ignore `llm.api_key` when `key_in_keychain==true`; never persist a raw key.
- Startup: migrate a pre-existing plaintext `settings.llm.api_key` → `set_password` → verify → blank + `key_in_keychain=true` (same crash-safe shape as §11).
- `get_llm_api_key` returns `{ has_key: bool, masked: "sk-…1234" }`; the streaming code path reads the Keychain directly (never the renderer).

### 6.3 SEC-3 — export redaction (`commands/projects.rs:731-768`)

Before serializing: `let mut s = store.get_all()?; s.llm.api_key.clear(); s.llm.key_in_keychain = false;` and never include `git_credentials` (already true). Import: keep resetting `key_in_keychain=false`; also clear any incoming `api_key`.

### 6.4 SEC-4 — SSRF (`services/llm_service.rs:584-700`)

```rust
fn validate_endpoint(endpoint: &str, allow_local: bool) -> Result<(reqwest::Url, std::net::SocketAddr), AppError> {
    let url = reqwest::Url::parse(endpoint).map_err(|e| AppError::Llm(format!("invalid endpoint: {e}")))?;
    if !matches!(url.scheme(), "http" | "https") { return Err(AppError::Llm("scheme must be http(s)".into())); }
    let host = url.host_str().ok_or_else(|| AppError::Llm("missing host".into()))?;
    let port = url.port_or_known_default().unwrap_or(443);
    let addrs: Vec<std::net::IpAddr> = std::net::ToSocketAddrs::to_socket_addrs(&(host, port))
        .map_err(|e| AppError::Llm(format!("resolve failed: {e}")))?.map(|s| s.ip()).collect();
    for ip in &addrs {
        if is_blocked(ip) && !allow_local {
            return Err(AppError::Llm(format!("endpoint resolves to a private/special address {ip}; enable local network in settings to allow")));
        }
    }
    let chosen = addrs.into_iter().next().ok_or_else(|| AppError::Llm("no address".into()))?;
    Ok((url, std::net::SocketAddr::new(chosen, port)))
}

fn is_blocked(ip: &std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local()
            || v4.is_unspecified() || v4.is_multicast() || v4.is_broadcast(),
        std::net::IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() { return is_blocked(&std::net::IpAddr::V4(v4)); }
            v6.is_loopback() || v6.is_unspecified() || v6.is_multicast()
                || (v6.segments()[0] & 0xfe00) == 0xfc00   // fc00::/7 ULA
                || (v6.segments()[0] & 0xffc0) == 0xfe80   // fe80::/10 link-local
        }
    }
}
```
Per-request client (replace the static `get_client()` for LLM calls, or cache per host):
```rust
let client = reqwest::Client::builder()
    .timeout(Duration::from_secs(120))
    .redirect(reqwest::redirect::Policy::none())
    .no_proxy()
    .resolve(host, pinned_socket_addr)      // pin validated IP -> defeats DNS rebinding
    .build()?;
```
Add `llm.allow_local_network: bool` (default false, UI warning) so local Ollama/self-hosted keep working. Bearer attached only after validation.

### 6.5 SEC-5 — capabilities (`src-tauri/capabilities/default.json:29-41`)

Narrow `fs:scope` from `$HOME/**` to explicit app dirs (`$APPDATA/git-switcher/**`, `$APPDATA/**`) plus dynamic per-project roots granted at project-add time via the fs plugin scope API. Keep `shell:allow-execute` empty scope (already denies arbitrary exec). Verify frontend only uses `shell:open`.

### 6.6 SEC-6 — HTML rendering

- `RemoteManager.tsx:249`: replace `dangerouslySetInnerHTML` with React text (renders `name`/`url` as text), **or** set `i18n.ts:153 interpolation:{escapeValue:true}` for this key.
- `DiffViewer.tsx:238-242`: escape header rows through `syntaxHighlight.ts escapeHtml` before assignment, or render header via React text node.
- Keep CSP; add regression tests asserting no `<img>`/`<script>` in DOM for hostile input.

---

## 7. Terminal lifecycle fixes (against `portable-pty 0.8.1`)

### 7.1 TERM-1 — reaping (dedicated reaper thread, single `wait`)

Change `TerminalSession` to store a **killer**, not the child; the reaper thread owns the child:
```rust
pub struct TerminalSession {
    pub master: Mutex<Box<dyn MasterPty + Send>>,
    pub writer: Mutex<Box<dyn Write + Send>>,
    pub killer: Mutex<Box<dyn ChildKiller + Send + Sync>>,   // clone_killer()
    pub pid: Option<u32>,
    pub running: Arc<AtomicBool>,
}
```
At spawn (in `spawn`, `terminal.rs:67`):
```rust
let mut child = pair.slave.spawn_command(cmd)?;
let pid = child.process_id();
let killer = child.clone_killer();
let running = Arc::new(AtomicBool::new(true));
{
    let running = running.clone(); let app = app.clone();
    std::thread::spawn(move || {
        let _ = child.wait();                 // reaps exactly once
        running.store(false, Ordering::SeqCst);
        if let Some(p) = pid { terminate_descendants(p); }   // kill leftover background jobs
        // emit "terminal-exited" + mark session None on the main/managed thread
    });
}
```
`kill()` (`:99-104`) becomes:
```rust
pub fn kill(&self) -> Result<(), AppError> {
    let session = self.session()?;
    if session.running.load(Ordering::SeqCst) {
        session.killer.lock()?.kill()?;      // portable-pty: SIGHUP→grace→SIGKILL to pid
    }
    Ok(())                                    // reaper thread will wait()/reap
}
```
No `wait()` in `kill` → no double-wait, no pid-reuse race. `close`/`kill_all` call `kill()` then drop the entry; the reaper thread reaps.

### 7.2 TERM-2 — do not hold global entries lock during PTY I/O

Change `TerminalEntry.session: Option<TerminalSession>` → `Option<Arc<TerminalSession>>`. In `write` (`:253-265`) and `resize` (`:267-280`):
```rust
pub fn write(&self, id: &str, data: &[u8]) -> Result<(), AppError> {
    let session: Arc<TerminalSession> = {
        let entries = self.entries.lock()...;   // SHORT lock
        Self::get(&entries, id)?.session.clone().ok_or(AppError::TerminalClosed)?
    };                                          // guard dropped here
    {
        let mut w = session.writer.lock()...;   // per-session lock only
        w.write_all(data)?; w.flush()?;
    }
    self.touch(id);                             // short entries lock to update last_activity
    Ok(())
}
```
The command handler (`terminal_write`, async) wraps the blocking body in `tokio::task::spawn_blocking(move || manager.write(...))` so the async runtime is never blocked.

### 7.3 TERM-3 — cleanup on exit + tree kill

- `lib.rs:547-548` keep `RunEvent::Exit → kill_all()`; add an `ExitRequested` arm that also calls `kill_all()`.
- `kill_all`/`close`: before signalling, collect the process tree of `pid` via `sysinfo`; signal the shell, then `terminate_descendants(pid)`:
```rust
fn terminate_descendants(root: u32) {
    use sysinfo::{System, Pid};
    let mut sys = System::new_all(); sys.refresh_all();
    // BFS children of root, then kill_with(Signal::Kill) deepest-first
    // sysinfo 0.40.5: Process::kill() / kill_with(Signal::Kill)
}
```
- `setsid` is already performed by `portable-pty` (`unix.rs:220`), so the plan's "spawn with setsid" is **not needed**; the shell is already a session/process-group leader. Foreground job groups have different pgids though, so **tree-kill via sysinfo** (not `kill(-pgid)`) is required for complete cleanup.
- Document macOS residual: no parent-death signal; a hard crash can orphan grandchildren. Normal quit is fully cleaned; abnormal termination is a known limitation (log it).

---

## 8. Routing table — every mutating command through `OpManager::run`

For each, `ticket` is required iff `operation_policy::policy(op).requires_confirmation`. All handlers become:

```rust
let ops = state.ops();
let repo = path.clone();
ops.run(OpKind::X, std::path::Path::new(&repo), &app, ticket.as_deref(),
        Duration::from_secs(TIMEOUT_X),
        move |cancel| GitService::x(&repo, ..., cancel.flag())).await
```

| Command(s) (`commands/git.rs` unless noted) | OpKind | Confirm | Notes |
|---|---|---|---|
| switch_branch:82 | Switch | no | also stash/cleanup handling unchanged |
| commit:251 | Commit | no | |
| git_stage_file, git_unstage_file, git_stage_all, git_unstage_all (194-235) | Stage/Unstage | no | lock to avoid racing a rewrite |
| git_discard_file | DiscardFile | **yes** | destructive to worktree |
| git_stash, git_stash_apply, git_stash_pop, git_stash_drop(destructive→yes) | Stash family | per policy | |
| create_branch | CreateBranch | no | |
| delete_branch:390 | DeleteBranch | **yes** | + force param (GIT-4); merged check |
| delete_merged_branches | DeleteMergedBranches | **yes** | per-branch re-check |
| merge_branch:398 | Merge | no*(clean tree) | CLI leave-state (GIT-2) |
| git_cherry_pick:452 / _range:504 | CherryPick(Range) | **yes** | CLI leave-state |
| git_rebase:560 (+continue/skip/abort:796-845) | Rebase | **yes** (start) | continue/abort exempt from confirm, still locked |
| git_reword_commit:613 | Reword | **yes** | keep replay_history |
| git_drop_commit:652 | Drop | **yes** | rebase --onto (GIT-5) |
| git_amend_commit | Amend | **yes** | |
| git_revert_commit:730 (+continue/abort:847-872) | Revert | **yes** | CLI leave-state |
| git_reset:910 | Reset | **yes** | keep dirty-refusal `:3173` |
| git_push:956 / git_pull:998 / git_fetch:1039 | Push/Pull/Fetch | push-force only | cancel via token |
| git_delete_remote_branch | DeleteRemoteBranch | **yes** | |
| sync_project:1534 | Sync | **yes** | |
| fetch_all, git_auto_fetch_all, pull_all, push_all, pull_behind, push_ahead, sync_all, task_workspace_execute (batch 1337-1590) | Batch(...) | per policy | §6.4 batch rule: one repo lock at a time, never `run` inside loop |
| tag create/delete/push (1170-1201) | TagCreate/TagPush | delete→**yes** | |
| remote add/remove/set_url (1210-1231) | Remote* | remove→**yes** | |
| conflict resolve (git_resolve_conflict 1647-1686) | ResolveConflict | no | lock; allowed during in-progress state |
| git_apply_patch, git_remove_worktree, git_clean (where present) | ApplyPatch/RemoveWorktree/Clean | **yes** | |
| `cancel_git_op:1607` | — | — | now: `ops.cancel(id)` flips `CancelToken` |
| `authorize_operation`, `list_active_ops` (new) | — | — | §4 |

Batch exception: batch `OpKind` registers one progress entry but acquires each repo's lock sequentially and calls the plain `GitService` method (not `run`) inside.

---

## 9. Git state policies

| Operation | `state()!=Clean` | dirty worktree | on conflict |
|---|---|---|---|
| merge / cherry-pick / revert / rebase | refuse | refuse (CLI enforces) | leave native state (continue/abort) |
| reset --hard | refuse | refuse (existing `:3173`) | n/a |
| checkout_commit | refuse | refuse unless `discard` | n/a |
| drop_commit | refuse | refuse | leave rebase state |
| amend / reword | refuse | refuse | n/a |
| delete_branch (non-force) | refuse | not required | n/a |
| switch_branch | refuse | stash-handled (existing) | n/a |
| continue/skip/abort | **exempt** | **exempt** | n/a |
| stage/unstage/discard/resolve | refuse (unless resolve during conflict) | n/a | n/a |

---

## 10. Migration procedures (crash-safe, idempotent)

### 10.1 Credentials (SEC-1)
Schema: `git_credentials` add `secret_store TEXT NOT NULL DEFAULT 'plaintext'`. Migration marker in a `meta` key (`credentials_migrated_at`). Startup, single `CredentialStore` mutex, for each `secret_store='plaintext' AND secret<>''`:
1. `set_password(SERVICE, &row.id, &row.secret)` (account = PK `id`, collision-free — `db/schema.rs:309`).
2. Verify `get_password == row.secret`. On mismatch/`Err` → log warning (no secret), **leave plaintext**, mark incomplete, retry next launch.
3. Only after verification: `UPDATE ... SET secret='', secret_store='keychain', updated_at=now WHERE id=?`, commit.
4. Idempotent: crash before (3) → rerun re-does (1)(2) harmlessly; crash after (3) → row is `keychain`, skipped. **No loss window.**
5. Keychain unavailable → keep plaintext + non-fatal warning; never delete.

### 10.2 LLM key (SEC-2)
Same pattern for `settings.llm.api_key`: `set_password("git-switcher","llm-api-key", key)` → verify → blank `api_key` + `key_in_keychain=true` → save. Idempotent.

### 10.3 Import (SEC-3)
`import_all_settings`: after loading, force `llm.key_in_keychain=false`, `llm.api_key.clear()`; offer to re-enter the key. Never write an imported raw key to Keychain silently (require explicit re-entry or a user-confirmed migration).

---

## 11. Regression tests (assert real repo contents/refs)

Use `tempfile::tempdir()` + `git init`; open with `git2` and assert `revparse_single`, `find_commit`, `tree.get_name`, and file bytes. Never touch real repos/credentials. Concrete tests:

1. **OpManager panic cleanup** — `run` with `f = || panic!()` → `entries` empty, lock re-acquirable immediately, exactly one terminal event (mock emitter channel), `OpState::Failed`.
2. **Lock serialization / canonicalization** — two concurrent `run` on the same repo serialize; a symlinked path alias maps to the same lock; batch loop never self-deadlocks.
3. **Cancel** — long `run_with_timeout` child (e.g. `git ...` on a FIFO) cancelled → child killed + waited, state `Cancelled`; cancel after success → `Succeeded`.
4. **Timeout** — child exceeding `timeout` → `TimedOut`, killed+reaped.
5. **Confirmation** — destructive command with no/invalid/expired/reused/wrong-op ticket → `AppError::ConfirmationRequired`; native-dialog-approval path (mock dialog) mints a usable single-use nonce.
6. **GIT-2** — conflicting merge: `.git/MERGE_HEAD` exists, index has `UU f`, working file has `<<<<<<<`; `success:false`; `git_merge_abort` restores; **dirty-tree FF merge refuses and preserves the uncommitted line**.
7. **GIT-3** — dirty `checkout_commit(discard=false)` errors, worktree unchanged; `discard=true` detaches and drops changes (assert file bytes).
8. **GIT-4** — unmerged delete refused; merged delete succeeds; `force` succeeds; `delete_merged_branches` deletes only merged ones.
9. **GIT-5** — repo A→B(adds `added_by_B`)→C; `drop_commit(B)` → replayed `C'` tree **has no `added_by_B`**, log lacks B; refs updated; reflog has entry; refuse root/merge/detached/dirty/off-branch.
10. **GIT-6** — each mutator refuses when `repo.state()!=Clean`; dirty-check ops refuse on dirtiness.
11. **SEC-1** — migration with simulated crash before UPDATE → rerun migrates; Keychain-unavailable → row stays plaintext; `get_git_credentials` DTO has no `secret`; `git_cmd` env contains `GIT_CREDS_ID`, not `GIT_CREDS_SECRET`; askpass resolves via fake `security` shim in PATH.
12. **SEC-2/3** — `update_all` cannot persist `api_key` in keychain mode; export file text contains no secret; import clears `api_key`.
13. **SEC-4** — `is_blocked` matrix (127.0.0.1, 10.x, 192.168.x, 169.254.x, fc00::, fe80::, ::ffff:127.0.0.1) blocked; public allowed; local listener blocked by default, allowed with `allow_local_network`; redirect to private blocked; DNS pin uses validated IP.
14. **SEC-6** — render `<img src=x onerror=alert(1)>` as remote name → escaped text, no element; DiffViewer header escaped.
15. **TERM-1** — spawn short-lived child, `close`, assert reaper called `wait` once (`try_wait` returns `Some`, no zombie), descendant `sleep` killed.
16. **TERM-2** — while one session writes a large buffer, a second manager call (e.g. `list`) completes without waiting on the writer (timing/`try_lock` probe); no global lock held during write.
17. **TERM-3** — `RunEvent::Exit` path kills a background descendant (PID gone within grace).

---

## 12. Acceptance criteria

**Global**
- [ ] `cargo test`, `cargo clippy -- -D warnings`, `cargo fmt --check` clean; no new entries in `Cargo.toml`/`Cargo.lock` beyond existing deps.
- [ ] No destructive/mutating command bypasses `OpManager::run` (routing table §8 fully covered; grep audit).
- [ ] No `active_ops.remove()` after `?`; no `abort_to_head` calls remain.
- [ ] `replay_history` unchanged; only `drop_commit` reworked.
- [ ] No secret appears in any `AppError`/`GitOpEvent`/`log!`/export file/IPC DTO (grep + test).

**Per finding**
- [ ] GIT-1: every destructive command requires a valid ticket minted only by native-dialog-approved `authorize_operation`; bypass paths closed.
- [ ] GIT-2: merge/cherry/revert leave native conflict state; no hard reset on conflict; no force-checkout over dirty tree.
- [ ] GIT-3: `checkout_commit` uses `safe()`; discard only via ticket-gated flag.
- [ ] GIT-4: `-d` semantics + explicit force; `delete_merged_branches` re-verifies.
- [ ] GIT-5: drop removes the commit's content from descendants (tree assertion) via `rebase --onto`; refuses unsafe cases; reflog present.
- [ ] GIT-6: matrix §9 enforced.
- [ ] SEC-1: Keychain migration crash-safe/idempotent; `has_secret` DTO; no env secret; deletion cleans Keychain.
- [ ] SEC-2: UI writes key to Keychain; `settings.json` has empty `api_key`; `get_llm_api_key` returns masked.
- [ ] SEC-3: export redacted; import clears key.
- [ ] SEC-4: endpoint validation + DNS pin + no redirect + opt-in local; Ollama works when enabled.
- [ ] SEC-5: `fs:scope` narrowed; no arbitrary exec.
- [ ] SEC-6: no `dangerouslySetInnerHTML` for untrusted text; escaping tests pass.
- [ ] OPS-1: panic/cancel/timeout never leave a stuck op or leaked entry.
- [ ] OPS-2: all CLI/network ops cancellable; cancel observed and child reaped.
- [ ] TERM-1: no zombies; `wait` exactly once.
- [ ] TERM-2: global entries lock not held across PTY I/O.
- [ ] TERM-3: normal exit kills shell + descendants; crash residual documented.

---

## 13. Dependency-aware implementation order

Phases are independently shippable and each gated by its regression tests + global checks. Do **not** batch unrelated modules.

- **Phase 0 — scaffolding (no behaviour change).** Add `services/op_manager.rs` types + `commands/op_manager.rs` commands + `app.manage(OpManager)` + `git-op-progress` event + `AppError` variants + `list_active_ops`. Compile/tests pass; nothing routes yet.
- **Phase 1 — OPS-1/OPS-2 + locks.** Route push/pull/fetch/sync (already cancellable) through `run`; thread `CancelToken` into `run_with_timeout`; `run_cli` gains cancel. Remove ad-hoc `active_ops`/`remove-after-?`. Tests §11.1-4.
- **Phase 2 — GIT-1 confirmation.** Native-dialog `authorize_operation`; add `ticket` param + `run` confirm gate to all destructive commands; close bypass paths; frontend wiring. Tests §11.5.
  *Depends on Phase 1 (`run`).*
- **Phase 3 — Git semantics.** GIT-6 guards → GIT-3 → GIT-4 → GIT-2 (merge/cherry/revert CLI + continue/abort commands). Tests §11.6-10.
  *GIT-2 depends on nothing beyond Phase 1; do GIT-6 first so new CLI paths inherit guards.*
- **Phase 4 — GIT-5 drop.** Implement `rebase --onto`; route `git_drop_commit` through `run`. Tests §11.9.
  *Depends on Phase 1 + Phase 3 (rebase continue/abort plumbing reused).*
- **Phase 5 — SEC-1/2/3.** `CredentialStore` + schema `secret_store` + startup migrations + redacted DTO + askpass-from-Keychain; LLM wiring + migration; export redaction. Tests §11.11-12.
  *Independent of Git phases; touches `credentials.rs`/`settings.rs`/`projects.rs`/`git_service.rs git_cmd`.*
- **Phase 6 — SEC-4/5/6.** SSRF validator + pinned client + `allow_local_network`; capabilities narrowing; XSS escaping. Tests §11.13,15.
  *Independent.*
- **Phase 7 — TERM-1/2/3.** `Arc<TerminalSession>`, reaper threads, `terminate_tree`, exit handling. Tests §11.16-18.
  *Independent.*
- **Phase 8 — hardening.** Batch locking rule (§6.4) across batch commands; canonicalization audit; read-tolerance notes; final grep audit of routing table.

**Cross-dependency graph:** Phase 2 → Phase 1; Phase 4 → Phase 1,3; Phase 3 → Phase 1; Phases 5,6,7 independent; Phase 8 depends on 1–7.

---

## 14. Non-goals (explicit)

- No generic workflow engine, scheduler, DAG, or plugin system.
- No new crates (verified: dialog/sysinfo/tokio/dashmap/keyring/git2/reqwest/tempfile already present; `libc`/`nix` **not** added — terminal tree-kill uses `sysinfo`).
- No change to product direction or unrelated refactors.
- No weakening of existing Git safety (`git_reset` dirty-refusal at `:3173` retained; new guards only add refusals).
- No silent discard of user changes (force paths are ticket-gated and explicit).
- No secret printing in code, tests, logs, or this plan.
