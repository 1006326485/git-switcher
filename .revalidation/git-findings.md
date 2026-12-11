# Git-Safety Findings Revalidation — git-switcher

**Scope:** Revalidate P0 Git-safety findings GIT-1 … GIT-6 against the current working tree.
**Repo:** `/Users/spire/git-switcher`, branch `main`, HEAD `a1c1ebb5e5e57890f273075fb98ed152aa14271d` (working tree clean at time of audit).
**Mode:** READ-ONLY. No production code under `src/` or `src-tauri/` was modified. No destructive Git command was run against the real repository. Runtime reproductions used throwaway repos under `/tmp` only.
**Stack:** Tauri v2 + Rust backend (`src-tauri/src`), React/TS frontend (`src/`).

> Note on provenance: the original assessment document is missing. The six statements in the task brief are treated as the authoritative finding definitions. Runtime reproductions were performed where practical; otherwise a source-level proof is given and labelled as such.

## Summary table

| Finding | Classification | Key evidence (file:line) | One-line rationale |
|---|---|---|---|
| GIT-1 destructive-operation confirmation | **CONFIRMED** | `src-tauri/src/commands/operation_policy.rs:84-100`; all wrappers in `src-tauri/src/commands/git.rs` | `get_operation_preview` is advisory copy only; it issues/validates no token, and every destructive `#[tauri::command]` is directly invocable with no confirm parameter. Confirmation is a UI convention, bypassed by several call sites. |
| GIT-2 merge conflict handling | **CONFIRMED** | `src-tauri/src/services/git_service.rs:93-103`, `:1488-1496`, `:1590-1598`, `:1679-1687` | All three merge variants call `abort_to_head` on conflict, which does a **hard reset** → pre-existing uncommitted changes are destroyed and no recoverable conflict state is left for the in-app resolve/abort UI. No pre-merge dirty check. |
| GIT-3 force-discard checkout paths | **CONFIRMED** | `src-tauri/src/services/git_service.rs:4249-4251` (also `:1467`, `:841`) | `checkout_commit` uses `checkout_tree(&obj, Some(CheckoutBuilder::new().force()))` then `set_head_detached` — silently discards uncommitted changes, no guard/confirmation. (Ordinary `switch_branch` is now non-force/safe.) |
| GIT-4 unmerged branch deletion | **CONFIRMED** | `src-tauri/src/services/git_service.rs:1411-1423`, `:4093-4104` | `delete_branch` calls `branch.delete()` (= `git branch -D`), no merge-status check; `delete_merged_branches` loops `delete_branch` with no re-check. Verified against `git branch -d`/`-D` in `/tmp`. |
| GIT-5 drop_commit correctness | **CONFIRMED** | `src-tauri/src/services/git_service.rs:3700-3733`, `:3533-3628` | `replay_history` rebuilds descendants from their **original full trees**, so dropping a commit removes it from the DAG but keeps its file changes (verified: `b.txt` survives). Merge commits drop via `parent(0)` only; initial-commit drop orphans; only current ref updated. |
| GIT-6 missing in-progress operation guards | **CONFIRMED** | `src-tauri/src/services/git_service.rs:3498-3506` (def); only used at `:3643,:3702,:3746,:3831` | `ensure_clean_state` is wired into only reword/drop/amend/revert. switch/merge/delete/stash/clean/discard/commit/stage/checkout don't check `repo.state()` (and `ensure_clean_state` does not even test working-tree dirtiness). |

**Dependency overview:** GIT-1 is the umbrella issue — because no backend confirmation exists, every other destructive path (GIT-2/3/4/5) can be triggered by a single unconfirmed invoke. Fixing GIT-1 mitigates user-facing *exposure* but not the correctness bugs in GIT-2/4/5. GIT-2 and GIT-3 share a root cause (destructive `hard reset` / `force` checkout of the worktree) and should be fixed with one shared worktree-preservation helper. GIT-4's batch path depends on the single-branch fix. GIT-6's guard is used by GIT-5's rewrite functions, so widening it also hardens GIT-5.

---

## GIT-1 — Destructive operations have no enforced confirmation

**Classification: CONFIRMED**

### Evidence

`src-tauri/src/commands/operation_policy.rs:84-100` — the only "confirmation" mechanism is a preview generator that returns *copy* for a dialog. It takes no operation-impact proof, issues no token, and validates nothing:

```rust
#[tauri::command]
pub fn get_operation_preview(
    operation: String,
    targets: Vec<OperationTarget>,
) -> Result<OperationPreview, AppError> {
    if targets.is_empty() {
        return Err(AppError::Other(crate::i18n::tl("backend.policy.emptyImpact", &[])));
    }
    Ok(OperationPreview { policy: policy(&operation)?, targets })
}
```

`policy()` (`:41-82`) always sets `requires_confirmation: true, allow_skip_confirmation: false` — but this is *metadata consumed by the UI dialog*, not an enforcement gate. The unit test at `:106-120` (`destructive_operations_always_require_confirmation_without_skip`) only asserts the preview's data fields; it proves nothing about enforcement.

Every destructive operation is an independent, directly-invocable `#[tauri::command]` whose parameter list contains **no confirm token/flag/proof**:

- `src-tauri/src/commands/git.rs:901-940` `git_reset(path, target, mode)` → `GitService::git_reset`
- `src-tauri/src/commands/git.rs:2336-2341` `git_checkout_commit(path, hash)` → `GitService::checkout_commit`
- `src-tauri/src/commands/git.rs:1693-1703` `git_clean_execute(path, include_ignored)` → `GitService::execute_clean`; `git_clean_preview` (`:1681-1691`) is a *separate* command — nothing forces preview before execute.
- Also present with no confirm parameter: `delete_branch`, `delete_merged_branches`, `merge_branch`, `git_cherry_pick(_range)`, `git_rebase`, `git_reword_commit`, `git_drop_commit`, `git_revert_commit`, `git_amend_commit`, `git_delete_remote_branch`, `git_stash_drop`, `git_delete_tag`, `git_push(force_with_lease)`.

A `grep -i "confirm\|token\|policy\|preview" src-tauri/src/commands/git.rs` returns only the `git_clean_preview` command name — there is zero enforcement wiring in the command layer.

**Frontend is the only gate, and it is optional / bypassed.** `src/lib/tauri.ts:97-107` `trackDestructiveOp` merely records an undo snapshot (`capturePreOpSnapshot`) then runs the op — it is not a confirmation step. Confirmation only happens if a component chooses to render `src/components/OperationConfirmDialog.tsx` (which loads the preview and shows a dialog; the dialog enforces nothing itself). Several destructive paths invoke the command with **no** dialog:
- `src/components/GitOpsPanel.tsx:698` `handleForcePush` → `api.gitPush(path, undefined, true)` (force push), directly via `handleAction`.
- `src/hooks/useProjects.ts:163-193` `switchBranch` → `api.switchBranch(...)` directly.
- `src/hooks/useOperationHistory.ts:111` redo → `api.switchBranch(...)`.
- `src/lib/tauri.ts:276` `delete_branch` and `:307` `git_clean_execute` and `:222` `git_push` are plain `invoke(...)` calls, not even wrapped in `trackDestructiveOp` (so no undo snapshot either).

### Call chain
Tauri command (`git.rs`) → `GitService::*` (`git_service.rs`). Frontend: component/hook → `src/lib/tauri.ts` wrapper → `invoke("git_*")`. There is no shared confirmation middleware on either side of the boundary.

### Reproduction
Source-level proof (definitive): invoke any destructive command directly, e.g. from the webview console `await window.__TAURI__.core.invoke("git_clean_execute", { path: "/tmp/repo", includeIgnored: false })` or `invoke("git_reset", { path, target: "HEAD~1", mode: "hard" })` — it executes with no preview/confirm. No confirm argument exists to supply, so the UI gate is trivially bypassable and cannot be enforced server-side.

### Fix (smallest correct)
Add a backend enforcement token. Minimal design:
1. `get_operation_preview` mints a short-lived, single-use, operation-scoped token (HMAC/HashMap keyed by operation+targets+repo, with TTL) and returns it in `OperationPreview`.
2. Every destructive command gains a `confirm_token: Option<String>` parameter; a shared helper `verify_confirm_token(op, &targets, token)?` runs first and returns an error if missing/invalid/expired/reused.
3. `execute_clean` must require a token whose scope matches a prior `preview_clean`/preview.

Related code that must change together: all `#[tauri::command]` wrappers in `git.rs` for the catalogued operations, the `tauri.ts` wrappers (pass the returned token), and `OperationConfirmDialog.tsx` (surface/thread the token). Batch entry points (`push_all`, `sync_all`, etc.) need a batch token.

### Regressions
Clients that call commands directly (tests, scripted/automation paths) break until they carry a token; must update all `invoke` call sites and any integration tests. Token store must be per-repo and cleared on repo close to avoid cross-repo replay.

### Regression test
Backend integration test: assert each destructive command returns an error when called without a valid token, and succeeds when called with the token from a matching preview; assert a token cannot be reused or used for a different operation/target.

### Dependencies
Foundational — GIT-2/3/4/5 all remain reachable only because GIT-1 has no enforcement. Best fixed first, but does not fix those correctness bugs.

---

## GIT-2 — Merge conflicts: unsafe, non-recoverable handling that destroys local changes

**Classification: CONFIRMED**

### Evidence

`src-tauri/src/services/git_service.rs:93-103` — the "conflict abort" helper hard-resets the worktree:

```rust
fn abort_to_head(repo: &Repository) {
    if let Ok(head) = repo.head() {
        if let Some(oid) = head.target() {
            if let Ok(obj) = repo.find_object(oid, Some(git2::ObjectType::Commit)) {
                let _ = repo.reset(&obj, git2::ResetType::Hard, None);   // destroys uncommitted changes
            }
        }
    }
    let _ = repo.cleanup_state();                                      // clears MERGE_HEAD → no recovery
}
```

All three merge variants call it on conflict:
- `merge_branch` `:1488-1496`: `if index.has_conflicts() { let conflicts = Self::collect_conflicts(&mut index)?; Self::abort_to_head(&repo); return Ok(MergeResult { success: false, ... conflicts }) }`
- `merge_no_ff` `:1590-1598`: same pattern.
- `merge_squash` `:1679-1687`: same pattern.

There is **no pre-merge cleanliness guard**: none of `merge_branch`/`merge_no_ff`/`merge_squash` calls `ensure_clean_state` or checks `repo.statuses(...)` before `repo.merge(...)` (`:1481`, `:1584`, `:1673`). So a dirty worktree proceeds into the merge.

Consequences:
1. **Pre-existing uncommitted changes are destroyed.** `abort_to_head` = `git reset --hard HEAD`, which wipes *all* worktree changes, not just merge-conflicted files. This includes unrelated edits and untracked files removed by checkout.
2. **No recoverable conflicted state.** `cleanup_state()` removes `MERGE_HEAD` and the conflicted index; the conflict is returned only as a `Vec<String>` of paths. The in-app resolve-flow commands (`resolve_conflict_ours:3089`, `resolve_conflict_theirs:3095`, `abort_merge:3101`) therefore have nothing to act on — the merge is already gone.
3. **Merge proceeds despite local changes** because there is no guard; the very changes that made the merge unsafe are then destroyed by the abort.

Contrast: single-commit `git_cherry_pick` returns `success:false` on conflict **without** aborting (leaves `CHERRY_PICK_HEAD`, recoverable), but `git_cherry_pick_range` aborts via `abort_to_head` (destroys) — inconsistent recovery behaviour.

### Call chain
`git.rs merge_branch` (`:397-449`) → `GitService::merge_with_strategy` (`:1548`) → `merge_branch`/`merge_no_ff`/`merge_squash` (`:1425/:1560/:1649`) → on conflict `abort_to_head` (`:94`).

### Reproduction (performed, `/tmp`)
Throwaway repo `/tmp/gitreval2.dKpzod`: base commit with `a.txt` + `unrelated.txt`; branch `topic` changes `a.txt`; `master` changes `a.txt`; user makes an uncommitted edit to `unrelated.txt`; `git merge topic` → CONFLICT in `a.txt`, `MERGE_HEAD` present. Simulating `abort_to_head` (`git reset --hard HEAD`) → `MERGE_HEAD` gone **and** `unrelated.txt` reverted to base (local edit destroyed). Observed output: *"unrelated.txt after abort: 'base'"*. Exact app commands: `git -C /tmp/gitreval2.dKpzod reset --hard HEAD` after a conflicted `git merge`.

### Fix (smallest correct)
1. Guard before merging: call `ensure_clean_state(&repo)` **and** reject if `repo.statuses(...)` is non-empty (dirty worktree) unless the user explicitly opts into stashing — or auto-stash like `switch_branch` does for remote checkout.
2. On conflict, do **not** hard-reset. Leave the conflicted merge in place (real `MERGE_HEAD` state) so `resolve_conflict_*` / `abort_merge` (which should use `git merge --abort`, not hard reset) can run, and surface `conflicts` to the UI while keeping the worktree recoverable.
3. Apply the same treatment to `merge_no_ff`, `merge_squash`, and `git_cherry_pick_range` (which currently aborts).

Related paths to change together: `abort_to_head` callers (`:1490,:1592,:1681`, `git_cherry_pick_range`), `abort_merge:3101` (already `git merge --abort`), `continue_rebase` conflict handling.

### Regressions
Leaving the merge in-progress changes command return semantics (`success:false` now means "left in conflicted state"); downstream UI that assumed the tree is clean after a conflicted merge must be updated. Tests expecting a clean HEAD after conflict will need updating.

### Regression test
In a temp repo: create an uncommitted unrelated edit, trigger a conflicting merge through `GitService::merge_branch`, assert (a) the uncommitted edit still exists, (b) `repo.state()` is `Merge`, (c) `abort_merge` restores the pre-merge worktree including the local edit.

### Dependencies
Shares root cause and fix with GIT-3 (worktree-preserving abort). Depends on GIT-1 for enforcement exposure.

---

## GIT-3 — Force-discard checkout paths silently destroy uncommitted changes

**Classification: CONFIRMED** (branch *switching* itself is now non-force; the `checkout_commit` / ff-merge paths still force-discard)

### Evidence

`src-tauri/src/services/git_service.rs:4242-4254` — `checkout_commit` (detached checkout of a commit) uses a **forced** checkout and no guard:

```rust
pub fn checkout_commit(path: &str, hash: &str) -> Result<(), AppError> {
    let repo = Self::open_repo(path)?;
    let oid = git2::Oid::from_str(hash)...;
    let obj = repo.find_object(oid, Some(git2::ObjectType::Commit))...;
    repo.checkout_tree(&obj, Some(CheckoutBuilder::new().force()))   // FORCE → discards local changes
        .map_err(|e| AppError::Git(format!("Failed to checkout tree: {}", e)))?;
    repo.set_head_detached(oid)...;
    Ok(())
}
```

Reached by Tauri command `git_checkout_commit` (`src-tauri/src/commands/git.rs:2336-2341`), wrapper `src/lib/tauri.ts:924` (`trackDestructiveOp("checkout", ...)` — snapshot only, no confirmation).

Other force/checkout paths:
- `merge_branch` fast-forward `:1467` `repo.checkout_head(Some(&mut CheckoutBuilder::new().force()))` — a fast-forward merge onto a dirty worktree force-overwrites tracked files, no guard.
- `discard_file:813-846` tracked-file branch `:841` `repo.checkout_tree(&head, Some(CheckoutBuilder::new().path(file_path).force()))` — appropriate for an explicit "discard this file", but still no confirmation.
- `resolve_conflict_ours:3089` / `resolve_conflict_theirs:3095` use CLI `git checkout --ours/--theirs`, which is per-file and expected.

**Important nuance (partial mitigation already present):** ordinary branch switching in `switch_branch:382-500` does **not** use force. The local-branch path uses `repo.checkout_tree(&object, None)` (`:397`) — the libgit2 default `SAFE` strategy, which refuses to clobber conflicting local edits. The remote-branch path (`:401-472`) auto-stashes dirty changes (`Self::stash(...)` `:437`), runs a plain `git checkout <name>` / `git checkout -b <name> --track <remote>` (`:448`,`:453`, no `-f`), and pops the stash afterwards. The tag/other path also uses `checkout_tree(&object, None)` (`:483`). So the classic "branch switch uses force checkout" sub-claim is **not** reproducible — that path is safe.

The remaining live risk is therefore `checkout_commit` (and ff-merge): a user with uncommitted changes who checks out a commit loses those changes silently, with no confirmation.

### Call chain
`git_checkout_commit` (`git.rs:2336`) → `GitService::checkout_commit` (`git_service.rs:4242`) → `checkout_tree(..., force())` `:4249`.

### Reproduction (source-level, definitive; runtime requires libgit2)
Temp repo `/tmp`: commit A (file `f=v1`); edit `f=v2` uncommitted; call `GitService::checkout_commit(repo, <A>)`. `checkout_tree(force)` overwrites `f` with A's tree and `set_head_detached(A)`; the `v2` edit is gone. Equivalent CLI proof: `git -c ... checkout -f <A>` discards the edit. (Branch-switch safety verified separately: `git checkout <branch>` refuses on conflicting edits.)

### Fix (smallest correct)
In `checkout_commit` (and ff-merge), check the worktree first (`repo.statuses(...)`); if dirty, refuse (like `git_reset` hard does at `:3193-3209`) or auto-stash with recovery, and drop `.force()` to `CheckoutBuilder::new().safe()` where semantic allows, or confirm explicitly. Same for `merge_branch` ff `:1467`.

### Regressions
Without `.force()`, `checkout_commit` will start failing where it previously "just worked" on dirty trees — expected/desired. Need to ensure the error is surfaced and that stash-pop recovery is offered, mirroring `switch_branch`.

### Regression test
Temp repo with uncommitted edit; `checkout_commit` to another commit must either fail with a clear "uncommitted changes" error or preserve the edit via stash; assert the working-tree edit is not silently lost.

### Dependencies
Shares the worktree-preservation approach with GIT-2. Exposed by GIT-1 (no confirmation).

---

## GIT-4 — Deleting a local branch that is not fully merged

**Classification: CONFIRMED**

### Evidence

`src-tauri/src/services/git_service.rs:1411-1423` — `delete_branch` performs no merge status check and calls `Branch::delete`, which is libgit2's force delete (`git branch -D` semantics), not `git branch -d`:

```rust
pub fn delete_branch(path: &str, name: &str) -> Result<(), AppError> {
    let repo = Self::open_repo(path)?;
    let mut branch = repo
        .find_branch(name, BranchType::Local)
        .map_err(|e| AppError::Git(format!("Branch '{}' not found: {}", name, e)))?;
    branch
        .delete()                                  // == git branch -D — deletes unmerged, no check
        .map_err(|e| AppError::Git(format!("Failed to delete branch '{}': {}", name, e)))?;
    Ok(())
}
```

The batch path `delete_merged_branches:4093-4104` loops the same function with **no re-verification** that each branch is still merged — so it accepts arbitrary branch names and there is a TOCTOU window (a branch could gain commits after the caller's merge check but before deletion):

```rust
// delete_merged_branches:4093-4104 (loop body)
for name in branches { Self::delete_branch(path, name)?; }   // no merged re-check
```

### Call chain
`git.rs delete_branch` (`:388-395`) → `GitService::delete_branch` (`:1411`). Batch: `git.rs` batch command → `GitService::delete_merged_branches` (`:4093`) → `delete_branch` per branch.

### Reproduction (performed, `/tmp`)
Throwaway repo `/tmp/gitreval.npqdbH`: create `feature` with one unmerged commit. `git branch -d feature` → `error: the branch 'feature' is not fully merged`. `git branch -D feature` (= the `Branch::delete` the app calls) → `Deleted branch feature (was 0945c23).` Confirms unmerged local deletion succeeds with zero warning.

### Fix (smallest correct)
In `delete_branch`, before `branch.delete()`, treat it like `git branch -d`: if the branch is not merged into HEAD or its upstream, either refuse or require an explicit `force: bool` flag from the caller (surfaced as a distinct confirmation). Use `repo.graph_descendant_of(head_oid, branch_oid)` / merge-base check. For `delete_merged_branches`, re-check merged-ness inside the loop and skip/flag branches that are no longer merged.

Related paths: the `tauri.ts:276` `deleteBranch` wrapper and `BranchManager.tsx:116`/`BranchHealthPanel.tsx` call sites; add a `force` parameter.

### Regressions
`delete_branch` will start refusing unmerged branches; callers that relied on hard-delete must pass an explicit force flag. The UI must distinguish "delete merged" vs "force delete unmerged".

### Regression test
Temp repo: branch with an unmerged commit → `delete_branch` (non-force) must error; with force flag must delete. `delete_merged_branches` must refuse a branch that received a commit after the merge.

### Dependencies
Batch path depends on the single-branch fix. Exposed by GIT-1.

---

## GIT-5 — `drop_commit` correctness bugs

**Classification: CONFIRMED**

### Evidence

`src-tauri/src/services/git_service.rs:3700-3733` `drop_commit`:

```rust
pub fn drop_commit(path: &str, commit_hash: &str) -> Result<String, AppError> {
    let repo = Self::open_repo(path)?;
    Self::ensure_clean_state(&repo)?;
    let oid = git2::Oid::from_str(commit_hash)...;
    let target = repo.find_commit(oid)...;
    let head = repo.head()...;
    let head_oid = head.target()...;
    if oid == head_oid {
        return Err(AppError::Git("Cannot drop HEAD commit — use reset or amend instead".to_string()));
    }
    Self::ensure_ancestor(&repo, oid, head_oid, commit_hash)?;
    // Dropping the initial commit orphans its descendants (same as `git rebase`).
    let new_root = target.parent(0).ok().map(|parent| parent.id());   // parent(0) only
    Self::replay_history(&repo, oid, new_root)?;
    Ok(format!("Dropped commit {}", &commit_hash[..7.min(commit_hash.len())]))
}
```

`src-tauri/src/services/git_service.rs:3533-3628` `replay_history` — the critical lines rebuild every descendant from its **original tree** (`:3596-3609`):

```rust
let tree = commit
    .tree()                                   // ORIGINAL descendant tree, verbatim
    .map_err(|e| AppError::Git(format!("Tree error: {}", e)))?;
let message = commit.message().unwrap_or("").to_string();
let new_oid = repo.commit(None, &commit.author(), &commit.committer(), &message, &tree, &parent_refs)?;
```

and it rewrites only the current branch ref (or detached HEAD) — `:3617-3625`:

```rust
if detached {
    repo.set_head_detached(tip)...;
} else if let Some(refname) = head_refname {
    repo.reference(&refname, tip, true, "history rewritten by Git Switcher")...;
    repo.set_head(&refname)...;
}
```

**Bugs:**

1. **(Primary) Dropping a commit does not remove its file changes.** Because each descendant is recreated with its original *absolute* tree, the dropped commit's changes persist in every descendant's tree. `git rebase`-style "drop" re-applies descendants as *patches* onto the new base, so the dropped change should disappear. Here it does not. Verified at runtime (below): after dropping the commit that added `b.txt`, `b.txt` is still present at HEAD.
2. **Dropping a merge commit discards the second-parent lineage.** `new_root = target.parent(0)` uses only the first parent. In `replay_history`, `revwalk.hide(root)` (`:3561`) hides `root` **and all its ancestors**, which includes both parents of a merge — so the entire merged-in branch's commits are never visited/rewritten and are silently orphaned from the resulting history (they remain in the object DB but are unreachable from the branch). The merge's parents are not remapped meaningfully (the dropped merge's `rewritten` entry maps to first-parent only).
3. **Dropping the initial commit** maps `root → None`; every child has its parent removed and becomes a new rootless commit. The doc claims "same as `git rebase`", but `git rebase` cannot drop the root; this can produce multiple roots and an unfamiliar base-less history. Not necessarily corrupt, but surprising and untested.
4. **Upstream/other refs not updated.** Only the current branch ref (or detached HEAD) is moved. Other local branches, remote-tracking refs (`refs/remotes/...`), and tags that pointed at rewritten commits keep the old OIDs → later push is rejected / requires force, and the repo has divergent pointers. No explicit reflog entry is written (`repo.reference` with force does not guarantee a reflog message for recovery).
5. **`ensure_clean_state` does not check working-tree dirtiness** (see GIT-6), so a rewrite can run on a dirty tree. For drop/reword (trees preserved) the tip tree is unchanged so this happens to be safe; for `amend` it commits staged content.
6. **Test gap:** `history_rewrite_tests::drop_removes_the_commit_and_keeps_descendants` (`:4392-4410`) asserts only `log_messages` — it never checks file content, so bug #1 is invisible to the suite. No test covers dropping a merge commit, dropping the initial commit, or non-linear history.

### Call chain
`git.rs git_drop_commit` (`:644`) → `GitService::drop_commit` (`:3700`) → `ensure_clean_state` (`:3498`) + `ensure_ancestor` (`:3509`) + `replay_history` (`:3533`).

### Reproduction (performed, `/tmp`)
Repo `/tmp/gitreval.npqdbH`: `Initial` → `first` (adds `a.txt`) → `second` (adds `b.txt`) → `third` (adds `c.txt`). Simulated `replay_history(drop second)` exactly as the code does it (new tip = commit with `third`'s full tree, parent = `first`). Result: `git log --oneline` = `third, first, Initial commit`; `git ls-tree --name-only HEAD` = `a.txt b.txt c.txt init.txt` — **`b.txt` is still present** even though the commit that introduced it was "dropped". Correct `git rebase` drop semantics produce `a.txt + c.txt` (no `b.txt`). Definitively demonstrates bug #1.

### Fix (smallest correct)
Do not recreate descendants from their absolute trees; replay them as **patches/diffs** onto the new base (three-way merge each descendant's diff), as `git rebase`/libgit2's rebase machinery does — or delegate the whole operation to `git rebase --onto <newbase> <root> <head>` semantics. For merge targets, either refuse to drop merge commits (like `revert_commit` already refuses `parent_count()>1` at `:3828-3833`) or handle all parents explicitly. For the initial commit, refuse (or require a dedicated "truncate history" operation). Update all local/remote-tracking refs that point into the rewritten range, or refuse when such refs exist; write a reflog entry for recovery.

Related paths: `reword_commit:3633` shares `replay_history` and the same "preserve absolute tree" choice — that is **correct** for reword (only the message changes), so the fix must specialise drop/replay rather than change reword. `amend_commit:3739`.

### Regressions
Switching drop to patch-replay will change resulting trees (correctly removing dropped changes), which can conflict; need conflict handling. Refusing merge/initial drops removes functionality some users may rely on — mitigate with a clear error and an explicit override. Rewriting all branch refs is broader blast radius.

### Regression test
Extend `drop_removes_the_commit_and_keeps_descendants` to assert file content: after dropping the commit that added `b.txt`, `repo` tree at HEAD must NOT contain `b.txt` while `c.txt` (from a later commit) must remain. Add: dropping a merge commit (assert both parents' surviving content and ancestry), dropping the initial commit behaviour, and dropping on non-linear history. Add a test that other branch refs are updated or the op refuses.

### Dependencies
Uses the `ensure_clean_state` guard from GIT-6 (which itself needs the dirtiness check). Exposed by GIT-1.

---

## GIT-6 — Missing in-progress Git operation guards

**Classification: CONFIRMED**

### Evidence

`src-tauri/src/services/git_service.rs:3498-3506` — the guard exists but (a) only checks `repo.state()` (not working-tree dirtiness) and (b) is called from exactly four places:

```rust
/// Refuse history rewrites while another Git operation is mid-flight.
fn ensure_clean_state(repo: &Repository) -> Result<(), AppError> {
    match repo.state() {
        git2::RepositoryState::Clean => Ok(()),
        _ => Err(AppError::Git(
            "Another Git operation (merge/rebase/cherry-pick) is in progress — finish or abort it first".to_string(),
        )),
    }
}
```

A `grep -n "ensure_clean_state"` in `git_service.rs` yields the definition at `:3498` and **only** these call sites:
- `reword_commit` `:3643`
- `drop_commit` `:3702`
- `amend_commit` `:3746`
- `revert_commit` `:3831`

It is **not** called by any of the other worktree/index-mutating functions:
- `switch_branch:382` (no `repo.state()` check)
- `merge_branch:1425` / `merge_no_ff:1560` / `merge_squash:1649`
- `delete_branch:1411`
- `execute_clean:3029`
- `discard_file:813`
- `stash:1040`, `stash_drop:1131`
- `commit:968` (builds tree from index and `repo.commit(Some("HEAD"), ...)` with no in-progress check)
- `stage_file:736`, `unstage:750`, `stage_all:777`, `unstage_all:791`
- `git_reset:3173` (only checks dirtiness for hard reset at `:3193-3209`, not `repo.state()`)
- `checkout_commit:4242`

So an operation such as `switch_branch`, `execute_clean`, `stash`, `discard_file`, or a second `merge` can be started while a merge/rebase/cherry-pick is in progress, corrupting the index/worktree and the in-flight operation. (`repo.state()` is exactly what would report `Merge`/`Rebase`/`CherryPick`/`Bisect` in progress.)

### Call chain
Each command in `git.rs` → corresponding `GitService::*`. Only reword/drop/amend/revert transitively guard via `ensure_clean_state`.

### Reproduction
Source-level proof: none of the listed functions reference `repo.state()` or `ensure_clean_state` (verified by grep). Runtime: in a temp repo, start a conflicting `git merge` (state = Merge), then call `GitService::switch_branch` or `execute_clean` — both proceed, mutating the worktree/index mid-merge.

### Fix (smallest correct)
Widen the guard: call `ensure_clean_state(&repo)` at the top of every worktree/index-mutating function (`switch_branch`, `merge_*`, `delete_branch`, `execute_clean`, `discard_file`, `stash`/`stash_drop`, `commit` (with the caveat that committing to *finish* a merge is legitimate), `stage_*`, `git_reset`, `checkout_commit`). Also make `ensure_clean_state` optionally assert a clean working tree (a separate `ensure_no_dirty_worktree`) since its current name over-promises — but be careful: `commit`/`stage` legitimately run on a dirty tree, so the dirtiness check must be opt-in per operation.

Related paths: all the command wrappers that need to surface the new error; `git_cherry_pick`/`git_cherry_pick_range`/`git_rebase` also mutate state and should check.

### Regressions
Over-guarding breaks legitimate flows (e.g. `commit` during a merge to conclude it; `stage` during conflict resolution). The guard must be operation-aware: "no other op in progress" vs "may legitimately continue this op".

### Regression test
Temp repo: put it into a Merge (and separately Rebase) state, then assert `switch_branch`, `execute_clean`, `discard_file`, `delete_branch` all return an error mentioning the in-progress operation, while `commit`/`stage` during conflict resolution still work where intended.

### Dependencies
Provides the guard used by GIT-5's rewrite functions; must be widened together with the GIT-5 fix. Exposed by GIT-1.

---

## Appendix — Reproductions run during this audit

All under `/tmp` throwaway repos; the real repo was never touched.

1. **GIT-5 drop content bug** (`/tmp/gitreval.npqdbH`): linear history Initial→first(a.txt)→second(b.txt)→third(c.txt); replay-drop of `second` per the code's algorithm keeps `b.txt` at HEAD (`ls-tree` = a.txt b.txt c.txt init.txt). Demonstrated.
2. **GIT-4 branch delete semantics** (same repo): `git branch -d feature` (unmerged) errors "not fully merged"; `git branch -D feature` (= `Branch::delete`) deletes. Demonstrated.
3. **GIT-2 conflicted merge + hard-reset abort** (`/tmp/gitreval2.dKpzod`): uncommitted edit to `unrelated.txt` is destroyed by `git reset --hard HEAD` after a conflicted merge; `MERGE_HEAD` cleared. Demonstrated.

Commands used are reproducible with any local git; they do not depend on the app.
