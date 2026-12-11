use crate::db::Database;
use crate::models::{RunPreset, RunPresetItem};
use crate::AppError;
use tauri::State;

#[tauri::command]
pub async fn create_run_preset(
    db: State<'_, Database>,
    name: String,
    items: Vec<RunPresetItem>,
) -> Result<RunPreset, String> {
    let db = db.inner().clone();
    let id = uuid::Uuid::new_v4().to_string();
    let existing = db.get_all_run_presets().unwrap_or_default();
    let sort_order = existing.len() as i32;
    let items_json = serde_json::to_string(&items).map_err(|e| e.to_string())?;
    db.insert_run_preset(&id, &name, &items_json, sort_order)
        .map_err(|e| e.to_string())?;
    Ok(RunPreset {
        id,
        name,
        items,
        sort_order,
        created_at: chrono::Utc::now().to_rfc3339(),
    })
}

#[tauri::command]
pub async fn list_run_presets(db: State<'_, Database>) -> Result<Vec<RunPreset>, String> {
    let db = db.inner().clone();
    db.get_all_run_presets().map_err(|e| e.to_string())
}

/// §10: a permanent deletion is authorized against backend state, never a
/// renderer-supplied label — the dialog names the stored preset's name. A
/// missing id is `NotFound` without asking for consent (there is nothing to
/// authorize); a declined dialog is `Cancelled` and deletes nothing.
#[tauri::command]
pub async fn delete_run_preset(
    app: tauri::AppHandle,
    db: State<'_, Database>,
    id: String,
) -> Result<(), AppError> {
    let db = db.inner().clone();
    delete_run_preset_with(&db, id, move |target| async move {
        crate::commands::op_manager::show_native_confirm(
            &app,
            &crate::i18n::tl("backend.confirm.deleteTitle", &[]),
            &crate::i18n::tl("backend.confirm.deleteBody", &[("target", target.as_str())]),
        )
        .await
    })
    .await
}

/// Shared, testable core of `delete_run_preset`.
///
/// `confirm` is injected so the accept/decline/missing-row paths can be tested
/// without a real dialog; production passes the backend-owned native dialog.
pub(crate) async fn delete_run_preset_with<F, Fut>(
    db: &Database,
    id: String,
    confirm: F,
) -> Result<(), AppError>
where
    F: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = Result<bool, AppError>>,
{
    let target = {
        let preset = db
            .get_all_run_presets()?
            .into_iter()
            .find(|preset| preset.id == id)
            .ok_or_else(|| AppError::NotFound(format!("Run preset not found: {}", id)))?;
        if preset.name.trim().is_empty() {
            preset.id
        } else {
            preset.name
        }
    };

    if !confirm(target).await? {
        return Err(AppError::Cancelled);
    }

    db.delete_run_preset(&id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_db(name: &str) -> (Database, PathBuf) {
        let dir = std::env::temp_dir().join(format!("git-switcher-preset-test-{}", name));
        let _ = std::fs::remove_dir_all(&dir);
        let db = Database::new(&dir).unwrap();
        (db, dir)
    }

    fn sample_items() -> Vec<RunPresetItem> {
        vec![
            RunPresetItem {
                cwd: "/repos/a".to_string(),
                project_title: "gcf-cod".to_string(),
                title: "serve:watch".to_string(),
                command: Some("yarn run serve:watch".to_string()),
            },
            RunPresetItem {
                cwd: "/repos/b".to_string(),
                project_title: "api".to_string(),
                title: "zsh".to_string(),
                command: None,
            },
        ]
    }

    #[test]
    fn run_preset_round_trips_items() {
        let (db, dir) = temp_db("roundtrip");
        let items = sample_items();
        let items_json = serde_json::to_string(&items).unwrap();
        db.insert_run_preset("p1", "Dev Stack", &items_json, 0)
            .unwrap();
        let presets = db.get_all_run_presets().unwrap();
        assert_eq!(presets.len(), 1);
        assert_eq!(presets[0].name, "Dev Stack");
        assert_eq!(presets[0].items.len(), 2);
        assert_eq!(
            presets[0].items[0].command.as_deref(),
            Some("yarn run serve:watch")
        );
        assert_eq!(presets[0].items[0].project_title, "gcf-cod");
        assert!(presets[0].items[1].command.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn run_preset_deletes_only_existing() {
        let (db, dir) = temp_db("delete");
        db.insert_run_preset("p1", "Dev Stack", "[]", 0).unwrap();
        db.delete_run_preset("p1").unwrap();
        assert!(db.get_all_run_presets().unwrap().is_empty());
        assert!(db.delete_run_preset("missing").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// §10: the confirmation target is the stored name, never a renderer label.
    #[tokio::test]
    async fn confirmed_delete_removes_the_preset_and_names_it_from_the_row() {
        let (db, dir) = temp_db("confirm-delete");
        db.insert_run_preset("p1", "Dev Stack", "[]", 0).unwrap();

        let seen = std::cell::RefCell::new(Vec::new());
        delete_run_preset_with(&db, "p1".into(), |target| {
            seen.borrow_mut().push(target);
            std::future::ready(Ok(true))
        })
        .await
        .unwrap();

        assert!(db.get_all_run_presets().unwrap().is_empty());
        assert_eq!(seen.borrow().len(), 1);
        assert_eq!(seen.borrow()[0], "Dev Stack");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn declined_delete_keeps_the_preset_and_returns_cancelled() {
        let (db, dir) = temp_db("declined-delete");
        db.insert_run_preset("p1", "Dev Stack", "[]", 0).unwrap();

        let err = delete_run_preset_with(&db, "p1".into(), |_| std::future::ready(Ok(false)))
            .await
            .unwrap_err();

        assert_eq!(err.to_string(), "operation cancelled");
        assert_eq!(db.get_all_run_presets().unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn deleting_a_missing_preset_is_not_found_without_a_dialog() {
        let (db, dir) = temp_db("missing-delete");
        let called = std::cell::Cell::new(false);

        let err = delete_run_preset_with(&db, "missing".into(), |_| {
            called.set(true);
            std::future::ready(Ok(true))
        })
        .await
        .unwrap_err();

        assert!(!called.get(), "a missing row must not open a dialog");
        assert!(err.to_string().starts_with("not found:"), "{}", err);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
