# P0 Round 3 — Stage 4 Rollback / Concurrent Key Rotation: Final Adversarial Fix

**Date:** 2026-12-11
**Branch:** `p0-remediation-round2`
**HEAD:** `a1c1ebb5e5e57890f273075fb98ed152aa14271d` (unchanged; no commit, merge, reset, clean, restore, stash or branch switch)
**Scope:** `src-tauri/src/commands/settings.rs` (production + tests) and the P0 Round 3 reports. No other production code was touched.

**Abstract (EN).** The reported interleaving was real: two rotations could both snapshot
the pre-rotation Keychain item, the first would delete it in Stage 5, and the second
would then roll the settings pointer back to that deleted item on a Stage 4 failure —
a permanent API-key-loss path. The lifecycle was also not serialised, and Stage 4 read
`settings.json` outside the settings mutex. The fix serialises the **entire** rotation
lifecycle behind a new in-process rotation guard, makes the durability read happen under
the settings mutex, and refuses to roll the pointer back to an item that no longer exists.
The rollback keeps restoring only the key reference, never a stale full snapshot.

**摘要（中文）.** 审计给出的并发序列确实可达：两个 rotation 都可能把 P0 当作 previous，
R1 在 Stage 5 删除 P0 后，R2 在 Stage 4 失败时会把 settings 指针回滚到已被删除的 P0，
造成 API key 永久丢失。原实现还没有对整个 rotation 生命周期串行化，Stage 4 的读取也没有
持有 settings mutex。修复方式是：新增进程内 rotation guard 串行化完整生命周期；Stage 4
在 settings mutex 下读取并同时校验磁盘与内存；回滚前确认 previous item 仍然存在，绝不把
指针恢复到已删除的 Keychain item。回滚仍然只恢复 key 引用，不恢复整份旧快照。

---

## 1. Repository state

| | Before this task | After this task |
|---|---|---|
| Branch | `p0-remediation-round2` | `p0-remediation-round2` |
| HEAD | `a1c1ebb5e5e57890f273075fb98ed152aa14271d` | same |
| `git status --short` entries | 90 (58 M, 1 D, 31 ??) | 91 (58 M, 1 D, 32 ??) |
| Tracked diff | 59 files, +17 727 / −2 598 | 59 files, +18 001 / −2 598 |
| P0 Round 3 docs present | 12 | 13 (+ this report) |

No git mutation command was executed. The only tracked file modified by this task is
`src-tauri/src/commands/settings.rs`; every other entry is pre-existing uncommitted work
from earlier rounds.

---

## 2. Race found (deterministic ordering)

### R-A — Rollback could restore a deleted previous item (CONFIRMED, key loss)

Pre-fix data flow in `commit_versioned_key` (`src-tauri/src/commands/settings.rs`):

```
set_llm_api_key_with(key):
  previous_account = referenced_account(get_all())      // no serialisation
  commit_versioned_key(...)
    Stage 1  write_at(P_new)          // candidate
    Stage 2  read_at(P_new)           // verify exact value
    Stage 3  original = get_all(); commit_settings(pointer = P_new)
    Stage 4  confirm_pointer_durable(P_new)   // read settings.json, NO settings lock
             on failure -> rollback_key_pointer(&original, P_new)
                           // conditional on still_ours, but NO existence check
             if rollback returned true -> delete_at(P_new)
    Stage 5  delete_at(previous_account)      // may be P0
```

The audited sequence is therefore reachable in-process:

1. Settings point at `P0`. Rotation **R1** reads `previous_account = P0`.
2. Rotation **R2** also reads `previous_account = P0` (no lifecycle serialisation).
3. R1 writes `P1`, commits the pointer to `P1`, and passes Stage 4.
4. R1 Stage 5 deletes `P0`.
5. R2 writes `P2`, commits the pointer to `P2`.
6. R2 Stage 4 fails (read error, parse error, or any other failure path).
7. R2 calls `rollback_key_pointer(&original = {pointer: P0, ...}, P2)`.
8. The `still_ours` check passes, because the current pointer is R2's own candidate `P2`.
9. The rollback writes `pointer = P0` — an item R1 already deleted.
10. R2 deletes `P2`.
11. Settings now name a **deleted** Keychain item: the API key is gone.

`still_ours` protects a *newer writer's* pointer, but not against a snapshot that is
older than the item's lifetime.

### R-B — Stage 4 read was not under the settings mutex (spurious failure, CONFIRMED)

`confirm_pointer_durable` read `settings.json` with `fs::read_to_string` while
`SettingsStore::save` writes it with `fs::write` (truncate, then write). Without the
rotation guard, an in-process rotation and a confirmed settings write could overlap:
the reader could observe a truncated/partial file, Stage 4 would fail, and the rotation
would enter the rollback path for a transient reason. With R-A unfixed, that rollback
was destructive. (Cross-process writers remain unsynchronised; see §7.)

### R-C — Full-snapshot rollback (fixed in the previous pass, retained)

The rollback previously restored the whole stale snapshot (`update_all(&original)`),
which reverted endpoint, orphan ledger and unrelated fields. It now restores only
`api_key` / `key_in_keychain` / `keychain_account`, conditionally, under the settings lock.

---

## 3. Data flow after the fix

```
set_llm_api_key_with(key) / migrate_llm_key_with(store):
  let _rotation = self.lock_rotation();              // NEW: whole lifecycle, in-process
  cleanup_orphaned_keychain_items_with(store)
  previous_account = referenced_account(get_all())   // read under the rotation guard
  commit_versioned_key(...)
    Stage 1  write_at(P_new)
    Stage 2  read_at(P_new)                          // separate Entry, exact value
    Stage 3  original = get_all(); commit_settings(pointer = P_new)   // settings lock
    Stage 4  confirm_pointer_durable(P_new)          // settings lock held for the read;
                                                      // requires disk AND memory to agree
             on failure -> rollback_key_pointer(store, &original, P_new)
                           1. referenced_account(original) -> read_at(previous)
                              missing/empty/error  => keep candidate, return false
                              (never point settings at a dead item)
                           2. commit_settings_if(still_ours) -> restore ONLY the key
                              reference from `original` into the *current* settings
                              (endpoint / ledger / model preserved)
                           3. save failure => keep candidate, return false
             if rollback returned true -> delete_at(P_new)   // candidate unreferenced
    Stage 5  delete_at(previous_account)             // still under the rotation guard;
                                                      // failure => record_orphan, rotation Ok
```

New/changed items in `src-tauri/src/commands/settings.rs`:

| Item | Line | Purpose |
|---|---|---|
| `SettingsStore.rotation: Mutex<()>` | 147–156 | in-process rotation lifecycle guard |
| `lock_rotation()` | 245 | recovers from poisoning (the guard protects ordering, not data) |
| `migrate_llm_key_with` guard | 458–462 | serialises the migration rotation |
| `set_llm_api_key_with` guard | 529–534 | serialises the interactive rotation |
| `commit_versioned_key` doc + call | 561 | documents/enforces "caller holds the guard" |
| `rollback_key_pointer(store, original, new_account)` | 672 | existence check before restore |
| `confirm_pointer_durable` | 735 | settings lock for the durability read; disk+memory check |
| `FAIL_NEXT_POINTER_CONFIRMATION`, `BEFORE_POINTER_CONFIRMATION_FAILURE` | 163–174 | `#[cfg(test)]` only, thread-local injection seams (no production effect) |
| `LlmKeyStore::delete()` | removed | dead legacy fixed-account deletion surface (no callers after the import path stopped deleting keys) |

---

## 4. Serialization mechanism and coverage

* **Mechanism:** one in-process `Mutex<()>` per `SettingsStore` (`rotation`), acquired
  for the *entire* lifecycle — orphan cleanup, previous-reference read, candidate
  write, read-back, Stage 3, Stage 4, rollback, Stage 5 cleanup. It is released only
  when the rotation function returns.
* **Why the settings mutex alone is not enough:** `commit_settings*` only covers Stage 3
  (and the rollback/durability writes). A second rotation could still be between its
  previous-reference read and Stage 3 while the first deletes that item in Stage 5.
  The rotation guard closes exactly that window.
* **Lock order:** rotation → settings, everywhere. No code path takes the settings
  mutex and then the rotation guard, so no lock inversion is possible. The guard is a
  plain `std::sync::Mutex`; it is never held across an `await` (the whole lifecycle is
  synchronous), so no async-lifetime hazard is introduced.
* **Poisoning:** `lock_rotation` recovers with `into_inner()`; the guard protects
  ordering only, so a panic in a previous rotation cannot leave data behind it
  inconsistent.
* **Scope:** in-process only. It is not, and is not claimed to be, a cross-process lock
  (see §7).

### Production rotation call paths (exhaustive)

`commit_versioned_key` has exactly three production call sites, all inside the two
guarded entry points:

| Call site | Entry point | Guard |
|---|---|---|
| `settings.rs:489` | `migrate_llm_key_with` Case A (legacy plaintext) | `settings.rs:461` |
| `settings.rs:519` | `migrate_llm_key_with` Case C (legacy fixed account) | `settings.rs:461` |
| `settings.rs:554` | `set_llm_api_key_with` (interactive set/replace) | `settings.rs:533` |

Command-level paths:

* `set_llm_api_key` (Tauri command) → `set_llm_api_key_guarded` (native replacement
  confirmation) → `set_llm_api_key_with` → guarded.
* Startup: `lib.rs` → `SettingsStore::migrate_llm_key()` → `migrate_llm_key_with` → guarded.
* Settings import (`import_all_settings_core`) never rotates or deletes a Keychain
  item; it only retains the current reference through `commit_settings_guarded`.

No other production caller of `commit_versioned_key`, `record_orphan` or
`cleanup_orphaned_keychain_items_with` exists outside these guarded entry points
(the remaining hits are tests).

---

## 5. Tests and mutation checks

New behavioral tests in `src-tauri/src/commands/settings.rs` (`mod tests`), all driving
real `SettingsStore` + `FakeKeyStore` state (no source-string assertions):

| Test | Line | Asserts |
|---|---|---|
| `stage_four_rollback_never_restores_a_deleted_previous_item` | 1491 | rollback of a snapshot naming a deleted item keeps the live candidate, never writes the dead account; store still resolves a key |
| `a_failed_pointer_confirmation_after_a_completed_rotation_keeps_a_live_key` | 1530 | end-to-end: R1 completes and deletes P0, R2 Stage 4 fails → pointer is R1's live item, no key loss, only the referenced item remains |
| `two_overlapping_rotations_keep_exactly_one_live_pointer` | 1573 | two real threads with a barrier → one pointer, referenced item exists and is readable, original item retired |
| `a_failed_pointer_confirmation_keeps_a_concurrent_settings_write` | 1625 | a confirmed settings write between Stage 3 and Stage 4 (endpoint + model) survives the rollback; only the key reference is rolled back |

Retained (signature updated to pass the store): `stage_four_rollback_keeps_a_newer_writers_pointer`
(1376), `stage_four_rollback_restores_only_the_key_reference` (1414),
`stage_four_rollback_keeps_the_candidate_when_it_cannot_be_saved` (1453),
`stage_four_rollback_never_restores_a_full_snapshot` (1666, supplementary source guard only).

### Mutation checks (each mutation applied to production code, test run, code restored)

| # | Mutation | Test that failed | Failure evidence |
|---|---|---|---|
| M1 | remove the "previous item still exists" check (return `true` instead of `false`) | `stage_four_rollback_never_restores_a_deleted_previous_item` | FAILED (would restore the dead account) |
| M2 | drop the newer-writer guard in the conditional rollback | `stage_four_rollback_keeps_a_newer_writers_pointer` | FAILED: left `Some("llm-api-key-<uuid>")`, right `Some("llm-api-key-newer")` |
| M3 | skip the rollback and delete the candidate on Stage 4 failure | `a_failed_pointer_confirmation_after_a_completed_rotation_keeps_a_live_key` | FAILED (pointer named a deleted candidate) |
| M4 | restore the full stale snapshot instead of only the key reference | `a_failed_pointer_confirmation_keeps_a_concurrent_settings_write` | FAILED: endpoint reverted to the pre-write value |
| M5 | return `true` when the rollback cannot be persisted | `stage_four_rollback_keeps_the_candidate_when_it_cannot_be_saved` | FAILED: "a candidate that is still referenced must not be deleted" |

After restoring the code, all tests pass again.

---

## 6. Verification results (actually run, this pass)

| Command | Result |
|---|---|
| `cargo fmt --check` | FMT_OK |
| `cargo clippy --all-targets -- -D warnings` | exit 0, no warnings |
| `cargo test --lib commands::settings` | **45 passed / 0 failed** (includes the real macOS Keychain rotation test) |
| `cargo test --lib` | **455 passed / 0 failed** |
| `cargo test --tests` | 2 + 4 integration tests passed / 0 failed |
| Total | **461 passed / 0 failed** |

No frontend code changed in this pass; the last recorded frontend results remain
`npx tsc --noEmit` exit 0 and `npx vitest run` 110 files / 710 tests passed.

---

## 7. Same-process vs cross-process safety boundary

**Guaranteed in-process** (proven by the tests above):

1. Rollback never points settings at a deleted Keychain item.
2. A rotation never deletes an item another rotation may still need (the loser's
   candidate is the only thing that can be deleted, and only when unreferenced).
3. A newer writer's pointer is never overwritten by a stale rotation.
4. If a rollback cannot be persisted, the candidate still referenced by settings is kept.
5. Endpoint, orphan ledger and unrelated settings are never reverted by a rotation
   rollback.
6. No mutex nesting/deadlock: rotation → settings only; the rotation guard is never
   held across an `await`.

**Not provided (explicitly out of scope this round; recorded as residuals):**

* There is **no cross-process lock** and no single-instance guard. Two OS processes
  sharing `settings.json` still race last-writer-wins.
* The rotation guard is per-process. A cross-process rotation can delete an item between
  another process's existence check and its pointer commit (TOCTOU). The check narrows
  the window and is defence in depth, but it is not a cross-process guarantee.
* `SettingsStore::new` still performs legacy migrations with a direct `fs::write`
  *before* the store is managed by Tauri. Two processes starting simultaneously can
  overwrite each other's migrated settings. Being un-managed at that point is not a
  synchronisation mechanism.
* These are documented in `P0_ROUND3_RESIDUAL_RISK_REGISTER.md` (R-16, R-18, R-19);
  closing them requires a cross-process lock / single-instance policy, which this task
  explicitly excluded.

---

## 8. Files changed

| File | Change |
|---|---|
| `src-tauri/src/commands/settings.rs` | rotation guard + `lock_rotation`; guards in both rotation entry points; Stage 4 durability read under the settings mutex with disk+memory check; `rollback_key_pointer` existence check and store parameter; `#[cfg(test)]` injection seams; 4 new behavioral tests; 3 existing rollback tests updated; removed the unused `LlmKeyStore::delete()` legacy surface |
| `P0_ROUND3_STAGE4_ROTATION_RACE_FIX.md` | this report (new) |
| `P0_ROUND3_SETTINGS_CONCURRENCY_CLOSURE.md` | cross-reference to this report in the Stage 4 / residual sections |
| `P0_ROUND3_RESIDUAL_RISK_REGISTER.md` | R-16 updated, R-18/R-19 added |

No test was deleted or weakened; the only removed code is the dead `LlmKeyStore::delete()`
trait method, which had no production callers after the settings-import path stopped
deleting Keychain items.

---

## 9. Residual risks

| ID | Risk | Severity | Why it remains |
|---|---|---|---|
| R-18 | Cross-process rotation TOCTOU: another OS process can delete an item between `read_at` and the pointer commit. | Low (architecture has no cross-process lock; out of scope this round) | Requires a cross-process lock or single-instance policy; the in-process guard cannot provide it. |
| R-19 | `SettingsStore::new` legacy migration `fs::write` can overwrite a concurrently starting process's settings. | Low | Constructor writes before Tauri management; no cross-process lock. |
| R-20 | A future caller could invoke `commit_versioned_key` without `lock_rotation`. | Low | Documented on the function; both current callers hold it and were verified by inspection. |
| R-16 | `settings.json` writes are last-writer-wins across processes. | Low | Pre-existing; unchanged. |
| R-17 | Two racing rotations can leave an unreferenced candidate item (item leak, never key loss). | Low | Deletion of an item another rotation may still need is now impossible in-process; an unreferenced leftover is allowed and can be cleaned up as an orphan. |

Not claimed: atomicity of the Keychain + settings pair; cross-process serialisation;
survival of `SIGKILL`/machine crash; live-GUI dialog observation.

---

## 10. Final judgment

**SAFE TO MERGE for the Stage 4 concurrency closure (in-process).**

The confirmed key-loss interleaving is now impossible in-process: the whole rotation
lifecycle is serialised, the durability read is consistent with the settings mutex, a
rollback never restores a deleted item, and every one of the five protections is covered
by a deterministic behavioral test that fails when the protection is removed. The
cross-process boundary is explicitly documented and not claimed as solved.
