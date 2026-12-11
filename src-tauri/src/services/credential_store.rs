//! Secure credential storage (SEC-1).
//!
//! Git credentials are kept in the macOS Keychain rather than in the SQLite
//! database. The database keeps only non-secret metadata plus a `secret_store`
//! marker; the secret is read back lazily at `git` invocation time by the
//! generated askpass helper (which shells out to `security`), so the secret
//! never travels through the process environment, IPC, logs, or exports.

use crate::db::Database;
use crate::AppError;

/// Keychain service name shared by every stored credential.
const KEYCHAIN_SERVICE: &str = "git-switcher";

/// Abstraction over the secret store so migration logic can be unit-tested
/// against an in-memory fake (never touching the real user Keychain).
pub trait SecretBackend {
    fn set_secret(&self, id: &str, secret: &str) -> Result<(), AppError>;
    fn get_secret(&self, id: &str) -> Result<Option<String>, AppError>;
    fn delete_secret(&self, id: &str) -> Result<(), AppError>;
    fn is_available(&self) -> bool;
}

/// Real OS Keychain-backed store.
pub struct KeychainBackend;

fn entry(id: &str) -> Result<keyring::Entry, AppError> {
    keyring::Entry::new(KEYCHAIN_SERVICE, id)
        .map_err(|e| AppError::Config(format!("OS Keychain unavailable: {}", e)))
}

impl SecretBackend for KeychainBackend {
    fn set_secret(&self, id: &str, secret: &str) -> Result<(), AppError> {
        entry(id)?.set_password(secret).map_err(|e| {
            AppError::Config(format!("Failed to store credential in OS Keychain: {}", e))
        })
    }

    fn get_secret(&self, id: &str) -> Result<Option<String>, AppError> {
        match entry(id)?.get_password() {
            Ok(secret) => Ok(Some(secret)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(AppError::Config(format!(
                "Failed to read credential from OS Keychain: {}",
                e
            ))),
        }
    }

    fn delete_secret(&self, id: &str) -> Result<(), AppError> {
        match entry(id)?.delete_credential() {
            Ok(()) => Ok(()),
            Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(AppError::Config(format!(
                "Failed to delete credential from OS Keychain: {}",
                e
            ))),
        }
    }

    fn is_available(&self) -> bool {
        // Each probe uses its own account so two concurrent probes (commands run
        // on a thread pool) can never delete each other's item and report a
        // healthy Keychain as unavailable.
        let n = PROBE_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        probe(&format!(
            "__git-switcher-probe-{}-{}",
            std::process::id(),
            n
        ))
    }
}

/// Value written by the availability probe.
const PROBE_VALUE: &str = "probe";

static PROBE_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Harmless round-trip on a throwaway account tells us whether the system
/// Keychain can actually be written to (e.g. it is locked).
///
/// GATE A / A1: the write and the read-back MUST use *separate* `Entry`
/// instances. `keyring` is compiled with a platform backend (`apple-native`,
/// see Cargo.toml); when no backend is selected it falls back to a process-local
/// mock store whose state lives inside the `Entry` value, so a write followed by
/// a read on the *same* `Entry` always "succeeds" and a fresh `Entry` always
/// returns `NoEntry`. Probing through a brand-new `Entry` is therefore the only
/// way to tell a real backend from the mock.
fn probe(account: &str) -> bool {
    let wrote = entry(account)
        .and_then(|e| {
            e.set_password(PROBE_VALUE)
                .map_err(|err| AppError::Config(err.to_string()))
        })
        .is_ok();
    if !wrote {
        return false;
    }

    // Read back through a newly constructed Entry.
    let round_tripped = matches!(
        entry(account)
            .and_then(|e| e.get_password().map_err(|err| AppError::Config(err.to_string()))),
        Ok(ref v) if v == PROBE_VALUE
    );

    // Clean up through yet another fresh Entry; a failure to delete does not
    // make the backend unavailable.
    if let Ok(e) = entry(account) {
        let _ = e.delete_credential();
    }

    round_tripped
}

/// SEC-1 migration: write → verify → clear, idempotent and crash-safe.
///
/// A plaintext secret is moved into the Keychain and only cleared from the
/// database after a verified read-back matches. If the Keychain is unavailable
/// (or verification fails) the plaintext value is left untouched so the user
/// never loses a working credential; migration will retry on the next launch.
/// Returns the number of credentials successfully migrated.
pub fn migrate_credentials(db: &Database, backend: &dyn SecretBackend) -> Result<usize, AppError> {
    if !backend.is_available() {
        log::warn!(
            "OS Keychain unavailable — leaving stored git credentials in place (degraded mode)"
        );
        return Ok(0);
    }

    let creds = db.get_git_credentials()?;
    let mut migrated = 0usize;
    for c in creds {
        if c.secret_store == "keychain" || c.secret.is_empty() {
            continue;
        }
        if let Err(e) = backend.set_secret(&c.id, &c.secret) {
            log::warn!(
                "Could not migrate credential {} to OS Keychain: {} (keeping plaintext)",
                c.id,
                e
            );
            continue;
        }
        match backend.get_secret(&c.id) {
            Ok(Some(stored)) if stored == c.secret => {
                db.set_git_credential_secret(&c.id, "", "keychain")?;
                migrated += 1;
            }
            _ => {
                log::warn!(
                    "Keychain verification failed for credential {}; keeping plaintext",
                    c.id
                );
            }
        }
    }
    Ok(migrated)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;

    /// In-memory fake store for tests. Never touches the real Keychain.
    struct FakeBackend {
        available: bool,
        // If true, a readback returns a mismatched value to simulate a failed
        // verification (crash before clearing).
        corrupt_readback: bool,
        data: RefCell<HashMap<String, String>>,
    }

    impl FakeBackend {
        fn new(available: bool) -> Self {
            Self {
                available,
                corrupt_readback: false,
                data: RefCell::new(HashMap::new()),
            }
        }
    }

    impl SecretBackend for FakeBackend {
        fn set_secret(&self, id: &str, secret: &str) -> Result<(), AppError> {
            self.data
                .borrow_mut()
                .insert(id.to_string(), secret.to_string());
            Ok(())
        }
        fn get_secret(&self, id: &str) -> Result<Option<String>, AppError> {
            let value = self.data.borrow().get(id).cloned();
            if self.corrupt_readback {
                Ok(value.map(|_| "corrupted".to_string()))
            } else {
                Ok(value)
            }
        }
        fn delete_secret(&self, id: &str) -> Result<(), AppError> {
            self.data.borrow_mut().remove(id);
            Ok(())
        }
        fn is_available(&self) -> bool {
            self.available
        }
    }

    fn temp_db() -> (tempfile::TempDir, Database) {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = Database::new(&dir.path().to_path_buf()).expect("db");
        (dir, db)
    }

    #[test]
    fn migration_moves_plaintext_to_keychain_and_clears_it() {
        let (_dir, db) = temp_db();
        db.upsert_git_credential(
            "c1",
            "",
            "https://example.com/r.git",
            "alice",
            "secret-123",
            "plaintext",
        )
        .unwrap();

        let backend = FakeBackend::new(true);
        let migrated = migrate_credentials(&db, &backend).expect("migrate");
        assert_eq!(migrated, 1);
        assert_eq!(
            backend.data.borrow().get("c1").cloned(),
            Some("secret-123".to_string())
        );

        let rows = db.get_git_credentials().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].secret, "", "plaintext secret must be cleared");
        assert_eq!(rows[0].secret_store, "keychain");
    }

    #[test]
    fn migration_is_idempotent() {
        let (_dir, db) = temp_db();
        db.upsert_git_credential(
            "c1",
            "",
            "https://example.com/r.git",
            "alice",
            "s",
            "plaintext",
        )
        .unwrap();
        let backend = FakeBackend::new(true);
        assert_eq!(migrate_credentials(&db, &backend).unwrap(), 1);
        // Second run finds nothing to migrate.
        assert_eq!(migrate_credentials(&db, &backend).unwrap(), 0);
    }

    #[test]
    fn migration_leaves_plaintext_when_keychain_unavailable() {
        let (_dir, db) = temp_db();
        db.upsert_git_credential(
            "c1",
            "",
            "https://example.com/r.git",
            "alice",
            "keep-me",
            "plaintext",
        )
        .unwrap();
        let backend = FakeBackend::new(false);
        assert_eq!(migrate_credentials(&db, &backend).unwrap(), 0);
        let rows = db.get_git_credentials().unwrap();
        assert_eq!(
            rows[0].secret, "keep-me",
            "must never lose a working credential"
        );
        assert_eq!(rows[0].secret_store, "plaintext");
    }

    #[test]
    fn migration_keeps_plaintext_when_verification_fails() {
        let (_dir, db) = temp_db();
        db.upsert_git_credential(
            "c1",
            "",
            "https://example.com/r.git",
            "alice",
            "keep-me",
            "plaintext",
        )
        .unwrap();
        let mut backend = FakeBackend::new(true);
        backend.corrupt_readback = true;
        assert_eq!(migrate_credentials(&db, &backend).unwrap(), 0);
        let rows = db.get_git_credentials().unwrap();
        assert_eq!(rows[0].secret, "keep-me");
        assert_eq!(rows[0].secret_store, "plaintext");
    }
}

/// GATE A / A1 — real macOS Keychain integration tests.
///
/// These use a randomly named service *and* account, never `KEYCHAIN_SERVICE`,
/// so they can never read, overwrite or delete a real user credential. They
/// exercise the property the audit demanded: a secret written through one
/// `Entry` must be readable through a **brand-new, separately constructed**
/// `Entry`. That property is exactly what the keyring mock store violates,
/// which is why the crate must be compiled with `apple-native`.
#[cfg(all(test, target_os = "macos"))]
mod macos_keychain {
    use super::*;
    use uuid::Uuid;

    fn fresh_pair() -> (String, String) {
        (
            format!("git-switcher-selftest-{}", Uuid::new_v4()),
            format!("account-{}", Uuid::new_v4()),
        )
    }

    #[test]
    fn real_keychain_round_trip_through_separate_entries() {
        let (service, account) = fresh_pair();
        let secret = format!("s3cr3t-{}", Uuid::new_v4());

        // 1 + 2: create an Entry and write a random test secret.
        let writer = keyring::Entry::new(&service, &account).expect("writer entry");
        writer.set_password(&secret).expect("write to Keychain");

        // 3 + 4: a brand-new separate Entry must read the same secret back.
        let reader = keyring::Entry::new(&service, &account).expect("separate reader entry");
        let read_back = reader.get_password().expect("read back from Keychain");

        // 5: compare for equality.
        assert_eq!(
            read_back, secret,
            "a secret written through one Entry must be readable through a separate Entry"
        );

        // 6: delete through a third fresh Entry.
        let deleter = keyring::Entry::new(&service, &account).expect("deleter entry");
        deleter.delete_credential().expect("delete from Keychain");

        // 7: verify deletion — a fourth fresh Entry must report NoEntry.
        let verifier = keyring::Entry::new(&service, &account).expect("verifier entry");
        assert!(
            matches!(verifier.get_password(), Err(keyring::Error::NoEntry)),
            "deleted Keychain item must be gone, got {:?}",
            verifier.get_password()
        );
    }

    /// `is_available()` must reflect the *real* backend, not a throwaway entry
    /// that can satisfy itself. With the mock store this fails, because the
    /// read-back goes through a freshly constructed `Entry`.
    #[test]
    fn is_available_reflects_a_real_backend() {
        assert!(
            KeychainBackend.is_available(),
            "OS Keychain round-trip through separate Entries failed — either keyring is \
             built without `apple-native` (mock store) or no login Keychain is reachable"
        );
    }

    /// The probe must not leave an item behind in the real Keychain.
    #[test]
    fn is_available_probe_cleans_up_after_itself() {
        let account = format!("__git-switcher-probe-test-{}", Uuid::new_v4());
        assert!(probe(&account), "the real Keychain must be reachable");
        let entry = keyring::Entry::new(KEYCHAIN_SERVICE, &account).expect("probe entry");
        assert!(
            matches!(entry.get_password(), Err(keyring::Error::NoEntry)),
            "availability probe left an item in the Keychain"
        );
    }

    /// Two probes running concurrently must not delete each other's item and
    /// report a healthy Keychain as unavailable.
    #[test]
    fn concurrent_availability_probes_all_report_a_healthy_keychain() {
        let handles: Vec<_> = (0..8)
            .map(|_| std::thread::spawn(|| KeychainBackend.is_available()))
            .collect();
        for h in handles {
            assert!(h.join().expect("probe thread"), "a concurrent probe failed");
        }
    }

    /// The backend used by the migration must be able to store and read a
    /// secret through its own (separately constructed) entries.
    #[test]
    fn keychain_backend_set_and_get_use_separate_entries() {
        let backend = KeychainBackend;
        let id = format!("selftest-{}", Uuid::new_v4());
        let secret = format!("v-{}", Uuid::new_v4());

        backend.set_secret(&id, &secret).expect("set_secret");
        assert_eq!(
            backend.get_secret(&id).expect("get_secret"),
            Some(secret.clone())
        );
        backend.delete_secret(&id).expect("delete_secret");
        assert_eq!(backend.get_secret(&id).expect("get after delete"), None);
    }
}
