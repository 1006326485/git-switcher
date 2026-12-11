# Revalidation — Operations & Terminal Infrastructure

- **Repo:** `/Users/spire/git-switcher` — branch `main`, HEAD `a1c1ebb5e5e57890f273075fb98ed152aa14271d`, working tree clean.
- **Method:** READ-ONLY source audit (read/grep). No production files modified; no real user terminal sessions spawned/killed. Runtime reproductions below are *plans* (not executed) where the constraint forbids it; source-level proof is given in every case.
- **Crate:** `git-switcher` v1.6.2 (Tauri v2). Dependencies of interest: `portable-pty 0.8.1`, `dashmap 6`, `sysinfo`, `tokio`.
- **Panic model:** `src-tauri/Cargo.toml` defines **no `[profile.*] panic` key** → default `panic = "unwind"`. Therefore a panic inside `spawn_blocking` is caught by Tokio and surfaced as a `JoinError`; it does **not** abort the process. This matters for OPS-1.

## Classification summary

| Finding | Classification | Key file:line | One-line rationale |
|---|---|---|---|
| OPS-1 stuck ops after panic | **CONFIRMED** | `src-tauri/src/commands/git.rs:967-969` (+ 1008/1049/1561) | `.await.map_err(JoinError→AppError)?` returns early *before* `active_ops.remove(&op_id)` and *before* `emit_op_*`, so a panicked blocking task leaks the DashMap entry and leaves the frontend op "running" forever. |
| OPS-2 incorrect cancellation | **PARTIALLY_FIXED** | `src-tauri/src/services/git_service.rs:1299-1305`; `commands/git.rs:1606-1612` | Cancellation genuinely kills+waits the git subprocess and cannot target the wrong op, but is wired only for push/pull/fetch/sync; every other op's cancel is silently ignored; a SIGKILL'd `pull --rebase`/`fetch` leaves partial on-disk state; reader threads + grandchild procs are not handled. |
| TERM-1 child reaping | **CONFIRMED** | `src-tauri/src/commands/terminal.rs:99-104` (kill, no wait); also 282-293, 296-315, 318-327, 337-380 | No `child.wait()` on any lifecycle path; `std::process::Child` Drop does not reap → one zombie per exited/closed/killed shell for the app's lifetime. |
| TERM-2 global mutex held across PTY I/O | **CONFIRMED** | `src-tauri/src/commands/terminal.rs:253-265` (write), `267-280` (resize) | `self.entries()` global `MutexGuard` is alive across blocking `write_all+flush` / `master.resize()`, stalling every other terminal command/window. |
| TERM-3 cleanup on app exit | **PARTIALLY_FIXED** | `src-tauri/src/lib.rs:546-557` (`RunEvent::Exit` → `kill_all`) | Graceful quit now invokes `kill_all`, so shells are killed; but it only SIGKILLs the direct shell (not descendant jobs), does not wait-reap, and abnormal termination (crash/SIGKILL) bypasses `RunEvent::Exit` entirely → leaks. |

---

## Task A — Detailed findings

### OPS-1 — Stuck operations after panic (or worker-thread panic)

**Classification: CONFIRMED**

**Relevant paths / lines**
- `src-tauri/src/commands/op_tracker.rs:1-14` (whole file)
- `src-tauri/src/commands/events.rs:13-54` — `emit_op_start/done/error` broadcast `git-op-start` / `git-op-done` / `git-op-error` with `GitOpEvent { id: u64, op, path, error: Option<String> }`.
- `src-tauri/src/commands/git.rs` — network ops that use `ActiveOps`:
  - push: insert `955`, `.await.map_err(...)?` `967`, `active_ops.remove(&op_id);` `969`
  - pull: insert `997`, map_err `1008`, remove `1010`
  - fetch: insert `1038`, map_err `1049`, remove `1051`
  - sync_project: insert `1533`, map_err `1561`, remove `1563`
- `src-tauri/src/commands/git.rs:60-124` — non-network skeleton (e.g. `switch_branch`): `emit_op_start` at `84`, result computed `93-101`, `.map_err(...)?` at `101`, `match &result { Ok => emit_op_done, Err => emit_op_error }` at `103-119`.

**Verbatim key code**

`op_tracker.rs`:
```rust
static OP_COUNTER: AtomicU64 = AtomicU64::new(1);
pub type ActiveOps = DashMap<u64, Arc<AtomicBool>>;
pub fn next_op_id() -> u64 { OP_COUNTER.fetch_add(1, Ordering::Relaxed) }
```
No `Drop`, no reaper, no cleanup routine — the only mutation of `ActiveOps` is `insert`/`remove` in `commands/git.rs`.

`git_push` (`git.rs:951-970`):
```rust
    let op_id = next_op_id();
    let cancel_flag = Arc::new(AtomicBool::new(true));
    active_ops.insert(op_id, cancel_flag.clone());
    emit_op_start(&app, op_id, "push", &path);
    ...
    let result = tokio::task::spawn_blocking(move || -> Result<String, AppError> {
        let _canonical = validate_repo_path(&path_clone)?;
        GitService::push(&path_clone, branch.as_deref(), force, Some(cancel_flag))
    })
    .await
    .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?;   // <-- line 967

    active_ops.remove(&op_id);                                        // <-- line 969 (SKIPPED on JoinError)
    match &result { Ok(_) => emit_op_done(...), Err(e) => emit_op_error(...) }
```

`switch_branch` (`git.rs:93-119`) has the identical early-`?`:
```rust
    let result = tokio::task::spawn_blocking(move || -> Result<ProjectDetail, AppError> { ... })
        .await
        .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?;   // line 101: early return on JoinError
    match &result { Ok(_) => emit_op_done(...), Err(e) => emit_op_error(...) }  // never reached on panic
```

**Call chain**
`#[tauri::command] git_push/git_pull/git_fetch/sync_project` (or any op command) → `tokio::task::spawn_blocking(closure)` where the closure does real git2/CLI work → a panic inside the closure unwinds → Tokio converts to `JoinError` → `.await` yields `Err(JoinError)` → `.map_err(...)?` returns `Err(AppError::Other("Task failed: …"))` from the command **before** lines 969/1010/1051/1563 (`active_ops.remove`) and **before** the `match` that emits `git-op-done`/`git-op-error`.

**Evidence**
- The `?` on the join result is placed *ahead of* cleanup and event emission in every one of the ~90 `spawn_blocking` command handlers (grep of `AppError::Other("Task failed…")` shows the pattern at git.rs lines 70, 101, 134, …, 955/967/969, 997/1008/1010, 1038/1049/1051, 1533/1561/1563, etc.).
- `ActiveOps` is only ever inserted and removed in `commands/git.rs`; nothing sweeps stale entries (`op_tracker.rs` has no timer/Drop; `lib.rs` idle-reaper only reclaims *terminals*, `terminal::reap_idle_if_enabled`, not ops).
- No global panic safety net: `std::panic::set_hook` is **never called** anywhere in `src-tauri/src`. `catch_unwind` exists only in `src-tauri/src/commands/mod.rs:84-110` (per-thread `get_project_detail` in `fetch_project_details_batch`) and in `git_service.rs` unit tests (`:2174`, `:2312`) — never around the op commands.
- Frontend impact (two independent symptoms): `src/hooks/useGitOpTracker.ts:19-31` builds `activeOps` from `git-op-start` and only removes on `git-op-done`/`git-op-error`; on panic no terminal event arrives ⇒ the op (spinner + Cancel button) sticks forever. `src/hooks/useAutoRefresh.ts:16-31` increments `busyOpsRef` on start and decrements on done/error; a missing terminal event leaves it non-zero ⇒ auto-refresh (`:39` focus, `:67` timer) is disabled until app restart.
- Non-network ops (switch_branch/commit/stash/merge/reset/…) do not touch `ActiveOps`, so panic for them does not leak the DashMap; but they still emit `git-op-start` and skip `git-op-done/error` via the same `?`, so the UI spinner/auto-refresh still stick. OPS-1 as a "stuck operation" is therefore confirmed for both classes; the *DashMap leak* specifically applies to push/pull/fetch/sync.

**Minimal safe reproduction plan (source-level; runtime described)**
- Source-level proof is decisive: the `?` at git.rs:967/1008/1049/1561 returns before `active_ops.remove` and before `emit_op_*`; with `panic="unwind"` a closure panic becomes `JoinError` there.
- Runtime plan (temp dir, no user terminals): create `/tmp/ops1-XXXX` git repo; temporarily make the blocking closure panic (e.g. a test-only feature that calls `panic!()` after `emit_op_start`, or trigger a known `unwrap` on a malformed repo). Invoke `git_push`; observe (a) `ActiveOps` still contains `op_id` (`task_manager_snapshot`/debug endpoint) and (b) the renderer received `git-op-start` but never `git-op-done`/`git-op-error`. Since we may not modify production code, this is documented as a plan.
- Do **not** require cargo test; the source ordering proves it.

**Smallest correct fix**
1. Convert the join handling into an explicit `match` so *all* paths clean up and emit, e.g.:
```rust
let join = tokio::task::spawn_blocking(move || -> Result<String, AppError> { ... }).await;
active_ops.remove(&op_id);                       // always
let result = match join {
    Ok(Ok(v))  => { emit_op_done(&app_clone, op_id, "push", &path); Ok(v) }
    Ok(Err(e)) => { emit_op_error(&app_clone, op_id, "push", &path, &e.to_string()); Err(e) }
    Err(join_err) => {
        let msg = format!("Task failed: {}", join_err);
        emit_op_error(&app_clone, op_id, "push", &path, &msg);
        Err(AppError::Other(msg))
    }
};
result
```
2. Stronger, DRY: an RAII `OpGuard { active_ops, app, op_id, op, path, finished: bool }` whose `Drop` removes the DashMap entry and emits `git-op-error` if `!finished`. Use it in every command so panic/unwind paths are covered uniformly, including non-network ops (guard with `ActiveOps` optional).
3. Optionally wrap the closure body in `std::panic::catch_unwind(AssertUnwindSafe(..))` so the panic detail becomes a normal `AppError` (better message than `JoinError`).

**Related paths / regressions**
- Every command in `src-tauri/src/commands/git.rs` sharing the inline skeleton (all ~90 `.map_err("Task failed")?` sites) — fix must be systematic, not just push.
- `src/hooks/useGitOpTracker.ts`, `src/hooks/useAutoRefresh.ts` (behavior improves once events always fire).
- Regression risk: emitting `op_error` twice if both `Ok(Err)` and a guard fire — the guard's `finished` flag must be set on every terminal path. Ensure `active_ops.remove` is idempotent (DashMap remove is).

**Regression test idea**
- Unit test (no prod change needed if added under a test-only module): call a small helper that mirrors the command skeleton with a `spawn_blocking` closure that panics; assert `ActiveOps` is empty afterwards and exactly one `git-op-error` was emitted (capture via a test `AppHandle` mock or by extracting the emit into a trait).
- Or a `trybuild`/direct test on the `OpGuard` Drop semantics.

**Dependencies:** none blocking; Tokio `JoinError` API (`join_err.is_panic()` / `into_panic()` available).

---

### OPS-2 — Incorrect cancellation behavior

**Classification: PARTIALLY_FIXED**

**Relevant paths / lines**
- `src-tauri/src/services/git_service.rs:1260-1363` — `run_with_timeout(path, op, cmd, timeout_secs, cancel_flag: Option<Arc<AtomicBool>>)`.
- `src-tauri/src/services/git_service.rs:1006-1038` — `push`/`pull`/`fetch` pass `Some(cancel_flag)` and `120` s.
- `src-tauri/src/services/git_service.rs:1368-1377` — `run_cli(path, args, timeout_secs, op)` calls `run_with_timeout(..., None, op)` ⇒ **not cancellable**.
- `src-tauri/src/services/git_service.rs:2980-2987` — `run_git_command` → `run_cli(..., 120, &op)` ⇒ not cancellable.
- `src-tauri/src/commands/git.rs:1606-1612` — `cancel_git_op`.
- `src-tauri/src/commands/git.rs:951-955/997/1038/1533` — flag creation/insertion (only these four ops).

**Verbatim key code**

`run_with_timeout` poll loop (`git_service.rs:1297-1331`):
```rust
        let status = loop {
            if let Some(ref flag) = cancel_flag {
                if !flag.load(Ordering::SeqCst) {
                    let _ = child.kill();          // SIGKILL, direct git process only
                    let _ = child.wait();          // reaps direct child
                    return Err(AppError::Other("Operation cancelled".to_string()));
                }
            }
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {
                    if start.elapsed() > timeout {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err(AppError::git_with_context(op, path, format!("timed out after {}s", timeout_secs)));
                    }
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                Err(e) => { let _ = child.kill(); let _ = child.wait(); return Err(...); }
            }
        };
```

`cancel_git_op` (`git.rs:1606-1612`):
```rust
#[tauri::command]
pub async fn cancel_git_op(id: u64, active_ops: State<'_, ActiveOps>) -> Result<(), AppError> {
    if let Some(flag) = active_ops.get(&id) {
        flag.store(false, std::sync::atomic::Ordering::SeqCst);
    }
    Ok(())
}
```
Flag semantics: created as `Arc::new(AtomicBool::new(true))` (**true = "not cancelled"**); `run_with_timeout` cancels when it loads `false`.

**Sub-findings (what works, what does not)**
1. **Actually stops work — YES for network ops.** push/pull/fetch/sync pass `Some(cancel_flag)`; the poll loop detects `false` within ≤100 ms, does `child.kill(); child.wait();` and returns `Err("Operation cancelled")`. Command then still runs `active_ops.remove(&op_id)` (the cancel path yields `Ok(Err(..))`, so the `?` does not fire) and emits `git-op-error`. So cancellation is real and cleans up the op.
2. **Cancel the wrong op — NO.** `ActiveOps` is keyed by a monotonically increasing `next_op_id()` (`op_tracker.rs`); `cancel_git_op` only touches the flag for that exact id, and a stale id simply misses (`get` → `None`, no-op). No cross-op cancellation.
3. **Cancelled op still mutates state — YES, partially.** `pull --rebase` or `fetch` killed by SIGKILL can leave an in-progress rebase, stale `.git/*.lock`/tmp pack files, or a half-written object store; no rollback/`git rebase --abort` happens. Because `kill()` only signals the direct `git` PID (no process-group kill), a `git` over SSH leaves its `ssh` grandchild alive briefly, which can keep touching the remote/tmp files.
4. **Cancel ignored — YES for most ops.** `run_cli`/`run_git_command` pass `None`, so reset/clean/checkout/merge/rebase/bisect/tag/stash-apply, etc. are **not cancellable**. Yet every one emits `git-op-start`, so the UI shows a Cancel button for them; clicking it calls `cancel_git_op(id)` which finds no `ActiveOps` entry and silently no-ops. Also, even for network ops the flag is polled only every 100 ms (up to 100 ms latency).
5. **Reader threads on the cancel/timeout path are not joined** (join is only at `git_service.rs:1333-1338` after normal completion). The threads are detached and will finish once the killed child's pipes close, but if a grandchild still holds the write end they can linger.

**Minimal safe reproduction plan**
- Source-level: push/pull/fetch pass `Some`, all other `run_cli` callers pass `None` — grep-verifiable.
- Runtime (temp dir, no real user terminal): `git fetch` from a temp repo against a deliberately slow/blackholed remote (`GIT_SSH_COMMAND` already forces `ConnectTimeout=15`; point remote to `ssh://10.255.255.1/...`), then call `cancel_git_op(id)`; observe the child is killed within ~100 ms and `git-op-error: Operation cancelled` fires. Then repeat on e.g. `git_reset` and observe Cancel is a silent no-op.

**Smallest correct fix**
- Thread `cancel_flag: Option<Arc<AtomicBool>>` through `run_cli`/`run_git_command` and all op commands (or at minimum the long ones: rebase/merge/bisect/clean), so cancellation is universal.
- Kill the whole process tree on cancel: on Unix spawn the child in its own process group (`pre_exec(|| { libc::setpgid(0,0); Ok(()) })`) and on cancel `libc::kill(-pgid, SIGKILL)`, then `wait()`; this also lets you join the reader threads (close pipes).
- On cancel, if a rebase/merge/`pull --rebase` was interrupted, either abort the in-progress operation or surface a clear "state may be inconsistent" message (do not silently leave a half-rebase).
- Only render a Cancel control for ops that actually carry a cancel flag (frontend `useGitOpTracker` could filter by `op`) to stop advertising a no-op.

**Related paths / regressions:** `useGitOpTracker.ts:42-49` (`cancelOp`), `src/lib/tauri.ts:265`. Regression risk: process-group kill could terminate git's legitimate children unexpectedly if signalled after the git process already exited (guard with `wait`/re-check); ensure `setpgid` doesn't break `GIT_SSH_COMMAND`.

**Regression test idea:** unit-test `run_with_timeout` with a `sleep`-like `std::process::Command` and a flag toggled false; assert elapsed < ~300 ms and `Err("Operation cancelled")`, and that the child is reaped (`try_wait` → `Some`).

**Dependencies:** `libc` (already transitively present via `std`/nix on Unix) for `setpgid`/`kill`.

---

### TERM-1 — Terminal child process reaping

**Classification: CONFIRMED**

**Relevant paths / lines**
- `src-tauri/src/commands/terminal.rs:54-63` — `pub struct TerminalSession { master: Mutex<Box<dyn MasterPty+Send>>, writer: Mutex<Box<dyn Write+Send>>, child: Mutex<Box<dyn Child+Send+Sync>>, pid: Option<u32> }`.
- `src-tauri/src/commands/terminal.rs:99-104` — `fn kill(&self)`.
- `src-tauri/src/commands/terminal.rs:282-293` — `pub fn kill_all(&self)`.
- `src-tauri/src/commands/terminal.rs:296-315` — `pub fn close(&self, id)`.
- `src-tauri/src/commands/terminal.rs:318-327` — `pub fn mark_exited(&self, id)`.
- `src-tauri/src/commands/terminal.rs:337-380` — `pub fn reap_idle(&self, timeout)`.
- `src-tauri/src/commands/terminal.rs:727-761` — `spawn_reader_thread`.
- `portable-pty-0.8.1/src/unix.rs` `SlavePty::spawn_command` → `Box::new(self.fd.spawn_command(builder)?)` where `spawn_command` returns `std::process::Child`; `portable-pty/src/lib.rs` `impl Child for std::process::Child { fn wait(...) { std::process::Child::wait(self) } ... }`.

**Verbatim key code**

`kill()` (`terminal.rs:99-104`):
```rust
    fn kill(&self) {
        let mut child = match self.child.lock() { Ok(g) => g, Err(p) => p.into_inner() };
        if let Err(e) = child.kill() {
            log::warn!("failed to kill pty child: {}", e);
        }
        // NOTE: no child.wait() — the Child is merely dropped when the session is dropped.
    }
```

`kill_all()` (`terminal.rs:282-293`):
```rust
    pub fn kill_all(&self) {
        let mut entries = self.entries();
        for entry in entries.iter() {
            if let Some(session) = &entry.session { session.kill(); }
        }
        entries.clear();              // drops each TerminalSession / Box<dyn Child> without wait()
        *self.active_guard() = None;
    }
```

`mark_exited()` (`terminal.rs:318-327`) sets `entry.session = None` (drops the `Child` without `wait()`), and `reap_idle()` (`:337-380`) calls `session.kill()` for idle non-active sessions — also no `wait()`. `spawn_reader_thread` hits EOF and calls `mark_exited(id)`.

**Call chain**
spawn (`terminal.rs:67-97`) → `slave.spawn_command(...)` returns `Box<dyn Child>` wrapping `std::process::Child` → stored in `TerminalSession.child`. On user close → `close()` → `session.kill()` + entry removal; on idle → `reap_idle()` → `session.kill()`; on shell self-exit → reader thread EOF → `mark_exited()` → `entry.session = None`; on app exit → `lib.rs:548 kill_all()`. **None of these calls `child.wait()`.** `std::process::Child`'s `Drop` does not reap, so each terminated shell remains a zombie child of the app until the app process itself exits (at which point the OS reparents/reaps).

**Evidence / scope**
- grep for `.wait(`/`try_wait` in `src-tauri/src`: `child.wait()` appears **only** in `terminal.rs:1222` (a unit test) and `git_service.rs:1302/1312/1323` (the `run_with_timeout` cancel/timeout paths). Every `terminal.rs` `kill()` call site (`:101`, `:287`, `:305`, `:366`) has no paired `wait()`.
- `portable-pty`'s `Child` is a thin wrapper over `std::process::Child`; `impl Child for std::process::Child` just forwards `wait`, and `std::process::Child`'s `Drop` does **not** call `wait`, so dropping a zombie-producing child leaks a zombie.
- Note the existing test name `kill_all_reaps_every_session` (`terminal.rs:984`) is aspirational — it asserts the entry vector is cleared/selection reset, **not** that the OS child was reaped.

**Minimal safe reproduction plan (source-level; runtime described)**
- Source-level: no `wait()` anywhere on the terminal lifecycle ⇒ zombies by construction.
- Runtime plan (do NOT run against a real user session in this task; described): open one terminal, type `exit`; then in a shell `ps -o pid,ppid,stat,comm -p <lib_pid>` or `ps -axo stat,ppid,comm | grep defunct` shows a `<defunct>` (Z) child owned by the app. Repeat with window-close and `kill_all` (quit) — same defunct entries. (Running this would spawn/kill a terminal session, so it is intentionally not executed here.)

**Smallest correct fix**
- In `kill()`: `let _ = child.kill(); let _ = child.wait();` — always reap after signalling.
- In `mark_exited()`: before setting `entry.session = None`, if a session exists call `let _ = session.child.lock().map(|mut c| c.wait());` (or move the `Child` into a detached `std::thread::spawn(move || { let _ = child.wait(); })` reaper so the global mutex is not held while blocking).
- In `kill_all()`/`close()`: reap (preferably off-thread) after kill, and do it *outside* the `entries` lock to avoid blocking other commands.
- Better: give each session a dedicated waiter thread at spawn time that owns the `Child` and calls `wait()` when it exits; store neither a long-lived `Child` under the global lock nor drop it unwaited.

**Related paths / regressions:** `reap_idle` (`:337-380`) and `has_living_descendants` (`:460-474`, sysinfo `parent() == Some(pid)`) rely on the pid; if you move the `Child` into a waiter, keep `pid: u32` for descendant checks. Regression risk: calling `wait()` synchronously while holding `entries()`'s mutex could stall (see TERM-2); run the wait off the lock.

**Regression test idea:** implement a fake `portable_pty::Child` that records `wait()` calls; assert `kill()`, `close()`, `mark_exited()`, `kill_all()`, `reap_idle()` each cause the fake child's `wait()` to be invoked exactly once. (Alternatively an OS-level test spawning `/bin/sh -c true`, closing, and asserting `kill(pid, 0)` fails with ESRCH after reap.)

**Dependencies:** none; `portable_pty::Child::wait()` is already available.

---

### TERM-2 — Global terminal mutex held during blocking PTY writes

**Classification: CONFIRMED**

**Relevant paths / lines**
- `src-tauri/src/commands/terminal.rs:132-139` — `TerminalManager { entries: Mutex<Vec<TerminalEntry>>, active: Mutex<Option<String>> }`.
- `src-tauri/src/commands/terminal.rs:142-144` — `fn entries(&self) -> MutexGuard<'_, Vec<TerminalEntry>> { self.entries.lock()... }`.
- `src-tauri/src/commands/terminal.rs:253-265` — `pub fn write(&self, id, data)`.
- `src-tauri/src/commands/terminal.rs:267-280` — `pub fn resize(&self, id, cols, rows)`.
- `src-tauri/src/commands/terminal.rs:402-407` — `fn get<'a>(entries: &'a [TerminalEntry], id) -> Result<&'a TerminalEntry, AppError>`.
- `src-tauri/src/commands/terminal.rs:409-414` — `fn live(entry: &TerminalEntry) -> Result<&TerminalSession, AppError>`.

**Verbatim key code**

`write()` (`terminal.rs:253-265`):
```rust
    pub fn write(&self, id: &str, data: &str) -> Result<(), AppError> {
        let entries = self.entries();                         // global MutexGuard<Vec<TerminalEntry>> — held to end of fn
        let entry = Self::get(&entries, id)?;                 // borrows from entries
        let session = Self::live(entry)?;                     // &TerminalSession borrowed from entries
        let mut writer = session.writer.lock()...;            // per-session writer Mutex
        writer.write_all(data.as_bytes()).map_err(...)?;      // BLOCKING write
        writer.flush().map_err(...)?;                         // BLOCKING flush
        Ok(())
    }
```

`resize()` (`terminal.rs:267-280`) is structurally identical: `let entries = self.entries();` then `session.master.lock()` → `master.resize(...)` while the `entries` guard is still alive.

**Evidence**
- `get`/`live` return references *borrowed from the `entries` slice*, so the `entries` `MutexGuard` must stay alive for the whole function body. The per-session `writer` lock plus blocking `write_all`/`flush` therefore execute **while the single global `entries` mutex is held**.
- `TerminalManager` is a process-wide singleton (`.manage(commands::TerminalManager::default())`, `lib.rs:62`), shared by **all** terminal windows. `entries()` is also taken by `list`, `spawn`, `close`, `kill_all`, `reap_idle`, `mark_exited`, and both `write`/`resize`. So a single slow/stalled PTY write (full PTY buffer because the child isn't reading, a suspended foreground job, or a hung process) blocks the entire terminal subsystem: no new tabs, no closing, no idle-reap, no writes to any other tab/window.

**Minimal safe reproduction plan**
- Source-level: guard lifetime is the function body; `get`/`live` borrow from it.
- Runtime plan (temp terminal, no user data): open terminal A, `SIGSTOP` its reader (e.g. run a program that never reads stdin / `kill -STOP` the shell's foreground process), then paste a large block (> PTY buffer, ~64 KB) into A. Attempt to type in terminal B or open a new tab → blocked until A's buffer drains. (Intentionally not executed; requires spawning terminals.)

**Smallest correct fix**
- Store the per-session writer/master behind `Arc` so the global `entries` lock can be released before I/O, e.g. change `TerminalSession.writer: Mutex<Box<dyn Write+Send>>` → `Arc<Mutex<Box<dyn Write+Send>>>` (same for `master`), and restructure:
```rust
    let (writer_arc, meta) = {
        let entries = self.entries();
        let entry = Self::get(&entries, id)?;
        let s = Self::live(entry)?;
        (s.writer.clone(), entry.meta.clone())   // clone Arc; `entries` guard drops here
    };
    let mut writer = writer_arc.lock()...;       // lock outside the global mutex
    writer.write_all(data.as_bytes())?; writer.flush()?;
```
- Alternative: replace `Mutex<Vec<TerminalEntry>>` with `DashMap<String, Arc<TerminalSession>>` so lookup returns a cloned `Arc` and needs no long-lived guard.

**Related paths / regressions:** `resize` needs the same treatment; `list`/`broadcast_sessions` should also avoid holding the guard while serializing large payloads. Regression risk: ensure ordering of writes per session is still serialized by the per-session `writer` mutex; avoid holding `Arc` clones that outlive session removal (use `Arc` + accounting or accept transient handles).

**Regression test idea:** a `SlowWriter` mock that blocks in `write_all`; start `write()` on thread 1 and assert `manager.list()` or a `write()` to a *different* session completes on thread 2 within a short timeout. (Today it deadlocks/timeouts.)

**Dependencies:** none beyond restructuring; `Arc` is std.

---

### TERM-3 — Terminal cleanup on application exit

**Classification: PARTIALLY_FIXED**

**Relevant paths / lines**
- `src-tauri/src/lib.rs:546-557` — `.run(...)` closure with `RunEvent::Exit`.
- `src-tauri/src/commands/terminal.rs:282-293` — `kill_all`.
- `src-tauri/src/lib.rs:127-149` — main-window `CloseRequested` → `api.prevent_close()` + hide to tray (does **not** quit).
- `src-tauri/src/lib.rs:152-163` — terminal-window `CloseRequested` → prevent_close + dismiss.
- `src-tauri/src/main.rs:1-8` — `fn main(){ if let Err(e)=git_switcher_lib::run(){ eprintln!...; std::process::exit(1) } }`.
- `src-tauri/src/commands/tray.rs:235` — `TrayAction::Quit => app.exit(0)`.
- `src-tauri/src/macos_menu.rs:14-23` — app menu uses `.quit()` (native `terminate:` / Cmd+Q).
- `src-tauri/src/lib.rs:289-304` — periodic idle reaper → `terminal::reap_idle_if_enabled` (`terminal.rs:484-509`).

**Verbatim key code**

`lib.rs:546-557`:
```rust
        .run(|app, event| {
            if let RunEvent::Exit = event {
                app.state::<commands::TerminalManager>().kill_all();
            }
            #[cfg(target_os = "macos")]
            if let RunEvent::Reopen { .. } = event { dock::show_main(app); }
        })
```
(There is **no** `ExitRequested` / `prevent_exit` handler.)

**Behaviour**
- **Graceful quit path — cleanup present.** Cmd+Q (native `.quit()` → `terminate:`), tray **Quit** (`app.exit(0)`), and any `app.exit()` all drive the Tauri event loop to `RunEvent::Exit`, which calls `kill_all()` → every session's `kill()` (SIGKILL to the shell). Since the process is exiting, the Killed shells are reaped by the OS (init) — so on a *normal* quit the shells themselves are **not** leaked. This is an improvement over a build with no exit handler; hence PARTIALLY (not fully) fixed.
- **Gaps that remain:**
  1. **Descendant jobs are not killed.** `kill_all` → `session.kill()` only `child.kill()`s the direct shell PID. A running foreground job usually receives SIGHUP when the PTY master closes on drop, but a *backgrounded/detached* child (e.g. `pnpm dev &`, `nohup …`, a server that ignores SIGHUP) survives reparented to init. So "leaks shells" is true for process **trees**, not the shell itself.
  2. **No reaping (`wait`) in `kill_all`** — acceptable at process exit (OS reaps), but combined with TERM-1 it means there is never a deliberate reap; if exit is slightly delayed, zombies exist momentarily.
  3. **Abnormal termination bypasses everything.** `SIGKILL` (`kill -9`), Force Quit, a crash, `panic=abort`-style crash, or power loss do not deliver `RunEvent::Exit`; there is no signal handler / `atexit` / `RunEvent::ExitRequested` safety net, so all shells + descendants leak. `main.rs` only calls `std::process::exit(1)` on a fatal `run()` error (which also skips `kill_all`).
  4. Windows hidden-to-tray: `CloseRequested` intentionally hides rather than quits (`lib.rs:127-149`); shells keep running while hidden (by design), and only die on actual quit.

**Minimal safe reproduction plan**
- Source-level: `kill_all` → `session.kill()` → `child.kill()` only; no process-group/descendant kill; `RunEvent::Exit` is the only cleanup trigger.
- Runtime plan (temp, no user data): open a terminal, run `sleep 300 &` (background), then quit the app gracefully → `pgrep -a sleep` still lists the orphan (descendant leak). Then repeat but `kill -9` the app → the shell and any foreground job also survive. (Not executed; would spawn terminals.)

**Smallest correct fix**
- In `kill_all`, gather session pids (and descendants via `sysinfo`) while holding the lock, then kill the **process group / descendants** (`libc::kill(-pgid, SIGKILL)` or iterate `sysinfo` children) and `wait()` each direct child — doing the blocking work outside the `entries` lock.
- Add a `RunEvent::ExitRequested` handler that also calls `kill_all` (covers some quit flows that don't reach `Exit` in order), and/or install `signal_hook`/`ctrlc` handlers for `SIGTERM`/`SIGINT` that run cleanup.
- For hard crashes, rely on the OS/PTY: closing the master fd sends SIGHUP (covers most foreground jobs); to cover detached jobs, start the shell in its own process group and track it (same mechanism as OPS-2).

**Related paths / regressions:** `terminal.rs:282-293` (`kill_all`), `:99-104` (`kill`), `:460-474` (`has_living_descendants`), `lib.rs:546-557`. Regression risk: killing a process group could hit unrelated processes if pgid is wrong — verify pgid equals the shell pid (`setpgid` at spawn). Ensure cleanup is fast (non-blocking) so quitting isn't delayed.

**Regression test idea:** spawn a terminal running `sh -c 'sleep 60 & wait'`, call `kill_all()`, assert neither the shell nor the `sleep` PID is alive (`kill(pid,0)` → ESRCH or `sysinfo` absent) after a short grace period.

**Dependencies:** `libc`/`sysinfo` (sysinfo already used), optionally `signal-hook` for SIGTERM/SIGINT.

---

## Task B — Inventory of existing operation-management infrastructure

1. **Operation identity & cancellation**
   - `src-tauri/src/commands/op_tracker.rs:1-14`: `static OP_COUNTER: AtomicU64 = AtomicU64::new(1);` `pub type ActiveOps = DashMap<u64, Arc<AtomicBool>>;` `pub fn next_op_id() -> u64 { OP_COUNTER.fetch_add(1, Relaxed) }`. Global singleton managed at `lib.rs:59`. **No reaper, no `Drop`, no max-age sweep** — entries only removed by the owning command.
   - Attached only by the four network ops: `git_push` (`git.rs:951-955`, insert 955), `git_pull` (insert 997), `git_fetch` (insert 1038), `sync_project` (insert 1533), each creating `Arc::new(AtomicBool::new(true))` (true = running/not-cancelled) and inserting into `ActiveOps`. All other commands emit `git-op-start` but register **no** cancel flag.
   - Canceller: `cancel_git_op(id, active_ops)` (`git.rs:1606-1612`) → `active_ops.get(&id).store(false, SeqCst)`.
2. **Confirmation enforcement**
   - `src-tauri/src/commands/operation_policy.rs`: `enum OperationRisk { Destructive, HistoryRewrite, BatchDestructive }`; `struct OperationPolicy { operation, risk, title, description, confirm_label, requires_confirmation, allow_skip_confirmation }`; `struct OperationTarget { path, label }`; `struct OperationPreview { policy, targets }`. `fn policy(operation)` maps ~13 op names → risk + localized strings; `#[tauri::command] get_operation_preview(operation: String, targets: Vec<OperationTarget>) -> Result<OperationPreview, AppError>` errors on empty targets and always returns `requires_confirmation = true`, `allow_skip_confirmation = false`. Registered `lib.rs:500`.
   - Frontend: wrapper `src/lib/tauri.ts:969` (`getOperationPreview`); consumed by `src/components/OperationConfirmDialog.tsx:49` (called in a `useEffect`, renders `ConfirmDialog` with `policy.title/description/risk/targets`); mocked in many `*.test.tsx` (BranchManager, CommitLog, TagManager, WorktreeManager, StashManager, GitLogViewer, BranchHealthPanel, GitOpsPanel).
3. **Per-repository locking**
   - **NONE.** The only path-keyed lock in the backend is the credential cache `fn credential_cache() -> &'static RwLock<HashMap<String, GitCredential>>` (`src-tauri/src/services/git_service.rs:1160-1161`) — that guards credentials, not repository operations. No `Mutex`/`RwLock`/`HashMap` keyed by repo path guards git work; two operations on the same repo can execute concurrently (only Git's own `index.lock` may cause the second to error). This is the gap an Operation Manager would fill.
4. **Timeouts**
   - `src-tauri/src/services/git_service.rs:1260-1363` `run_with_timeout(path, op, cmd, timeout_secs, cancel_flag)` — 100 ms poll loop; on cancel/timeout/`try_wait` error it `kill()`+`wait()`s the direct child and returns a contextual `AppError`; on success joins stdout/stderr reader threads (`:1333-1338`).
   - CLI entry points: `run_cli(path, args, timeout_secs, op)` (`:1368-1377`) passes `cancel_flag = None`; `run_git_command` (`:2980-2987`) calls `run_cli(..., 120, &op)` (120 s). Network push/pull/fetch pass `120` s **and** `Some(cancel_flag)` (`:1025`, `:1031`, `:1037`). libgit2-backed ops have no wall-clock timeout (they run inside `spawn_blocking`).
5. **Progress reporting**
   - Per-op: only start/terminal events `git-op-start` / `git-op-done` / `git-op-error` (`events.rs:13-54`, broadcast `GitOpEvent{id,op,path,error}`). No percentage/intermediate ticks for a single op.
   - Batch: `batch-start` (label,total), `batch-result` (per-repo as each settles, via `GitService::run_batch_streaming`), `batch-done` (`git.rs:1251-1327`, `run_batch_filtered` `:1422-1467`).
   - Background: `background-refresh-done` with `RefreshCounts{behind_count,ahead_count,dirty_count}` (`services/background.rs`).
6. **Background / foreground coordination**
   - `src-tauri/src/services/background.rs` (174 L): `BackgroundService { inner: Arc<Mutex<BackgroundInner>>, pause: Arc<AtomicBool>, interval_tx: watch::Sender<u64> }`; `start()` spawns a Tokio interval loop; each tick `spawn_blocking(do_refresh(db))` then emits `background-refresh-done`. `do_refresh` fetches each project silently (`GitService::fetch(path, None)` — non-cancellable) and builds `get_project_summary`.
   - `src-tauri/src/commands/background.rs` (32 L): `pause_background_refresh`, `resume_background_refresh`, `set_background_interval` (min 60 s inside service), `get_background_status`. Foreground ops and background refresh share **no** per-repo lock (see item 3) — background `git fetch` can race a user `git pull` on the same repo.
7. **Multi-window state sync**
   - Backend broadcast events (`app.emit`, all windows): `settings-changed` (`commands/settings.rs:132`, `:157`), `projects-changed` with `ProjectsChanged { paths }` (`services/watcher.rs:255`), `git-op-start/done/error` (`events.rs`), `batch-start/result/done` (`commands/git.rs`), `background-refresh-done`, `request-refresh-all`, `terminal-sessions`, `terminal-active`, `terminal-focus-session`, `toggle-builtin-terminal`, `terminal-data`, `ai-review-chunk`, `drag-drop-*`.
   - Frontend listeners: `src/App.tsx:177` (background-refresh-done), `:197`/`:898` (settings-changed); `src/hooks/useAutoRefresh.ts:17-23` (git-op-*); `src/hooks/useGitOpTracker.ts:19-31` (git-op-*); `src/hooks/useBatchOps.ts:53-67` (batch-*); `src/hooks/useTerminal.ts:161-194` (terminal-*); `src/lib/tauri.ts:962` (projects-changed). No central store — each window re-reads its own state on the event.
8. **Panic handling**
   - **No `std::panic::set_hook`** anywhere in `src-tauri/src`. `catch_unwind` only in `src-tauri/src/commands/mod.rs:84-110` (parallel `get_project_detail` in `fetch_project_details_batch`, with `ProjectDetail::fallback` on panic) and in `git_service.rs` tests (`:2174`, `:2312`). Panics inside `spawn_blocking` op closures surface as unhandled `JoinError` → the OPS-1 stuck-op path.
9. **Terminal manager locking (tie to TERM-1/2)**
   - `TerminalManager { entries: Mutex<Vec<TerminalEntry>>, active: Mutex<Option<String>> }` (`terminal.rs:132-139`); `entries()` at `:142-144` is the single global lock guarding the whole `Vec`. Held across blocking PTY I/O in `write` (`:253-265`) and `resize` (`:267-280`) — TERM-2. `kill_all` (`:282-293`), `close` (`:296-315`), `reap_idle` (`:337-380`) all take `entries()`; reader threads at `:727-761`; idle reaper driven from `lib.rs:291-304` → `terminal::reap_idle_if_enabled` (`:484-509`). No `wait()` on any lifecycle path — TERM-1.

---

## Cross-cutting design notes for the future Operation Manager
- **Single choke point absent:** ops are ~90 ad-hoc `spawn_blocking` command bodies in `commands/git.rs`; identity (`op_id`) and events are hand-wired per command and **not** panic- or error-safe (OPS-1). A manager that owns a `spawn` wrapper (RAII guard + `catch_unwind` + guaranteed `emit_*`) would fix OPS-1 once for all ops.
- **No per-repo serialization (item 3):** the manager should introduce a `DashMap<RepoPath, OpGate>` (or a `tokio`/std mutex keyed by canonical repo path) so background `fetch` and foreground `pull` can't race — currently they share only Git's own `index.lock`.
- **Cancellation is opt-in per call:** unify by threading an `OpHandle { id, cancel: Arc<AtomicBool> }` into `run_with_timeout`, and register it for *every* op so Cancel works everywhere (OPS-2).
- **Terminal subsystem is orthogonal** but shares the "kill only direct child, never reap, hold a global lock across I/O" anti-patterns — fix TERM-1/TERM-2/TERM-3 independently (they are not part of git op tracking but are in the same `TaskManager`/`task_manager_snapshot` surface, `lib.rs:543`).
