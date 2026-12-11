use chrono::Utc;
use tauri::State;
use uuid::Uuid;

use crate::db::Database;
use crate::models::{Group, ProjectDetail};
use crate::AppError;

#[tauri::command]
pub async fn create_group(
    name: String,
    color: Option<String>,
    db: State<'_, Database>,
) -> Result<Group, AppError> {
    let db = db.inner().clone();
    tokio::task::spawn_blocking(move || {
        let now = Utc::now().to_rfc3339();
        let group = Group {
            id: Uuid::new_v4().to_string(),
            name,
            color,
            sort_order: 0,
            created_at: now,
        };
        db.insert_group(&group)?;
        Ok(group)
    })
    .await
    .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?
}

#[tauri::command]
pub async fn list_groups(db: State<'_, Database>) -> Result<Vec<Group>, AppError> {
    let db = db.inner().clone();
    tokio::task::spawn_blocking(move || db.get_all_groups())
        .await
        .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?
}

#[tauri::command]
pub async fn update_group(group: Group, db: State<'_, Database>) -> Result<Group, AppError> {
    let db = db.inner().clone();
    tokio::task::spawn_blocking(move || {
        db.update_group(&group)?;
        Ok(group)
    })
    .await
    .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?
}

/// Permanently delete a group.
///
/// §10: a permanent deletion is authorized against backend state, never a
/// renderer-supplied label. The dialog names `"<name> (<n> projects)"` derived
/// from the stored row; a missing group is `NotFound` without a dialog, and a
/// declined dialog is `Cancelled` with nothing deleted.
#[tauri::command]
pub async fn delete_group(
    app: tauri::AppHandle,
    id: String,
    db: State<'_, Database>,
) -> Result<(), AppError> {
    let db = db.inner().clone();
    delete_group_core(db, id, move |target| async move {
        crate::commands::op_manager::show_native_confirm(
            &app,
            &crate::i18n::tl("backend.confirm.deleteTitle", &[]),
            &crate::i18n::tl("backend.confirm.deleteBody", &[("target", target.as_str())]),
        )
        .await
    })
    .await
}

/// Shared, testable core of `delete_group`. `confirm` is injected so the
/// accept / decline / missing-row paths can be exercised without an AppHandle.
pub(crate) async fn delete_group_core<F, Fut>(
    db: Database,
    id: String,
    confirm: F,
) -> Result<(), AppError>
where
    F: FnOnce(String) -> Fut + Send,
    Fut: std::future::Future<Output = Result<bool, AppError>> + Send,
{
    let lookup = db.clone();
    let lookup_id = id.clone();
    let target = tokio::task::spawn_blocking(move || {
        let group = lookup
            .get_all_groups()?
            .into_iter()
            .find(|g| g.id == lookup_id)
            .ok_or_else(|| AppError::NotFound(format!("Group not found: {}", lookup_id)))?;
        let count = lookup
            .get_all_projects()?
            .iter()
            .filter(|p| p.group_id == group.id)
            .count();
        Ok::<String, AppError>(format!("{} ({} projects)", group.name, count))
    })
    .await
    .map_err(|e| AppError::Other(format!("Task failed: {}", e)))??;

    if !confirm(target).await? {
        return Err(AppError::Cancelled);
    }

    tokio::task::spawn_blocking(move || db.delete_group(&id))
        .await
        .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?
}

#[tauri::command]
pub async fn assign_to_group(
    project_id: String,
    group_id: String,
    db: State<'_, Database>,
) -> Result<(), AppError> {
    let db = db.inner().clone();
    tokio::task::spawn_blocking(move || db.assign_project_to_group(&project_id, &group_id))
        .await
        .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?
}

#[tauri::command]
pub async fn list_projects_in_group(
    group_id: String,
    db: State<'_, Database>,
) -> Result<Vec<ProjectDetail>, AppError> {
    let db = db.inner().clone();
    tokio::task::spawn_blocking(move || {
        let projects = db.get_projects_in_group(&group_id)?;
        Ok(super::fetch_project_details_batch(&db, projects))
    })
    .await
    .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::GitProject;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    fn seeded(group_name: &str, projects: usize) -> (tempfile::TempDir, Database, String) {
        let data = tempfile::tempdir().expect("data tempdir");
        let db = Database::new(&data.path().to_path_buf()).expect("database");
        let group = Group {
            id: "group-del".to_string(),
            name: group_name.to_string(),
            color: None,
            sort_order: 0,
            created_at: Utc::now().to_rfc3339(),
        };
        db.insert_group(&group).expect("insert group");
        for i in 0..projects {
            db.insert_project(&GitProject::new(
                format!("repo-{}", i),
                format!("/nonexistent/repo-{}", i),
                group.id.clone(),
            ))
            .expect("insert project");
        }
        (data, db, group.id)
    }

    #[tokio::test]
    async fn confirmed_delete_removes_the_group_and_names_it_from_the_row() {
        let (_data, db, id) = seeded("Work", 2);
        let seen = Arc::new(AtomicBool::new(false));
        let flag = seen.clone();

        delete_group_core(db.clone(), id.clone(), move |target| {
            flag.store(true, Ordering::SeqCst);
            assert_eq!(target, "Work (2 projects)");
            async { Ok(true) }
        })
        .await
        .expect("delete");

        assert!(seen.load(Ordering::SeqCst));
        assert!(
            db.get_all_groups().unwrap().iter().all(|g| g.id != id),
            "the deleted group must be gone"
        );
    }

    #[tokio::test]
    async fn declined_delete_keeps_the_group_and_returns_cancelled() {
        let (_data, db, id) = seeded("Work", 1);

        let err = delete_group_core(db.clone(), id.clone(), |_target| async { Ok(false) })
            .await
            .expect_err("declined delete must fail");

        assert!(matches!(err, AppError::Cancelled));
        assert!(
            db.get_all_groups().unwrap().iter().any(|g| g.id == id),
            "a declined delete must keep the group"
        );
    }

    #[tokio::test]
    async fn deleting_a_missing_group_is_not_found_without_a_dialog() {
        let (_data, db, _id) = seeded("Work", 0);

        let err = delete_group_core(db, "does-not-exist".to_string(), |_target| async {
            panic!("a missing group must not prompt")
        })
        .await
        .expect_err("missing group");

        assert!(matches!(err, AppError::NotFound(_)));
    }
}
