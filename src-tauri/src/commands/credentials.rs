use crate::db::Database;
use crate::models::{GitCredential, GitCredentialView};
use crate::services::credential_store::{KeychainBackend, SecretBackend};
use crate::services::GitService;
use crate::AppError;
use tauri::State;

/// List every stored git credential. Secrets are never sent to the renderer;
/// callers only learn whether one is stored (`has_secret`) and where it lives
/// (`secret_store`).
#[tauri::command]
pub async fn get_git_credentials(
    db: State<'_, Database>,
) -> Result<Vec<GitCredentialView>, AppError> {
    let db = db.inner().clone();
    tokio::task::spawn_blocking(move || {
        let rows = db.get_git_credentials()?;
        Ok(rows.into_iter().map(GitCredentialView::from).collect())
    })
    .await
    .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?
}

/// Create or update a credential, then refresh the in-memory cache the git
/// subprocess paths read from so the next fetch/push/pull uses it immediately.
///
/// GATE A / A3: the secret is written to the OS Keychain first and verified by
/// a read-back through a **separate** Keychain entry; only then is it recorded
/// (with the plaintext blanked) in the database. There is no plaintext fallback:
/// if the Keychain cannot be used the command fails and nothing is stored, so
/// the UI can never claim a credential is safely stored when it is not.
#[tauri::command]
pub async fn upsert_git_credential(
    db: State<'_, Database>,
    id: String,
    project_path: String,
    remote_url: String,
    username: String,
    secret: String,
) -> Result<(), AppError> {
    let db = db.inner().clone();
    tokio::task::spawn_blocking(move || {
        upsert_with(
            &db,
            &KeychainBackend,
            &id,
            &project_path,
            &remote_url,
            &username,
            &secret,
        )
    })
    .await
    .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?
}

/// Testable core of `upsert_git_credential`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn upsert_with(
    db: &Database,
    backend: &dyn SecretBackend,
    id: &str,
    project_path: &str,
    remote_url: &str,
    username: &str,
    secret: &str,
) -> Result<(), AppError> {
    let existing = db.get_git_credentials()?.into_iter().find(|c| c.id == id);

    let (effective_secret, effective_store) = if secret.is_empty() {
        // An empty secret on edit means "keep the currently stored secret".
        match existing {
            Some(existing) => (existing.secret, existing.secret_store),
            None => {
                return Err(AppError::Config(
                    "A secret is required to create a credential.".into(),
                ))
            }
        }
    } else {
        if !backend.is_available() {
            return Err(AppError::Config(
                "The OS Keychain is unavailable, so the credential was NOT saved. Git \
                 credentials are never written to disk in plaintext — unlock the Keychain and \
                 try again."
                    .into(),
            ));
        }
        backend.set_secret(id, secret)?;
        match backend.get_secret(id) {
            Ok(Some(stored)) if stored == secret => (String::new(), "keychain".to_string()),
            other => {
                // Do not leave an unverifiable item behind that a later read
                // could pick up.
                let _ = backend.delete_secret(id);
                return Err(AppError::Config(format!(
                    "Failed to verify the credential in the OS Keychain ({}); nothing was saved.",
                    match other {
                        Ok(_) => "the stored value did not match".to_string(),
                        Err(e) => e.to_string(),
                    }
                )));
            }
        }
    };

    db.upsert_git_credential(
        id,
        project_path,
        remote_url,
        username,
        &effective_secret,
        &effective_store,
    )?;
    // GATE A / A3: a rotated secret must never be served from a stale plaintext
    // temp file.
    GitService::purge_secret_file(id);
    refresh_credential_cache(db)?;
    Ok(())
}

/// Delete a credential's Keychain entry and database row, then refresh the cache.
///
/// GATE A / A3: if the Keychain item cannot be removed, the database mapping is
/// **kept** and the command fails, so a retry still knows which Keychain item
/// to remove. Deleting the row anyway would orphan the secret forever.
///
/// §10: a permanent deletion is authorized against backend state, never a
/// renderer-supplied label — the dialog names `<username>@<host>` derived from
/// the stored row. A missing row is `NotFound` without a dialog; a declined
/// dialog is `Cancelled` and deletes nothing.
#[tauri::command]
pub async fn delete_git_credential(
    app: tauri::AppHandle,
    db: State<'_, Database>,
    id: String,
) -> Result<(), AppError> {
    let db = db.inner().clone();
    delete_git_credential_with(db, &KeychainBackend, id, move |target| async move {
        crate::commands::op_manager::show_native_confirm(
            &app,
            &crate::i18n::tl("backend.confirm.deleteTitle", &[]),
            &crate::i18n::tl("backend.confirm.deleteBody", &[("target", target.as_str())]),
        )
        .await
    })
    .await
}

/// Shared, testable core of `delete_git_credential`.
///
/// `confirm` is injected so the accept/decline/missing-row paths can be tested
/// without a real dialog; production passes the backend-owned native dialog and
/// receives the target derived from the stored row.
pub(crate) async fn delete_git_credential_with<F, Fut>(
    db: Database,
    backend: &(dyn SecretBackend + Sync),
    id: String,
    confirm: F,
) -> Result<(), AppError>
where
    F: FnOnce(String) -> Fut + Send,
    Fut: std::future::Future<Output = Result<bool, AppError>> + Send,
{
    let lookup_db = db.clone();
    let lookup_id = id.clone();
    let not_found = AppError::NotFound(format!("Git credential not found: {}", id));
    let target = tokio::task::spawn_blocking(move || {
        lookup_db
            .get_git_credentials()?
            .into_iter()
            .find(|credential| credential.id == lookup_id)
            .map(|credential| credential_target(&credential))
            .ok_or(not_found)
    })
    .await
    .map_err(|e| AppError::Other(format!("Task failed: {}", e)))??;

    if !confirm(target).await? {
        return Err(AppError::Cancelled);
    }

    // The Keychain item must go before the database mapping, so a failure keeps
    // the row that identifies the secret (same invariant as `delete_with`). It
    // stays on this path because the borrow is not `'static` and so cannot be
    // moved into `spawn_blocking`; it is a single OS round-trip after consent.
    remove_keychain_item(backend, &id)?;

    tokio::task::spawn_blocking(move || delete_row_and_refresh(&db, &id))
        .await
        .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?
}

/// Testable core of `delete_git_credential` for an already-authorized delete.
/// Only the sync unit tests exercise this path; production goes through
/// `delete_git_credential_with`, which owns the confirmation step.
#[cfg(test)]
pub(crate) fn delete_with(
    db: &Database,
    backend: &dyn SecretBackend,
    id: &str,
) -> Result<(), AppError> {
    remove_keychain_item(backend, id)?;
    delete_row_and_refresh(db, id)
}

/// Remove the Keychain item. On failure the row is kept, so the secret can still
/// be identified and a retry can finish the removal.
fn remove_keychain_item<B: SecretBackend + ?Sized>(backend: &B, id: &str) -> Result<(), AppError> {
    if let Err(e) = backend.delete_secret(id) {
        return Err(AppError::Config(format!(
            "Could not remove the credential from the OS Keychain ({}). The credential was \
             left in place so the removal can be retried.",
            e
        )));
    }
    Ok(())
}

/// Drop the database mapping, purge any plaintext temp file and refresh the git
/// subprocess credential cache.
fn delete_row_and_refresh(db: &Database, id: &str) -> Result<(), AppError> {
    db.delete_git_credential(id)?;
    GitService::purge_secret_file(id);
    refresh_credential_cache(db)?;
    Ok(())
}

/// Human-readable target for the delete confirmation, derived only from the
/// stored row: `<username>@<host>`, the host alone when no username is stored,
/// and the row id as a last resort so the dialog never shows a blank target.
pub(crate) fn credential_target(credential: &GitCredential) -> String {
    let host = remote_host(&credential.remote_url);
    let username = credential.username.trim();
    match (username.is_empty(), host.is_empty()) {
        (true, true) => credential.id.clone(),
        (true, false) => host,
        (false, true) => username.to_string(),
        (false, false) => format!("{}@{}", username, host),
    }
}

/// Extract the host from a git remote URL without trusting renderer input.
///
/// Handles `scheme://[user@]host[:port]/path`, the scp-like `[user@]host:path`
/// form and bracketed IPv6 literals. Anything unrecognised is returned trimmed.
fn remote_host(remote_url: &str) -> String {
    let url = remote_url.trim();
    if url.is_empty() {
        return String::new();
    }
    if let Some((_scheme, rest)) = url.split_once("://") {
        let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
        let host_port = authority.rsplit('@').next().unwrap_or(authority);
        return host_without_port(host_port).to_string();
    }
    if let Some((before, _path)) = url.split_once(':') {
        if !before.contains('/') {
            return before.rsplit('@').next().unwrap_or(before).to_string();
        }
    }
    url.rsplit('@').next().unwrap_or(url).to_string()
}

/// Strip a trailing `:port` from a host, keeping a bracketed IPv6 literal intact.
fn host_without_port(host_port: &str) -> &str {
    if let Some(rest) = host_port.strip_prefix('[') {
        return rest.split(']').next().unwrap_or(rest);
    }
    host_port.split(':').next().unwrap_or(host_port)
}

/// Reload every stored credential into the git subprocess credential cache.
pub(crate) fn refresh_credential_cache(db: &Database) -> Result<(), AppError> {
    let all = db.get_git_credentials()?;
    GitService::set_git_credentials(all);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;

    struct FakeBackend {
        available: bool,
        fail_write: bool,
        fail_delete: bool,
        corrupt_readback: bool,
        data: Mutex<HashMap<String, String>>,
    }

    impl FakeBackend {
        fn new() -> Self {
            Self {
                available: true,
                fail_write: false,
                fail_delete: false,
                corrupt_readback: false,
                data: Mutex::new(HashMap::new()),
            }
        }
    }

    impl SecretBackend for FakeBackend {
        fn set_secret(&self, id: &str, secret: &str) -> Result<(), AppError> {
            if self.fail_write {
                return Err(AppError::Config("write failed".into()));
            }
            self.data.lock().unwrap().insert(id.into(), secret.into());
            Ok(())
        }
        fn get_secret(&self, id: &str) -> Result<Option<String>, AppError> {
            let value = self.data.lock().unwrap().get(id).cloned();
            Ok(value.map(|v| {
                if self.corrupt_readback {
                    "corrupted".to_string()
                } else {
                    v
                }
            }))
        }
        fn delete_secret(&self, id: &str) -> Result<(), AppError> {
            if self.fail_delete {
                return Err(AppError::Config("keychain locked".into()));
            }
            self.data.lock().unwrap().remove(id);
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
    fn upsert_stores_the_secret_in_the_keychain_and_blanks_the_row() {
        let (_dir, db) = temp_db();
        let backend = FakeBackend::new();
        upsert_with(
            &db,
            &backend,
            "c1",
            "",
            "https://example.com/r.git",
            "alice",
            "token-123",
        )
        .unwrap();

        let rows = db.get_git_credentials().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].secret, "");
        assert_eq!(rows[0].secret_store, "keychain");
        assert_eq!(
            backend.data.lock().unwrap().get("c1").cloned(),
            Some("token-123".into())
        );

        let view = GitCredentialView::from(rows[0].clone());
        assert!(view.has_secret);
        assert_eq!(view.secret_store, "keychain");
    }

    /// The degraded-mode plaintext fallback is gone: an unavailable Keychain
    /// must fail loudly and store nothing.
    #[test]
    fn upsert_fails_and_stores_nothing_when_the_keychain_is_unavailable() {
        let (_dir, db) = temp_db();
        let mut backend = FakeBackend::new();
        backend.available = false;

        let err = upsert_with(
            &db,
            &backend,
            "c1",
            "",
            "https://example.com/r.git",
            "alice",
            "token-123",
        )
        .unwrap_err();
        assert!(err.to_string().contains("NOT saved"), "{}", err);
        assert!(db.get_git_credentials().unwrap().is_empty());
        assert!(backend.data.lock().unwrap().is_empty());
    }

    #[test]
    fn upsert_stores_nothing_when_the_readback_mismatches() {
        let (_dir, db) = temp_db();
        let mut backend = FakeBackend::new();
        backend.corrupt_readback = true;

        assert!(upsert_with(
            &db,
            &backend,
            "c1",
            "",
            "https://example.com/r.git",
            "alice",
            "token-123",
        )
        .is_err());
        assert!(db.get_git_credentials().unwrap().is_empty());
        assert!(
            backend.data.lock().unwrap().is_empty(),
            "an unverifiable Keychain item must be removed"
        );
    }

    #[test]
    fn upsert_stores_nothing_when_the_write_fails() {
        let (_dir, db) = temp_db();
        let mut backend = FakeBackend::new();
        backend.fail_write = true;

        assert!(upsert_with(
            &db,
            &backend,
            "c1",
            "",
            "https://example.com/r.git",
            "alice",
            "token-123",
        )
        .is_err());
        assert!(db.get_git_credentials().unwrap().is_empty());
    }

    #[test]
    fn upsert_without_a_secret_requires_an_existing_row() {
        let (_dir, db) = temp_db();
        let backend = FakeBackend::new();
        assert!(upsert_with(&db, &backend, "c1", "", "u", "alice", "").is_err());
        assert!(db.get_git_credentials().unwrap().is_empty());
    }

    #[test]
    fn upsert_without_a_secret_keeps_the_stored_one() {
        let (_dir, db) = temp_db();
        let backend = FakeBackend::new();
        upsert_with(&db, &backend, "c1", "", "u", "alice", "token-123").unwrap();
        upsert_with(&db, &backend, "c1", "", "u", "bob", "").unwrap();

        let rows = db.get_git_credentials().unwrap();
        assert_eq!(rows[0].username, "bob");
        assert_eq!(rows[0].secret, "");
        assert_eq!(rows[0].secret_store, "keychain");
        assert_eq!(
            backend.data.lock().unwrap().get("c1").cloned(),
            Some("token-123".into())
        );
    }

    #[test]
    fn delete_removes_the_keychain_item_and_the_row() {
        let (_dir, db) = temp_db();
        let backend = FakeBackend::new();
        upsert_with(&db, &backend, "c1", "", "u", "alice", "token-123").unwrap();

        delete_with(&db, &backend, "c1").unwrap();
        assert!(db.get_git_credentials().unwrap().is_empty());
        assert!(backend.data.lock().unwrap().is_empty());
    }

    /// A failed Keychain delete must NOT destroy the database mapping, or the
    /// secret is orphaned with nothing left to identify it.
    #[test]
    fn delete_keeps_the_row_when_the_keychain_delete_fails() {
        let (_dir, db) = temp_db();
        let backend = FakeBackend::new();
        upsert_with(&db, &backend, "c1", "", "u", "alice", "token-123").unwrap();

        let mut failing = FakeBackend::new();
        failing.fail_delete = true;
        let err = delete_with(&db, &failing, "c1").unwrap_err();
        assert!(err.to_string().contains("left in place"), "{}", err);

        let rows = db.get_git_credentials().unwrap();
        assert_eq!(
            rows.len(),
            1,
            "the mapping must survive a failed Keychain delete"
        );
        assert_eq!(rows[0].secret_store, "keychain");
    }

    fn credential(id: &str, username: &str, remote_url: &str) -> GitCredential {
        GitCredential {
            id: id.into(),
            project_path: "/repos/a".into(),
            remote_url: remote_url.into(),
            username: username.into(),
            secret: String::new(),
            secret_store: "keychain".into(),
            created_at: String::new(),
            updated_at: String::new(),
        }
    }

    /// §10: the confirmation target is derived from the stored row, never from a
    /// renderer-supplied label.
    #[test]
    fn credential_target_is_derived_from_the_stored_row() {
        assert_eq!(
            credential_target(&credential(
                "c1",
                "alice",
                "https://github.com/acme/repo.git"
            )),
            "alice@github.com"
        );
        assert_eq!(
            credential_target(&credential("c2", "", "git@github.com:acme/repo.git")),
            "github.com"
        );
        assert_eq!(
            credential_target(&credential("c3", "  ", "ssh://git@example.com:2222/x.git")),
            "example.com"
        );
        assert_eq!(credential_target(&credential("c4", "", "")), "c4");
    }

    #[test]
    fn remote_host_parses_the_common_remote_forms() {
        assert_eq!(
            remote_host("https://github.com/acme/repo.git"),
            "github.com"
        );
        assert_eq!(
            remote_host("https://user:pass@github.com:8443/acme/repo.git"),
            "github.com"
        );
        assert_eq!(remote_host("git@github.com:acme/repo.git"), "github.com");
        assert_eq!(remote_host("github.com:acme/repo.git"), "github.com");
        assert_eq!(
            remote_host("  https://example.com/repo.git  "),
            "example.com"
        );
        assert_eq!(
            remote_host("https://[2001:db8::1]:8443/repo.git"),
            "2001:db8::1"
        );
        assert_eq!(remote_host(""), "");
    }

    #[tokio::test]
    async fn confirmed_delete_removes_the_row_and_the_keychain_item() {
        let (_dir, db) = temp_db();
        let backend = FakeBackend::new();
        upsert_with(
            &db,
            &backend,
            "c1",
            "",
            "https://github.com/acme/repo.git",
            "alice",
            "token-123",
        )
        .unwrap();
        let verify_db = db.clone();

        let seen = Mutex::new(Vec::new());
        delete_git_credential_with(db, &backend, "c1".into(), |target| {
            seen.lock().unwrap().push(target);
            std::future::ready(Ok(true))
        })
        .await
        .unwrap();

        assert!(verify_db.get_git_credentials().unwrap().is_empty());
        assert!(backend.data.lock().unwrap().is_empty());
        assert_eq!(seen.lock().unwrap().len(), 1);
        assert_eq!(seen.lock().unwrap()[0], "alice@github.com");
    }

    #[tokio::test]
    async fn declined_delete_keeps_the_row_and_returns_cancelled() {
        let (_dir, db) = temp_db();
        let backend = FakeBackend::new();
        upsert_with(
            &db,
            &backend,
            "c1",
            "",
            "https://github.com/acme/repo.git",
            "alice",
            "token-123",
        )
        .unwrap();
        let verify_db = db.clone();

        let err = delete_git_credential_with(db, &backend, "c1".into(), |_| {
            std::future::ready(Ok(false))
        })
        .await
        .unwrap_err();

        assert_eq!(err.to_string(), "operation cancelled");
        assert_eq!(verify_db.get_git_credentials().unwrap().len(), 1);
        assert_eq!(
            backend.data.lock().unwrap().get("c1").cloned(),
            Some("token-123".into()),
            "a declined dialog must not touch the Keychain"
        );
    }

    #[tokio::test]
    async fn deleting_a_missing_credential_is_not_found_without_a_dialog() {
        let (_dir, db) = temp_db();
        let backend = FakeBackend::new();
        let called = std::sync::atomic::AtomicBool::new(false);

        let err = delete_git_credential_with(db, &backend, "missing".into(), |_| {
            called.store(true, std::sync::atomic::Ordering::Relaxed);
            std::future::ready(Ok(true))
        })
        .await
        .unwrap_err();

        assert!(
            !called.load(std::sync::atomic::Ordering::Relaxed),
            "a missing row must not open a dialog"
        );
        assert!(err.to_string().starts_with("not found:"), "{}", err);
    }
}
