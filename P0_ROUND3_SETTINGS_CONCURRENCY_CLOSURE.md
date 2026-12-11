# P0 Round 3 — SettingsStore Concurrency Closure Audit

Scope: one narrowly scoped adversarial audit of the SettingsStore synchronization
introduced by the Round 3 concurrency remediation, plus the smallest safe
correction of the remaining Stage 4 rollback path. No unrelated refactoring, no
git state changes.

Verdict: **SAFE TO MERGE** — the Stage 4 stale-snapshot rollback was a real
defect, it is fixed and covered by deterministic regression tests (including a
mutation check), and the remaining limitations are documented below.

---

## 1. Repository state

| Item | Value |
| --- | --- |
| Branch | `p0-remediation-round2` |
| HEAD | `a1c1ebb5e5e57890f273075fb98ed152aa14271d` (unchanged) |
| Worktree before this pass | 89 entries (58 modified, 1 deleted, 30 untracked) |
| Worktree after this pass | 90 entries (58 modified, 1 deleted, 31 untracked — the new report) |
| Git operations performed | none (no reset / clean / restore / stash / commit / merge / branch switch) |
| Historical audit reports | untouched (`P0_ROUND3_FINAL_AUDIT.md`, `P0_ROUND3_FINAL_COMMAND_RECONCILIATION.md`, `P0_ROUND3_FINAL_EVIDENCE_MATRIX.md`, `P0_ROUND3_IMPLEMENTATION_REPORT.md`) |

Files changed by this pass (production code, 2 files + 4 documents):

- `src-tauri/src/commands/settings.rs` — new `commit_settings_if`,
  `rollback_key_pointer`; Stage 4 rewritten; `update_all` restricted to
  `#[cfg(test)]`; 4 new tests.
- `src-tauri/src/commands/projects.rs` — stale doc comment on
  `import_all_settings_core` corrected (it still described the removed
  `update_all` / `carry_previous_key_reference` flow).
- Documents: this file, `P0_ROUND3_FINAL_CONSISTENCY_AUDIT.md`,
  `P0_ROUND3_REMEDIATION_REPORT.md`, `P0_ROUND3_RESIDUAL_RISK_REGISTER.md`.

---

## 2. Complete settings write-path inventory

`SettingsStore` is `{ path: PathBuf, settings: Mutex<AppSettings> }`
(`src-tauri/src/commands/settings.rs:156`). `settings.json` is written by exactly
one private function, `save` (`:769`), which is called under the settings lock by
the three commit functions below; the only other disk write is the constructor's
one-time legacy-migration write.

### 2.1 Production writers

| # | Writer | Caller(s) | Mutex held? | Reads current state under that lock? | Disk write before or after lock? | Can overwrite a newer snapshot? | Pointer / orphan ledger |
| --- | --- | --- | --- | --- | --- | --- | --- |
| W1 | `SettingsStore::new` legacy-migration write (`settings.rs:213-219`, direct `fs::write`) | `src-tauri/src/lib.rs:46` (startup, before `.manage(settings_store)` at `:113`) | n/a — object not shared yet | reads the file it just parsed | construction time, single-threaded | No — no other writer exists yet | No (only `in_app_toggle_terminal` / `review_prompt` migrations) |
| W2 | `commit_settings_guarded` (`:291`) → `save` (`:320`) | `update_settings` (`:873`), `update_settings_partial` (`:930`), `import_all_settings_core` (`projects.rs:1623`), import rollback (`projects.rs:1636`) | Yes | Yes — `read_persisted_settings` (`:365`) **and** in-memory state, both while locked | After the lock is acquired | No — rejects unless persisted **and** in-memory endpoint equal the approved endpoint; `build` derives from the current state | Pointer/ledger are copied from `current` by the callers (`copy_secret_fields`, `retain_previous_key_reference`) |
| W3 | `commit_settings` (`:328`) → `save` (`:338`) | `commit_versioned_key` Stage 3 (`:550`), `record_orphan` (`:683`), `cleanup_orphaned_keychain_items_with` (`:715`) | Yes | Yes (in-memory current) | After the lock | Cannot revert a consent-gated write (builds from current). Two concurrent rotations serialize last-writer-wins (see §7) | Yes — Stage 3 sets the new pointer; orphan record/cleanup change only the ledger |
| W4 | `commit_settings_if` (`:347`) → `save` | `rollback_key_pointer` (`:630`, Stage 4 only) | Yes | Yes | After the lock | No — declines the write unless the pointer is still the candidate; restores only the key reference | Pointer restore (conditional); ledger kept from `current` |
| W5 | `update_all` (`:758`) | none — `#[cfg(test)]` only (production build has no such symbol) | n/a | n/a | n/a | n/a | n/a |

`save` (`:769`) strips a plaintext `api_key` whenever `key_in_keychain` is set,
serializes pretty JSON, writes the file, then applies `harden_private_file`.
There is **no production path that writes settings without the mutex**.

### 2.2 Keychain pointer changes

| Change | Location | Guard |
| --- | --- | --- |
| Rotation sets `keychain_account` / `key_in_keychain` / clears `api_key` | `settings.rs:457`, `:487`, `:518` (apply closures) via `commit_versioned_key` (`:526`) | `set_llm_api_key_with` (`:482`) and startup-only `migrate_llm_key_with` (`:415`, called from `lib.rs:77` before handlers are registered) |
| Stage 4 rollback restores the previous reference | `settings.rs:642` (`rollback_key_pointer`) | conditional: only while the pointer is still the candidate; restores only `api_key` / `key_in_keychain` / `keychain_account` |
| Import retains the current reference | `projects.rs:1487` `retain_previous_key_reference`, applied inside the W2 `build` against `current` | import file's own pointer was cleared by `sanitize_imported_settings` (`projects.rs:1418`, `:1463`) |
| Consent writers pin the reference | `restore_secret_fields` (`settings.rs:237`) + `copy_secret_fields(current, …)` inside the W2 `build` | renderer patch cannot carry the fields (`strip_secret_patch_members`, `:790`) |

### 2.3 Orphan-ledger changes

`record_orphan` (`:683`), `cleanup_orphaned_keychain_items_with` (`:715`) — both
through W3; import copies the ledger from `current` inside W2
(`retain_previous_key_reference`); the Stage 4 rollback keeps the ledger from
`current`; `strip_secret_patch_members` removes the ledger from renderer patches;
`sanitize_imported_settings` clears the imported ledger. No path deletes a
Keychain item that settings reference (`cleanup` skips the referenced account).

---

## 3. Stage 4 rollback analysis

`commit_versioned_key` (`settings.rs:526`) stages: write candidate → read back →
commit pointer (Stage 3, W3) → `confirm_pointer_durable` (Stage 4) → delete the
previous item (Stage 5). Stage 4 fails when `confirm_pointer_durable` (`:661`)
returns an error:

1. the settings file cannot be read (I/O error);
2. the file is not parseable;
3. the persisted pointer is **not** the candidate account — i.e. another writer
   changed the pointer between Stage 3's save and Stage 4's read.

**Reachability of (3).** The only in-process writers that change the pointer are
`set_llm_api_key_with` and startup `migrate_llm_key_with`. `migrate_llm_key` runs
in `lib.rs:46-77`, before the store is managed and before any window/command
exists, so it cannot overlap. That leaves two concurrent `set_llm_api_key`
invocations: the command is `async` and not serialized by the backend, so two
IPC invokes can overlap. The normal single-window UI disables Save while
`saving` (`src/components/LlmSettings.tsx:465`) and the terminal window's
capability set does not include `set_llm_api_key`, so the *UI* cannot produce the
interleaving, but the backend command surface can. The sequence was therefore
treated as reachable.

**Old behaviour (defect).** On any Stage 4 failure the rollback executed
`update_all(&original)` — restoring the **full** pre-rotation snapshot (endpoint,
pointer, orphan ledger, unrelated fields). For the failing interleaving
(rotation R1 Stage 3 commits pointer P1; rotation R2 commits pointer P2; R1
Stage 4 reads P2):

- R1 overwrote R2's committed settings with its own stale snapshot;
- if R2 had read `previous_account = P0` before R1's Stage 3 (both start from the
  same pointer), R2's Stage 5 then deleted P0 — and R1's rollback had just made
  the persisted pointer name P0 again, i.e. a **pointer to a deleted Keychain
  item** (the "marked as stored but no Keychain entry exists" state = key loss);
- a concurrent endpoint change was silently reverted to the old endpoint.

**Fix (smallest safe change).** Stage 4 now calls `rollback_key_pointer`
(`:630`), which uses the new `commit_settings_if` (`:347`) — a locked
compare-and-commit whose builder may decline the write:

- under the settings lock it re-checks that the pointer is still the candidate
  account this rotation wrote; if another writer owns it, **nothing is written**
  (the stale snapshot is never restored);
- when the pointer is still ours it restores **only** `api_key`,
  `key_in_keychain`, `keychain_account` from the pre-rotation snapshot; the
  endpoint, the orphan ledger and every unrelated field come from the state
  current at rollback time;
- the candidate item is deleted only when it is unreferenced (rollback applied,
  or another writer took over). If the rollback cannot be persisted, the
  candidate is kept because the settings still reference it.

**Interleavings checked**

| Interleaving | Old behaviour | New behaviour |
| --- | --- | --- |
| R1 snapshots A; R2 commits B; R1 Stage 4 writes snapshot A | B overwritten (endpoint/pointer/ledger), possible pointer-to-deleted-item | no write; B preserved; R1's candidate removed |
| Stage 4 fails (I/O/parse) while a newer endpoint C was committed | C reverted to the old endpoint | C preserved; only the key reference is restored |
| Stage 4 fails while an orphan-ledger update was committed | ledger reverted to the stale list | newer ledger preserved |
| Stage 4 fails while startup cleanup ran | cannot overlap in-process (startup precedes the store being shared) | same |
| Two rotations, no Stage 4 failure | last commit wins; loser's item may leak (see §7) | unchanged |

**Regression tests** (all in `settings::tests`):

- `stage_four_rollback_keeps_a_newer_writers_pointer` — pointer owned by a newer
  writer must not be overwritten (in memory **and** on disk); the candidate is
  reported deletable.
- `stage_four_rollback_restores_only_the_key_reference` — the pointer returns to
  the verified previous item while the newer endpoint and the newer orphan
  ledger are preserved.
- `stage_four_rollback_keeps_the_candidate_when_it_cannot_be_saved` — when the
  rollback write fails, the candidate stays (it is still referenced).
- `stage_four_rollback_never_restores_a_full_snapshot` — source-level guard that
  Stage 4 uses `rollback_key_pointer` and no `update_all`.

**Mutation check.** Replacing the `still_ours` guard with an unconditional
restore makes `stage_four_rollback_keeps_a_newer_writers_pointer` fail with
`left: Some("llm-api-key-<uuid>") right: Some("llm-api-key-newer")` — the test
detects exactly the pre-fix stale-pointer resurrection. The fix was restored
afterwards.

---

## 4. SettingsStore instance ownership

- Production constructs **exactly one** `SettingsStore`:
  `src-tauri/src/lib.rs:46`, moved into Tauri state at `lib.rs:113`
  (`.manage(settings_store)`). Every command receives it as
  `State<'_, SettingsStore>`; there is no second production instance and no
  background/startup task constructs one.
- `SettingsStore::new` also appears in `#[cfg(test)]` code only:
  `settings.rs` test helpers and `projects.rs:2127`, `:2493` (the latter
  deliberately creates a second store on the same directory to exercise
  cross-instance behaviour).
- `migrate_llm_key` / `cleanup_orphaned_keychain_items` (the public wrappers) run
  on the managed instance at startup only; no scheduled/background job uses them.
- No production code path bypasses the shared instance: `update_all` is now
  `#[cfg(test)]`, and `save` is private.

## 5. Cross-instance writes

Within one process: impossible in production (one instance). The mutex is
instance-local, so *if* a second in-process instance were ever created, W3
(`commit_settings`) would not see the other instance's writes (it builds from its
own memory) and could lose an update; W2 mitigates this by consulting
`settings.json` for the endpoint guard, but it is not a cross-instance lock.

Across processes: the app does **not** enforce single-instance operation (no
`tauri-plugin-single-instance` in `src-tauri/Cargo.toml`), so a user can launch
two copies of the app, both of which would hold a store over the same
`settings.json` (and the same SQLite database). Those writes are last-writer-wins.
This is a pre-existing architectural property, not introduced by this
remediation; closing it would require a cross-process lock, which the audit
brief explicitly says not to add unless the architecture needs it. It is
recorded as a documented residual (§7) rather than claimed as synchronized.

---

## 6. Compare-and-commit invariant

Invariant: *a change confirmed against endpoint A must not overwrite settings
whose endpoint or secret reference changed after the confirmation snapshot.*

| Field | Consent writers (`update_settings`, `update_settings_partial`, `import_all_settings_core`) | Non-consent writers (rotation, migration, orphan record/cleanup, rollback) |
| --- | --- | --- |
| `endpoint` | `commit_settings_guarded` rejects unless the persisted and in-memory endpoints still equal the approved endpoint; the value is then built from `current` | rotation/migration never change the endpoint (build from `current`); Stage 4 rollback restores only the key reference |
| `key_in_keychain` / `keychain_account` | copied from `current` inside the locked build (`copy_secret_fields` / `retain_previous_key_reference`) — a rotation that completed during the dialog is preserved | rotation sets its own new pointer from `current`; rollback is conditional on still owning the pointer |
| `orphaned_keychain_items` | copied from `current` inside the locked build | record/cleanup build from `current`; rollback keeps `current`'s ledger |
| unrelated fields | patch/import fields only, built on top of `current` | untouched |

The renderer cannot supply any secret field: `strip_secret_patch_members` removes
them from patches, `sanitize_imported_settings` clears them from import files, and
`restore_secret_fields`/`copy_secret_fields` overwrite them from `current` under
the lock.

---

## 7. Remaining limitations

1. **Cross-process writes** (§5): two OS processes over the same data directory
   are not serialized; no single-instance guard exists. Pre-existing, not
   introduced here.
2. **Two concurrent rotations** serialize on the mutex, but the losing rotation's
   candidate Keychain item can remain unreferenced (the loser deletes only its
   own candidate; the winner deletes only the previous item it read). That is an
   item leak, not a key-loss path; the referenced pointer always survives.
3. **`save` is not crash-atomic** (`fs::write` truncates then writes); a crash
   mid-write can leave `settings.json` unparseable, and the next launch falls
   back to defaults (pre-existing durability limitation, unrelated to locking).
4. **Runtime GUI verification** remains `NOT_VERIFIABLE` in this environment:
   the fix and its tests are backend-level (unit/integration); no live GUI
   concurrency exercise was performed.
5. `migrate_llm_key_with` Case B does not self-heal a vanished Keychain item
   (pre-existing, unchanged).

---

## 8. Tests and exact results

Commands run in `src-tauri/` with the warm target directory:

| Command | Result |
| --- | --- |
| `cargo fmt --check` | `FMT_OK` (exit 0) |
| `cargo clippy --all-targets -- -D warnings` | exit 0, no warnings |
| `cargo test --lib commands::settings` | **41 passed / 0 failed** (37 before + 4 new) |
| `cargo test --lib commands::projects` | **48 passed / 0 failed** |
| `cargo test --lib` | **451 passed / 0 failed** |
| `cargo test --tests` (integration) | **2 + 4 passed / 0 failed** (total suite **457 passed / 0 failed**) |
| Mutation check (temporary, reverted) | `stage_four_rollback_keeps_a_newer_writers_pointer` FAILED as expected, then passed after restore |

Frontend files were not touched, so `tsc`/`vitest` were not re-run; the last
recorded results remain `npx tsc --noEmit` exit 0 and `npx vitest run` 110 files /
710 tests passed.

## 9. Verdict

**SAFE TO MERGE.**

Basis: the only remaining stale-snapshot restore in the settings subsystem
(Stage 4) was proven reachable through the backend command surface, fixed with a
locked conditional rollback that restores only the key reference, and covered by
deterministic regression tests plus a mutation check. Every production settings
write goes through one of the locked commit functions (the unguarded `update_all`
is now test-only), and the compare-and-commit invariant holds for endpoint,
key reference, orphan ledger and unrelated fields. The residuals in §7 —
cross-process writes, a possible unreferenced Keychain item after two racing
rotations, non-atomic `save`, and the absence of live-GUI verification — are
documented and do not reintroduce the audited defect.

---

## 10. Follow-up (2026-12-11): full rotation-lifecycle serialisation

The Stage 4 rollback described above was still reachable through a *second* race that
this report did not close: two rotations could both snapshot the same previous Keychain
item, one could delete it in Stage 5, and the other could then roll the pointer back to
the deleted item on a Stage 4 failure (API-key loss). The durability read also ran
outside the settings mutex.

Both are now fixed in `src-tauri/src/commands/settings.rs`: the **entire** rotation
lifecycle is serialised behind an in-process rotation guard, the Stage 4 read happens
under the settings mutex with a disk+memory check, and the rollback refuses to restore a
reference whose Keychain item no longer exists. Tests and mutation checks are recorded in
`P0_ROUND3_STAGE4_ROTATION_RACE_FIX.md`; the cross-process boundary remains out of scope
(R-16, R-18, R-19). The Stage 4 verdict in §9 is superseded by that report's verdict:
SAFE TO MERGE for the in-process closure, with the cross-process residuals documented.
