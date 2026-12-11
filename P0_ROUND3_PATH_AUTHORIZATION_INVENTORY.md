# P0 Round 3 — Path Authorization Inventory (F-6)

Branch `p0-remediation-round2`, HEAD `a1c1ebb5e5e57890f273075fb98ed152aa14271d`.
Scope: every Tauri command that accepts a renderer-supplied path-like argument
(`path`, `repo`, `cwd`, `dir`, `file`, `file_path`, `workspace`, `root`, `folder`,
`project_path`, `target`, `output`, `location`, `worktree`).

Note on the `workspace` token: six task-workspace commands take `workspace_id`, a database
identifier rather than a filesystem path. They match the token set above and appear in the
`EXCEPTION` category because they never use it as a path. Under a strict path-only reading
the headline would be 114 = 108 gated + 6 exceptions, with exactly the same 108 gated
commands; the table lists all 120 so that no command is silently dropped.

## Correction notice (this revision)

The previous revision of this file reported **117 path-argument commands / 106 gated /
11 documented exceptions**. That arithmetic does not reconcile with the current source and
is withdrawn. Re-running the extraction against `src-tauri/build.rs` `APP_COMMANDS` (196
registered commands) and the actual `#[tauri::command]` function bodies gives:

| Quantity | Previous revision | Current source |
|---|---:|---:|
| Path-argument commands | 117 | **120** |
| Gated by a backend authorization boundary | 106 | **108** |
| Documented exceptions | 11 | **12** |
| Sum | 117 | **120** |

Three commands were missing from the previous pass:

* `ai_review_streaming` and `generate_commit_msg` — both are declared **after** an in-file
  `#[cfg(test)] mod` in `src-tauri/src/commands/ai_review.rs` (line 129), so an extractor
  that truncated at the first test module never saw them.
* `terminal_open` — its `#[tauri::command]` attribute is written across multiple lines,
  which defeated the earlier single-line attribute regex.

All three are gated (`validate_review` / `validate_registered_repo_path` / `authorize_cwd`).

The previous "11 documented exceptions" was a **row count, not a command count**: the last
exception row covered two commands (`preflight_task_workspace` and
`list_task_workspace_outcomes`). There are **12** exception commands.

The previous summary-by-mechanism table also summed to 109, not 106; the table below is
mutually exclusive and sums to 108.

## Exact arithmetic

```
196 registered commands
 −76 commands without a path-like argument
 =120 path-argument commands

120 = 108 gated + 12 documented exceptions

108 = 88 hardened in this pass + 20 gated before this pass
 88 = 27 read-only Git + 4 AI + 29 previously validate_repo_path-only + 28 routed-without-validation
 20 = add_project, bulk_import_projects, create_archive, get_gitignore, get_hook_content,
      get_readme_preview, git_index_lock_status, import_workspace, init_git_project,
      list_hooks, list_project_scripts, open_in_finder, open_in_terminal, open_in_vscode,
      read_file_text, save_gitignore, scan_directory_for_repos, terminal_open, toggle_hook,
      write_repo_file_text
```

**Resolution of the "18-command gap".** The earlier report subtracted the 88 hardened
commands from a gated total of 106 and got 18 unexplained commands. With the corrected
gated total of 108 the remainder is **20**, and every one of those 20 is listed above and in
the per-command table (category `PRE-EXISTING`). The three newly discovered commands split
as follows: `ai_review_streaming` and `generate_commit_msg` belong to the 88 (the "4 AI"
category), and `terminal_open` belongs to the 20. No hardened command was missing from the
27/4/29/28 categories; only the inventory denominator was wrong.

## Summary by mechanism (mutually exclusive, sums to 108)

| Mechanism | Commands | Authorization model |
|---|---:|---|
| `validate_registered_repo_path` (direct; read-only + mutators) | 92 | Path must canonicalize inside a project registered in the app database |
| `validate_review` → `validate_registered_repo_path` | 2 | Same check before the diff is read and uploaded |
| `resolve_authorized_dir` (+ `ensure_openable_dir`, `read_regular_file_in_root`) | 4 | Canonical directory inside a registered root; real directory only |
| `read_readme_preview` → `resolve_registered_project_root` + `read_regular_file_in_root` | 1 | Registered root + no-follow read |
| `authorize_cwd` (terminal) | 1 | Registered root; empty cwd → canonical home |
| native root consent (`confirm_project_roots`) | 2 | Renderer path is checked, then the native dialog authorizes registering that exact root |
| backend native picker (`pick_directory` / `pick_workspace_file`) | 3 | Renderer value is only a dialog hint; the selected path is the authorization action |
| `validate_archive_destination` + backend save dialog | 1 | Backend-owned destination; parent canonicalized; symlinks refused |
| `read_repo_file_text` / `write_repo_file` (`O_NOFOLLOW` + dev/ino) | 2 | Registered root + no-follow + post-open identity re-check |
| **Gated total** | **108** | |
| Documented exceptions (no filesystem use of the supplied path) | 12 | See below |

Assignment convention (so the counts are mutually exclusive and reproducible):

* Raw `validate_registered_repo_path(` appears in **93** path-command bodies; `create_archive`
  also validates its repository, but is counted once under the archive row.
* `list_project_scripts` performs its check one level down in
  `list_project_scripts_core` → `resolve_authorized_dir`, so it is counted under that row.
* `import_workspace` calls both `pick_workspace_file` and `confirm_project_roots`; it is
  counted once under the native-picker row (the picker is the authorization action).

Additional (not separate mechanisms): 8 commands pass a **second, repository-relative file
argument** through `resolve_repo_relative` — directly in `blame_file`, `get_file_diff`,
`get_file_diff_stats`, `git_file_history`, `git_stage_file`, `git_unstage_file`, and via the
`dirty_file_target` / `conflict_file_target` helpers in `git_discard_file` /
`git_resolve_conflict`. (`git_apply_patch` derives its targets from patch content through
`patch_targets`, which also rejects paths that escape the repository.)

## Per-command inventory (120 commands)

Columns: `Category` is `FIXED-RO` / `FIXED-AI` / `FIXED-29` / `FIXED-28` (hardened in this
pass), `PRE-EXISTING` (already gated) or `EXCEPTION`. `Evidence` uses
**U** = Rust behavioral test, **I** = Rust integration test, **S** = source inspection.

| Command | Path argument | Provenance | Gate | Effect | Category | Evidence |
|---|---|---|---|---|---|---|
| `add_project` | path | renderer repo path + native consent | canonicalize + is-git-repo, then native root consent (confirm_project_roots) | DB write | PRE-EXISTING | U `add_project_requires_explicit_authorization`, `add_project_rejects_a_non_repository_before_asking` |
| `add_task_workspace_project` | workspace_id | DB workspace id (not a path) | none (documented exception) | DB write | EXCEPTION | S no filesystem use of the path (see exceptions) |
| `ai_review` | path | renderer repo path | validate_review → validate_registered_repo_path | read + diff sent to LLM endpoint | FIXED-AI | S body gate (`validate_review`/`validate_registered_repo_path`); U `an_unregistered_repository_is_refused` |
| `ai_review_streaming` | path | renderer repo path | validate_review → validate_registered_repo_path | read + diff sent to LLM endpoint | FIXED-AI | S body gate (`validate_review`/`validate_registered_repo_path`); U `an_unregistered_repository_is_refused` |
| `analyze_branch_health` | path | renderer repo path | validate_registered_repo_path | read-only (repo) | FIXED-RO | U `an_unregistered_repository_is_refused`; S `read_only_repository_commands_check_the_registered_root` |
| `authorize_operation` | targets, repo | renderer repo path + renderer target list | none (documented exception) | none (native dialog + ticket registration; `std::fs::canonicalize` only) | EXCEPTION | S `canonicalize` at `src-tauri/src/commands/op_manager.rs:89` — stat/readlink only, no open/read/write/exec (see exceptions) |
| `blame_file` | path, file_path | renderer repo path + repo-relative file arg | validate_registered_repo_path | read-only (repo) | FIXED-RO | U `an_unregistered_repository_is_refused`; S `read_only_repository_commands_check_the_registered_root` |
| `bulk_import_projects` | paths | renderer path list + native consent | canonicalize + is-git-repo per path, then native root consent | DB write | PRE-EXISTING | U `import_candidates_must_be_real_git_repositories` + native consent |
| `create_archive` | path | renderer repo path; destination from backend save dialog | validate_registered_repo_path + backend save dialog + validate_archive_destination | file write outside repo (native destination) | PRE-EXISTING | I `archive_tests::*` (9); U `an_unregistered_repository_is_refused` |
| `create_branch` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-28 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `create_custom_command` | project_path | metadata string | none (documented exception) | DB write | EXCEPTION | S no filesystem use of the path (see exceptions) |
| `delete_branch` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-28 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `delete_merged_branches` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-29 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `generate_commit_msg` | path | renderer repo path | validate_registered_repo_path | read + diff sent to LLM endpoint | FIXED-AI | S body gate (`validate_review`/`validate_registered_repo_path`); U `an_unregistered_repository_is_refused` |
| `get_branch_diff` | path | renderer repo path | validate_registered_repo_path | read + diff sent to LLM endpoint | FIXED-AI | S body gate (`validate_review`/`validate_registered_repo_path`); U `an_unregistered_repository_is_refused` |
| `get_branches` | path | renderer repo path | validate_registered_repo_path | read-only (repo) | FIXED-RO | U `an_unregistered_repository_is_refused`; S `read_only_repository_commands_check_the_registered_root` |
| `get_file_diff` | path, file_path | renderer repo path + repo-relative file arg | validate_registered_repo_path | read-only (repo) | FIXED-RO | U `an_unregistered_repository_is_refused`; S `read_only_repository_commands_check_the_registered_root` |
| `get_file_diff_stats` | path, file_path | renderer repo path + repo-relative file arg | validate_registered_repo_path | read-only (repo) | FIXED-RO | U `an_unregistered_repository_is_refused`; S `read_only_repository_commands_check_the_registered_root` |
| `get_gitignore` | path | renderer repo path | validate_registered_repo_path | file read (repo) | PRE-EXISTING | U `gitignore_read_and_write_use_the_validated_path`, `gitignore_read_refuses_a_symlink` |
| `get_hook_content` | path | renderer repo path | validate_registered_repo_path | file read (repo) | PRE-EXISTING | U `hook_reads_refuse_a_symlinked_hook` |
| `get_operation_preview` | targets | renderer target list (not a path) | none (documented exception) | none (pure policy computation) | EXCEPTION | S no filesystem use of the path (see exceptions) |
| `get_project_stats` | path | renderer repo path | validate_registered_repo_path | read-only (repo) | FIXED-RO | U `an_unregistered_repository_is_refused`; S `read_only_repository_commands_check_the_registered_root` |
| `get_readme_preview` | path | renderer repo path | read_readme_preview → resolve_registered_project_root + read_regular_file_in_root | file read (repo) | PRE-EXISTING | U `readme_preview_reads_a_registered_project_root`, `readme_preview_rejects_a_directory_outside_registered_projects`, `readme_preview_refuses_a_symlinked_readme` |
| `get_status` | path | renderer repo path | validate_registered_repo_path | read-only (repo) | FIXED-RO | U `an_unregistered_repository_is_refused`; S `read_only_repository_commands_check_the_registered_root` |
| `git_abort_cherry_pick` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-28 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `git_abort_merge` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-28 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `git_add_remote` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-28 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `git_add_worktree` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-28 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `git_amend_commit` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-29 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `git_apply_patch` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-29 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `git_bisect_bad` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-29 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `git_bisect_good` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-29 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `git_bisect_reset` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-29 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `git_bisect_start` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-29 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `git_bisect_status` | path | renderer repo path | validate_registered_repo_path | read-only (repo) | FIXED-RO | U `an_unregistered_repository_is_refused`; S `read_only_repository_commands_check_the_registered_root` |
| `git_check_patch` | path | renderer repo path | validate_registered_repo_path | read-only (temp patch + apply --check) | FIXED-RO | U `an_unregistered_repository_is_refused`; S `read_only_repository_commands_check_the_registered_root` |
| `git_checkout_commit` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-29 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `git_cherry_pick` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-29 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `git_cherry_pick_continue` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-28 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `git_cherry_pick_range` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-29 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `git_clean_execute` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-29 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `git_clean_preview` | path | renderer repo path | validate_registered_repo_path | read-only (dry run) | FIXED-RO | U `an_unregistered_repository_is_refused`; S `read_only_repository_commands_check_the_registered_root` |
| `git_commit` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-28 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `git_compare_branches` | path | renderer repo path | validate_registered_repo_path | read-only (repo) | FIXED-RO | U `an_unregistered_repository_is_refused`; S `read_only_repository_commands_check_the_registered_root` |
| `git_create_patch` | path | renderer repo path | validate_registered_repo_path | read-only (format-patch to stdout) | FIXED-RO | U `an_unregistered_repository_is_refused`; S `read_only_repository_commands_check_the_registered_root` |
| `git_create_tag` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-28 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `git_delete_remote_branch` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-29 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `git_delete_tag` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-28 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `git_discard_file` | path, file | renderer repo path + repo-relative file arg | validate_registered_repo_path | git mutation | FIXED-29 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `git_drop_commit` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-29 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `git_fetch` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-29 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `git_file_history` | path, file_path | renderer repo path + repo-relative file arg | validate_registered_repo_path | read-only (repo) | FIXED-RO | U `an_unregistered_repository_is_refused`; S `read_only_repository_commands_check_the_registered_root` |
| `git_get_files` | path | renderer repo path | validate_registered_repo_path | read-only (repo) | FIXED-RO | U `an_unregistered_repository_is_refused`; S `read_only_repository_commands_check_the_registered_root` |
| `git_get_log` | path | renderer repo path | validate_registered_repo_path | read-only (repo) | FIXED-RO | U `an_unregistered_repository_is_refused`; S `read_only_repository_commands_check_the_registered_root` |
| `git_get_reflog` | path | renderer repo path | validate_registered_repo_path | read-only (repo) | FIXED-RO | U `an_unregistered_repository_is_refused`; S `read_only_repository_commands_check_the_registered_root` |
| `git_get_staged_diff` | path | renderer repo path | validate_registered_repo_path | read-only (repo) | FIXED-RO | U `an_unregistered_repository_is_refused`; S `read_only_repository_commands_check_the_registered_root` |
| `git_index_lock_status` | path | renderer repo path | validate_registered_repo_path | read-only (.git/index.lock stat) | PRE-EXISTING | U `index_lock_diagnostic_reports_without_removing_a_recent_lock` |
| `git_init_submodules` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-28 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `git_list_conflicts` | path | renderer repo path | validate_registered_repo_path | read-only (repo) | FIXED-RO | U `an_unregistered_repository_is_refused`; S `read_only_repository_commands_check_the_registered_root` |
| `git_list_remotes` | path | renderer repo path | validate_registered_repo_path | read-only (repo) | FIXED-RO | U `an_unregistered_repository_is_refused`; S `read_only_repository_commands_check_the_registered_root` |
| `git_list_submodules` | path | renderer repo path | validate_registered_repo_path | read-only (repo) | FIXED-RO | U `an_unregistered_repository_is_refused`; S `read_only_repository_commands_check_the_registered_root` |
| `git_list_tags` | path | renderer repo path | validate_registered_repo_path | read-only (repo) | FIXED-RO | U `an_unregistered_repository_is_refused`; S `read_only_repository_commands_check_the_registered_root` |
| `git_list_worktrees` | path | renderer repo path | validate_registered_repo_path | read-only (repo) | FIXED-RO | U `an_unregistered_repository_is_refused`; S `read_only_repository_commands_check_the_registered_root` |
| `git_log` | path | renderer repo path | validate_registered_repo_path | read-only (repo) | FIXED-RO | U `an_unregistered_repository_is_refused`; S `read_only_repository_commands_check_the_registered_root` |
| `git_merge_continue` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-28 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `git_operation_state` | path | renderer repo path | validate_registered_repo_path | read-only (repo) | FIXED-RO | U `an_unregistered_repository_is_refused`; S `read_only_repository_commands_check_the_registered_root` |
| `git_prune_worktrees` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-29 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `git_pull` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-29 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `git_push` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-29 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `git_push_tag` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-28 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `git_rebase` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-29 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `git_rebase_abort` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-28 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `git_rebase_continue` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-28 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `git_rebase_skip` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-28 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `git_remove_remote` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-29 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `git_remove_worktree` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-28 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `git_reset` | path, target | renderer repo path + renderer ref/target (not a path) | validate_registered_repo_path | git mutation | FIXED-29 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `git_resolve_conflict` | path, file_path | renderer repo path + repo-relative file arg | validate_registered_repo_path | git mutation | FIXED-29 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `git_revert_abort` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-28 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `git_revert_commit` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-29 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `git_revert_continue` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-28 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `git_reword_commit` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-29 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `git_set_remote_url` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-29 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `git_squash_commits` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-29 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `git_stage_all` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-28 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `git_stage_file` | path, file | renderer repo path + repo-relative file arg | validate_registered_repo_path | git mutation | FIXED-28 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `git_stash` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-28 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `git_stash_apply` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-28 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `git_stash_drop` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-28 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `git_stash_list` | path | renderer repo path | validate_registered_repo_path | read-only (repo) | FIXED-RO | U `an_unregistered_repository_is_refused`; S `read_only_repository_commands_check_the_registered_root` |
| `git_stash_pop` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-29 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `git_stash_show` | path | renderer repo path | validate_registered_repo_path | read-only (repo) | FIXED-RO | U `an_unregistered_repository_is_refused`; S `read_only_repository_commands_check_the_registered_root` |
| `git_unstage_all` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-28 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `git_unstage_file` | path, file | renderer repo path + repo-relative file arg | validate_registered_repo_path | git mutation | FIXED-28 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `git_update_submodule` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-28 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `import_workspace` | file_path | renderer hint only → native file picker | backend pick_workspace_file + confirm_project_roots | DB write | PRE-EXISTING | U `workspace_import_requires_authorization_for_its_folders` |
| `init_git_project` | path | renderer hint only → native directory picker | backend pick_directory + OpKind::InitProject lock | git mutation (git init) + DB write | PRE-EXISTING | U `init_git_project_core_initializes_only_the_picked_directory`; routed `OpKind::InitProject` |
| `list_hooks` | path | renderer repo path | validate_registered_repo_path | file read (repo) | PRE-EXISTING | U `hook_reads_refuse_a_symlinked_hook`, `hook_resolution_refuses_a_symlinked_hooks_directory` |
| `list_project_scripts` | path | renderer repo path | resolve_authorized_dir + read_regular_file_in_root | file read (repo) | PRE-EXISTING | U `list_project_scripts_rejects_paths_outside_registered_projects`, `list_project_scripts_refuses_a_symlinked_package_json` |
| `list_reviews` | path | DB lookup key | none (documented exception) | DB read | EXCEPTION | S no filesystem use of the path (see exceptions) |
| `list_task_workspace_outcomes` | workspace_id | DB workspace id (not a path) | none (documented exception) | DB read | EXCEPTION | S no filesystem use of the path (see exceptions) |
| `log_operation` | project_path | audit-log label | none (documented exception) | audit log write | EXCEPTION | S no filesystem use of the path (see exceptions) |
| `merge_branch` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-28 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `open_in_finder` | path | renderer repo path | resolve_authorized_dir + ensure_openable_dir | OS reveal (Finder) | PRE-EXISTING | U `open_targets_refuse_a_symlink_that_escapes_the_project`, `opening_a_path_never_executes_a_file_inside_it` |
| `open_in_terminal` | path | renderer repo path | resolve_authorized_dir + ensure_openable_dir | process execution (Terminal) | PRE-EXISTING | U `open_targets_must_be_directories_inside_a_registered_project`, `open_targets_reject_traversal_and_empty_paths` |
| `open_in_vscode` | path | renderer repo path | resolve_authorized_dir + ensure_openable_dir | process execution (VS Code) | PRE-EXISTING | U `opening_a_path_never_executes_a_file_inside_it` |
| `preflight_task_workspace` | workspace_id | DB workspace id (not a path) | none (documented exception) | DB read + read-only git | EXCEPTION | S no filesystem use of the path (see exceptions) |
| `read_file_text` | project_path, file | renderer repo path | read_repo_file_text (registered root, O_NOFOLLOW, dev/ino) | file read (repo) | PRE-EXISTING | U `reads_and_writes_files_inside_a_registered_project`, `rejects_symlink_escape_from_a_malicious_repository` |
| `refresh_project` | path | renderer repo path | validate_registered_repo_path | read-only (repo) + DB activity update | FIXED-RO | U `an_unregistered_repository_is_refused`; S `read_only_repository_commands_check_the_registered_root` |
| `remove_task_workspace_project` | workspace_id | DB workspace id (not a path) | none (documented exception) | DB write | EXCEPTION | S no filesystem use of the path (see exceptions) |
| `reorder_task_workspace_entries` | workspace_id | DB workspace id (not a path) | none (documented exception) | DB write | EXCEPTION | S no filesystem use of the path (see exceptions) |
| `save_gitignore` | path | renderer repo path | validate_registered_repo_path | file write inside repo (.gitignore, atomic rename) | PRE-EXISTING | U `gitignore_write_refuses_a_symlink_and_leaves_the_target_untouched`, `gitignore_read_and_write_use_the_validated_path` |
| `scan_directory_for_repos` | path | renderer hint only → native directory picker | backend pick_directory + scan_for_repos (canonical, inside root) | read-only (filesystem scan) | PRE-EXISTING | U `scan_finds_repositories_only_inside_the_selected_root`, `scan_never_follows_symlinks_out_of_the_selected_root` |
| `switch_branch` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-29 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `sync_project` | path | renderer repo path | validate_registered_repo_path | git mutation | FIXED-29 | S `mutating_repository_commands_check_the_registered_root`; U `an_unregistered_repository_is_refused` |
| `terminal_open` | cwd | renderer cwd (terminal) | authorize_cwd (registered root; empty → canonical home) | process execution (PTY spawn) | PRE-EXISTING | U `owner_window_can_write_but_another_trusted_window_cannot`, `authorize_cwd_accepts_a_registered_project_and_its_subdirectories` |
| `toggle_hook` | path | renderer repo path | validate_registered_repo_path | file rename inside .git/hooks | PRE-EXISTING | U `hook_reads_refuse_a_symlinked_hook`, `hook_resolution_refuses_a_symlinked_hooks_directory` |
| `update_task_workspace_entry` | workspace_id | DB workspace id (not a path) | none (documented exception) | DB write | EXCEPTION | S no filesystem use of the path (see exceptions) |
| `upsert_git_credential` | project_path | metadata key (secret → Keychain) | none (documented exception) | Keychain write + DB write | EXCEPTION | S no filesystem use of the path (see exceptions) |
| `write_repo_file_text` | project_path, file | renderer repo path | write_repo_file (registered root, O_NOFOLLOW, dev/ino) | file write inside repo | PRE-EXISTING | U `reads_and_writes_files_inside_a_registered_project`, `refuses_to_create_new_files` |

## Documented exceptions (12 commands)

Each of these accepts a path-like parameter but never opens, reads, writes or executes that
value as a filesystem path. Category `EXCEPTION`; no gate is applied by design.

| Command | Path argument | Why no filesystem authorization is applied |
|---|---|---|
| `add_task_workspace_project` | `workspace_id` | Database identifier, not a path. |
| `remove_task_workspace_project` | `workspace_id` | Database identifier, not a path. |
| `reorder_task_workspace_entries` | `workspace_id` | Database identifier, not a path. |
| `update_task_workspace_entry` | `workspace_id` | Database identifier, not a path. |
| `preflight_task_workspace` | `workspace_id` | Database identifier; it only reads stored workspace rows and runs read-only Git queries on the stored project paths. |
| `list_task_workspace_outcomes` | `workspace_id` | Database identifier; reads stored outcomes. |
| `create_custom_command` | `project_path` (optional) | Stored as command metadata only; never opened or executed. |
| `upsert_git_credential` | `project_path` | Metadata key for a credential row; the secret goes to the OS Keychain. No filesystem access. |
| `list_reviews` | `path` | Database lookup key only (`get_reviews_for_project`); no filesystem access. |
| `log_operation` | `project_path` | Audit-log label. Deliberately never fails — failing an audit write would lose evidence. |
| `authorize_operation` | `repo`, `targets` | Inactive ticket API (F-4): calls `std::fs::canonicalize(&repo)` (`commands/op_manager.rs:89`, stat/readlink only) and shows a native dialog, but registers a ticket no command consumes; not reachable from the current frontend. Documented residual R-01. |
| `get_operation_preview` | `targets` | Pure `operation_policy::policy` computation; no filesystem access. |

## Category reconciliation with the acceptance matrix

| Acceptance-matrix category | Count | Meaning | Evidence |
|---|---:|---|---|
| 27 read-only Git commands | 27 | Path gate added at body start | U helper test + S inventory test |
| 4 AI commands | 4 | Gate before diff read / LLM upload | S body gate + U helper test |
| 29 previously `validate_repo_path`-only mutators | 29 | Registration gate added, inner validation kept | U helper test + S inventory test |
| 28 routed mutators with no path validation | 28 | Registration gate added; stage/unstage confine `file` | U helper test + S inventory test |
| **Hardened in this pass** | **88** | | |
| Pre-existing gated commands | 20 | Gated before this pass (P0-1/P0-2/P1 work) | per-command tests listed in the table |
| **Gated total** | **108** | | |
| Documented exceptions | 12 | No filesystem effect | S (this file) |
| **Path-argument total** | **120** | | |

## OpManager routing totals (verified from call sites)

| Quantity | Value | Call-site evidence |
|---|---:|---|
| Registered commands | 196 | `src-tauri/build.rs` `APP_COMMANDS`; `src-tauri/src/lib.rs` `generate_handler!` |
| GIT classification entries | 68 | `P0_ROUND3_SECURITY_INVENTORY.md` §GIT (routed Git mutations + 2 read-only entries) |
| Routed GIT commands | 66 | 68 − `refresh_project`, `git_create_patch` (both read-only) |
| Non-routed GIT entries | 2 | `refresh_project`, `git_create_patch` |
| Routed outside the GIT class | 2 | `init_git_project` (direct `ops.run(OpKind::InitProject, …)` at `src-tauri/src/commands/projects.rs:656`), `save_gitignore` (`run_op(OpKind::SaveGitignore, …)` at `src-tauri/src/commands/git.rs:3354`) |
| **Total routed commands** | **68** | 66 + 2 |

Mechanism split of the 68 routed commands (exclusive, counted per command body):
`run_op` 40 (39 GIT + `save_gitignore`), `run_op_as` 4, `run_op_opts` 6,
`run_repo_scoped_op` 9 (family total 59), `run_batch_locked` 6 (`fetch_all`, `pull_all`,
`pull_behind`, `push_ahead`, `push_all`, `sync_all`), `run_multi_with_env` 2
(`execute_task_workspace_plan`, `git_auto_fetch_all`), direct `ops.run` 1 (`init_git_project`,
written as a multi-line `ops\n.run(...)` at `projects.rs:652-666`). The tray helper
`run_batch_sync` (`git.rs:2146`) is a 7th `run_batch_locked` **call site** but not a command.
The two batch fan-outs
`execute_task_workspace_plan` and `git_auto_fetch_all` are **inside** the GIT class, which is
why they are not part of the "+2 outside GIT". Tray-menu Git actions
(`src-tauri/src/commands/tray.rs:257-259`) go through `run_batch_sync`
(`src-tauri/src/commands/git.rs:2146`) → `run_batch_locked`, so they are locked too.

### No mutating repository operation outside OpManager

All 128 non-routed commands were scanned for mutating `GitService::` calls (stage, commit,
push/pull/fetch, reset, clean, stash, branch, merge, rebase, revert, cherry-pick, tag,
remote, worktree, submodule, checkout, discard, apply, bisect, prune, init, sync, switch).
The scan produced exactly one hit, `import_workspace` → `init_repo`, which is a body-slicing
artifact: the `init_repo` call belongs to the adjacent `init_git_project_core` helper, which
runs inside `OpKind::InitProject` via `ops.run` (`projects.rs:656`). Every other non-routed
command only:

* reads Git state (`get_*`, `git_get_*`, `git_list_*`, `git_log`, `blame_file`, previews, `git_check_patch`);
* writes app metadata / the app database (`add_project`, `bulk_import_projects`, `import_workspace`, task-workspace commands, custom commands, credentials, reviews, audit log);
* reads a file inside a registered project (`get_gitignore`, `get_hook_content`, `list_hooks`, `get_readme_preview`, `read_file_text`, `list_project_scripts`);
* writes a file inside a registered project (`save_gitignore`, `toggle_hook`, `write_repo_file_text` — all gated; the first two also routed);
* writes outside the repository through the backend save dialog (`create_archive`);
* launches a process on a validated directory (`open_in_terminal`, `open_in_finder`, `open_in_vscode`, `terminal_open`).

Filesystem writes that are *not* Git mutations: `save_gitignore` and `toggle_hook` are routed
through `OpKind::SaveGitignore` / `OpKind::ToggleHook`; `write_repo_file_text` is not routed
but is gated by `write_repo_file` (`O_NOFOLLOW`, registered root, dev/ino re-check).

## Limitations of this evidence

* The 88 hardened commands are proven by one behavioral helper test
  (`path_boundary_tests::an_unregistered_repository_is_refused`, which exercises the shared
  helper against a real registered/unregistered repository pair) plus source-level inventory
  tests that assert every listed command body contains the gate. There is no per-command
  behavioral fixture for all 88; building one git fixture per mutator was out of scope.
  This is recorded as U + S, not as 88 independent behavioral tests.
* The 20 pre-existing gated commands have individual behavioral tests for the subsets listed
  in the table (archive, gitignore, hooks, README, scripts, scan, open, add/import/init,
  terminal, index lock); the remaining ones are gated by the same shared helpers.
* The 12 exceptions rely on source inspection (the path value is never used as a filesystem
  path). `log_operation` intentionally cannot fail.
* `import_projects` (and the group/project import inside `import_all_settings`) accepts
  payload-embedded paths rather than a top-level path argument, so it is not in the 120 by
  this signature-level definition. It is still authorized: `plan_import_targets` canonicalizes
  each candidate and `confirm_project_roots` requires native consent before registration.
* `authorize_operation` is an exception in the sense that it never opens the path; it does call
  `std::fs::canonicalize` (stat/readlink only), and the ticket it registers is consumed by no
  command (F-4, residual R-01). Native confirmation inside `OpManager::execute` is the
  enforced boundary.
* Runtime GUI command availability is NOT_VERIFIABLE in this environment.
