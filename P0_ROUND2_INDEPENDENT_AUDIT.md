# Git Switcher — P0 Remediation Round 2 Independent Final Audit

Adversarial, independent verification of the "SAFE TO MERGE" claim in
`P0_REMEDIATION_REPORT.md`. This audit trusts no report wording; every status below is
backed by current source, a genuinely exercising test, or an empirical reproduction in an
isolated `/tmp` repository. The original `P0_INDEPENDENT_AUDIT.md` is the primary baseline.

No production code, test, or report was modified. No commit, merge, reset, clean, stash,
checkout, or discard was performed. No real credential was read or printed.

---

## 1. Repository integrity and baseline

| Item | Value |
|---|---|
| Branch | `p0-remediation-round2` |
| HEAD | `a1c1ebb5e5e57890f273075fb98ed152aa14271d` (a1c1ebb) |
| Staged diff | 0 files |
| Unstaged diff | `46 files changed, 10439 insertions(+), 2066 deletions(-)` |
| Status counts | 1 deleted + 45 modified + 15 untracked |
| Untracked reports | `P0_ACCEPTANCE_MATRIX.md`, `P0_COMMAND_SECURITY_INVENTORY.md`, `P0_DESIGN_REVIEW.md`, `P0_FINAL_IMPLEMENTATION_PLAN.md`, `P0_FIX_DESIGN.md`, `P0_IMPLEMENTATION_REPORT.md`, `P0_INDEPENDENT_AUDIT.md`, `P0_REMEDIATION_ACCEPTANCE_MATRIX.md`, `P0_REMEDIATION_REPORT.md`, `P0_REVALIDATION_REPORT.md`, plus `.revalidation/` |
| Untracked source | `src-tauri/src/commands/op_manager.rs`, `src-tauri/src/services/credential_store.rs`, `src-tauri/src/services/op_manager.rs`, `src/lib/capabilities.test.ts` |

All prior assessment documents remain present and byte-intact; none were overwritten. The
tree is the remediation tree produced in the prior round; this audit left it untouched.
No new dependency was introduced (Cargo.toml/lock and package manifests were not changed by
this audit).

---

## 2. Executive verdict

**NOT SAFE TO MERGE.**

The Round 2 work is substantial and much of it is genuinely correct: the real macOS Keychain
backend is now selected and passes live separate-`Entry` tests, cherry-pick/merge/revert/
drop-commit/branch-delete/fast-forward now operate on real Git state, the LLM client pins DNS
validated addresses and ignores proxy environment variables, and the operation lifecycle now
has honest terminal-state accounting with genuine behavioral tests. The previously reported
headline blockers are largely closed.

However, the "SAFE TO MERGE" conclusion is not supported by the evidence, for four independent
reasons:

1. **An original arbitrary-file-overwrite residual was not fixed.** `create_archive` accepts
   any absolute, writable, non-`.git` path — the added validator *explicitly permits* an
   out-of-repo target, and a test codifies that behaviour. The validator's own comment names
   `~/.ssh/authorized_keys` as the unstopped attack. (C-4, NOT_FIXED.)
2. **Two new regressions were introduced and are undisclosed.** (a) `git_clear_stale_index_lock`
   can delete a lock held by a *concurrently running* external `git` process, reproducibly
   causing index corruption (F-10). (b) `set_llm_api_key_with` overwrites the existing Keychain
   entry *before* verification and deletes it on verification failure, destroying a previously
   valid key with the UI still reporting "has key" (A4).
3. **Material claims in the remediation report are false.** The "seven non-cooperative workers
   marked `.non_cancellable()`" claim is false (six exist; a 39-command body still ignores the
   token); the terminal IPC is claimed to be scoped to a trusted window when both windows get
   every command; the report's keyring mechanism explanation names the wrong framework version;
   the ACL grant count is wrong (193, not 189). Eight `gate_e2_tests` and the manifest/capability
   tests are source-text assertions, not behavioral evidence of runtime authorization.
4. **Backend execution is repeatedly presented as backend authorization.** A compromised
   renderer can delete projects/groups/credentials, launch external processes, and replace the
   LLM key with no backend native confirmation, because every command is granted to both
   webviews and the renderer is fully trusted.

Re-classification of the original 17 findings: **VERIFIED_FIXED 11, PARTIALLY_FIXED 6,
NOT_FIXED 0, NOT_VERIFIABLE 0.** The improvement is real, but six findings remain partial and
new P0 issues offset the gain.

---

## 3. Original finding-by-finding classification (primary baseline: `P0_INDEPENDENT_AUDIT.md`)

For each: previous failure mechanism → current source/function → genuinely exercising test →
remaining attack path → final classification.

| ID | Previous failure mechanism | Current implementation (file:fn) | Test & genuine? | Remaining path | Classification |
|---|---|---|---|---|---|
| GIT-1 Destructive auth | Only ~10 commands gated; renderer-only confirms | 65 commands route via `run_op`/`run_op_opts`/`run_repo_scoped_op`/`run_batch_locked`/`run_multi_with_env`; native dialog in `OpManager::execute` (`commands/op_manager.rs:31-53`) | `op_manager.rs:2295` destructive-without-ticket asks env; `:2317` denial cancels before registry — genuine. `git.rs:3400+ gate_e2_tests` are source-text only | 5 git/metadata mutators outside OpManager (`git_clear_stale_index_lock`, `toggle_hook`, `init_git_project`, `save_gitignore`, `create_archive`); 39 cancellable commands ignore token; cancel has no ownership check; ticket path dead | PARTIALLY_FIXED |
| GIT-2 Merge conflict data safety | Conflict hard-reset via `abort_to_head`; no CHERRY_PICK_HEAD; FF clobbered untracked | `commit` reads MERGE_HEAD as parents (`git_service.rs:1053-1126`); FF `ensure_no_untracked_overwrites`+`.safe()`+rollback (`git_service.rs:1916-1950`); `abort_to_head` removed repo-wide | `git_service.rs:6131` 2-parent merge (parent_id(1)==feature tip), `:5955`/`:5985` FF untracked — genuine | `commit()` still omits `ensure_clean_state` (pre-existing, low) | VERIFIED_FIXED |
| GIT-3 checkout_commit | Force/discard variant could overwrite worktree | `git_service.rs:4945-4973` `ensure_clean_state`+`ensure_worktree_clean`+`ensure_no_untracked_overwrites`+`.safe()`+`set_head_detached` after success | `:6192` genuine | none material | VERIFIED_FIXED |
| GIT-4 Branch deletion | Unborn HEAD `_ => true` deleted unmerged branch | `git_service.rs:1822-1874` fail-closed on `(None,Some)`/`(_,None)` unless explicit force | `:6022`/`:6060` genuine | none material | VERIFIED_FIXED |
| GIT-5 drop_commit | Merge commit inside range flattened | `git_service.rs:4319-4429` revwalks `target..HEAD`, refuses any `parent_count()>1`; no unconditional rebase abort | `:6080` genuine | none material | VERIFIED_FIXED |
| GIT-6 Clean-state guards | Invisible cherry-pick state; stale index.lock; checkout under rebase | `ensure_clean_state` on all mutators incl. `checkout_commit`; `index_lock_status`/`clear_stale_index_lock` primitives; `GIT_EDITOR` set; process-group kill | `:6192`, `:6266` genuine | **F-10:** clearing a lock held by a live external `git` (GIT_DIR cwd outside repo) corrupts index — reproducibly demonstrated; TOCTOU between active-check and remove | PARTIALLY_FIXED |
| SEC-1 Keychain storage | keyring no `apple-native` → mock → key destroyed | `Cargo.toml:63-66` macOS target `features=["apple-native"]`; real backend resolved (`cargo tree`: security-framework 3.7.0); no `set_default_credential_builder` override | `credential_store.rs:312-408` 13 real macOS Keychain tests incl. separate-`Entry` round trip — **13/13 pass** with real backend | non-macOS targets still mock (out of scope) | VERIFIED_FIXED |
| SEC-2 Plaintext fallback | Secret in 0644 SQLite; silent migration success | Real Keychain default; degraded mode 0600 tempfile retained in registry, purged on CRUD + `RunEvent::Exit`; migration write→verify→clear with plaintext preserved on every failure | `migration_*`, `settings_json_is_owner_only`, `pre_existing_loose_permissions_are_tightened` pass | import Keychain delete skipped when unavailable → orphaned live secret (hygiene) | VERIFIED_FIXED |
| SEC-3 Secret over IPC | `get_settings` returned raw `llm.api_key`; last-4 leak | `RedactedSettings` Serialize strips `llm.api_key`, adds `has_api_key`; `GitCredential.secret` `#[serde(skip)]`; `get_llm_api_key` returns status only | `git_credential_serialization_never_contains_the_secret` passes | none material | VERIFIED_FIXED |
| SEC-4 SSRF | No DNS pinning; no `.no_proxy()`; redirects followed | `llm_service.rs:976-995 build_pinned_client` `.resolve_to_addrs` + `.no_proxy()` + `redirect::none()`; per-request revalidation; host never rewritten (SNI intact); bounded DNS/body; classifier gaps closed | `rebinding_never_reaches_the_second_answer`, pinned-set, proxy-control, streaming all genuine | **B4:** `import_all_settings` can silently repoint `llm.endpoint` to any valid public HTTPS endpoint with no endpoint-specific confirmation (local-network flag is forced false); key is deleted first so no old-key exfiltration | PARTIALLY_FIXED |
| SEC-5 Capabilities/runtime | `$HOME/**` fs scope; shell plugin; no app ACL | `build.rs:15-216` app manifest (193 commands, 193 allow+193 deny); `default.json` no fs/shell grants, no `$HOME`; plugin init removed from `lib.rs:95-120`; CSP `form-action 'self'` added | `capabilities.test.ts` + fresh build verify manifest/config — **static only**; compiled ACL confirms 193/193 | Both windows receive all commands; no capability split; live GUI denied-invoke never exercised; WebKit ignores `navigate-to` → navigation exfiltration residual | PARTIALLY_FIXED |
| SEC-6 Unsafe HTML | Raw HTML sinks | `escapeHtml` first, then span insertion in all 3 sinks; no raw `href`/`src`/eval sinks | prior audit verified; unchanged this round | OSC-8/`navigate-to` residual disclosed | VERIFIED_FIXED |
| OPS-1 Lifecycle | `?`-returns leaked active_ops; no terminal event guarantee; nested deadlock | `op_manager.rs` `TerminalGuard` single-terminal-transition, `catch_unwind` panic cleanup, `nested_run_check`, timeout keeps lock (`TimedOutStillRunning`) | 36 genuine behavioral tests incl. `timeout_keeps_the_repo_fenced_until_the_worker_stops`, `*_emits_exactly_one_terminal_event` | wedged worker fenced forever (availability, disclosed) | VERIFIED_FIXED |
| OPS-2 Cancellation | cancel reported success after completion; errors masked | `execute` maps Done(Ok)+cancel → `SucceededDespiteCancel`; `is_worker_reported_cancellation` for errors; `run_with_timeout` checks `try_wait()` before cancel flag; `CancelOutcome` honest | `op_manager.rs:2154`/`:2184` genuine | 39 production workers still `move |_cancel|` ignoring token (only 6 marked `.non_cancellable()`); `cancel_git_op` has no ownership check | PARTIALLY_FIXED |
| TERM-1 Reaping | 60s give-up zombie; EINTR treated as EOF; stale PID | `mark_exited`/`reap_idle`/`kill_all`/`close` take sessions out + set `meta.exited`; `group_is_ours` validates start_time; `reap_once` Err→false; pending-reap registry | 35 terminal tests genuine; `35/35 pass`; decoy PID-reuse tests `:2246-2299` | pending reap only retries once, no re-signal; `close(id)` twice won't re-drain | VERIFIED_FIXED |
| TERM-2 Global mutex | `entries` held across blocking kill/write | `kill_all`/`close`/`reap_idle` release lock before terminate; `write`/`resize` clone `Arc` out of lock; `spawn_blocking` for async terminal cmds | `:2620-2649` (<300ms list during close), `:2653-2693` (4 writers×200 + close) genuine | none material | VERIFIED_FIXED |
| TERM-3 Descendants on exit | Only direct child killed; reparented descendants survive | `signal_group_and_descendants` `killpg` after identity guard; SIGTERM→400ms→SIGKILL→1500ms reap; panic hook emergency cleanup | `:2445-2523` real `sleep 300 &`+`nohup &` test genuine | descendant calling `setsid()` itself escapes group+ppid tree; no SIGKILL/SIGSEGV/abort handler (source honest) | PARTIALLY_FIXED |

**Tally:** VERIFIED_FIXED 11 · PARTIALLY_FIXED 6 · NOT_FIXED 0 · NOT_VERIFIABLE 0
(prior audit: VERIFIED_FIXED 3 · PARTIAL 12 · NOT_FIXED 2).

---

## 4. New residual-risk assessment

Original 65 residuals: the large majority in the five closed blocker families are now fixed
(SEC-1/2/3, DNS pinning, GIT data safety, terminal reaping/locking). The still-open residuals,
plus newly introduced ones, are listed here with IDs used in the detailed sections.

| # | Residual | Area | Status |
|---|---|---|---|
| R-1 | `create_archive` arbitrary out-of-repo overwrite; validator test codifies unsafe behavior | C-4 | NOT_FIXED |
| R-2 | `git_clear_stale_index_lock` deletes a live external git's lock → index corruption (reproduced) | F-10 | NOT_FIXED |
| R-3 | `set_llm_api_key_with` destroys previous valid key on verification failure | A4 | NOT_FIXED |
| R-4 | `import_all_settings` silently repoints LLM endpoint without confirmation | B4 | PARTIALLY_FIXED |
| R-5 | 39 `move |_cancel|` workers ignore cancellation; only 6 marked non-cancellable | G5/G6 | NOT_FIXED |
| R-6 | Five git/metadata mutators outside OpManager; ticket path dead; unauthenticated cancel | G2/G4/G9 | PARTIALLY_FIXED |
| R-7 | Terminal IPC scoped to both windows, not a trusted subset; arbitrary PTY write = RCE | I-5/E4/D-7 | NOT_FIXED |
| R-8 | `get_hook_content`/`toggle_hook`/`save_gitignore` read/write any git repo, follow final-component symlinks | C-1/C-2/C-3 | PARTIALLY_FIXED |
| R-9 | Unvalidated renderer-path FS commands: `get_readme_preview`, `scan_directory_for_repos`, `list_project_scripts`, `import_workspace`, `init_git_project`, `list_hooks` | C-5/C-8 | NOT_FIXED |
| R-10 | DB/credential/process-launch commands lack backend native confirmation | E1/E2/E5 | NOT_FIXED |
| R-11 | Empty cwd → home directory with no root check; descendant `setsid()` escapes kill | D-4/H-2 | PARTIALLY_FIXED |
| R-12 | Live GUI authorization and real TLS handshake never exercised | I-6, D1 | NOT_VERIFIABLE |
| R-13 | `has_api_key` over-reports when Keychain entry missing | B5 | PARTIALLY_FIXED (minor) |
| R-14 | `authorize_cwd` root set widenable by renderer via `add_project`/`bulk_import_projects` | C-6/E1 | PARTIALLY_FIXED |

---

## 5. Detailed verification by section

### A. Keychain and secrets (fa-a, independently re-run)

- **apple-native selected — VERIFIED_FIXED.** `Cargo.toml:41` plain `keyring = "3"` plus
  `:63-66` `[target.'cfg(target_os = "macos")'.dependencies] keyring = { version = "3",
  features = ["apple-native"] }`. `cargo tree -e features -p keyring` shows
  `security-framework v3.7.0`; no `set_default_credential_builder` override exists. The
  report's `:16` claim that "keyring 3.6.3 pins the older 2.x/0.9.x line" is factually wrong
  (3.7.0 is resolved for macOS; 2.11.1 is the iOS line), though its conclusion is right.
- **Real separate-Entry Keychain tests — VERIFIED_FIXED.** `credential_store.rs:312-408`
  `mod macos_keychain`: `real_keychain_round_trip_through_separate_entries` uses a brand-new
  reader `Entry`, a third deleter, and a fourth verifier. Command `cargo test ... keychain
  -- --nocapture` → **13 passed, 0 failed, 0 ignored**. FakeBackend tests do not substitute for
  these; these are real.
- **Failed migration preserves original — VERIFIED_FIXED.** `credential_store.rs:123-159`,
  `settings.rs:215-261`; tests assert DB/JSON secret non-empty after failure.
- **Failed `set_llm_api_key` — PARTIALLY_FIXED / new P0.** `settings.rs:266-297
  set_llm_api_key_with`: `store.write(key)?` at `:274` overwrites the existing entry before
  verification; mismatch/error branches `:277-290` call `let _ = store.delete()` on the now-new
  key, so the old key is unrecoverable while `RedactedSettings::has_api_key` still reports true.
  The test `set_api_key_verifies_through_a_separate_entry` uses plaintext-mode FakeBackend
  (`store_with("sk-old", false)`) and does **not** exercise the overwrite-then-delete path.
  Frontend `LlmSettings.tsx:114-155` amplifies: `setLlmApiKey` is called at `:127` *before*
  `updateSettings` at `:147`; cancelling the network-change dialog leaves the new key written
  and the endpoint unchanged.
- **Restart recoverability — VERIFIED_FIXED** (`lib.rs:58-71` startup migration, idempotent).
- **Keychain delete failure keeps DB row — VERIFIED_FIXED** (`credentials.rs:136-152`).
- **No secret over IPC/logs/env/tempfiles — VERIFIED_FIXED.** `#[serde(skip)] secret`,
  `RedactedSettings`, `strip_secret_patch_members`, `get_llm_api_key` status-only,
  `askpass_script()` retains only a non-secret 0700 script, `secret_file()` 0600 + registry +
  purge, no secret in argv/env. The one residual is the import-time orphan noted above.

### B. Settings and local-network opt-in (fa-a + lead)

- `confirm_llm_network_change` (`settings.rs:351-384`) is genuinely wired into
  `update_settings:400` and `update_settings_partial:432` **before** `update_all`, calls real
  `show_native_confirm` + `LlmService::validate_config`, and denies → `AppError::Cancelled`.
  `before` is the authoritative `store.get_all()`, so JSON-merge cannot inject a benign
  baseline. Renderer **cannot** silently enable `allow_local_network`, change the endpoint, or
  redirect the stored key via these commands (`ai_review.rs:112-141` also rejects a stored key
  when endpoint differs). These are VERIFIED_FIXED.
- **`import_all_settings` is the gap.** `projects.rs:852-895` forces `allow_local_network=false`
  and validates the config, but never calls `confirm_llm_network_change`; a crafted backup can
  repoint `llm.endpoint` to any valid public HTTPS endpoint without an endpoint-specific
  warning. Local network cannot be enabled via import (blocked), and the old key is deleted
  first, so this is a future-key-redirection risk, not old-key exfiltration. **D1/B4:
  PARTIALLY_FIXED.** The remediation report's `:86` calls native confirmation a "follow-up"
  while marking D1 VERIFIED_FIXED — that admission is now partly stale (the dialog exists for
  settings commands) but accurate for the import path.

### C. Hook content and filesystem (fa-b + lead)

- `get_hook_content` (`git.rs:3377-3391`): `sanitize_hook_name` rejects traversal/separators;
  `resolve_hook_path` canonicalizes the hooks dir and checks the parent. But `validate_repo_path`
  is only `canonicalize()` + `is_git_repo()` — **no registered-project check** — and the final
  component is never canonicalized, so a symlink planted at `.git/hooks/<name>` yields arbitrary
  file read; a `.exists()`→`read_to_string` TOCTOU remains. **PARTIALLY_FIXED.** The remediation
  report does not describe this remediation at all.
- `toggle_hook`, `get_gitignore`/`save_gitignore` share the sanitizer/validator but retain
  the any-git-repo and final-component-symlink gaps; their tests are source-text only.
  **PARTIALLY_FIXED.**
- **`create_archive` — NOT_FIXED (P0).** `git.rs:3112-3155`,
  `validate_archive_output_path:3162-3247` requires absolute/no `..`/existing canonical parent/
  not dir/not symlink/not inside `.git` — but **no check that the output is inside the repo or
  a registered root**. The comment at `:3129-3131` names `~/.ssh/authorized_keys` as the exact
  unstopped attack, and the test `validate_archive_output_rejects_relative_and_parent_traversal`
  asserts `is_ok()` for `/tmp/archive.zip` with repo `/tmp/example-repo`, codifying the unsafe
  behaviour. `git archive --output` overwrites existing regular files.
- `read_file_text`/`write_repo_file_text` — **VERIFIED_FIXED** with a genuine 11-test suite
  (`projects.rs:1203-1378`: traversal, absolute-outside, unregistered root, symlink escape,
  symlinked intermediate dir, no-create, non-regular, post-open swap TOCTOU, O_NOFOLLOW).
  Residual: `add_project`/`bulk_import_projects` let the renderer widen `registered_project_roots`
  with no native confirmation.
- Other unvalidated renderer-path commands (**NOT_FIXED**; report silent): `get_readme_preview`
  (`projects.rs:355-440`), `scan_directory_for_repos` (`:524-562`), `list_project_scripts`
  (`scripts.rs:40-58`), `import_workspace` (`projects.rs:182-202`), `list_hooks`
  (`git.rs:3259-3297`), `init_git_project` (`projects.rs:204-238`).

### D. Terminal IPC trust boundary (fa-c)

- Caller identity — VERIFIED_FIXED: `terminal_open/write/resize/close` take a real
  `tauri::WebviewWindow` injected by Tauri 2.12 IPC context and call
  `assert_trusted_terminal_window` reading `window.label()` against `MAIN_WINDOW_LABEL`/
  `TERMINAL_WINDOW_LABEL`; a renderer-supplied label string is never trusted. Test at `:2785`
  is only string-matching, but the framework injection mechanism is sound by source.
- Startup command inert — VERIFIED_FIXED: `sanitize_command_label:1118-1140` bounds the label
  and rejects control chars; it is stored as metadata, never typed; `open_and_run` is not a
  Tauri command.
- CWD — PARTIALLY_FIXED: `authorize_cwd:1074-1105` canonicalizes and confines to registered
  roots, but empty/whitespace cwd returns `dirs::home_dir()` with no root check.
- Session-id bypass — the window check runs before the id is used (VERIFIED_FIXED), but there is
  no per-session window ownership; both trusted windows share the bundle.
- **Residual RCE from an authorized window — NOT_FIXED.** `terminal_write` writes arbitrary PTY
  bytes; this is inherent to a terminal and is disclosed at `P0_REMEDIATION_REPORT.md:138`.
  The claim that terminal IPC is scoped to a trusted terminal window is false (see I-5).

### E. App database CRUD and the remaining 59 commands (fa-e)

Backend execution ≠ backend authorization. These commands perform actions backend-side but add
no consent or scope check; a compromised renderer can invoke them directly (frontend React
ConfirmDialogs are not a boundary):
- Record deletion without native confirm — `remove_project` (`projects.rs:153`, DB row only),
  `delete_group` (`groups.rs:52`), `clear_notifications` (`notifications.rs:95`), `delete_review`
  (`ai_review.rs:82`), task-workspace/archive/entry deletions (`task_workspaces.rs:129/172`),
  custom-command and run-preset CRUD. **NOT_FIXED** (outside original Git P0 scope, but not safe).
- Credential/secret mutation — `credentials.rs:33/128` storage integrity is genuine, but no
  native confirm on upsert/delete; `settings.rs:456 set_llm_api_key` has no native confirm and
  does not call the network gate. **PARTIALLY_FIXED**.
- Process launching — `open_in_terminal`/`open_in_finder`/`open_in_vscode` (`projects.rs:313/
  465/491`) spawn on a renderer-supplied path with no canonicalization, root check, or confirm;
  macOS `open -a Terminal` on a `.command` file is a plausible code-exec vector. **NOT_FIXED**.
- `execute_task_workspace_plan` is correctly fenced via `run_multi_with_env` with DB-derived
  targets (VERIFIED_FIXED for the executor).

### F. Git operation correctness (fa-d)

F-1 through F-9 and F-11 through F-13 are VERIFIED_FIXED with genuine tests (see §3). The one
confirmed corruption path:
- **F-10 stale index.lock — NOT_FIXED (P0).** `git_process_active` (`git_service.rs:1563-1588`)
  misses a live git invoked as `GIT_DIR=/repo/.git git ...` from a cwd outside the repo with no
  repo path in argv. Reproduction in `/tmp/fa-d-lock-repo`: such a process held `.git/index.lock`;
  the replicated check returned false; with the lock backdated past `STALE_INDEX_LOCK_SECS=300`,
  `clear_stale_index_lock` deleted the lock while PID 41686 was alive, and a second writer then
  corrupted the index. Test `:6234` never runs a live git process. The app's own `git_cmd` uses
  `current_dir(path)` and is detected, but external git processes are not.

### G. Operation lifecycle and command inventory (fa-e)

- Inventory independently reproduced: 193 defined = 193 registered, 0 gaps (raw grep has 2
  false positives). Confirmed.
- Batch locking, completion-vs-cancel, and timeout fencing are VERIFIED_FIXED with genuine
  behavioral tests (`op_manager.rs:1987/2048/2069`, `:2154/2184`, `:1793/1852`).
- Gaps: 5 git/metadata mutators outside OpManager; dead `active_ops` state + unauthenticated
  `cancel_git_op` (no ownership check); only six `.non_cancellable()` sites while 39 cancellable
  workers ignore the token (the report's "seven" claim is false); five destructive ops use
  renderer-supplied targets with only non-empty validation; `requires_confirmation` excludes
  `Sync`/`Merge`/normal `Push` and the five mutators; ticket path is dead code (frontend never
  calls `authorize_operation`); `gate_e2_tests` are source-text assertions. All PARTIALLY_FIXED.
- The report's residual §6.1 claim that all 59 ungated commands are "app-DB CRUD/terminal/secret
  mutations, none are git-repository mutators" is FALSE — at least three are git/worktree
  mutators (`create_archive`, `save_gitignore`, `toggle_hook`) and `init_git_project` creates a
  `.git` directory.

### H. Terminal lifecycle (fa-c)

Stale-PID/PID reuse, process-group identity validation, pending-reap ownership, lock discipline,
EINTR handling, reader shutdown, and repeated-cleanup safety are VERIFIED_FIXED with genuine
tests (`35/35 terminal tests pass`, real `setsid` decoy tests at `:2246-2299`, descendant kill
test `:2445-2523`). PARTIALLY_FIXED: a descendant that itself calls `setsid()` escapes both the
group and the ppid tree after reparenting (source admits at `:298-299`; test does not cover it);
the panic hook has no SIGKILL/SIGSEGV/abort/signal handler, so crash cleanup cannot be claimed;
pending reap retries only once and a second `close(id)` will not re-drain. Do not claim
protection against SIGKILL or machine crashes.

### I. Tauri capabilities and runtime enforcement (fa-b)

- App ACL manifest — VERIFIED_FIXED: `build.rs:15-216` declares **193** commands; a fresh
  build emits `__app-acl__` with **193 allow + 193 deny** permissions, 0 fs/shell grants. The
  report's "189 allow + 189 deny" is wrong.
- fs/shell plugin init removed (`lib.rs:95-120`) and no fs/shell grants or `$HOME` scope in
  `default.json` — VERIFIED_FIXED. CSP `form-action 'self'` present; `navigate-to` cannot be
  enforced by WebKit.
- `capabilities.test.ts` is static source-text inspection only — it cannot detect a live denied
  invoke, does not check CSP or plugin init, and its test named "does not silently widen the
  default capability to every window" actually asserts both windows get identical full grants.
- Window scoping — NOT_FIXED: both `main` and `terminal` receive all 193 commands; terminal
  source comments admit a compromised renderer in either window reaches everything.
- Live GUI authorization — **NOT_VERIFIABLE**: no denied `invoke()` was exercised in a running
  application; compiled-artifact and unit-test evidence only.

---

## 6. Test results (independently re-run, isolated target dir)

All commands run with `CARGO_TARGET_DIR=/tmp/round2-audit-target`; log at `/tmp/round2_audit_tests.log`.

| Command | Exit | Exact result |
|---|---|---|
| `cargo fmt --manifest-path src-tauri/Cargo.toml --check` | 0 | clean |
| `cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings` | 0 | `Finished dev profile in 5m 13s` |
| `cargo test --manifest-path src-tauri/Cargo.toml` | 0 | lib `running 318 tests / ok. 318 passed; 0 failed; 0 ignored; 0 filtered out`; src/main.rs 0; file_list_lifecycle 2; submodule_rows 4; doc-tests 0 → **324 passed, 0 failed, 0 skipped** |
| `npx tsc --noEmit` | 0 | clean |
| `npx vitest run` | 0 | `Test Files 108 passed (108) | Tests 691 passed (691)`, 40.95s |

Additionally: `cargo test ... keychain -- --nocapture` → 13 passed (real macOS Keychain);
`cargo test --lib commands::terminal -- --nocapture` → 35 passed; `cargo test --lib` (fa-e) →
318 passed. No test was skipped or ignored in the full run. A prior transient 12-failure vitest
run was traced to a load average of 33.56 (external ESLint node process at 93.8% CPU), not a
code defect; after adding `asyncUtilTimeout: 5000` (settings-load→panel-mount exceeded the
1000ms `waitFor` under parallel load), repeated full-suite runs were green. This is an
environmental timing cause with a concrete fix, not an unexplained "flaky" label.

**Test-quality caveat:** passing counts alone do not establish security. The `gate_e2_tests`
(8) and `capabilities.test.ts` assertions are source-text regex/contains checks, not runtime
behavior; the credential storage-integrity tests use FakeBackend except for the 13 real
macOS Keychain tests; and no test exercises `confirm_llm_network_change`, `set_llm_api_key` at
the command boundary, live GUI authorization, or a live TLS handshake against a pinned host.

---

## 7. Mismatch table — claims vs actual evidence

| # | Previous claim | Actual evidence | Verdict |
|---|---|---|---|
| 1 | Report: SAFE TO MERGE | 4 independent reasons in §2; 6 partial original findings + new P0 regressions | Rejected |
| 2 | Report: "seven non-cooperative workers marked `.non_cancellable()`" | Six production sites; 39 commands still `move |_cancel|` ignoring token | False |
| 3 | Report: terminal IPC scoped to trusted terminal window | Both windows get all 193 commands; `assert_trusted_terminal_window` accepts both | False |
| 4 | Report `:16`: keyring pins 2.x/0.9.x line | `cargo tree` resolves security-framework 3.7.0 on macOS | Mechanism wrong, conclusion right |
| 5 | Report: 189 allow + 189 deny ACL permissions | Fresh build emits 193 + 193 | Wrong count |
| 6 | Report: D1 VERIFIED_FIXED; native confirm a "follow-up" | Settings commands are gated (VERIFIED_FIXED), but `import_all_settings` repoints endpoint with no confirmation | D1 PARTIALLY_FIXED |
| 7 | Report: `get_hook_content` not discussed | Source shows any-git-repo + final-component symlink gaps | Residual undisclosed |
| 8 | Report §6.1: all 59 ungated are app-DB/terminal/secret, none git mutators | `create_archive`, `save_gitignore`, `toggle_hook`, `init_git_project` are git/worktree mutators | False |
| 9 | Acceptance matrix: 19/19 VERIFIED_FIXED | Tests pass, but several are source-text assertions; real Keychain tests genuine; no runtime GUI/TLS tests | Overstated evidence quality |
| 10 | Report: `create_archive` remediated | Validator explicitly permits out-of-repo absolute paths; test codifies `/tmp/archive.zip` as OK; original overwrite primitive remains | NOT_FIXED |
| 11 | Report: index.lock handling VERIFIED_FIXED | Reproducible external-git lock deletion → index corruption | NOT_FIXED |
| 12 | Report: key rotation verifies through separate entry | Test uses FakeBackend; real Keychain path overwrites-then-deletes, destroying old key | Regression undisclosed |

---

## 8. Remaining P0/P1/P2 issues

**P0 (merge blockers):**
- R-1 `create_archive` arbitrary out-of-repo overwrite (restrict to registered project roots or
  a backend-owned native save dialog; change the test that codifies unsafe behavior).
- R-2 `git_clear_stale_index_lock` corrupts an index locked by a live external git (read PID
  from the lock / `lsof` / refuse unless no git process system-wide; add a live-process test).
- R-3 `set_llm_api_key_with` destroys the previous key on verification failure (verify through a
  separate `Entry` against the *old* value before overwriting; add a Keychain-mode test with a
  pre-existing key).
- R-4/R-7 `import_all_settings` endpoint repoint without confirmation; terminal IPC granted to
  both windows with arbitrary PTY write (add endpoint confirmation on import; enforce a real
  window/session boundary or explicitly accept the RCE risk).
- R-5 39 cancellable-but-token-ignoring workers and unauthenticated cancel (mark honest or make
  cooperative; bind cancel to operation owner).

**P1:**
- R-6 five git/metadata mutators outside OpManager; dead ticket path; renderer-supplied targets
  with only non-empty validation (route through OpManager; derive targets from backend state).
- R-8/R-9 hook/gitignore final-component symlink + any-git-repo scope; unvalidated renderer-path
  FS commands (`get_readme_preview`, `scan_directory_for_repos`, `list_project_scripts`,
  `import_workspace`, `list_hooks`, `init_git_project`).
- R-10 DB/credential/process-launch commands lack backend native confirmation.
- R-11 descendant `setsid()` escape; empty-cwd→home without root check.

**P2:**
- R-12 live GUI authorization and real TLS handshake remain unexercised (NOT_VERIFIABLE).
- R-13 `has_api_key` over-report; R-14 renderer-widenable root set; report wording corrections
  (framework version, 193 vs 189, "seven" vs six, remove stale window-scoping comments).

---

## 9. Final merge recommendation

**NOT SAFE TO MERGE.**

The remediation genuinely closed the five original headline blockers and most of the 17 findings,
with real tests for the highest-risk areas (real macOS Keychain, DNS rebinding, Git data safety,
operation lifecycle, terminal reaping). That progress is acknowledged. Merge is nevertheless
not justified while an original arbitrary-file-overwrite residual remains unfixed (`create_archive`),
two new data-loss/corruption regressions are present (`git_clear_stale_index_lock`, `set_llm_api_key_with`),
and central security claims in the report are factually false or unverified (cancellation honesty,
terminal window scoping, runtime authorization). Address the P0 list in §8, re-run the full suite
plus the specific reproduction tests, and re-audit before merging. If the product explicitly
accepts the inherent terminal RCE risk, that must be a documented, scoped decision — not an
implicit consequence of granting every command to both webviews.

This audit did not modify production code, tests, reports, or Git state, and did not commit or merge.
