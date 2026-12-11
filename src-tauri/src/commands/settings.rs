use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tauri::{Emitter, State};

use crate::db::schema::{harden_private_dir, harden_private_file};
use crate::models::{AppSettings, LlmConfig, RedactedSettings};
use crate::AppError;

const KEYCHAIN_SERVICE: &str = "git-switcher";
const KEYCHAIN_USER: &str = "llm-api-key";
/// Dedicated throwaway account prefix for the availability probe. It must never
/// be `KEYCHAIN_USER`, otherwise probing would clobber the user's real API key.
const KEYCHAIN_PROBE_USER: &str = "__git-switcher-llm-probe__";
const KEYCHAIN_PROBE_VALUE: &str = "probe";
static LLM_PROBE_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// P0-3: prefix for versioned, per-key Keychain account ids. Every rotation
/// writes a brand-new item so a failed candidate can never overwrite the item
/// that is still referenced by settings.
const KEYCHAIN_ACCOUNT_PREFIX: &str = "llm-api-key-";

/// A fresh unique account id for a versioned Keychain item.
fn new_account_id() -> String {
    format!("{}{}", KEYCHAIN_ACCOUNT_PREFIX, uuid::Uuid::new_v4())
}

/// Resolve the Keychain account currently referenced by `settings`.
///
/// `None` means "no Keychain-backed key". A `Some(KEYCHAIN_USER)` means a legacy
/// install whose key still lives in the fixed account id; `Some(other)` is a
/// versioned item created by P0-3.
fn referenced_account(settings: &AppSettings) -> Option<String> {
    if !settings.llm.key_in_keychain {
        return None;
    }
    Some(
        settings
            .llm
            .keychain_account
            .clone()
            .unwrap_or_else(|| KEYCHAIN_USER.to_string()),
    )
}

/// GATE A / A2 — the secret store used for the LLM API key.
///
/// Every method constructs a **new** keyring `Entry`. That is the whole point:
/// `keyring`'s mock store keeps its state inside the `Entry` value, so writing
/// and reading through the same `Entry` "verifies" successfully even though
/// nothing was persisted anywhere. A verification that reuses the writing entry
/// proves nothing, so the trait makes the separate read explicit.
pub trait LlmKeyStore {
    fn is_available(&self) -> bool;

    /// P0-3: write the secret to the item identified by `account`, through a
    /// brand-new `Entry`. Rotation always targets a fresh account so a failed
    /// candidate can never clobber an item that is still referenced.
    fn write_at(&self, account: &str, key: &str) -> Result<(), AppError>;

    /// P0-3: read the item identified by `account` through a **newly
    /// constructed** entry. `Ok(None)` means "no item". `Ok(Some(""))` is an
    /// empty item and is treated as absent by callers.
    fn read_at(&self, account: &str) -> Result<Option<String>, AppError>;

    /// P0-3: delete the item identified by `account`. Missing items are not an
    /// error (idempotent).
    fn delete_at(&self, account: &str) -> Result<(), AppError>;
}

fn keychain_entry(user: &str) -> Result<keyring::Entry, AppError> {
    keyring::Entry::new(KEYCHAIN_SERVICE, user)
        .map_err(|e| AppError::Config(format!("OS Keychain unavailable: {}", e)))
}

/// Real OS Keychain implementation.
pub struct KeychainLlmKeyStore;

impl LlmKeyStore for KeychainLlmKeyStore {
    fn is_available(&self) -> bool {
        // A unique account per call: two concurrent probes on a shared account
        // would delete each other's item and report a healthy Keychain as
        // unavailable.
        let n = LLM_PROBE_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let user = format!("{}{}-{}", KEYCHAIN_PROBE_USER, std::process::id(), n);
        let wrote = keychain_entry(&user)
            .and_then(|e| {
                e.set_password(KEYCHAIN_PROBE_VALUE)
                    .map_err(|err| AppError::Config(err.to_string()))
            })
            .is_ok();
        if !wrote {
            return false;
        }
        // Read back through a brand-new entry: the mock store fails here.
        let round_tripped = matches!(
            keychain_entry(&user).and_then(|e| e
                .get_password()
                .map_err(|err| AppError::Config(err.to_string()))),
            Ok(ref v) if v == KEYCHAIN_PROBE_VALUE
        );
        if let Ok(e) = keychain_entry(&user) {
            let _ = e.delete_credential();
        }
        round_tripped
    }

    fn write_at(&self, account: &str, key: &str) -> Result<(), AppError> {
        keychain_entry(account)?
            .set_password(key)
            .map_err(|e| AppError::Config(format!("Failed to store key in OS Keychain: {}", e)))
    }

    fn read_at(&self, account: &str) -> Result<Option<String>, AppError> {
        match keychain_entry(account)?.get_password() {
            Ok(key) => Ok(Some(key)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(AppError::Config(format!(
                "Failed to read key from OS Keychain: {}",
                e
            ))),
        }
    }

    fn delete_at(&self, account: &str) -> Result<(), AppError> {
        match keychain_entry(account)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(AppError::Config(format!(
                "Failed to delete key from OS Keychain: {}",
                e
            ))),
        }
    }
}

/// Copy the backend-owned secret-reference fields from `from` into `to`.
///
/// GATE A / A2 + P0-3: the renderer must never set, blank or retarget these
/// fields, and a settings change must not revert a Keychain reference that was
/// rotated by another writer while a confirmation dialog was open.
pub(crate) fn copy_secret_fields(from: &AppSettings, to: &mut AppSettings) {
    to.llm.api_key = from.llm.api_key.clone();
    to.llm.key_in_keychain = from.llm.key_in_keychain;
    to.llm.keychain_account = from.llm.keychain_account.clone();
    to.llm.orphaned_keychain_items = from.llm.orphaned_keychain_items.clone();
}

pub struct SettingsStore {
    path: PathBuf,
    settings: Mutex<AppSettings>,
    /// Serialises complete Keychain key-rotation lifecycles. The settings mutex
    /// alone only covers Stage 3 (the pointer commit); two rotations that
    /// interleave outside it can delete a Keychain item the other one still
    /// needs for its rollback. Lock order is always rotation -> settings; no
    /// code path takes them in the opposite order.
    rotation: Mutex<()>,
}

#[cfg(test)]
thread_local! {
    /// Test seam: fail the next pointer-durability confirmation without
    /// touching the filesystem, so the Stage 4 failure/rollback path can be
    /// exercised deterministically. Thread-local so parallel tests cannot
    /// consume each other's injection.
    pub(crate) static FAIL_NEXT_POINTER_CONFIRMATION: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };

    /// Test seam: run a hook just before the injected pointer-confirmation
    /// failure, to simulate a settings write (another process / another store
    /// instance) landing between Stage 3 and Stage 4. Thread-local like the
    /// failure flag.
    pub(crate) static BEFORE_POINTER_CONFIRMATION_FAILURE:
        std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
}

impl SettingsStore {
    fn with_settings<F, T>(&self, f: F) -> Result<T, AppError>
    where
        F: FnOnce(&AppSettings) -> Result<T, AppError>,
    {
        let settings = self
            .settings
            .lock()
            .map_err(|e| AppError::Other(format!("Lock poisoned: {}", e)))?;
        f(&settings)
    }

    pub fn new(app_data_dir: &Path) -> Self {
        // GATE A / A3: settings.json can still hold a legacy plaintext API key,
        // and the directory also holds the credential database.
        harden_private_dir(app_data_dir);
        let path = app_data_dir.join("settings.json");
        let settings = if path.exists() {
            match fs::read_to_string(&path) {
                Ok(content) => match serde_json::from_str::<AppSettings>(&content) {
                    Ok(s) => s,
                    Err(e) => {
                        log::warn!("Corrupt settings.json, falling back to defaults: {}", e);
                        AppSettings::default()
                    }
                },
                Err(e) => {
                    log::warn!("Failed to read settings.json: {}", e);
                    AppSettings::default()
                }
            }
        } else {
            AppSettings::default()
        };

        // One-time legacy upgrades (see migrate_legacy_toggle_terminal and
        // migrate_legacy_review_prompt). Written back immediately so they are
        // no longer indistinguishable from a value the user later edits — that
        // is what made Control+~ impossible to save.
        let mut settings = settings;
        let mut migrated = false;
        if crate::models::settings::migrate_legacy_toggle_terminal(&mut settings) {
            log::info!("Migrated legacy in_app_toggle_terminal default to CmdOrCtrl+`");
            migrated = true;
        }
        if crate::models::settings::migrate_legacy_review_prompt(&mut settings) {
            log::info!("Cleared the legacy copy of the built-in LLM review prompt");
            migrated = true;
        }
        if migrated {
            if let Ok(content) = serde_json::to_string_pretty(&settings) {
                if let Err(e) = fs::write(&path, content) {
                    log::warn!("Failed to persist migrated settings.json: {}", e);
                }
            }
        }
        if path.exists() {
            harden_private_file(&path);
        }

        Self {
            path,
            settings: Mutex::new(settings),
            rotation: Mutex::new(()),
        }
    }

    /// Serialise a complete key-rotation lifecycle. Poisoning is recovered
    /// because this guard protects ordering only, not data: a panic in an
    /// earlier rotation leaves no partially mutated state behind this lock.
    fn lock_rotation(&self) -> std::sync::MutexGuard<'_, ()> {
        self.rotation.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn get_all(&self) -> Result<AppSettings, AppError> {
        self.with_settings(|settings| Ok(settings.clone()))
    }

    /// GATE A / A2 — an inbound settings object from the renderer must never be
    /// able to set, blank or overwrite the stored API key or its storage flag.
    /// Only `set_llm_api_key` may change them. P0-3: the Keychain *pointer*
    /// (`keychain_account`) and the orphan ledger are equally secret-adjacent —
    /// letting a renderer retarget the pointer could make the app read an
    /// attacker-chosen item, so they are restored too.
    pub fn restore_secret_fields(&self, incoming: &mut AppSettings) -> Result<(), AppError> {
        let current = self.get_all()?;
        copy_secret_fields(&current, incoming);
        Ok(())
    }

    /// Get LLM config with API key resolved from the Keychain when flagged.
    ///
    /// GATE A / A2: a key flagged as living in the Keychain that cannot be read
    /// back is an error, not a silently unauthenticated request.
    pub fn get_llm_config_with_key(&self) -> Result<LlmConfig, AppError> {
        self.llm_config_with_key_store(&KeychainLlmKeyStore)
    }

    /// [`SettingsStore::get_llm_config_with_key`] against an arbitrary key store.
    ///
    /// Used by the settings-import lifecycle tests to prove that a key preserved
    /// across an import is still *retrievable* through the same path the LLM
    /// service uses, without touching a developer's real Keychain.
    pub(crate) fn llm_config_with_key_store(
        &self,
        keys: &dyn LlmKeyStore,
    ) -> Result<LlmConfig, AppError> {
        let mut config = self.with_settings(|settings| Ok(settings.llm.clone()))?;
        if config.key_in_keychain {
            let account = config
                .keychain_account
                .clone()
                .unwrap_or_else(|| KEYCHAIN_USER.to_string());
            match keys.read_at(&account)? {
                Some(key) if !key.is_empty() => config.api_key = key,
                _ => {
                    return Err(AppError::Config(
                        "The LLM API key is marked as stored in the OS Keychain but no Keychain \
                         entry exists. Re-enter the key in Settings → LLM."
                            .into(),
                    ))
                }
            }
        }
        Ok(config)
    }

    /// F-2b (TOCTOU + concurrency): the confirmation approves one exact endpoint
    /// transition, and that approval must still hold when the settings are
    /// written.
    ///
    /// The endpoint guard, the derivation of the new settings, the durable write
    /// and the in-memory replace all happen under the settings mutex, so no other
    /// settings writer can interleave between the check and the write. `build`
    /// receives the settings that are *current at commit time* — not a snapshot
    /// taken before the confirmation dialog — so a key rotation (or any other
    /// change) that completed while the dialog was open is preserved instead of
    /// being reverted by a stale snapshot.
    pub(crate) fn commit_settings_guarded<F>(
        &self,
        expected_endpoint: &str,
        build: F,
    ) -> Result<AppSettings, AppError>
    where
        F: FnOnce(&AppSettings) -> Result<AppSettings, AppError>,
    {
        let mut current = self
            .settings
            .lock()
            .map_err(|e| AppError::Other(format!("Lock poisoned: {}", e)))?;

        // settings.json is the cross-instance truth; a fresh install may not have
        // written it yet, in which case the in-memory state is authoritative.
        let persisted = self
            .read_persisted_settings()?
            .unwrap_or_else(|| current.clone());
        if persisted.llm.endpoint != expected_endpoint || current.llm.endpoint != expected_endpoint
        {
            return Err(AppError::Config(
                "The LLM endpoint changed while this settings change was being applied; nothing \
                 was saved. Please try again."
                    .into(),
            ));
        }

        let next = build(&current)?;
        // Write to disk first so in-memory and disk stay consistent on failure.
        self.save(&next)?;
        *current = next.clone();
        Ok(next)
    }

    /// Apply a change derived from the settings that are current at commit time,
    /// under the settings lock. Used by writers that are not consent-gated but
    /// must not revert a concurrent confirmed write with a stale snapshot.
    fn commit_settings<F>(&self, build: F) -> Result<AppSettings, AppError>
    where
        F: FnOnce(&AppSettings) -> Result<AppSettings, AppError>,
    {
        let mut current = self
            .settings
            .lock()
            .map_err(|e| AppError::Other(format!("Lock poisoned: {}", e)))?;
        let next = build(&current)?;
        // Write to disk first so in-memory and disk stay consistent on failure.
        self.save(&next)?;
        *current = next.clone();
        Ok(next)
    }

    /// Like [`Self::commit_settings`], but the builder may decline the write by
    /// returning `None`. Used by rollback paths: a rollback must never overwrite
    /// state that a newer writer committed after the snapshot it wants to
    /// restore was taken.
    fn commit_settings_if<F>(&self, build: F) -> Result<Option<AppSettings>, AppError>
    where
        F: FnOnce(&AppSettings) -> Result<Option<AppSettings>, AppError>,
    {
        let mut current = self
            .settings
            .lock()
            .map_err(|e| AppError::Other(format!("Lock poisoned: {}", e)))?;
        let Some(next) = build(&current)? else {
            return Ok(None);
        };
        // Write to disk first so in-memory and disk stay consistent on failure.
        self.save(&next)?;
        *current = next.clone();
        Ok(Some(next))
    }

    /// Read `settings.json` from disk, if it exists.
    fn read_persisted_settings(&self) -> Result<Option<AppSettings>, AppError> {
        match fs::read_to_string(&self.path) {
            Ok(content) => serde_json::from_str::<AppSettings>(&content)
                .map(Some)
                .map_err(|e| {
                    AppError::Config(format!(
                        "Could not re-read the persisted settings ({}); nothing was saved.",
                        e
                    ))
                }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(AppError::Io(e)),
        }
    }

    /// P0-3 / R-13: does a *usable* key actually exist right now?
    ///
    /// For a Keychain-backed key this performs a real read of the referenced
    /// item instead of trusting `key_in_keychain`, so a missing item reports
    /// `false` rather than a stale `true`. Never returns key material.
    fn key_present(&self, settings: &AppSettings) -> bool {
        self.key_present_with(settings, &KeychainLlmKeyStore)
    }

    /// [`SettingsStore::key_present`] against an arbitrary key store.
    ///
    /// The authorization decision in [`set_llm_api_key_guarded`] must ask the
    /// *same* store the rotation will use — otherwise a test (or a future
    /// backend) would consult the real Keychain while writing elsewhere.
    fn key_present_with(&self, settings: &AppSettings, keys: &dyn LlmKeyStore) -> bool {
        if settings.llm.key_in_keychain {
            let account = referenced_account(settings).unwrap_or_else(|| KEYCHAIN_USER.to_string());
            match keys.read_at(&account) {
                Ok(Some(key)) => !key.is_empty(),
                Ok(None) => false,
                Err(e) => {
                    log::warn!(
                        "Could not read the LLM API key from the OS Keychain while reporting \
                         status: {}",
                        e
                    );
                    false
                }
            }
        } else {
            !settings.llm.api_key.is_empty()
        }
    }

    /// Build the IPC-safe settings wrapper with a backend-resolved `has_api_key`.
    pub fn redacted(&self) -> Result<RedactedSettings, AppError> {
        let settings = self.get_all()?;
        let present = self.key_present(&settings);
        Ok(RedactedSettings::from(settings).with_resolved_has_api_key(present))
    }

    /// GATE A / A2: migrate a pre-existing LLM API key into the OS Keychain.
    pub fn migrate_llm_key(&self) -> Result<(), AppError> {
        self.migrate_llm_key_with(&KeychainLlmKeyStore)
    }

    /// P0-3: migrate an old install onto a versioned Keychain item.
    ///
    /// Two legacy shapes are handled identically via `commit_versioned_key`:
    /// * plaintext key in settings.json (`key_in_keychain == false`), and
    /// * key already in the fixed legacy account (`key_in_keychain == true` but
    ///   `keychain_account == None`).
    ///
    /// The source is preserved on every failure path; the plaintext is only
    /// cleared (and the flag flipped) after the new item is written, verified
    /// through a separate entry, and the pointer is durably persisted.
    pub fn migrate_llm_key_with(&self, store: &dyn LlmKeyStore) -> Result<(), AppError> {
        // The whole lifecycle (cleanup, previous-reference read, candidate
        // write/read-back, pointer commit, durability check, previous-item
        // delete, rollback) is serialised against every other rotation.
        let _rotation = self.lock_rotation();
        // Best-effort orphan cleanup on this key operation (never the referenced item).
        let _ = self.cleanup_orphaned_keychain_items_with(store);

        let settings = self.get_all()?;

        // Case A: a legacy plaintext key still sitting in settings.json.
        if !settings.llm.key_in_keychain {
            if settings.llm.api_key.is_empty() {
                return Ok(());
            }
            if !store.is_available() {
                return Err(AppError::Config(
                    "OS Keychain unavailable — the LLM API key was left untouched in settings.json"
                        .into(),
                ));
            }
            let value = settings.llm.api_key.clone();
            return self.commit_versioned_key(store, &value, None, |s, account| {
                s.llm.api_key = String::new();
                s.llm.key_in_keychain = true;
                s.llm.keychain_account = Some(account.to_string());
            });
        }

        // Case B: already versioned — nothing to do.
        if settings.llm.keychain_account.is_some() {
            return Ok(());
        }

        // Case C: key lives in the fixed legacy account; move it to a versioned one.
        if !store.is_available() {
            return Err(AppError::Config(
                "OS Keychain unavailable — the LLM API key was left untouched in the legacy \
                 Keychain item"
                    .into(),
            ));
        }
        let legacy_value =
            match store.read_at(KEYCHAIN_USER)? {
                Some(v) if !v.is_empty() => v,
                _ => return Err(AppError::Config(
                    "The LLM API key is marked as stored in the OS Keychain but the legacy entry \
                     is missing. Re-enter the key in Settings → LLM."
                        .into(),
                )),
            };
        let previous_account = Some(KEYCHAIN_USER.to_string());
        self.commit_versioned_key(store, &legacy_value, previous_account, |s, account| {
            s.llm.api_key = String::new();
            s.llm.key_in_keychain = true;
            s.llm.keychain_account = Some(account.to_string());
        })
    }

    /// P0-3: store a new API key with a staged, versioned transaction.
    ///
    /// 1. write the new secret to a **fresh** account;
    /// 2. read it back through a **separate** entry and require an exact match;
    /// 3. only then persist the pointer (`keychain_account`, `key_in_keychain`,
    ///    cleared `api_key`);
    /// 4. confirm the pointer is durably on disk;
    /// 5. only then delete the previous item. A failed delete is recorded as an
    ///    orphan and the rotation still succeeds.
    ///
    /// Any failure before step 3 leaves the old item **and** the old settings
    /// untouched; only the uncommitted candidate is best-effort deleted.
    pub fn set_llm_api_key_with(&self, key: &str, store: &dyn LlmKeyStore) -> Result<(), AppError> {
        // The whole lifecycle is serialised: the previous-reference read below
        // must not be stale by the time Stage 5 deletes it, and two rotations
        // must never delete an item the other one could still roll back to.
        let _rotation = self.lock_rotation();
        // Best-effort orphan cleanup on this key operation (never the referenced item).
        let _ = self.cleanup_orphaned_keychain_items_with(store);

        if !store.is_available() {
            return Err(AppError::Config(
                "OS Keychain unavailable — the API key was NOT saved (it is never written to \
                 disk in plaintext)."
                    .into(),
            ));
        }
        let previous_account = referenced_account(&self.get_all()?);
        self.commit_versioned_key(store, key, previous_account, |s, account| {
            s.llm.api_key = String::new();
            s.llm.key_in_keychain = true;
            s.llm.keychain_account = Some(account.to_string());
        })
    }

    /// The staged versioned-commit transaction shared by set and migrate.
    ///
    /// The caller must hold the rotation guard ([`Self::lock_rotation`]); both
    /// callers do. The guard is what makes the previous item safe to delete in
    /// Stage 5: no other rotation can be between its snapshot and its rollback
    /// while this one runs.
    ///
    /// `apply` mutates settings to point at the new account; it must not touch
    /// the secret material other than clearing the plaintext copy.
    fn commit_versioned_key(
        &self,
        store: &dyn LlmKeyStore,
        key: &str,
        previous_account: Option<String>,
        apply: impl Fn(&mut AppSettings, &str),
    ) -> Result<(), AppError> {
        let new_account = new_account_id();

        // Stage 1: write the candidate to a brand-new item.
        if let Err(e) = store.write_at(&new_account, key) {
            let _ = store.delete_at(&new_account);
            return Err(AppError::Config(format!(
                "Could not write the LLM API key to the OS Keychain ({}); nothing was changed.",
                e
            )));
        }

        // Stage 2: verify through a brand-new entry.
        match store.read_at(&new_account) {
            Ok(Some(stored)) if stored == key => {}
            Ok(_) => {
                let _ = store.delete_at(&new_account);
                return Err(AppError::Config(
                    "OS Keychain verification failed; the previous API key was kept and nothing \
                     was changed."
                        .into(),
                ));
            }
            Err(e) => {
                let _ = store.delete_at(&new_account);
                return Err(AppError::Config(format!(
                    "Could not read the LLM API key back from the OS Keychain ({}); the previous \
                     key was kept and nothing was changed.",
                    e
                )));
            }
        }

        // Stage 3: switch the persisted pointer. A failure here leaves the old
        // settings AND the old item untouched; only the candidate is removed.
        let original = self.get_all()?;
        // Switch the pointer under the settings lock: a concurrent confirmed
        // write (for example an endpoint change) must not be reverted by this
        // snapshot.
        if let Err(e) = self.commit_settings(|current| {
            let mut updated = current.clone();
            apply(&mut updated, &new_account);
            Ok(updated)
        }) {
            let _ = store.delete_at(&new_account);
            return Err(e);
        }

        // Stage 4: confirm the pointer is durably on disk before deleting the
        // old item, so a crash can never leave the old item deleted while the
        // pointer still names it.
        if let Err(e) = self.confirm_pointer_durable(&new_account) {
            // Rare storage-failure path: put the pointer back on the verified
            // pre-rotation item. The rollback is conditional and only restores
            // the key reference, so a newer writer (an endpoint change or a
            // second rotation) is never overwritten by a stale snapshot.
            if self.rollback_key_pointer(store, &original, &new_account) {
                let _ = store.delete_at(&new_account);
            }
            return Err(e);
        }

        // Stage 5: only now delete the previous item. A delete failure is
        // recorded as an orphan and does NOT fail the rotation.
        if let Some(prev) = previous_account {
            if prev != new_account {
                if let Err(e) = store.delete_at(&prev) {
                    log::warn!(
                        "Could not delete the previous LLM Keychain item {}: {} (recorded as \
                         orphaned for later cleanup)",
                        prev,
                        e
                    );
                    self.record_orphan(&prev);
                }
            }
        }
        Ok(())
    }

    /// Roll the Keychain pointer back to the pre-rotation reference after
    /// [`Self::confirm_pointer_durable`] failed.
    ///
    /// Three properties matter here:
    ///
    /// * The previous reference must still be **usable**. The caller holds the
    ///   rotation guard, so no in-process rotation can delete it between the
    ///   check and the commit; the check itself is defence in depth against a
    ///   *cross-process* rotation (which the in-process guard cannot serialise)
    ///   and against future callers that forget the guard. Without it a
    ///   rollback could point settings at an item that was already deleted —
    ///   the API key would be lost.
    /// * The rollback is **conditional** under the settings lock: it only runs
    ///   while the pointer is still the candidate account this rotation wrote.
    ///   If a newer writer owns the pointer, restoring the old snapshot would
    ///   resurrect a reference that writer is about to delete, so nothing is
    ///   written.
    /// * The rollback restores **only the key reference** (`api_key`,
    ///   `key_in_keychain`, `keychain_account`). Every other field — endpoint,
    ///   the orphan ledger, unrelated settings — is kept from the state that is
    ///   current at rollback time.
    ///
    /// Returns `true` when the candidate account is unreferenced and safe to
    /// delete, `false` when the candidate must be kept (the settings still
    /// reference it, or the previous reference is no longer usable).
    fn rollback_key_pointer(
        &self,
        store: &dyn LlmKeyStore,
        original: &AppSettings,
        new_account: &str,
    ) -> bool {
        // Never restore a reference whose item is gone: that would leave
        // settings pointing at a deleted Keychain item (key loss).
        if let Some(previous) = referenced_account(original) {
            match store.read_at(&previous) {
                Ok(Some(value)) if !value.is_empty() => {}
                other => {
                    log::warn!(
                        "Not rolling the LLM API key pointer back to {} ({}); keeping the \
                         verified new item instead",
                        previous,
                        match other {
                            Ok(_) => "the item is empty".to_string(),
                            Err(e) => e.to_string(),
                        }
                    );
                    return false;
                }
            }
        }
        let rolled_back = self.commit_settings_if(|current| {
            let still_ours = current.llm.key_in_keychain
                && current.llm.keychain_account.as_deref() == Some(new_account);
            if !still_ours {
                // A newer writer owns the pointer; never restore a stale
                // snapshot over it.
                return Ok(None);
            }
            let mut next = current.clone();
            next.llm.api_key = original.llm.api_key.clone();
            next.llm.key_in_keychain = original.llm.key_in_keychain;
            next.llm.keychain_account = original.llm.keychain_account.clone();
            Ok(Some(next))
        });
        match rolled_back {
            // Rolled back (or another writer already took over): the candidate
            // is unreferenced in both cases.
            Ok(Some(_)) | Ok(None) => true,
            Err(e) => {
                log::warn!(
                    "Could not roll back the LLM API key pointer ({}); the new Keychain item is \
                     kept because the settings still reference it",
                    e
                );
                false
            }
        }
    }

    /// Re-read settings.json from disk and confirm it names `account`.
    ///
    /// The read happens under the settings mutex. `save` writes with
    /// `fs::write` (truncate, then write), so an in-process writer that is
    /// between those two steps would otherwise be observable as a truncated
    /// file — a spurious Stage 4 failure. The rotation guard is already held by
    /// the caller, so the lock order is rotation -> settings here as everywhere
    /// else; nothing takes them in the opposite order, so this cannot deadlock.
    /// Cross-process writers remain unsynchronised (documented residual).
    fn confirm_pointer_durable(&self, account: &str) -> Result<(), AppError> {
        #[cfg(test)]
        if let Some(hook) =
            BEFORE_POINTER_CONFIRMATION_FAILURE.with(|slot| slot.borrow_mut().take())
        {
            hook();
        }
        #[cfg(test)]
        if FAIL_NEXT_POINTER_CONFIRMATION.with(|flag| flag.replace(false)) {
            return Err(AppError::Config(
                "injected pointer-confirmation failure (test seam)".into(),
            ));
        }
        let current = self
            .settings
            .lock()
            .map_err(|e| AppError::Other(format!("Lock poisoned: {}", e)))?;
        let content = fs::read_to_string(&self.path)?;
        let on_disk: AppSettings = serde_json::from_str(&content).map_err(|e| {
            AppError::Config(format!(
                "Could not confirm the API key pointer was persisted ({}); the previous key was \
                 kept.",
                e
            ))
        })?;
        let on_disk_ok =
            on_disk.llm.key_in_keychain && on_disk.llm.keychain_account.as_deref() == Some(account);
        let in_memory_ok =
            current.llm.key_in_keychain && current.llm.keychain_account.as_deref() == Some(account);
        if on_disk_ok && in_memory_ok {
            Ok(())
        } else {
            Err(AppError::Config(
                "Could not confirm the API key pointer was persisted; the previous key was kept."
                    .into(),
            ))
        }
    }

    /// Record a Keychain item that could not be deleted after a successful
    /// rotation, so a later key operation can retry. Never records the item that
    /// settings currently references.
    fn record_orphan(&self, account: &str) {
        // Decide and write under the same lock so a concurrent confirmed write
        // is never reverted by a stale ledger snapshot.
        let recorded = self.commit_settings(|current| {
            let mut next = current.clone();
            if referenced_account(&next).as_deref() == Some(account)
                || next
                    .llm
                    .orphaned_keychain_items
                    .iter()
                    .any(|a| a == account)
            {
                return Ok(next);
            }
            next.llm.orphaned_keychain_items.push(account.to_string());
            Ok(next)
        });
        if let Err(e) = recorded {
            log::warn!(
                "Could not persist orphaned Keychain item {}: {}",
                account,
                e
            );
        }
    }

    /// Best-effort cleanup of recorded orphaned Keychain items. Never touches
    /// the item settings currently references.
    pub fn cleanup_orphaned_keychain_items(&self) -> Result<(), AppError> {
        self.cleanup_orphaned_keychain_items_with(&KeychainLlmKeyStore)
    }

    pub fn cleanup_orphaned_keychain_items_with(
        &self,
        store: &dyn LlmKeyStore,
    ) -> Result<(), AppError> {
        let settings = self.get_all()?;
        if settings.llm.orphaned_keychain_items.is_empty() {
            return Ok(());
        }
        let referenced = referenced_account(&settings);
        let mut still_orphaned = Vec::new();
        for account in &settings.llm.orphaned_keychain_items {
            if referenced.as_deref() == Some(account.as_str()) {
                // Never delete the referenced item, even if it was mis-recorded.
                continue;
            }
            if let Err(e) = store.delete_at(account) {
                log::warn!(
                    "Retrying delete of orphaned Keychain item {} failed again: {}",
                    account,
                    e
                );
                still_orphaned.push(account.clone());
            }
        }
        if still_orphaned != settings.llm.orphaned_keychain_items {
            let wanted = still_orphaned;
            self.commit_settings(|current| {
                let mut next = current.clone();
                next.llm.orphaned_keychain_items = wanted.clone();
                Ok(next)
            })?;
        }
        Ok(())
    }

    /// Replace the whole settings object.
    ///
    /// Test-only: this bypasses the read-under-lock discipline that
    /// [`Self::commit_settings`] and [`Self::commit_settings_guarded`] provide,
    /// so production writers must not use it. It is kept for tests that need to
    /// install a settings snapshot directly (including deliberately racing one
    /// against a commit).
    #[cfg(test)]
    pub fn update_all(&self, new_settings: &AppSettings) -> Result<(), AppError> {
        // Write to disk first so in-memory and disk stay consistent on failure
        self.save(new_settings)?;
        let mut settings = self
            .settings
            .lock()
            .map_err(|e| AppError::Other(format!("Lock poisoned: {}", e)))?;
        *settings = new_settings.clone();
        Ok(())
    }

    fn save(&self, settings: &AppSettings) -> Result<(), AppError> {
        // SEC-2: never persist a raw LLM API key once it is managed by the
        // Keychain. A key that is still plaintext here is a legacy value that
        // has not been migrated yet (the migration only clears it after a
        // verified Keychain round-trip); it is protected by the 0600 file mode.
        let mut sanitized = settings.clone();
        if sanitized.llm.key_in_keychain {
            sanitized.llm.api_key = String::new();
        }
        let content = serde_json::to_string_pretty(&sanitized)
            .map_err(|e| AppError::Config(format!("Failed to serialize settings: {}", e)))?;
        fs::write(&self.path, content)?;
        harden_private_file(&self.path);
        Ok(())
    }
}

/// GATE A / A2: strip the secret-bearing members from an arbitrary JSON patch
/// before it is merged into the stored settings.
pub fn strip_secret_patch_members(patch: &mut serde_json::Value) {
    if let Some(llm) = patch.get_mut("llm").and_then(|v| v.as_object_mut()) {
        llm.remove("api_key");
        llm.remove("key_in_keychain");
        // P0-3: the Keychain pointer and orphan ledger are backend-owned; a
        // renderer patch must not retarget which item is read.
        llm.remove("keychain_account");
        llm.remove("orphaned_keychain_items");
    }
    if let Some(obj) = patch.as_object_mut() {
        obj.remove("api_key");
    }
}

/// GATE D1: enabling the local-network opt-in or repointing the LLM endpoint is a
/// security-relevant change, because the stored Keychain key is sent to whatever
/// the endpoint resolves to. A compromised renderer must not be able to silently
/// redirect that key to an address on the user's network.
///
/// So these two transitions require a **backend-owned native confirmation** the
/// renderer cannot suppress or pre-approve, and the new endpoint is revalidated
/// with the same rules a request would apply — an unusable configuration is
/// refused at save time rather than on the next AI review.
///
/// Per-request revalidation still happens on every outbound call; this only
/// closes the "silently repoint the key" path.
///
/// `pub(crate)` so other command modules can reuse the same guard when they
/// change the endpoint (e.g. a "test connection" path).
pub(crate) async fn confirm_llm_network_change(
    app: &tauri::AppHandle,
    before: &AppSettings,
    after: &AppSettings,
) -> Result<(), AppError> {
    let enabling_local = !before.llm.allow_local_network && after.llm.allow_local_network;
    let endpoint_changed = before.llm.endpoint != after.llm.endpoint;
    if !enabling_local && !endpoint_changed {
        return Ok(());
    }

    // Refuse an endpoint that would be refused at request time.
    crate::services::LlmService::validate_config(&after.llm).await?;

    let title = crate::i18n::tl("backend.ai.confirmNetworkChangeTitle", &[]);
    // F-2: disclose the exact endpoint pair and what happens to the stored key.
    // The backend behaviour for both `update_settings*` and settings import is
    // "keep the saved key and use it with the new endpoint", so the text says
    // exactly that (and that cancelling keeps the current endpoint + key).
    let from = before.llm.endpoint.as_str();
    let to = after.llm.endpoint.as_str();
    let body = if enabling_local && endpoint_changed {
        crate::i18n::tl(
            "backend.ai.confirmNetworkChangeBoth",
            &[("from", from), ("to", to)],
        )
    } else if enabling_local {
        crate::i18n::tl("backend.ai.confirmNetworkChangeLocal", &[])
    } else {
        crate::i18n::tl(
            "backend.ai.confirmNetworkChangeEndpoint",
            &[("from", from), ("to", to)],
        )
    };

    if !crate::commands::op_manager::show_native_confirm(app, &title, &body).await? {
        return Err(AppError::Cancelled);
    }
    Ok(())
}

#[tauri::command]
pub fn get_settings(store: State<'_, SettingsStore>) -> Result<RedactedSettings, AppError> {
    store.redacted()
}

#[tauri::command]
pub async fn update_settings(
    app: tauri::AppHandle,
    new_settings: AppSettings,
    store: State<'_, SettingsStore>,
) -> Result<RedactedSettings, AppError> {
    // GATE A / A2: the renderer cannot set or blank the API key through here.
    let before = store.get_all()?;
    confirm_llm_network_change(&app, &before, &new_settings).await?;
    apply_hotkey_if_changed(&app, &store, &new_settings)?;
    // F-2b: the endpoint guard and the write share the settings lock, and the
    // secret reference is taken from the settings that are current at commit
    // time — never from the snapshot that existed before the dialog.
    let applied = store.commit_settings_guarded(&before.llm.endpoint, |current| {
        let mut next = new_settings.clone();
        copy_secret_fields(current, &mut next);
        Ok(next)
    })?;
    // The frontend already switched itself; the tray and the other window need
    // the same language, so sync the Rust catalogue and tell them to re-render.
    crate::i18n::set_language(&applied.language);
    crate::commands::tray::rebuild(&app);
    let _ = app.emit("settings-changed", ());
    store.redacted()
}

/// Merge a renderer-supplied JSON patch into a settings snapshot.
///
/// Secret-bearing members must already have been stripped by
/// [`strip_secret_patch_members`].
fn merge_settings_patch(
    current: &AppSettings,
    patch: &serde_json::Value,
) -> Result<AppSettings, AppError> {
    let mut merged = serde_json::to_value(current)
        .map_err(|e| AppError::Config(format!("Failed to serialize: {}", e)))?;
    if let (Some(obj), Some(patch_obj)) = (merged.as_object_mut(), patch.as_object()) {
        for (k, v) in patch_obj {
            obj.insert(k.clone(), v.clone());
        }
    }
    serde_json::from_value(merged)
        .map_err(|e| AppError::Config(format!("Failed to deserialize: {}", e)))
}

#[tauri::command]
pub async fn update_settings_partial(
    app: tauri::AppHandle,
    patch: serde_json::Value,
    store: State<'_, SettingsStore>,
) -> Result<RedactedSettings, AppError> {
    let current = store.get_all()?;
    // GATE A / A2: an arbitrary JSON merge must not be able to write a key.
    let mut patch = patch;
    strip_secret_patch_members(&mut patch);
    // What the user is consenting to, computed against the current state.
    let preview = merge_settings_patch(&current, &patch)?;
    confirm_llm_network_change(&app, &current, &preview).await?;
    apply_hotkey_if_changed(&app, &store, &preview)?;
    // F-2b: merge again from the settings that are current at commit time, under
    // the same lock as the endpoint guard and the write.
    let applied = store.commit_settings_guarded(&current.llm.endpoint, |now| {
        let mut next = merge_settings_patch(now, &patch)?;
        copy_secret_fields(now, &mut next);
        Ok(next)
    })?;
    crate::i18n::set_language(&applied.language);
    crate::commands::tray::rebuild(&app);
    let _ = app.emit("settings-changed", ());
    store.redacted()
}

/// Registers the hotkey before persisting so an invalid or conflicting
/// shortcut never lands in the stored settings.
fn apply_hotkey_if_changed(
    app: &tauri::AppHandle,
    store: &State<'_, SettingsStore>,
    new_settings: &AppSettings,
) -> Result<(), AppError> {
    let current = store.get_all()?;
    if current.terminal_hotkey == new_settings.terminal_hotkey {
        return Ok(());
    }
    crate::hotkeys::apply_terminal_hotkey(app, &new_settings.terminal_hotkey)
}

/// P0-3 / §10: replacing an already-stored secret is an explicit-authorization
/// action, not a routine settings update.
///
/// The confirmation is owned by the backend (native dialog) and is only asked
/// for when a usable key already exists — first-time creation on a fresh
/// install destroys nothing and stays a single click. A declined dialog returns
/// [`AppError::Cancelled`] *before* the staged transaction starts, so the old
/// key and its settings pointer are untouched.
///
/// `confirm` receives the dialog body and returns whether the user accepted;
/// it is injected so the transaction can be tested without an `AppHandle`.
pub async fn set_llm_api_key_guarded<C, Fut>(
    store: &SettingsStore,
    key: &str,
    keys: &(dyn LlmKeyStore + Sync),
    confirm: C,
) -> Result<(), AppError>
where
    C: FnOnce(String) -> Fut + Send,
    Fut: std::future::Future<Output = Result<bool, AppError>> + Send,
{
    let settings = store.get_all()?;
    let replacing = store.key_present_with(&settings, keys);
    if replacing {
        let body = crate::i18n::tl("backend.confirm.replaceKeyBody", &[]);
        if !confirm(body).await? {
            return Err(AppError::Cancelled);
        }
    }
    store.set_llm_api_key_with(key, keys)
}

#[tauri::command]
pub async fn set_llm_api_key(
    app: tauri::AppHandle,
    key: String,
    store: State<'_, SettingsStore>,
) -> Result<(), AppError> {
    let title = crate::i18n::tl("backend.confirm.replaceKeyTitle", &[]);
    set_llm_api_key_guarded(&store, &key, &KeychainLlmKeyStore, move |body| async move {
        crate::commands::op_manager::show_native_confirm(&app, &title, &body).await
    })
    .await
}

/// GATE A / A2: status of the stored LLM API key. No key material — not even a
/// trailing fragment — is returned to the renderer.
#[derive(serde::Serialize, Debug, PartialEq)]
pub struct LlmKeyStatus {
    /// A usable key exists (Keychain entry, or a legacy plaintext value).
    pub has_key: bool,
    /// The key lives in the OS Keychain rather than in `settings.json`.
    pub key_in_keychain: bool,
}

#[tauri::command]
pub fn get_llm_api_key(store: State<'_, SettingsStore>) -> Result<LlmKeyStatus, AppError> {
    let settings = store.get_all()?;
    if settings.llm.key_in_keychain {
        // P0-3 / R-13: a real read of the referenced item. If it is missing or
        // unreadable, report has_key=false instead of trusting the stale flag.
        let account = referenced_account(&settings).unwrap_or_else(|| KEYCHAIN_USER.to_string());
        let present = match KeychainLlmKeyStore.read_at(&account) {
            Ok(Some(key)) => !key.is_empty(),
            Ok(None) => false,
            Err(e) => {
                log::warn!(
                    "Could not read the LLM API key from the OS Keychain while reporting status: \
                     {}",
                    e
                );
                false
            }
        };
        return Ok(LlmKeyStatus {
            has_key: present,
            key_in_keychain: present,
        });
    }
    Ok(LlmKeyStatus {
        has_key: !settings.llm.api_key.is_empty(),
        key_in_keychain: false,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::collections::{HashMap, HashSet};
    use std::sync::Mutex;

    /// In-memory fake keyed by Keychain account id. `mock_semantics` reproduces
    /// `keyring`'s mock store: a write is only visible to the *same* entry, so a
    /// read through a new entry returns `None`. It never touches the real
    /// Keychain.
    pub(crate) struct FakeKeyStore {
        pub(crate) available: bool,
        pub(crate) fail_write: bool,
        pub(crate) fail_read: bool,
        pub(crate) corrupt_readback: bool,
        pub(crate) mock_semantics: bool,
        /// Accounts whose `delete_at` fails (simulates an OS delete failure).
        pub(crate) fail_delete_accounts: Mutex<HashSet<String>>,
        pub(crate) data: Mutex<HashMap<String, String>>,
    }

    impl FakeKeyStore {
        pub(crate) fn new() -> Self {
            Self {
                available: true,
                fail_write: false,
                fail_read: false,
                corrupt_readback: false,
                mock_semantics: false,
                fail_delete_accounts: Mutex::new(HashSet::new()),
                data: Mutex::new(HashMap::new()),
            }
        }

        /// Number of stored items (used to prove a candidate was cleaned up).
        pub(crate) fn len(&self) -> usize {
            self.data.lock().unwrap().len()
        }

        /// Raw stored value, bypassing read-failure/corruption injection.
        pub(crate) fn raw(&self, account: &str) -> Option<String> {
            self.data.lock().unwrap().get(account).cloned()
        }
    }

    impl LlmKeyStore for FakeKeyStore {
        fn is_available(&self) -> bool {
            self.available
        }
        fn write_at(&self, account: &str, key: &str) -> Result<(), AppError> {
            if self.fail_write {
                return Err(AppError::Config("write failed".into()));
            }
            self.data
                .lock()
                .unwrap()
                .insert(account.to_string(), key.to_string());
            Ok(())
        }
        fn read_at(&self, account: &str) -> Result<Option<String>, AppError> {
            if self.fail_read {
                return Err(AppError::Config("read failed".into()));
            }
            if self.mock_semantics {
                // A fresh Entry sees nothing.
                return Ok(None);
            }
            let value = self.data.lock().unwrap().get(account).cloned();
            Ok(value.map(|v| {
                if self.corrupt_readback {
                    "corrupted".to_string()
                } else {
                    v
                }
            }))
        }
        fn delete_at(&self, account: &str) -> Result<(), AppError> {
            if self.fail_delete_accounts.lock().unwrap().contains(account) {
                return Err(AppError::Config("delete failed".into()));
            }
            self.data.lock().unwrap().remove(account);
            Ok(())
        }
    }

    fn store_with(api_key: &str, key_in_keychain: bool) -> (tempfile::TempDir, SettingsStore) {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut settings = AppSettings::default();
        settings.llm.api_key = api_key.to_string();
        settings.llm.key_in_keychain = key_in_keychain;
        let content = serde_json::to_string_pretty(&settings).unwrap();
        fs::write(dir.path().join("settings.json"), content).unwrap();
        let store = SettingsStore::new(dir.path());
        (dir, store)
    }

    /// An empty store whose settings.json is already materialized on disk.
    fn store_empty() -> (tempfile::TempDir, SettingsStore) {
        store_with("", false)
    }

    /// Seed a store that already holds a versioned key, returning its account id.
    fn seed_versioned(store: &SettingsStore, fake: &FakeKeyStore, key: &str) -> String {
        store
            .set_llm_api_key_with(key, fake)
            .expect("seed versioned key");
        store
            .get_all()
            .unwrap()
            .llm
            .keychain_account
            .expect("seed must set an account")
    }

    // ── P0-3 staged/versioned rotation ──────────────────────────────────

    #[test]
    fn first_time_creation_writes_a_versioned_item() {
        let (_dir, store) = store_empty();
        let fake = FakeKeyStore::new();
        store.set_llm_api_key_with("sk-first", &fake).expect("set");

        let settings = store.get_all().unwrap();
        let account = settings
            .llm
            .keychain_account
            .clone()
            .expect("must point at a versioned item");
        assert!(account.starts_with(KEYCHAIN_ACCOUNT_PREFIX));
        assert_ne!(
            account, KEYCHAIN_USER,
            "must not reuse the shared legacy id"
        );
        assert!(settings.llm.key_in_keychain);
        assert_eq!(settings.llm.api_key, "");
        assert_eq!(fake.read_at(&account).unwrap(), Some("sk-first".into()));
        assert!(settings.llm.orphaned_keychain_items.is_empty());
        assert_eq!(fake.len(), 1, "exactly one Keychain item");
    }

    #[test]
    fn successful_replacement_rotates_and_deletes_the_old_item() {
        let (_dir, store) = store_empty();
        let fake = FakeKeyStore::new();
        let old_account = seed_versioned(&store, &fake, "sk-old");

        store
            .set_llm_api_key_with("sk-new", &fake)
            .expect("replace");

        let settings = store.get_all().unwrap();
        let new_account = settings.llm.keychain_account.clone().expect("account");
        assert_ne!(old_account, new_account, "must be a new versioned item");
        assert_eq!(
            fake.read_at(&old_account).unwrap(),
            None,
            "the previous item must be deleted after a successful rotation"
        );
        assert_eq!(fake.read_at(&new_account).unwrap(), Some("sk-new".into()));
        assert!(settings.llm.orphaned_keychain_items.is_empty());
        assert_eq!(fake.len(), 1);
    }

    #[test]
    fn candidate_write_failure_preserves_the_old_key() {
        let (_dir, store) = store_empty();
        let mut fake = FakeKeyStore::new();
        let old_account = seed_versioned(&store, &fake, "sk-old");
        fake.fail_write = true;

        assert!(store.set_llm_api_key_with("sk-new", &fake).is_err());

        let settings = store.get_all().unwrap();
        assert_eq!(
            settings.llm.keychain_account.as_deref(),
            Some(old_account.as_str()),
            "pointer must be untouched"
        );
        assert!(settings.llm.key_in_keychain);
        assert_eq!(fake.raw(&old_account), Some("sk-old".into()));
        assert_eq!(fake.len(), 1, "no candidate item may survive");
    }

    #[test]
    fn readback_error_preserves_the_old_key() {
        let (_dir, store) = store_empty();
        let mut fake = FakeKeyStore::new();
        let old_account = seed_versioned(&store, &fake, "sk-old");
        fake.fail_read = true;

        assert!(store.set_llm_api_key_with("sk-new", &fake).is_err());

        let settings = store.get_all().unwrap();
        assert_eq!(
            settings.llm.keychain_account.as_deref(),
            Some(old_account.as_str())
        );
        assert_eq!(fake.raw(&old_account), Some("sk-old".into()));
        assert_eq!(fake.len(), 1, "the unverified candidate must be removed");
    }

    #[test]
    fn readback_mismatch_preserves_the_old_key() {
        let (_dir, store) = store_empty();
        let mut fake = FakeKeyStore::new();
        let old_account = seed_versioned(&store, &fake, "sk-old");
        fake.corrupt_readback = true;

        assert!(store.set_llm_api_key_with("sk-new", &fake).is_err());

        let settings = store.get_all().unwrap();
        assert_eq!(
            settings.llm.keychain_account.as_deref(),
            Some(old_account.as_str())
        );
        assert_eq!(fake.raw(&old_account), Some("sk-old".into()));
        assert_eq!(fake.len(), 1, "the mismatching candidate must be removed");
    }

    #[test]
    fn settings_persistence_failure_preserves_the_old_key() {
        let (_dir, store) = store_empty();
        let fake = FakeKeyStore::new();
        let old_account = seed_versioned(&store, &fake, "sk-old");

        // Sabotage the settings path so `update_all` fails after the candidate
        // has been written and verified.
        let path = store.path.clone();
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();

        assert!(store.set_llm_api_key_with("sk-new", &fake).is_err());

        // In-memory settings untouched (update_all writes disk first, then memory).
        let settings = store.get_all().unwrap();
        assert_eq!(
            settings.llm.keychain_account.as_deref(),
            Some(old_account.as_str())
        );
        assert_eq!(fake.raw(&old_account), Some("sk-old".into()));
        assert_eq!(fake.len(), 1, "the candidate must be cleaned up");

        let _ = fs::remove_dir(&path);
    }

    // ── Stage 4 rollback (pointer-confirmation failure) ─────────────────

    #[test]
    fn stage_four_rollback_keeps_a_newer_writers_pointer() {
        let (_dir, store) = store_empty();
        let fake = FakeKeyStore::new();
        let original_account = seed_versioned(&store, &fake, "sk-old");
        let original = store.get_all().unwrap();

        // A second rotation committed after this rotation's Stage 3: the pointer
        // now names a different item than the one this rotation wrote.
        let mut newer = store.get_all().unwrap();
        newer.llm.keychain_account = Some("llm-api-key-newer".into());
        newer.llm.endpoint = "https://newer.example/v1".into();
        store.update_all(&newer).unwrap();

        let deletable = store.rollback_key_pointer(&fake, &original, "llm-api-key-ours");

        assert!(deletable, "an uncommitted candidate is safe to delete");
        let after = store.get_all().unwrap();
        assert_eq!(
            after.llm.keychain_account.as_deref(),
            Some("llm-api-key-newer"),
            "the newer rotation's pointer must never be overwritten"
        );
        assert_eq!(after.llm.endpoint, "https://newer.example/v1");
        assert_ne!(
            after.llm.keychain_account.as_deref(),
            Some(original_account.as_str()),
            "the stale snapshot must not be resurrected"
        );
        let on_disk: AppSettings =
            serde_json::from_str(&fs::read_to_string(&store.path).unwrap()).unwrap();
        assert_eq!(
            on_disk.llm.keychain_account.as_deref(),
            Some("llm-api-key-newer"),
            "the newer pointer must also survive on disk"
        );
    }

    #[test]
    fn stage_four_rollback_restores_only_the_key_reference() {
        let (_dir, store) = store_empty();
        let fake = FakeKeyStore::new();
        let original_account = seed_versioned(&store, &fake, "sk-old");
        let mut original = store.get_all().unwrap();
        original.llm.endpoint = "https://old.example/v1".into();
        original.llm.orphaned_keychain_items = vec!["acct-old-orphan".into()];

        // The candidate pointer is committed, and a concurrent confirmed write
        // changed the endpoint and the orphan ledger in the meantime.
        let candidate = "llm-api-key-candidate";
        let mut current = store.get_all().unwrap();
        current.llm.keychain_account = Some(candidate.into());
        current.llm.endpoint = "https://new.example/v1".into();
        current.llm.orphaned_keychain_items = vec!["acct-new-orphan".into()];
        store.update_all(&current).unwrap();

        assert!(store.rollback_key_pointer(&fake, &original, candidate));

        let after = store.get_all().unwrap();
        assert_eq!(
            after.llm.keychain_account.as_deref(),
            Some(original_account.as_str()),
            "the key reference is restored"
        );
        assert!(after.llm.key_in_keychain);
        assert_eq!(after.llm.api_key, "");
        assert_eq!(
            after.llm.endpoint, "https://new.example/v1",
            "the newer endpoint must be preserved"
        );
        assert_eq!(
            after.llm.orphaned_keychain_items,
            vec!["acct-new-orphan".to_string()],
            "the newer orphan ledger must be preserved"
        );
    }

    #[test]
    fn stage_four_rollback_keeps_the_candidate_when_it_cannot_be_saved() {
        let (_dir, store) = store_empty();
        let fake = FakeKeyStore::new();
        let _original_account = seed_versioned(&store, &fake, "sk-old");
        let original = store.get_all().unwrap();

        let candidate = "llm-api-key-candidate";
        let mut current = store.get_all().unwrap();
        current.llm.keychain_account = Some(candidate.into());
        store.update_all(&current).unwrap();

        // Sabotage the settings path so the rollback write fails.
        let path = store.path.clone();
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();

        let deletable = store.rollback_key_pointer(&fake, &original, candidate);

        assert!(
            !deletable,
            "a candidate that is still referenced must not be deleted"
        );
        assert_eq!(
            store.get_all().unwrap().llm.keychain_account.as_deref(),
            Some(candidate)
        );
        let _ = fs::remove_dir(&path);
    }

    /// A rotation's rollback must never resurrect a previous item that no
    /// longer exists.
    ///
    /// Deterministic reproduction of the reported interleaving, reduced to the
    /// rollback step: the pre-rotation snapshot names an item that has already
    /// been deleted (by a completed rotation or by another process), while the
    /// settings pointer still names this rotation's own candidate — so the
    /// still-ours check passes and the old code would restore the dead account.
    #[test]
    fn stage_four_rollback_never_restores_a_deleted_previous_item() {
        let (_dir, store) = store_empty();
        let fake = FakeKeyStore::new();
        let deleted_previous = "llm-api-key-deleted";
        let candidate = "llm-api-key-candidate";

        fake.write_at(candidate, "sk-new").unwrap();
        let mut original = AppSettings::default();
        original.llm.key_in_keychain = true;
        original.llm.keychain_account = Some(deleted_previous.into());

        let mut current = store.get_all().unwrap();
        current.llm.key_in_keychain = true;
        current.llm.keychain_account = Some(candidate.into());
        store.update_all(&current).unwrap();

        let deletable = store.rollback_key_pointer(&fake, &original, candidate);

        assert!(
            !deletable,
            "the candidate is still referenced and must be kept"
        );
        let after = store.get_all().unwrap();
        assert_eq!(
            after.llm.keychain_account.as_deref(),
            Some(candidate),
            "settings must never be pointed at a deleted Keychain item"
        );
        assert_eq!(fake.read_at(candidate).unwrap(), Some("sk-new".into()));
        assert_eq!(fake.read_at(deleted_previous).unwrap(), None);
        assert!(
            store.llm_config_with_key_store(&fake).is_ok(),
            "the store must still resolve a usable key"
        );
    }

    /// End-to-end: after a rotation has deleted the item an earlier snapshot
    /// names, a later rotation whose Stage 4 fails must keep a live pointer.
    #[test]
    fn a_failed_pointer_confirmation_after_a_completed_rotation_keeps_a_live_key() {
        let (_dir, store) = store_empty();
        let fake = FakeKeyStore::new();
        let p0 = seed_versioned(&store, &fake, "sk-p0");

        store.set_llm_api_key_with("sk-p1", &fake).expect("r1");
        let p1 = store
            .get_all()
            .unwrap()
            .llm
            .keychain_account
            .clone()
            .expect("r1 pointer");
        assert_eq!(fake.read_at(&p0).unwrap(), None, "R1 deletes P0");

        FAIL_NEXT_POINTER_CONFIRMATION.with(|flag| flag.set(true));
        assert!(store.set_llm_api_key_with("sk-p2", &fake).is_err());

        let settings = store.get_all().unwrap();
        let pointer = settings.llm.keychain_account.clone().expect("pointer");
        assert_ne!(
            pointer, p0,
            "the rollback must not resurrect the deleted item"
        );
        assert_eq!(pointer, p1, "the rollback restores the live previous item");
        assert_eq!(
            fake.read_at(&pointer).unwrap(),
            Some("sk-p1".into()),
            "the pointer must name a live, readable item"
        );
        assert!(
            store.llm_config_with_key_store(&fake).is_ok(),
            "no API key may be lost on this failure path"
        );
        assert_eq!(fake.len(), 1, "only the referenced item may remain");
    }

    /// Two rotations running at the same time leave exactly one live pointer.
    ///
    /// The rotation guard serialises the whole lifecycle, so the second
    /// rotation snapshots the first rotation's committed pointer (not the
    /// original item), and can only delete items nothing references any more.
    #[test]
    fn two_overlapping_rotations_keep_exactly_one_live_pointer() {
        let (_dir, store) = store_empty();
        let store = std::sync::Arc::new(store);
        let fake = std::sync::Arc::new(FakeKeyStore::new());
        let p0 = seed_versioned(&store, &fake, "sk-p0");

        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let mut handles = Vec::new();
        for key in ["sk-a", "sk-b"] {
            let store = std::sync::Arc::clone(&store);
            let fake = std::sync::Arc::clone(&fake);
            let barrier = std::sync::Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                store.set_llm_api_key_with(key, fake.as_ref())
            }));
        }
        for handle in handles {
            handle.join().expect("rotation thread").expect("rotation");
        }

        let settings = store.get_all().unwrap();
        let pointer = settings
            .llm
            .keychain_account
            .clone()
            .expect("exactly one pointer");
        let value = fake
            .read_at(&pointer)
            .unwrap()
            .expect("the referenced item must exist");
        assert!(value == "sk-a" || value == "sk-b");
        assert_eq!(
            fake.read_at(&p0).unwrap(),
            None,
            "the original item is retired"
        );
        assert!(
            store.llm_config_with_key_store(fake.as_ref()).is_ok(),
            "the final pointer must resolve a usable key"
        );
        // Any unreferenced candidate is an allowed orphan, but the referenced
        // item must never have been deleted.
        assert!(fake.len() >= 1);
    }

    /// A Stage 4 failure must not roll unrelated settings back to the snapshot.
    ///
    /// The orphan ledger is not used here because a rotation legitimately
    /// retires unreferenced orphans before it starts; `model` is an unrelated
    /// non-secret field that only a rollback of a full snapshot could revert.
    #[test]
    fn a_failed_pointer_confirmation_keeps_a_concurrent_settings_write() {
        let (_dir, store) = store_empty();
        let store = std::sync::Arc::new(store);
        let fake = FakeKeyStore::new();
        let p0 = seed_versioned(&store, &fake, "sk-p0");

        // A confirmed settings write lands between Stage 3 and Stage 4 (the
        // hook runs before the pointer-durability read). It only changes
        // unrelated settings and must not be reverted by the key rollback.
        let concurrent = std::sync::Arc::clone(&store);
        BEFORE_POINTER_CONFIRMATION_FAILURE.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move || {
                let mut newer = concurrent.get_all().unwrap();
                newer.llm.endpoint = "https://newer.example/v1".into();
                newer.llm.model = "newer-model".into();
                concurrent.update_all(&newer).unwrap();
            }));
        });
        FAIL_NEXT_POINTER_CONFIRMATION.with(|flag| flag.set(true));

        assert!(store.set_llm_api_key_with("sk-new", &fake).is_err());

        let after = store.get_all().unwrap();
        assert_eq!(
            after.llm.endpoint, "https://newer.example/v1",
            "the rollback must not revert the concurrent endpoint write"
        );
        assert_eq!(
            after.llm.model, "newer-model",
            "the rollback must not revert the concurrent model write"
        );
        assert_eq!(
            after.llm.keychain_account.as_deref(),
            Some(p0.as_str()),
            "only the key reference is rolled back"
        );
        assert!(fake.read_at(&p0).unwrap().is_some());
        assert!(store.llm_config_with_key_store(&fake).is_ok());
    }

    #[test]
    fn stage_four_rollback_never_restores_a_full_snapshot() {
        let src = include_str!("settings.rs");
        let production = src
            .split("#[cfg(test)]\npub(crate) mod tests")
            .next()
            .expect("production source");
        let stage_four = production
            .split("// Stage 4: confirm the pointer is durably on disk")
            .nth(1)
            .expect("stage 4 block");
        let stage_four = stage_four
            .split("// Stage 5:")
            .next()
            .expect("stage 5 boundary");
        assert!(
            stage_four.contains("rollback_key_pointer("),
            "Stage 4 must use the conditional key-reference rollback"
        );
        assert!(
            !stage_four.contains("update_all("),
            "Stage 4 must not restore a stale full settings snapshot"
        );
    }

    #[test]
    fn cleanup_failure_after_successful_rotation_records_an_orphan() {
        let (_dir, store) = store_empty();
        let fake = FakeKeyStore::new();
        let old_account = seed_versioned(&store, &fake, "sk-old");
        fake.fail_delete_accounts
            .lock()
            .unwrap()
            .insert(old_account.clone());

        // The rotation must still succeed even though the old item cannot be
        // deleted — the new key is already live and referenced.
        store
            .set_llm_api_key_with("sk-new", &fake)
            .expect("rotation must succeed");

        let settings = store.get_all().unwrap();
        let new_account = settings.llm.keychain_account.clone().expect("new account");
        assert_ne!(old_account, new_account);
        assert_eq!(
            settings.llm.orphaned_keychain_items,
            vec![old_account.clone()],
            "the undeleted previous item must be recorded as an orphan"
        );
        assert_eq!(
            fake.raw(&old_account),
            Some("sk-old".into()),
            "the orphaned item still exists (delete failed)"
        );
        assert_eq!(fake.raw(&new_account), Some("sk-new".into()));

        // A cleanup retry while the delete still fails must keep the orphan.
        store
            .cleanup_orphaned_keychain_items_with(&fake)
            .expect("cleanup retry");
        assert_eq!(
            store.get_all().unwrap().llm.orphaned_keychain_items,
            vec![old_account.clone()]
        );

        // Once the delete works, the orphan is cleared and the item removed.
        fake.fail_delete_accounts.lock().unwrap().clear();
        store
            .cleanup_orphaned_keychain_items_with(&fake)
            .expect("cleanup succeeds");
        assert!(store
            .get_all()
            .unwrap()
            .llm
            .orphaned_keychain_items
            .is_empty());
        assert_eq!(fake.raw(&old_account), None);
    }

    #[test]
    fn cleanup_never_deletes_the_referenced_item() {
        let (_dir, store) = store_empty();
        let fake = FakeKeyStore::new();
        let referenced = seed_versioned(&store, &fake, "sk-live");

        // Mis-record the referenced account as an orphan and try to clean up.
        let mut settings = store.get_all().unwrap();
        settings
            .llm
            .orphaned_keychain_items
            .push(referenced.clone());
        store.update_all(&settings).unwrap();

        store
            .cleanup_orphaned_keychain_items_with(&fake)
            .expect("cleanup");

        assert_eq!(
            fake.raw(&referenced),
            Some("sk-live".into()),
            "the referenced item must never be deleted"
        );
        assert!(
            store
                .get_all()
                .unwrap()
                .llm
                .orphaned_keychain_items
                .is_empty(),
            "the mis-recorded referenced item is dropped from the ledger, not deleted"
        );
    }

    #[test]
    fn restart_recovery_reads_the_versioned_account() {
        let dir = tempfile::tempdir().unwrap();
        let fake = FakeKeyStore::new();
        {
            let store = SettingsStore::new(dir.path());
            store
                .set_llm_api_key_with("sk-persist", &fake)
                .expect("set");
        }

        // Simulate a restart: a brand-new store reading the same directory.
        let store2 = SettingsStore::new(dir.path());
        let settings = store2.get_all().unwrap();
        assert!(settings.llm.key_in_keychain);
        let account = settings
            .llm
            .keychain_account
            .clone()
            .expect("the pointer must have been persisted durably");
        assert_eq!(fake.read_at(&account).unwrap(), Some("sk-persist".into()));
    }

    #[test]
    fn migration_from_the_legacy_fixed_account_moves_to_a_versioned_item() {
        // An old install: key_in_keychain=true, but no keychain_account, and the
        // secret still lives in the fixed legacy account.
        let (_dir, store) = store_with("", true);
        let fake = FakeKeyStore::new();
        fake.data
            .lock()
            .unwrap()
            .insert(KEYCHAIN_USER.to_string(), "sk-legacy".to_string());

        store
            .migrate_llm_key_with(&fake)
            .expect("migrate legacy keychain key");

        let settings = store.get_all().unwrap();
        let account = settings
            .llm
            .keychain_account
            .clone()
            .expect("must point at a new versioned item");
        assert_eq!(fake.read_at(&account).unwrap(), Some("sk-legacy".into()));
        assert_eq!(
            fake.raw(KEYCHAIN_USER),
            None,
            "the legacy fixed-account item must be deleted after the pointer switch"
        );
        assert!(settings.llm.key_in_keychain);
        assert_eq!(settings.llm.api_key, "");
    }

    #[test]
    fn migration_from_a_missing_legacy_entry_reports_an_error() {
        let (_dir, store) = store_with("", true);
        let fake = FakeKeyStore::new(); // no legacy item present

        let err = store.migrate_llm_key_with(&fake).unwrap_err();
        assert!(
            err.to_string().to_lowercase().contains("legacy"),
            "expected a legacy-missing error, got: {}",
            err
        );
        let settings = store.get_all().unwrap();
        assert!(
            settings.llm.keychain_account.is_none(),
            "an un-migratable pointer must not be written"
        );
    }

    #[test]
    fn an_inbound_settings_object_cannot_touch_the_keychain_pointer() {
        let (_dir, store) = store_empty();
        let fake = FakeKeyStore::new();
        let account = seed_versioned(&store, &fake, "sk-stored");

        let mut incoming = AppSettings::default();
        incoming.llm.api_key = "sk-injected".into();
        incoming.llm.key_in_keychain = false;
        incoming.llm.keychain_account = Some("attacker-controlled".into());
        incoming.llm.orphaned_keychain_items = vec!["victim-account".into()];

        store.restore_secret_fields(&mut incoming).unwrap();
        assert_eq!(
            incoming.llm.keychain_account.as_deref(),
            Some(account.as_str())
        );
        assert!(incoming.llm.orphaned_keychain_items.is_empty());
        assert!(incoming.llm.key_in_keychain);
        assert_eq!(incoming.llm.api_key, "");
    }

    // ── P0-3 / §10: replacing a stored secret needs explicit authorization ──

    /// First-time creation destroys nothing, so it must not prompt. The
    /// injected confirm would refuse, which proves it is never called.
    #[tokio::test]
    async fn first_time_key_creation_does_not_require_confirmation() {
        let (_dir, store) = store_empty();
        let fake = FakeKeyStore::new();
        let prompted = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = prompted.clone();

        set_llm_api_key_guarded(&store, "sk-first", &fake, move |_body| {
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
            async { Ok(false) }
        })
        .await
        .expect("first-time creation must not need a confirmation");

        assert!(!prompted.load(std::sync::atomic::Ordering::SeqCst));
        assert!(store.key_present_with(&store.get_all().unwrap(), &fake));
        assert_eq!(fake.len(), 1);
    }

    /// Declining the native dialog must leave the previous key, its account id
    /// and its settings pointer exactly as they were, and must not leave a
    /// half-written candidate item behind.
    #[tokio::test]
    async fn declining_a_replacement_keeps_the_previous_key() {
        let (_dir, store) = store_empty();
        let fake = FakeKeyStore::new();
        let previous = seed_versioned(&store, &fake, "sk-old");
        let before = store.get_all().unwrap();
        let prompted = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = prompted.clone();

        let err = set_llm_api_key_guarded(&store, "sk-new", &fake, move |body| {
            assert!(
                !body.is_empty(),
                "the dialog body must explain the replacement"
            );
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
            async { Ok(false) }
        })
        .await
        .expect_err("a declined replacement must fail");

        assert!(matches!(err, AppError::Cancelled));
        assert!(prompted.load(std::sync::atomic::Ordering::SeqCst));
        let after = store.get_all().unwrap();
        assert_eq!(
            after.llm.keychain_account.as_deref(),
            Some(previous.as_str()),
            "the pointer must not move"
        );
        assert_eq!(after.llm.key_in_keychain, before.llm.key_in_keychain);
        assert_eq!(after.llm.api_key, before.llm.api_key);
        assert_eq!(fake.raw(&previous).as_deref(), Some("sk-old"));
        assert_eq!(fake.len(), 1, "no uncommitted candidate may remain");
    }

    /// Accepting the dialog performs the normal staged rotation: a new item
    /// becomes the referenced one and the previous item is deleted only after
    /// the pointer switch is durable.
    #[tokio::test]
    async fn confirming_a_replacement_rotates_the_key() {
        let (_dir, store) = store_empty();
        let fake = FakeKeyStore::new();
        let previous = seed_versioned(&store, &fake, "sk-old");

        set_llm_api_key_guarded(&store, "sk-new", &fake, |_body| async { Ok(true) })
            .await
            .expect("confirmed replacement");

        let settings = store.get_all().unwrap();
        let account = settings.llm.keychain_account.clone().expect("new account");
        assert_ne!(account, previous, "the new key must live in a new item");
        assert_eq!(fake.read_at(&account).unwrap(), Some("sk-new".into()));
        assert_eq!(fake.raw(&previous), None, "the old item is cleaned up");
        assert_eq!(fake.len(), 1);
        assert!(settings.llm.key_in_keychain);
        assert_eq!(settings.llm.api_key, "");
    }

    /// The dialog is asked only when a *usable* key exists: a stale
    /// `key_in_keychain` flag whose item has vanished is not a replacement.
    #[tokio::test]
    async fn a_missing_keychain_item_is_not_treated_as_a_replacement() {
        let (_dir, store) = store_with("", true);
        let fake = FakeKeyStore::new(); // flag set, no item

        set_llm_api_key_guarded(&store, "sk-first", &fake, |_body| async {
            panic!("a missing item must not prompt")
        })
        .await
        .expect("creation on top of a stale flag");
    }

    /// R-13: the redacted wrapper must report `has_api_key = false` when the
    /// referenced Keychain item is missing, even though the stale flag is true.
    /// This reads the real backend (which returns `None` for the bogus account,
    /// or an error on an unavailable backend — both resolve to `false`).
    #[test]
    fn has_api_key_reports_false_when_the_keychain_item_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let mut settings = AppSettings::default();
        settings.llm.key_in_keychain = true;
        settings.llm.keychain_account =
            Some(format!("definitely-missing-{}", uuid::Uuid::new_v4()));
        fs::write(
            dir.path().join("settings.json"),
            serde_json::to_string_pretty(&settings).unwrap(),
        )
        .unwrap();
        let store = SettingsStore::new(dir.path());

        let redacted = store.redacted().expect("redacted");
        assert!(
            !redacted.has_api_key(),
            "a missing Keychain item must report has_api_key=false"
        );
    }

    #[test]
    fn migration_succeeds_only_after_a_separate_entry_readback() {
        let (_dir, store) = store_with("sk-original", false);
        let fake = FakeKeyStore::new();
        store.migrate_llm_key_with(&fake).expect("migrate");

        let settings = store.get_all().unwrap();
        assert_eq!(settings.llm.api_key, "", "plaintext must be cleared");
        assert!(settings.llm.key_in_keychain);
        let account = settings
            .llm
            .keychain_account
            .clone()
            .expect("must point at a versioned item");
        assert_eq!(
            fake.read_at(&account).unwrap(),
            Some("sk-original".into()),
            "the legacy plaintext must now live in the versioned item"
        );
    }

    #[test]
    fn migration_is_idempotent() {
        let (_dir, store) = store_with("sk-original", false);
        let fake = FakeKeyStore::new();
        store.migrate_llm_key_with(&fake).unwrap();
        store.migrate_llm_key_with(&fake).unwrap();
        let settings = store.get_all().unwrap();
        assert!(settings.llm.key_in_keychain);
        assert_eq!(settings.llm.api_key, "");
    }

    #[test]
    fn migration_preserves_the_key_when_the_keychain_is_unavailable() {
        let (_dir, store) = store_with("sk-original", false);
        let mut fake = FakeKeyStore::new();
        fake.available = false;
        let err = store.migrate_llm_key_with(&fake).unwrap_err();
        assert!(err.to_string().contains("Keychain unavailable"), "{}", err);

        let settings = store.get_all().unwrap();
        assert_eq!(settings.llm.api_key, "sk-original");
        assert!(
            !settings.llm.key_in_keychain,
            "must not claim a secure migration"
        );
    }

    #[test]
    fn migration_preserves_the_key_when_the_write_fails() {
        let (_dir, store) = store_with("sk-original", false);
        let mut fake = FakeKeyStore::new();
        fake.fail_write = true;
        assert!(store.migrate_llm_key_with(&fake).is_err());

        let settings = store.get_all().unwrap();
        assert_eq!(settings.llm.api_key, "sk-original");
        assert!(!settings.llm.key_in_keychain);
    }

    #[test]
    fn migration_preserves_the_key_when_the_readback_fails() {
        let (_dir, store) = store_with("sk-original", false);
        let mut fake = FakeKeyStore::new();
        fake.fail_read = true;
        assert!(store.migrate_llm_key_with(&fake).is_err());

        let settings = store.get_all().unwrap();
        assert_eq!(settings.llm.api_key, "sk-original");
        assert!(!settings.llm.key_in_keychain);
    }

    #[test]
    fn migration_preserves_the_key_when_the_readback_mismatches() {
        let (_dir, store) = store_with("sk-original", false);
        let mut fake = FakeKeyStore::new();
        fake.corrupt_readback = true;
        assert!(store.migrate_llm_key_with(&fake).is_err());

        let settings = store.get_all().unwrap();
        assert_eq!(settings.llm.api_key, "sk-original");
        assert!(!settings.llm.key_in_keychain);
    }

    /// The exact regression the audit found: with `keyring`'s mock store a read
    /// through a separate entry returns nothing, so the old code "verified" its
    /// own write and destroyed the key. Now the key survives.
    #[test]
    fn migration_preserves_the_key_under_mock_backend_semantics() {
        let (_dir, store) = store_with("sk-original", false);
        let mut fake = FakeKeyStore::new();
        fake.mock_semantics = true;
        assert!(store.migrate_llm_key_with(&fake).is_err());

        let settings = store.get_all().unwrap();
        assert_eq!(settings.llm.api_key, "sk-original");
        assert!(!settings.llm.key_in_keychain);
    }

    #[test]
    fn set_api_key_verifies_through_a_separate_entry() {
        let (_dir, store) = store_with("", false);
        let fake = FakeKeyStore::new();
        store.set_llm_api_key_with("sk-new", &fake).expect("set");

        let settings = store.get_all().unwrap();
        assert!(settings.llm.key_in_keychain);
        assert_eq!(settings.llm.api_key, "");
        let account = settings
            .llm
            .keychain_account
            .clone()
            .expect("must point at a versioned item");
        assert_eq!(fake.read_at(&account).unwrap(), Some("sk-new".into()));
    }

    #[test]
    fn set_api_key_fails_and_stores_no_plaintext_when_unavailable() {
        let (_dir, store) = store_with("sk-old", false);
        let mut fake = FakeKeyStore::new();
        fake.available = false;
        let err = store.set_llm_api_key_with("sk-new", &fake).unwrap_err();
        assert!(err.to_string().contains("NOT saved"), "{}", err);

        let settings = store.get_all().unwrap();
        assert_eq!(
            settings.llm.api_key, "sk-old",
            "must not persist the new key in plaintext"
        );
        assert!(!settings.llm.key_in_keychain);
    }

    #[test]
    fn set_api_key_fails_when_the_readback_mismatches() {
        let (_dir, store) = store_with("sk-old", false);
        let mut fake = FakeKeyStore::new();
        fake.corrupt_readback = true;
        assert!(store.set_llm_api_key_with("sk-new", &fake).is_err());

        let settings = store.get_all().unwrap();
        assert_eq!(settings.llm.api_key, "sk-old");
        assert!(!settings.llm.key_in_keychain);
    }

    #[test]
    fn set_api_key_fails_when_the_write_fails() {
        let (_dir, store) = store_with("sk-old", false);
        let mut fake = FakeKeyStore::new();
        fake.fail_write = true;
        assert!(store.set_llm_api_key_with("sk-new", &fake).is_err());

        let settings = store.get_all().unwrap();
        assert_eq!(settings.llm.api_key, "sk-old");
        assert!(!settings.llm.key_in_keychain);
    }

    /// Test 5 (F-1 / P0-3): every rotation failure path must keep the previous
    /// key recoverable *and* must never echo the candidate plaintext into an
    /// error string or log line.
    #[test]
    fn rotation_failures_never_echo_the_plaintext_key() {
        let secret = "sk-must-never-leak";
        let (_dir, store) = store_with("", false);
        let mut fake = FakeKeyStore::new();
        fake.fail_write = true;
        let err = store
            .set_llm_api_key_with(secret, &fake)
            .expect_err("a write failure must fail the rotation");
        let rendered = format!("{err:?} {err}");
        assert!(
            !rendered.contains(secret),
            "the plaintext key leaked into the error: {rendered}"
        );
        assert!(fake.len() == 0, "the failed candidate was cleaned up");

        // A readback mismatch must not leak either, and the previous item stays.
        let mut fake = FakeKeyStore::new();
        fake.corrupt_readback = true;
        let err = store
            .set_llm_api_key_with(secret, &fake)
            .expect_err("a readback mismatch must fail the rotation");
        let rendered = format!("{err:?} {err}");
        assert!(
            !rendered.contains(secret),
            "the plaintext key leaked into the error: {rendered}"
        );
    }

    #[test]
    fn an_inbound_settings_object_cannot_touch_the_stored_api_key() {
        let (_dir, store) = store_with("sk-stored", true);
        let mut incoming = AppSettings::default();
        incoming.llm.api_key = "sk-injected".into();
        incoming.llm.key_in_keychain = false;

        store.restore_secret_fields(&mut incoming).unwrap();
        assert_eq!(incoming.llm.api_key, "sk-stored");
        assert!(incoming.llm.key_in_keychain);
    }

    #[test]
    fn a_partial_patch_cannot_set_an_api_key() {
        let mut patch = serde_json::json!({
            "llm": {
                "api_key": "sk-injected",
                "key_in_keychain": true,
                "keychain_account": "attacker-controlled",
                "orphaned_keychain_items": ["victim-account"],
                "model": "gpt"
            },
            "api_key": "sk-top-level"
        });
        strip_secret_patch_members(&mut patch);
        assert_eq!(patch["llm"]["api_key"], serde_json::Value::Null);
        assert_eq!(patch["llm"]["key_in_keychain"], serde_json::Value::Null);
        assert_eq!(patch["llm"]["keychain_account"], serde_json::Value::Null);
        assert_eq!(
            patch["llm"]["orphaned_keychain_items"],
            serde_json::Value::Null
        );
        assert_eq!(patch["llm"]["model"], "gpt");
        assert!(patch.get("api_key").is_none());
    }

    #[test]
    fn the_key_status_dto_carries_no_key_material() {
        let json = serde_json::to_string(&LlmKeyStatus {
            has_key: true,
            key_in_keychain: true,
        })
        .unwrap();
        assert!(!json.contains("sk-"));
        assert_eq!(json, r#"{"has_key":true,"key_in_keychain":true}"#);
    }

    #[cfg(unix)]
    #[test]
    fn settings_json_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, store) = store_with("sk-original", false);
        store.update_all(&store.get_all().unwrap()).unwrap();
        let mode = fs::metadata(dir.path().join("settings.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "settings.json must be 0600, got {:o}", mode);
        let dir_mode = fs::metadata(dir.path()).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700, "data dir must be 0700, got {:o}", dir_mode);
    }

    #[cfg(unix)]
    #[test]
    fn pre_existing_loose_permissions_are_tightened() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        fs::write(
            &path,
            serde_json::to_string(&AppSettings::default()).unwrap(),
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).unwrap();

        let _store = SettingsStore::new(dir.path());
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(dir.path()).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }

    /// P0-3: real macOS Keychain integration. Exercises a full rotation through
    /// two genuinely separate `keyring::Entry` instances (the writer lives inside
    /// `KeychainLlmKeyStore`, the readers are constructed here) and asserts the
    /// previous versioned item is deleted. Skipped only if the Keychain is
    /// genuinely unavailable (build without `apple-native` or no login Keychain),
    /// which it states on stderr.
    /// F-2b: the endpoint guard is evaluated under the settings lock, so a change
    /// made after the pre-dialog snapshot is detected at commit time and nothing
    /// is written.
    #[test]
    fn guarded_commit_rejects_a_stale_expected_endpoint() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = SettingsStore::new(dir.path());
        let approved = store.get_all().unwrap().llm.endpoint;

        // Another settings writer moves the endpoint after the dialog was approved.
        let mut concurrent = store.get_all().unwrap();
        concurrent.llm.endpoint = "https://concurrent.invalid/v1".to_string();
        store.update_all(&concurrent).unwrap();

        let err = store
            .commit_settings_guarded(&approved, |_| {
                panic!("build must not run when the approval is stale")
            })
            .expect_err("a stale approval must be refused");
        assert!(matches!(err, AppError::Config(_)), "got {err:?}");
        assert_eq!(
            store.get_all().unwrap().llm.endpoint,
            "https://concurrent.invalid/v1",
            "the concurrent write must not be overwritten"
        );
    }

    /// F-2b: `build` sees the settings that are current at commit time, so a key
    /// rotation that completed while a confirmation dialog was open is preserved
    /// instead of being reverted to a deleted Keychain item.
    #[test]
    fn guarded_commit_keeps_a_key_rotated_after_the_snapshot() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = SettingsStore::new(dir.path());
        let keys = FakeKeyStore::new();
        store.set_llm_api_key_with("sk-old", &keys).unwrap();

        // Snapshot taken before the (simulated) confirmation dialog.
        let snapshot = store.get_all().unwrap();
        let old_account = snapshot
            .llm
            .keychain_account
            .clone()
            .expect("versioned account");

        // A concurrent rotation completes while the dialog is open.
        store.set_llm_api_key_with("sk-new", &keys).unwrap();
        let rotated = store.get_all().unwrap();
        assert_ne!(
            rotated.llm.keychain_account, snapshot.llm.keychain_account,
            "precondition: the rotation changed the referenced item"
        );
        assert!(
            keys.raw(&old_account).is_none(),
            "precondition: the rotation deleted the previous item"
        );

        let applied = store
            .commit_settings_guarded(&snapshot.llm.endpoint, |current| {
                let mut next = snapshot.clone();
                copy_secret_fields(current, &mut next);
                Ok(next)
            })
            .expect("commit");
        assert_eq!(
            applied.llm.keychain_account, rotated.llm.keychain_account,
            "the commit must keep the rotated reference, not the snapshot's"
        );
        let config = store.llm_config_with_key_store(&keys).unwrap();
        assert_eq!(config.api_key, "sk-new");
    }

    #[cfg(target_os = "macos")]
    mod macos_keychain {
        use super::*;

        #[test]
        fn real_keychain_versioned_rotation_round_trips_and_deletes_old() {
            if !KeychainLlmKeyStore.is_available() {
                eprintln!(
                    "skipping real macOS Keychain rotation test: the Keychain is genuinely \
                     unavailable (keyring built without apple-native, or no login Keychain)"
                );
                return;
            }

            let dir = tempfile::tempdir().expect("tempdir");
            let store = SettingsStore::new(dir.path());

            store
                .set_llm_api_key_with("sk-first", &KeychainLlmKeyStore)
                .expect("first set");
            let first = store
                .get_all()
                .unwrap()
                .llm
                .keychain_account
                .clone()
                .expect("first account");

            // Verify through a SEPARATE, freshly constructed entry.
            let reader1 = keyring::Entry::new(KEYCHAIN_SERVICE, &first).expect("reader1");
            assert_eq!(reader1.get_password().expect("read first"), "sk-first");

            store
                .set_llm_api_key_with("sk-second", &KeychainLlmKeyStore)
                .expect("second set");
            let second = store
                .get_all()
                .unwrap()
                .llm
                .keychain_account
                .clone()
                .expect("second account");
            assert_ne!(first, second, "rotation must move to a new versioned item");

            let reader2 = keyring::Entry::new(KEYCHAIN_SERVICE, &second).expect("reader2");
            assert_eq!(reader2.get_password().expect("read second"), "sk-second");

            // The old versioned item must be gone after the pointer switch.
            let old = keyring::Entry::new(KEYCHAIN_SERVICE, &first).expect("old reader");
            assert!(
                matches!(old.get_password(), Err(keyring::Error::NoEntry)),
                "the previous versioned item should have been deleted"
            );

            // Clean the item(s) this test created.
            if let Ok(entry) = keyring::Entry::new(KEYCHAIN_SERVICE, &second) {
                let _ = entry.delete_credential();
            }
            for account in store.get_all().unwrap().llm.orphaned_keychain_items {
                if let Ok(entry) = keyring::Entry::new(KEYCHAIN_SERVICE, &account) {
                    let _ = entry.delete_credential();
                }
            }
        }
    }
}
