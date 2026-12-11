use tauri::{AppHandle, State};

use crate::commands::settings::SettingsStore;
use crate::db::Database;
use crate::models::{BranchDiff, LlmConfig, ReviewResult};
use crate::services::LlmService;
use crate::AppError;

/// Validate config is enabled and branches have diffs. Returns the diff if valid.
///
/// The git diff extraction runs on the blocking pool: this fn is awaited from
/// async command handlers and must not stall a tokio worker thread.
async fn validate_review(
    store: &SettingsStore,
    db: &Database,
    path: &str,
    base_branch: &str,
    head_branch: &str,
) -> Result<(LlmConfig, BranchDiff), AppError> {
    let path = crate::commands::git::validate_registered_repo_path(db, path)?
        .to_string_lossy()
        .to_string();
    let config = store.get_llm_config_with_key()?;

    if !config.enabled {
        return Err(AppError::Llm(crate::i18n::tl(
            "backend.ai.reviewNotEnabled",
            &[],
        )));
    }

    let path = path.to_string();
    let base_branch = base_branch.to_string();
    let head_branch = head_branch.to_string();
    let diff = tokio::task::spawn_blocking(move || {
        LlmService::get_branch_diff(&path, &base_branch, &head_branch)
    })
    .await
    .map_err(|e| AppError::Other(format!("Task failed: {}", e)))??;

    if diff.files.is_empty() {
        return Err(AppError::Other(crate::i18n::tl("backend.ai.noDiff", &[])));
    }

    Ok((config, diff))
}

#[tauri::command]
pub async fn get_branch_diff(
    db: State<'_, Database>,
    path: String,
    base_branch: String,
    head_branch: String,
) -> Result<BranchDiff, AppError> {
    let path = crate::commands::git::validate_registered_repo_path(&db, &path)?
        .to_string_lossy()
        .to_string();
    tokio::task::spawn_blocking(move || {
        LlmService::get_branch_diff(&path, &base_branch, &head_branch)
    })
    .await
    .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?
}

#[tauri::command]
pub async fn ai_review(
    path: String,
    base_branch: String,
    head_branch: String,
    store: State<'_, SettingsStore>,
    db: State<'_, Database>,
) -> Result<ReviewResult, AppError> {
    let (config, diff) =
        validate_review(&store, db.inner(), &path, &base_branch, &head_branch).await?;
    let result = LlmService::review_diff(&diff, &config).await?;

    // Save to DB (best effort, don't fail the review if save fails)
    if let Err(e) = db.insert_review(&result, &path) {
        log::warn!("Failed to save review to DB: {}", e);
    }

    Ok(result)
}

#[tauri::command]
pub fn list_reviews(path: String, db: State<'_, Database>) -> Result<Vec<ReviewResult>, AppError> {
    db.get_reviews_for_project(&path)
}

/// A stored AI review is permanent metadata. Deleting one destroys recorded
/// history, so it requires an explicit native confirmation whose target is
/// derived from the backend row, never from a renderer-supplied label.
pub(crate) async fn delete_review_core<F, Fut>(
    db: &Database,
    id: &str,
    confirm: F,
) -> Result<(), AppError>
where
    F: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = Result<bool, AppError>>,
{
    let review = db
        .get_review(id)?
        .ok_or_else(|| AppError::NotFound(format!("Review not found: {}", id)))?;
    let target = format!("review {} → {}", review.base_branch, review.head_branch);
    if !confirm(target).await? {
        return Err(AppError::Cancelled);
    }
    db.delete_review(id)
}

#[tauri::command]
pub async fn delete_review(
    app: AppHandle,
    id: String,
    db: State<'_, Database>,
) -> Result<(), AppError> {
    delete_review_core(db.inner(), &id, move |target| async move {
        crate::commands::op_manager::show_native_confirm(
            &app,
            &crate::i18n::tl("backend.confirm.deleteTitle", &[]),
            &crate::i18n::tl("backend.confirm.deleteBody", &[("target", target.as_str())]),
        )
        .await
    })
    .await
}

#[cfg(test)]
mod delete_review_tests {
    use super::*;
    use crate::models::{DiffStats, ReviewFinding, ReviewResult};

    fn db() -> (tempfile::TempDir, Database) {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::new(&dir.path().to_path_buf()).unwrap();
        (dir, db)
    }

    fn insert(db: &Database, id: &str) {
        let review = ReviewResult {
            id: id.to_string(),
            base_branch: "main".into(),
            head_branch: "feature".into(),
            summary: "s".into(),
            findings: Vec::<ReviewFinding>::new(),
            stats: DiffStats {
                files_changed: 0,
                total_additions: 0,
                total_deletions: 0,
            },
            model: "m".into(),
            created_at: "2026-01-01T00:00:00Z".into(),
        };
        db.insert_review(&review, "/repo").unwrap();
    }

    #[tokio::test]
    async fn confirmed_delete_removes_the_review() {
        let (_dir, db) = db();
        insert(&db, "r1");
        let mut seen = String::new();
        delete_review_core(&db, "r1", |target| {
            seen = target;
            async { Ok(true) }
        })
        .await
        .unwrap();
        assert!(seen.contains("main"));
        assert!(db.get_review("r1").unwrap().is_none());
    }

    #[tokio::test]
    async fn declined_delete_keeps_the_review() {
        let (_dir, db) = db();
        insert(&db, "r2");
        let err = delete_review_core(&db, "r2", |_| async { Ok(false) })
            .await
            .unwrap_err();
        assert!(matches!(err, AppError::Cancelled));
        assert!(db.get_review("r2").unwrap().is_some());
    }

    #[tokio::test]
    async fn deleting_a_missing_review_is_not_found_without_a_dialog() {
        let (_dir, db) = db();
        let err = delete_review_core(&db, "nope", |_| async {
            panic!("dialog must not be shown for a missing row")
        })
        .await
        .unwrap_err();
        assert!(matches!(err, AppError::NotFound(_)));
    }
}

#[tauri::command]
pub async fn generate_commit_msg(
    db: State<'_, Database>,
    path: String,
    store: State<'_, SettingsStore>,
) -> Result<String, AppError> {
    let path = crate::commands::git::validate_registered_repo_path(&db, &path)?
        .to_string_lossy()
        .to_string();
    let config = store.get_llm_config_with_key()?;

    if !config.enabled {
        return Err(AppError::Llm(crate::i18n::tl("backend.ai.notEnabled", &[])));
    }

    LlmService::generate_commit_message(&path, &config).await
}

/// Model ids offered by the configured (or, while editing, unsaved) endpoint,
/// for the settings model picker.
///
/// Takes the connection settings as arguments instead of reading them from the
/// store so the picker works before the user has saved a new endpoint and key.
///
/// SEC-4: the stored keychain key is only used when the endpoint is the one
/// the user already saved. Pairing a renderer-supplied endpoint with the
/// stored key would be a one-call key-exfiltration primitive: any code running
/// in the webview could point the endpoint at a host it controls and receive
/// the user's real API key as a bearer token. A different endpoint therefore
/// requires a key supplied for that endpoint.
#[tauri::command]
pub async fn list_llm_models(
    endpoint: String,
    api_key: Option<String>,
    store: State<'_, SettingsStore>,
) -> Result<Vec<String>, AppError> {
    let mut config = LlmConfig {
        endpoint,
        api_key: api_key.unwrap_or_default(),
        ..Default::default()
    };
    if config.api_key.is_empty() {
        let stored = store.get_llm_config_with_key()?;
        if stored.endpoint.trim_end_matches('/') != config.endpoint.trim_end_matches('/') {
            return Err(AppError::Llm(
                "Enter an API key for this endpoint to list its models.".to_string(),
            ));
        }
        config.api_key = stored.api_key;
    }

    let models = LlmService::list_models(&config).await?;
    if models.is_empty() {
        return Err(AppError::Llm(crate::i18n::tl(
            "backend.ai.noModels",
            &[("endpoint", &config.endpoint)],
        )));
    }
    Ok(models)
}

#[tauri::command]
pub async fn ai_review_streaming(
    path: String,
    base_branch: String,
    head_branch: String,
    store: State<'_, SettingsStore>,
    db: State<'_, Database>,
    app: AppHandle,
) -> Result<ReviewResult, AppError> {
    let (config, diff) =
        validate_review(&store, db.inner(), &path, &base_branch, &head_branch).await?;
    let result = LlmService::review_diff_streaming(&diff, &config, &app).await?;

    // Save to DB (best effort, don't fail the review if save fails)
    if let Err(e) = db.insert_review(&result, &path) {
        log::warn!("Failed to save streaming review to DB: {}", e);
    }

    Ok(result)
}
