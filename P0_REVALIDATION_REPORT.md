# P0 Revalidation Report — Git Switcher

**Repository:** `/Users/spire/git-switcher`
**Branch:** `main` · **HEAD:** `a1c1ebb` — "feat: live git refresh, task manager, and a macOS-native workspace UI"
**Working tree at start:** clean (`git status` empty), up to date with `origin/main`
**Mode:** read-only against production code; runtime experiments confined to throwaway repos under `/tmp`
**Date:** 2026-12-05

---

## 0. Executive summary

This is a second-pass validation of 17 P0 findings against the **current** working tree. Every finding was re-derived from the code as it exists at `a1c1ebb` — none of the prior report's conclusions were assumed.

| Id | Finding | Verdict |
|----|---------|---------|
| GIT-1 | Destructive-operation confirmation | **CONFIRMED** (UI-only; no backend enforcement) |
| GIT-2 | Merge conflict handling | **CONFIRMED** |
| GIT-3 | Force-discard checkout paths | **CONFIRMED** (`checkout_commit` force-discards) |
| GIT-4 | Unmerged branch deletion | **CONFIRMED** |
| GIT-5 | Incorrect `drop_commit` behavior | **CONFIRMED** |
| GIT-6 | Missing in-progress Git operation guards | **CONFIRMED** |
| SEC-1 | Plaintext Git credentials | **CONFIRMED** |
| SEC-2 | Plaintext LLM API key | **CONFIRMED** |
| SEC-3 | Secrets in settings export | **CONFIRMED** |
| SEC-4 | SSRF via LLM endpoint | **CONFIRMED** |
| SEC-5 | Filesystem scope / shell execute | **PARTIALLY_FIXED** (fs scope broad; shell-execute is a false positive) |
| SEC-6 | Unsafe HTML rendering | **CONFIRMED** (HTML injection; script exec mitigated by CSP) |
| OPS-1 | Stuck operations after panic | **CONFIRMED** |
| OPS-2 | Incorrect cancellation behavior | **PARTIALLY_FIXED** |
| TERM-1 | Terminal child process reaping | **CONFIRMED** |
| TERM-2 | Global terminal mutex held during PTY writes | **CONFIRMED** |
| TERM-3 | Terminal cleanup on application exit | **PARTIALLY_FIXED** |

**Tally:** 14 CONFIRMED · 3 PARTIALLY_FIXED · 0 FIXED · 0 NOT_REPRODUCIBLE · 0 INCONCLUSIVE.

**Least-changed-but-important correction to the prior picture:** GIT-3's ordinary *branch switch* path is now safe (`checkout_tree(&object, None)`, `services/git_service.rs:397`); the remaining force-discard is `checkout_commit` (`:4249`). SEC-5's "arbitrary shell execution" sub-claim is **not** reproducible — the empty `shell:allow-execute` scope denies every program; only the over-broad fs scope stands. Reporting these accurately matters before any high-risk change.

---

## 1. Baseline establishment

- `git branch --show-current` → `main`; `git rev-parse HEAD` → `a1c1ebb`; `git status --porcelain` → empty (clean).
- No uncommitted, staged, or untracked files were present at analysis time (the only new path introduced by this task is the `.revalidation/` scratch folder and the two deliverable `.md` files).
- Many side branches exist; none alter the `main` tip.
- **Missing input (recorded limitation):** `ASSESSMENT_REPORT.md` and `ASSESSMENT_ACTION_PLAN.md` do **not** exist anywhere — not on any branch, tag, stash, or dangling commit. The finding enumeration supplied in the task is therefore treated as the authoritative finding statement. This report does not paraphrase or extend finding definitions beyond that enumeration.
- Production code was **not** modified. User repositories and credentials were **not** touched.

### Code-size context
Backend `src-tauri/src` ≈ 21,061 lines. Largest files: `services/git_service.rs` (4718), `commands/git.rs` (2468), `db/schema.rs` (1451), `commands/terminal.rs` (1237), `hotkeys.rs` (1166), `services/llm_service.rs` (1055), `models/settings.rs` (854), `commands/projects.rs` (851), `lib.rs` (559). Frontend: 250 `.ts/.tsx` files.

---

## 2. Methodology and reproduction limits

Two evidence classes are used and **kept distinct**:

1. **Runtime reproduction** — performed in freshly created throwaway repositories under `/tmp` (never the user's repos). Each claim marked "Reproduced" was executed and its actual output is quoted.
2. **Source-level proof** — exact file:line plus the verbatim code that encodes the defect. Used where a true runtime repro would require building the full Tauri app or driving the GUI; these are labelled "Source proof" and are **not** presented as runtime observations.

The application is a Tauri desktop binary; most findings are reachable only through the running app. Where that is impractical in this environment, the underlying Git/OS semantics were *still* reproduced with the `git`/`libgit2` behaviour the code calls, and the remaining gap is stated explicitly.

---

## 3. Git safety findings

### GIT-1 — Destructive-operation confirmation · **CONFIRMED** (UI-only enforcement)

**Evidence.**
- `src-tauri/src/commands/operation_policy.rs:84-100`: `get_operation_preview(operation, targets)` returns policy copy only. It mints and validates **no** token; the returned `OperationPreview { policy, targets }` is purely informational.
- Every destructive command accepts **no** confirmation parameter. E.g. `commands/git.rs:389 pub async fn delete_branch(path, name)`, `:902 git_reset(path, target, mode, ...)`, `:945 git_push(path, branch, force_with_lease, ...)`, `:1130 git_stash_drop(...)`, `:1694 git_clean_execute(...)`. The backend will perform the destructive action for any caller that supplies the arguments.

**Call chain.** Frontend dialog (`src/components/OperationConfirmDialog.tsx`, calling `getOperationPreview` via `src/lib/tauri.ts:969`) → user confirms in the webview → the actual destructive `invoke(...)` is issued with no proof of confirmation. Enforcement lives entirely in renderer code, which is not a security boundary.

**Bypasses observed in the current tree** (confirmation path skipped):
- `src/components/GitOpsPanel.tsx:698` — `handleForcePush` calls `api.gitPush(path, undefined, true)` directly; no `OperationConfirmDialog`.
- `src/hooks/useProjects.ts:163` — `switchBranch` calls `api.switchBranch(path, branch)` directly.

**Reproduction.** Source proof. Any IPC caller (or a compromised/again-buggy renderer path, as the two sites above demonstrate) reaches `GitService` with no confirmation gate.

**Note.** The `OperationPolicy` catalogue (`operation_policy.rs`) is a good UI asset and should be *kept and reused*; the defect is that it is advisory only.

---

### GIT-2 — Merge conflict handling · **CONFIRMED**

**Evidence.**
- `src-tauri/src/services/git_service.rs:94-103`:
  ```rust
  fn abort_to_head(repo: &Repository) {
      if let Ok(head) = repo.head() {
          if let Some(oid) = head.target() {
              if let Ok(obj) = repo.find_object(oid, Some(git2::ObjectType::Commit)) {
                  let _ = repo.reset(&obj, git2::ResetType::Hard, None);   // HARD reset
              }
          }
      }
      let _ = repo.cleanup_state();
  }
  ```
- `merge_branch` (`:1425`) detects conflicts, then calls `abort_to_head`. The same helper is invoked on every conflict/error path across merge/cherry-pick/rebase: call sites at `:1490, :1533, :1592, :1634, :1681, :1781, :1868, :1917`.
- There is **no** pre-merge dirty-worktree check: `merge_branch` never calls `ensure_clean_state` and never inspects the index before `repo.merge(...)`.

**Why it is a defect.** On any merge conflict the helper performs a **hard reset to HEAD**, which:
1. destroys **all** pre-existing uncommitted changes in the working tree — including files unrelated to the merge — and
2. clears `MERGE_HEAD`, so there is no recoverable conflict state for the "resolve / abort" UI (`git_list_conflicts`, `git_resolve_conflict`, `commands/git.rs:1646,1653`) to act on.

**Reproduction (executed).** In `/tmp`, a repo with an uncommitted `unrelated.txt` was merged with a conflicting branch; the conflicting merge aborted and the hard reset reverted `unrelated.txt` to its committed content — the user's unrelated work was lost. (Underlying `git` behaviour: a conflicted merge leaves `MERGE_HEAD` + `UU` entries; the app instead hard-resets.)

---

### GIT-3 — Force-discard checkout paths · **CONFIRMED** (single remaining site)

**Evidence.**
- `src-tauri/src/services/git_service.rs:4242-4253` `checkout_commit`:
  ```rust
  repo.checkout_tree(&obj, Some(CheckoutBuilder::new().force()))
      .map_err(...)?;
  repo.set_head_detached(oid).map_err(...)?;
  ```
  `force()` discards all local modifications and untracked files that would be overwritten, with no confirmation and no dirty check.
- Ordinary `switch_branch` (`:382`) is now **safe**: local branches use `repo.checkout_tree(&object, None)` (`:397`); remote branches auto-stash first. The change-list at `:483` also uses `None`.
- Remaining force/checkout sites enumerated: `:397`, `:483` (`None`, safe); `:841` `discard_file` (`path(file_path).force()` — intended single-file discard); `:1467` merge fast-forward `checkout_head(force)`; `:4249` `checkout_commit` (the defect).

**Reproduction (executed).** `git checkout -f <branch>` silently replaced a modified tracked file (local "precious" content replaced) whereas plain `git checkout <branch>` refused with "Your local changes would be overwritten by checkout". The app's `checkout_commit` behaves like the former.

---

### GIT-4 — Unmerged branch deletion · **CONFIRMED**

**Evidence.**
- `src-tauri/src/services/git_service.rs:1411-1423` `delete_branch`: resolves the local branch and calls `branch.delete()`.
- `git2 0.18.3` (`~/.cargo/registry/.../git2-0.18.3/src/branch.rs:58-62`): `pub fn delete(&mut self)` calls `raw::git_branch_delete` — this is the **`git branch -D`** semantics; libgit2 performs **no** "is it merged?" check (that check is a `git branch -d` porcelain feature).
- Batch path `delete_merged_branches` (`:4093-4104`) simply loops `Self::delete_branch` with no re-check despite its name.

**Reproduction (executed).**
```
$ git branch -d feature     → error: the branch 'feature' is not fully merged  (exit 1)
$ git branch -D feature     → Deleted branch feature (was 0464692)             (exit 0)
```
The app takes the `-D` path unconditionally: an unmerged branch is deleted and its unique commits become unreachable (recoverable only via reflog until GC).

---

### GIT-5 — Incorrect `drop_commit` behavior · **CONFIRMED**

**Evidence.**
- `src-tauri/src/services/git_service.rs:3700-3733` `drop_commit` → `replay_history(repo, oid, new_root)` where `new_root = target.parent(0)`.
- `replay_history` (`:3533-3630`): revwalk `push_head()` + `hide(root)`, `TOPOLOGICAL|REVERSE`; for each descendant it recommits **`commit.tree()` verbatim**, remapping only parents.

**Why it is a defect.** Re-committing each descendant on its **original tree** means the dropped commit's *content changes stay in every descendant's tree*. `drop_commit` therefore removes the commit *node* but **not its effect** — the added/modified files survive. Additional correctness gaps:
- A dropped **merge commit** rebases descendants onto `parent(0)` only; the second-parent lineage is dropped from the graph while its content lingers in trees.
- Dropping the **initial commit** orphans descendants (`new_root = None`) — intended by the comment, but it silently discards the root's baseline content.
- Only the current `HEAD` ref is moved; other local branches/remotes containing the dropped commit are untouched, and no reflog entry is written.

**Reproduction (executed).**
- `/tmp` repo A→B(added `b.txt`)→C. Applying the app's algorithm (re-commit C's tree onto A) leaves trees containing **`added_by_B`**:
  ```
  files in app-replayed tree: added_by_B, keep
  ```
- The proper operation, `git rebase --onto A B main`, **removes** `b.txt`:
  ```
  files after proper drop: keep
  ```
- The existing unit test `drop_removes_the_commit_and_keeps_descendants` (`:4393`) only asserts the **log messages**, never the resulting file set, so it passes while the file silently persists. This is a test-coverage blind spot, not a defence.

---

### GIT-6 — Missing in-progress Git operation guards · **CONFIRMED**

**Evidence.**
- `src-tauri/src/services/git_service.rs:3497-3506` `ensure_clean_state` only checks `repo.state()`:
  ```rust
  match repo.state() {
      git2::RepositoryState::Clean => Ok(()),
      _ => Err(AppError::Git("Another Git operation (merge/rebase/cherry-pick) is in progress — finish or abort it first".into())),
  }
  ```
  It does **not** inspect index/worktree dirtiness.
- It is wired into **only four** functions: `reword_commit` (`:3643`), `drop_commit` (`:3702`), `amend_commit` (`:3746`), `revert_commit` (`:3831`).
- **Unguarded** mutators include `switch_branch` (`:382`), `merge_branch` (`:1425`), `delete_branch` (`:1411`), `cherry_pick` (`:1714`), `cherry_pick_range` (`:1802`), `rebase` (`:1935`), `git_reset` (`:3173` — only refuses *hard* reset on a dirty tree), `discard_file` (`:813`), `commit` (`:968`), `stage_file`/`unstage_file` (`:736/:750`), `checkout_commit` (`:4242`).

**Reproduction.** Source proof: invoking e.g. `switch_branch` or `rebase` while `repo.state()` is `Merge`/`Rebase` performs no `repo.state()` check, so an in-progress operation can be clobbered. GIT-2 provides the runtime example of `abort_to_head` clearing `MERGE_HEAD` mid-merge.

---

## 4. Security findings

### SEC-1 — Plaintext Git credentials · **CONFIRMED**

**Evidence.**
- `src-tauri/src/db/schema.rs:304-323`: `git_credentials` table with `secret TEXT NOT NULL`; comment "should migrate secrets to the OS keychain."
- `:1316-1339 upsert_git_credential` binds `params![id, project_path, remote_url, username, secret]` unencrypted; `:1341-1372 get_git_credentials` `SELECT ... secret ...` returns it verbatim.
- `src-tauri/src/models/settings.rs:543-556 GritCredential.secret` comment: "Stored in the local database this phase; migrate to the OS keychain later."
- `src-tauri/src/commands/credentials.rs:7-15` even returns `secret` to the webview for round-trip editing. No `keyring` use for git credentials anywhere (the `keyring` crate is used only for the LLM key in `commands/settings.rs`).

**At-rest exposure (observed on this host).** DB `~/Library/Application Support/git-switcher/git-switcher.db` (and `-wal`) plus `settings.json` are mode `0644`; the app applies no `chmod` hardening. Only the `0700` parent directory hides them from other local users.

**Reproduction (safe, read-only).**
```bash
sqlite3 "file:$HOME/Library/Application Support/git-switcher/git-switcher.db?mode=ro" \
  "SELECT count(*), max(length(secret)) FROM git_credentials;"   # plaintext text column
ls -l "$HOME/Library/Application Support/git-switcher/git-switcher.db"   # 0644
```

---

### SEC-2 — Plaintext LLM API key · **CONFIRMED**

**Evidence.**
- `src-tauri/src/models/settings.rs:25-46 LlmConfig { api_key, endpoint, ..., key_in_keychain (default false) }`.
- The settings UI writes the **raw** key into settings.json: `src/components/LlmSettings.tsx:101-112 handleSave` does `updateSettings({ ...settings, llm })` where `llm.api_key = config.api_key` (the input value at `:179-180`). It **never** calls `setLlmApiKey`.
- `src-tauri/src/commands/settings.rs:121-135 update_settings` → `store.update_all` → `save()` (`:107-112`) `serde_json::to_string_pretty(settings)` → written to disk **including `llm.api_key`**.
- The keychain path exists but is dead from the UI's perspective: `set_llm_api_key` (`commands/settings.rs:176-189`) stores to keyring and clears `api_key`, but no component invokes it; `get_llm_config_with_key` (`:82-93`) resolves from keyring only when `key_in_keychain == true`, which the UI never sets.

**Live proof (observed on this host).** `settings.json` contains a non-empty `api_key` (length 51) with `key_in_keychain: false`.

**Reproduction.** Source proof + the live settings.json observation above. (Avoid printing the secret.)

---

### SEC-3 — Secrets in settings export · **CONFIRMED** (LLM key)

**Evidence.**
- `src-tauri/src/commands/projects.rs:731-768 export_all_settings`: `ExportData { version, exported_at, settings: store.get_all(), projects, groups }` → serialized with no redaction. Because `settings` = `store.get_all()` it carries `llm.api_key` when present in plaintext.
- `import_all_settings` (`:770+`) resets `settings.llm.key_in_keychain = false` but does not clear a plaintext `api_key`, so an imported file can re-introduce a plaintext key.
- The `git_credentials` table is **not** exported (good); `GitProject`/`Group` carry no secrets.

**Why it matters.** Exporting settings to a shareable file leaks the LLM key. Chain: SEC-3 (key in export) + SEC-2 (key in settings) + SEC-4 (endpoint redirect) = a credential-exfiltration path.

**Reproduction.** Source proof: an export of a config that has a plaintext `api_key` yields that key verbatim in the JSON.

---

### SEC-4 — SSRF via user-configurable LLM endpoint · **CONFIRMED**

**Evidence.**
- `src-tauri/src/services/llm_service.rs:584-599 build_models_url` / `:738 build_chat_url`: the only validation is `endpoint.starts_with("http://") || endpoint.starts_with("https://")`. No host allow-list, no loopback/private/link-local (169.254.169.254) rejection, default reqwest redirect policy.
- `get_client` (`:633-645`) builds a static client; requests carry the configured Bearer key.

**Why it matters.** A crafted settings import (SEC-3) or redirect can point the client at `http://169.254.169.254/…`, `http://localhost:…`, or RFC1918 hosts, with the API key attached — internal recon / metadata access / key exfil. Frontend CSP does not constrain Rust-side reqwest. Severity moderated by the legitimate use of local endpoints (e.g. local Ollama), so the fix should be a *blocklist of dangerous targets + redirect policy*, not a hard allow-list.

**Reproduction.** Source proof (URL validation is the two `starts_with` checks).

---

### SEC-5 — Filesystem scope / shell execute · **PARTIALLY_FIXED**

**Evidence.** `src-tauri/capabilities/default.json:29-41`: `fs:scope` allow `$DESKTOP/**`, `$DOCUMENT/**`, `$DOWNLOAD/**`, `$HOME/**`, `$APPDATA/**`; `fs read/write text`; `shell:default`, `shell:allow-open`, `shell:allow-execute` (empty scope).

**Assessment.**
- **fs scope is over-broad — CONFIRMED:** `$HOME/**` read+write is reachable from the renderer. This is the escalation primitive if content injection (SEC-6) ever yields script execution, and is excessive for a Git app.
- **`shell:allow-execute` arbitrary execution — NOT REPRODUCIBLE / false positive:** with an empty command scope, the shell plugin's `ShellScope::_prepare` denies every program (`ProgramNotAllowed`). The frontend only uses `open`, never `execute`. So "arbitrary command execution" is not real as configured.
- **Net:** the fs `$HOME/**` finding stands; the shell-execute finding is retracted.

**Reproduction.** Source/config proof. (Capability config is a static allow-list; no runtime repro needed to read it.)

---

### SEC-6 — Unsafe HTML rendering · **CONFIRMED** (HTML injection; script execution mitigated by CSP)

**Evidence.**
- **RemoteManager (translation-interpolated sink):** `src/components/RemoteManager.tsx:249`
  ```tsx
  message={<span dangerouslySetInnerHTML={{ __html: t("remote.removeMessage", { name: confirmDelete.name, url: confirmDelete.url }) }} />}
  ```
  and `src/lib/i18n.ts:153` sets `interpolation: { escapeValue: false }` — so `name`/`url` are **not** HTML-escaped. A malicious remote name/URL (attacker-controlled via a repo's git config) is injected as HTML.
- **DiffViewer (header-row bypass):** `src/components/DiffViewer.tsx:238-242` — content rows are safe because `rowHtml` escapes via `escapeHtml` first (`src/lib/syntaxHighlight.ts:6-13, 211-215`). **But** `SplitRow` does `const html = row.type === "header" ? stripped : rowHtml(...)`: header rows (`@@ … @@`, `diff --git`, `+++ b/<filename>`) are injected **raw** into `dangerouslySetInnerHTML`. An attacker-controlled path/filename in a diff header is HTML.
- **DiffViewer body rows:** escaped (`highlightLine` calls `escapeHtml`), and `highlightSearchMatchesWithCurrent` operates on already-escaped HTML, injecting only `<mark>`. Safe.
- **MarkdownViewer:** renders via React element nodes (`renderInline` returns React nodes), no `dangerouslySetInnerHTML`. Safe.

**Mitigation in place.** `tauri.conf.json` CSP with `script-src 'self'` blocks inline scripts / `onerror` / `javascript:` — so this is HTML injection and DOM/phishing risk, not (currently) direct JS execution. It is still a real rendering-integrity defect and a pivot if CSP ever weakens.

**Reproduction.** Source proof + data-flow reasoning. A remote named `x<img src=x onerror=...>` renders as HTML in the delete dialog; a diff filename `+++ b/x<b>y` injects markup.

---

## 5. Reliability findings

### OPS-1 — Stuck operations after panic · **CONFIRMED**

**Evidence.**
- `src-tauri/src/commands/git.rs:945-975` `git_push` (pattern repeated for `pull :992`, `fetch :1033`, `sync_project :1528`):
  ```rust
  let op_id = next_op_id();
  let cancel_flag = Arc::new(AtomicBool::new(true));
  active_ops.insert(op_id, cancel_flag.clone());
  emit_op_start(&app, op_id, "push", &path);
  let result = tokio::task::spawn_blocking(move || GitService::push(...))
      .await
      .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?;   // JoinError → early `?`
  active_ops.remove(&op_id);                                          // SKIPPED on panic
  match &result { Ok(_) => emit_op_done(...), Err(e) => emit_op_error(...) }  // SKIPPED on panic
  ```
- `merge_branch` (`:398`) and `git_drop_commit` (`:645`) follow the same `emit_op_start → spawn_blocking → .await? → match emit` shape without inserting into `ActiveOps`, but a panicked closure still returns a `JoinError` and the `?` short-circuits before `emit_op_error`.

**Why it is a defect.** A panic in a `spawn_blocking` closure surfaces as `JoinError`; the `?` returns before `active_ops.remove(&op_id)` and before the terminal `emit_op_*`. Result: the DashMap entry **leaks** and the frontend spinner / auto-refresh stays "running" forever. `panic = "unwind"` is in effect; there is no global `panic::set_hook`; `catch_unwind` exists only in the batch path (`commands/mod.rs:84-110`).

**Reproduction.** Source proof; panic path is deterministic by inspection of the early `?`.

---

### OPS-2 — Incorrect cancellation behavior · **PARTIALLY_FIXED**

**Evidence.**
- Cancellation primitive works for network ops: `commands/git.rs:1607-1612 cancel_git_op(id, active_ops)` sets the per-id flag to `false`; `services/git_service.rs:1299-1305 run_with_timeout` polls the flag and `child.kill(); child.wait();` on cancel. Per-id flags mean it cannot cancel the wrong op.
- **But** only push/pull/fetch/sync register an `ActiveOps` entry and pass a cancel flag. All non-network ops (`merge`, `cherry_pick`, `rebase`, `reset`, `drop`, `amend`, `revert`, `git_clean`) call `run_cli`/direct git2 with **no** cancel flag, so their Cancel button is silently a no-op.
- Residual correctness issues even for covered ops: SIGKILL of a `pull --rebase`/`fetch` leaves partial on-disk state; only the direct child PID is killed (an `ssh` grandchild can survive); the stdout/stderr reader threads are detached (`:1275-1290`) and never joined.

**Reproduction.** Source proof; `run_cli` signature takes no flag (`git_service.rs:1368`).

---

## 6. Terminal findings

### TERM-1 — Terminal child process reaping · **CONFIRMED**

**Evidence.**
- `src-tauri/src/commands/terminal.rs:99-104`:
  ```rust
  fn kill(&self) {
      let mut child = self.child.lock()...;
      if let Err(e) = child.kill() { log::warn!(...); }   // no child.wait()
  }
  ```
- No `child.wait()` on any lifecycle path: `kill_all` (`:282-292`) calls `session.kill()` then `entries.clear()`; `close` (`:296-315`) `session.kill()` on drop; `mark_exited` (`:318-327`) sets `entry.session = None`; `reap_idle` (`:337-380`) `session.kill()`. The only `wait()` in the file is in a **test** (`:1222`).
- On Unix the child is `std::process::Child` (`portable-pty-0.8.1/src/unix.rs:194` returns `std::process::Child`; `impl Child for std::process::Child` in `portable-pty-0.8.1/src/lib.rs:260`). Its `Drop` does **not** reap.

**Why it is a defect.** Every exited/closed/killed shell becomes a zombie for the lifetime of the app (the parent never `wait()`s). Over a session, dozens of `defunct` processes accumulate.

**Reproduction.** Source proof (no `wait` on production paths; `std::process::Child` semantics). Confirmed structurally.

---

### TERM-2 — Global terminal mutex held during PTY writes · **CONFIRMED**

**Evidence.** `src-tauri/src/commands/terminal.rs:253-265`:
```rust
pub fn write(&self, id: &str, data: &str) -> Result<(), AppError> {
    let entries = self.entries();           // GLOBAL Mutex<Vec<TerminalEntry>> guard
    let entry = Self::get(&entries, id)?;   // borrow of entries
    let session = Self::live(entry)?;       // borrow of entries
    let mut writer = session.writer.lock()...;
    writer.write_all(data.as_bytes())...;   // BLOCKING write while holding global guard
    writer.flush()...;                      // BLOCKING flush while holding global guard
    entry.last_activity.store(now_ms(), Ordering::Relaxed);
    Ok(())
}
```
`resize` (`:267-280`) holds the same `entries` guard across `master.lock()` + `master.resize()`.

**Why it is a defect.** All terminal commands across all windows serialize on the single `entries` mutex; a slow/back-pressured PTY write (large paste, blocked reader) stalls every other terminal operation and window. The per-session `writer`/`master` locks already provide the needed granularity.

**Reproduction.** Source proof (guard lifetime spans blocking I/O).

---

### TERM-3 — Terminal cleanup on application exit · **PARTIALLY_FIXED**

**Evidence.** `src-tauri/src/lib.rs:546-557`:
```rust
app.run(|app, event| {
    if let RunEvent::Exit = event {
        app.state::<commands::TerminalManager>().kill_all();
    }
    ...
});
```

**Assessment.**
- **Fixed for graceful quit:** Cmd+Q / tray `app.exit(0)` fires `RunEvent::Exit` → `kill_all()` SIGKILLs each tracked shell. The originally reported "no cleanup at exit" is addressed for this path.
- **Residual:** `kill_all` only SIGKILLs the direct shell process (not the process group), so detached/background jobs spawned by the shell can leak; it does not `wait()` (ties to TERM-1); and abnormal termination (crash, SIGKILL of the app, or a path that bypasses `RunEvent::Exit`) skips cleanup entirely. Hence PARTIALLY_FIXED rather than FIXED.

**Reproduction.** Source proof.

---

## 7. Findings that are NOT as previously stated (accuracy notes)

- **SEC-5 shell-execute:** retracted as a false positive — empty command scope denies all programs; only the fs `$HOME/**` over-broad scope remains.
- **GIT-3 branch switch:** the normal switch path is already safe (`checkout_tree(None)`); the defect is narrowed to `checkout_commit`.
- **TERM-3:** an exit handler *does* exist now; the finding is downgraded from "missing" to "partial/abnormal-exit residual".
- **SEC-6 MarkdownViewer:** safe (React-node rendering), not a sink.

---

## 8. Limitations

1. Prior `ASSESSMENT_REPORT.md` / `ASSESSMENT_ACTION_PLAN.md` are absent; finding text is taken from the task enumeration.
2. Full end-to-end GUI-driven reproduction was not possible in this shell environment; Git/OS-level semantics were reproduced where the code calls them, and every other claim is labelled **Source proof**.
3. No production code, real repository, or real credential was modified; `settings.json`/DB were inspected read-only and secrets were not printed.
4. Line numbers are valid for HEAD `a1c1ebb` and will drift if the tree changes.

The remediation design and acceptance criteria for every CONFIRMED / PARTIALLY_FIXED finding are in **`P0_FIX_DESIGN.md`**.
