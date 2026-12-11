use crate::db::Database;
use crate::models::CustomCommand;
use crate::AppError;
use tauri::State;

#[tauri::command]
pub async fn create_custom_command(
    db: State<'_, Database>,
    name: String,
    command: String,
    shortcut: Option<String>,
    project_path: Option<String>,
) -> Result<CustomCommand, String> {
    let db = db.inner().clone();
    let id = uuid::Uuid::new_v4().to_string();
    let existing = db.get_all_custom_commands().unwrap_or_default();
    let sort_order = existing.len() as i32;
    db.insert_custom_command(
        &id,
        &name,
        &command,
        shortcut.as_deref(),
        project_path.as_deref(),
        sort_order,
    )
    .map_err(|e| e.to_string())?;
    Ok(CustomCommand {
        id,
        name,
        command,
        shortcut,
        project_path,
        sort_order,
        created_at: chrono::Utc::now().to_rfc3339(),
    })
}

#[tauri::command]
pub async fn list_custom_commands(db: State<'_, Database>) -> Result<Vec<CustomCommand>, String> {
    let db = db.inner().clone();
    db.get_all_custom_commands().map_err(|e| e.to_string())
}

/// §10: a permanent deletion is authorized against backend state, never a
/// renderer-supplied label — the dialog names the stored command's name. A
/// missing id is `NotFound` without asking for consent (there is nothing to
/// authorize); a declined dialog is `Cancelled` and deletes nothing.
#[tauri::command]
pub async fn delete_custom_command(
    app: tauri::AppHandle,
    db: State<'_, Database>,
    id: String,
) -> Result<(), AppError> {
    let db = db.inner().clone();
    delete_custom_command_with(&db, id, move |target| async move {
        crate::commands::op_manager::show_native_confirm(
            &app,
            &crate::i18n::tl("backend.confirm.deleteTitle", &[]),
            &crate::i18n::tl("backend.confirm.deleteBody", &[("target", target.as_str())]),
        )
        .await
    })
    .await
}

/// Shared, testable core of `delete_custom_command`.
///
/// `confirm` is injected so the accept/decline/missing-row paths can be tested
/// without a real dialog; production passes the backend-owned native dialog.
pub(crate) async fn delete_custom_command_with<F, Fut>(
    db: &Database,
    id: String,
    confirm: F,
) -> Result<(), AppError>
where
    F: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = Result<bool, AppError>>,
{
    let target = {
        let command = db
            .get_all_custom_commands()?
            .into_iter()
            .find(|command| command.id == id)
            .ok_or_else(|| AppError::NotFound(format!("Custom command not found: {}", id)))?;
        if command.name.trim().is_empty() {
            command.id
        } else {
            command.name
        }
    };

    if !confirm(target).await? {
        return Err(AppError::Cancelled);
    }

    db.delete_custom_command(&id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_db(name: &str) -> (Database, PathBuf) {
        let dir = std::env::temp_dir().join(format!("git-switcher-cmd-test-{}", name));
        let _ = std::fs::remove_dir_all(&dir);
        let db = Database::new(&dir).unwrap();
        (db, dir)
    }

    #[test]
    fn project_path_migration_is_idempotent() {
        let (db, dir) = temp_db("migrate");
        db.insert_custom_command("c1", "Build", "yarn run build", None, None, 0)
            .unwrap();
        drop(db);
        let db = Database::new(&dir).unwrap();
        let cmds = db.get_all_custom_commands().unwrap();
        assert_eq!(cmds.len(), 1);
        assert!(cmds[0].project_path.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn custom_command_round_trips_project_binding() {
        let (db, dir) = temp_db("roundtrip");
        db.insert_custom_command(
            "c1",
            "Serve Watch",
            "yarn run serve:watch",
            None,
            Some("/repos/a"),
            0,
        )
        .unwrap();
        db.insert_custom_command("c2", "Build", "yarn run build", None, None, 1)
            .unwrap();
        let cmds = db.get_all_custom_commands().unwrap();
        assert_eq!(cmds.len(), 2);
        let bound = cmds.iter().find(|c| c.id == "c1").unwrap();
        assert_eq!(bound.project_path.as_deref(), Some("/repos/a"));
        let global = cmds.iter().find(|c| c.id == "c2").unwrap();
        assert!(global.project_path.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// §10: the confirmation target is the stored name, never a renderer label.
    #[tokio::test]
    async fn confirmed_delete_removes_the_command_and_names_it_from_the_row() {
        let (db, dir) = temp_db("confirm-delete");
        db.insert_custom_command("c1", "Build", "yarn run build", None, None, 0)
            .unwrap();

        let seen = std::cell::RefCell::new(Vec::new());
        delete_custom_command_with(&db, "c1".into(), |target| {
            seen.borrow_mut().push(target);
            std::future::ready(Ok(true))
        })
        .await
        .unwrap();

        assert!(db.get_all_custom_commands().unwrap().is_empty());
        assert_eq!(seen.borrow().len(), 1);
        assert_eq!(seen.borrow()[0], "Build");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn declined_delete_keeps_the_command_and_returns_cancelled() {
        let (db, dir) = temp_db("declined-delete");
        db.insert_custom_command("c1", "Build", "yarn run build", None, None, 0)
            .unwrap();

        let err = delete_custom_command_with(&db, "c1".into(), |_| std::future::ready(Ok(false)))
            .await
            .unwrap_err();

        assert_eq!(err.to_string(), "operation cancelled");
        assert_eq!(db.get_all_custom_commands().unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn deleting_a_missing_command_is_not_found_without_a_dialog() {
        let (db, dir) = temp_db("missing-delete");
        let called = std::cell::Cell::new(false);

        let err = delete_custom_command_with(&db, "missing".into(), |_| {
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
