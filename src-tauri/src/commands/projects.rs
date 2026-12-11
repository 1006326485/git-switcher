use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;
use tauri::{Manager, State};

use serde::{Deserialize, Serialize};

use crate::db::Database;
use crate::models::{AppSettings, GitProject, Group, ProjectDetail};
use crate::services::op_manager::OpKind;
use crate::services::{GitService, OpManager, ProjectWatcher, WorkspaceService};
use crate::AppError;

use super::try_update_activity;

/// Upper bound for a mutating operation run through the [`OpManager`] (matches
/// `commands::git::OP_TIMEOUT`).
const OP_TIMEOUT: Duration = Duration::from_secs(600);

fn canonicalize_path(path: &str) -> Result<String, AppError> {
    Path::new(path)
        .canonicalize()
        .map_err(|e| {
            AppError::Other(crate::i18n::tl(
                "backend.project.invalidPath",
                &[("error", e.to_string().as_str())],
            ))
        })
        .map(|p| p.to_string_lossy().to_string())
}

fn path_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "Unknown".to_string())
}

// ── R-8 / R-9 / R-14: backend-owned selection and root authorization ─────────
//
// Two different questions are answered here, and conflating them is exactly what
// the round-2 audit flagged:
//
//   * "which directory/file is the user looking at?" — for anything outside the
//     set of roots the app already trusts, the answer must come from a
//     **backend-owned native dialog**. A renderer-supplied path is not user
//     consent: a compromised renderer can call the command with any path it
//     likes, and it can open its own (forgeable) dialog.
//   * "is this path inside a root the user already trusted?" — for everything
//     that operates on a project, the answer comes from the database, never from
//     the renderer.

/// Canonicalize `path` and require it to be exactly a registered project root.
fn resolve_registered_project_root(db: &Database, path: &str) -> Result<PathBuf, AppError> {
    if path.is_empty() || path.contains('\0') {
        return Err(path_error("Invalid project path"));
    }
    let canonical = std::fs::canonicalize(path)
        .map_err(|e| path_error(format!("Invalid project path: {}", e)))?;
    if !registered_project_roots(db)?
        .iter()
        .any(|root| root == &canonical)
    {
        return Err(path_error("Path is not a registered project"));
    }
    Ok(canonical)
}

/// Canonicalize `path` and require it to be a directory at or below a registered
/// project root.
///
/// Canonicalization is what makes this sound for symlinks: every component
/// (including the final one) is resolved first and the *target* must still be
/// inside the root, so a crafted repository cannot point an operation outside
/// itself. A symlink that resolves to somewhere inside the root is not an escape
/// and stays usable.
pub(crate) fn resolve_authorized_dir(db: &Database, path: &str) -> Result<PathBuf, AppError> {
    if path.is_empty() || path.contains('\0') {
        return Err(path_error("Invalid path"));
    }
    let canonical =
        std::fs::canonicalize(path).map_err(|e| path_error(format!("Invalid path: {}", e)))?;
    if !canonical.is_dir() {
        return Err(path_error("Path is not a directory"));
    }
    if !registered_project_roots(db)?
        .iter()
        .any(|root| canonical.starts_with(root))
    {
        return Err(path_error("Path is outside every registered project"));
    }
    Ok(canonical)
}

/// Reject anything that is not an existing real directory.
///
/// `open`/`xdg-open`/`explorer` happily *execute* a file they are handed (on
/// macOS `open -a Terminal evil.command` runs it), so the targets of the
/// "open in …" commands must be directories and nothing else.
fn ensure_openable_dir(path: &str) -> Result<(), AppError> {
    let md = std::fs::symlink_metadata(path).map_err(AppError::Io)?;
    if md.file_type().is_symlink() {
        // The canonical target was already checked by the caller; a symlinked
        // final component is still refused so the path that gets opened is the
        // one that was authorized.
        return Err(path_error("Refusing to open a symlinked path"));
    }
    if !md.is_dir() {
        return Err(path_error(
            "Refusing to open anything that is not a directory",
        ));
    }
    Ok(())
}

/// Read a fixed, code-owned file name inside `root` without following a symlink
/// at the final component and without ever creating anything.
///
/// `Ok(None)` means "no such regular file" (absent, or a directory of that
/// name). A symlink is an explicit error rather than a silent skip: it is how a
/// malicious repository would redirect a read.
pub(crate) fn read_regular_file_in_root(
    root: &Path,
    name: &str,
) -> Result<Option<Vec<u8>>, AppError> {
    if name.is_empty() || name.contains('\0') {
        return Err(path_error("Invalid file name"));
    }
    let rel = Path::new(name);
    if rel.is_absolute() || !rel.components().all(|c| matches!(c, Component::Normal(_))) {
        return Err(path_error("Invalid file name"));
    }

    let path = root.join(rel);
    match std::fs::symlink_metadata(&path) {
        Ok(md) if md.file_type().is_symlink() => {
            return Err(path_error(
                "Refusing to follow a symlink inside the project",
            ));
        }
        Ok(md) if !md.is_file() => return Ok(None),
        Ok(_) => {}
        Err(_) => return Ok(None),
    }

    // O_NOFOLLOW refuses the symlink again at the syscall, which closes the
    // TOCTOU window between the metadata check above and the open.
    let mut handle = open_repo_file(&path, false)?;
    verify_opened_file(&handle, &path)?;
    let mut bytes = Vec::new();
    handle.read_to_end(&mut bytes).map_err(AppError::Io)?;
    Ok(Some(bytes))
}

/// Non-following existence check for a fixed file name inside `root`.
pub(crate) fn has_regular_file(root: &Path, name: &str) -> bool {
    matches!(
        std::fs::symlink_metadata(root.join(name)),
        Ok(md) if md.is_file() && !md.file_type().is_symlink()
    )
}

/// A directory chosen by the user through a **backend-owned** native dialog.
///
/// `start` is only a hint for where the dialog opens: it cannot make the command
/// operate on a path the user did not pick.
async fn pick_directory(
    app: &tauri::AppHandle,
    title: &str,
    start: Option<&str>,
) -> Result<Option<PathBuf>, AppError> {
    use tauri_plugin_dialog::DialogExt;
    let (tx, rx) = tokio::sync::oneshot::channel();
    let mut builder = app.dialog().file().set_title(title);
    if let Some(dir) = start.map(Path::new).filter(|p| p.is_dir()) {
        builder = builder.set_directory(dir);
    }
    builder.pick_folder(move |p| {
        let _ = tx.send(p);
    });
    match rx.await.ok().flatten() {
        Some(p) => p
            .into_path()
            .map(Some)
            .map_err(|e| AppError::Other(format!("Invalid path: {}", e))),
        None => Ok(None),
    }
}

/// A `*.code-workspace` file chosen through a **backend-owned** native dialog.
async fn pick_workspace_file(
    app: &tauri::AppHandle,
    start: Option<&str>,
) -> Result<Option<PathBuf>, AppError> {
    use tauri_plugin_dialog::DialogExt;
    let (tx, rx) = tokio::sync::oneshot::channel();
    let mut builder = app
        .dialog()
        .file()
        .set_title("Select a VS Code workspace file")
        .add_filter("Workspace", &["code-workspace"]);
    if let Some(dir) = start
        .map(Path::new)
        .and_then(|p| p.parent())
        .filter(|p| p.is_dir())
    {
        builder = builder.set_directory(dir);
    }
    builder.pick_file(move |p| {
        let _ = tx.send(p);
    });
    match rx.await.ok().flatten() {
        Some(p) => p
            .into_path()
            .map(Some)
            .map_err(|e| AppError::Other(format!("Invalid path: {}", e))),
        None => Ok(None),
    }
}

/// R-14: a registered project root is a *capability*, not just a row in the
/// database — it widens the terminal cwd allow-list and the file read/write
/// boundary. A renderer must not be able to widen it silently, so every command
/// that can register roots asks the user through this backend-owned native
/// dialog, which names the exact canonical paths being trusted.
///
/// Returns `Ok(false)` when the user declined.
async fn confirm_project_roots(
    app: &tauri::AppHandle,
    action: &str,
    roots: &[String],
) -> Result<bool, AppError> {
    let title = crate::i18n::tl("backend.confirm.registerRootsTitle", &[]);
    let mut roots_text = String::new();
    for root in roots.iter().take(10) {
        roots_text.push_str(&format!("• {}\n", root));
    }
    if roots.len() > 10 {
        roots_text.push_str(&format!("… and {} more", roots.len() - 10));
    }
    let body = crate::i18n::tl(
        "backend.confirm.registerRootsBody",
        &[("action", action), ("roots", roots_text.as_str())],
    );
    crate::commands::op_manager::show_native_confirm(app, &title, &body).await
}

/// Canonicalize renderer-supplied import targets and keep only real git
/// repositories, together with the per-path error messages for the entries that
/// cannot be registered. Nothing is written here, and nothing is authorized
/// here — the caller must obtain consent for the returned roots first.
fn plan_import_targets(raw_paths: &[String]) -> (Vec<String>, Vec<String>) {
    let mut candidates: Vec<String> = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    for raw in raw_paths {
        match canonicalize_path(raw) {
            Ok(p) if GitService::is_git_repo(&p) => {
                if !candidates.contains(&p) {
                    candidates.push(p);
                }
            }
            Ok(p) => errors.push(crate::i18n::tl(
                "backend.project.importNotGitRepo",
                &[("path", p.as_str())],
            )),
            Err(_) => errors.push(crate::i18n::tl(
                "backend.project.importPathNotFound",
                &[("path", raw.as_str())],
            )),
        }
    }
    (candidates, errors)
}

/// Core import logic shared by import_workspace and import_projects.
/// Takes an iterator of (Option<name>, raw_path) pairs.
fn import_projects_core(
    entries: impl IntoIterator<Item = (Option<String>, String)>,
    group_id: &str,
    db: &Database,
) -> Result<Vec<ProjectDetail>, AppError> {
    let group = db.get_group_by_id(group_id)?;
    let mut results = Vec::new();
    let mut errors = Vec::new();
    let mut skipped = 0usize;

    for (name, raw_path) in entries {
        let path = match canonicalize_path(&raw_path) {
            Ok(p) => p,
            Err(_) => {
                errors.push(crate::i18n::tl(
                    "backend.project.importPathNotFound",
                    &[("path", raw_path.as_str())],
                ));
                continue;
            }
        };
        if !GitService::is_git_repo(&path) {
            errors.push(crate::i18n::tl(
                "backend.project.importNotGitRepo",
                &[("path", path.as_str())],
            ));
            continue;
        }
        if db.project_exists(&path).unwrap_or(false) {
            skipped += 1;
            continue;
        }
        let project_name = name.unwrap_or_else(|| path_name(&path));
        let project = GitProject::new(project_name, path, group_id.to_string());

        if let Err(e) = db.insert_project(&project) {
            errors.push(crate::i18n::tl(
                "backend.project.importInsertFailed",
                &[
                    ("name", project.name.as_str()),
                    ("error", e.to_string().as_str()),
                ],
            ));
            continue;
        }
        match GitService::get_project_detail(&project, group.clone()) {
            Ok(detail) => results.push(detail),
            Err(e) => {
                log::warn!("failed to get detail for '{}': {}", project.path, e);
                results.push(ProjectDetail::fallback(project, group.clone()));
            }
        }
    }

    if results.is_empty() {
        if !errors.is_empty() {
            return Err(AppError::Other(crate::i18n::tl(
                "backend.project.importFailed",
                &[("errors", errors.join("; ").as_str())],
            )));
        }
        if skipped > 0 {
            return Err(AppError::Other(crate::i18n::tl(
                "backend.project.allAlreadyExist",
                &[("count", skipped.to_string().as_str())],
            )));
        }
    }

    if !errors.is_empty() {
        log::warn!("import partial failures: {}", errors.join("; "));
    }

    Ok(results)
}

/// Shared, testable core of `add_project`.
///
/// The path is renderer-supplied, so it is only *proposed*: it must be a real
/// git repository and the user must authorize the exact canonical root through
/// `confirm` (the production callback is a backend-owned native dialog the
/// renderer cannot suppress or pre-approve) before anything is written.
pub(crate) async fn add_project_core<F, Fut>(
    path: String,
    group_id: String,
    db: &Database,
    confirm: F,
) -> Result<ProjectDetail, AppError>
where
    F: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = Result<bool, AppError>>,
{
    let canonical = canonicalize_path(&path)?;

    if !GitService::is_git_repo(&canonical) {
        return Err(AppError::Other(crate::i18n::tl(
            "backend.project.notGitRepo",
            &[],
        )));
    }

    if db.project_exists(&canonical)? {
        return Err(AppError::Other(crate::i18n::tl(
            "backend.project.alreadyExists",
            &[],
        )));
    }

    if !confirm(canonical.clone()).await? {
        return Err(AppError::Cancelled);
    }

    // Re-validate after the dialog: the user consented to a path, so what is
    // registered must still be that path (and still a repository). A repository
    // swapped for a symlink or replaced while the dialog was open is refused.
    let canonical = canonicalize_path(&canonical)?;
    if !GitService::is_git_repo(&canonical) {
        return Err(AppError::Other(crate::i18n::tl(
            "backend.project.notGitRepo",
            &[],
        )));
    }
    if db.project_exists(&canonical)? {
        return Err(AppError::Other(crate::i18n::tl(
            "backend.project.alreadyExists",
            &[],
        )));
    }

    let group = db.get_group_by_id(&group_id)?;
    let name = path_name(&canonical);
    let project = GitProject::new(name, canonical, group_id);
    db.insert_project(&project)?;

    let detail = GitService::get_project_detail(&project, group)?;
    try_update_activity(
        db,
        &detail.project.id,
        detail.project.last_commit_hash.as_deref(),
    );
    Ok(detail)
}

#[tauri::command]
pub async fn add_project(
    app: tauri::AppHandle,
    path: String,
    group_id: String,
    db: State<'_, Database>,
) -> Result<ProjectDetail, AppError> {
    let db = db.inner().clone();
    add_project_core(path, group_id, &db, |canonical| async move {
        confirm_project_roots(&app, "This repository", &[canonical]).await
    })
    .await
}

/// Testable core of `remove_project`.
///
/// §10: a permanent deletion is authorized against **backend state**, never a
/// renderer-supplied label. The target string is derived from the stored project
/// row (name + path), so the dialog always names what is actually deleted.
///
/// A missing id is `NotFound` *without* asking for consent — there is nothing to
/// authorize — and a declined dialog returns `Cancelled` without deleting.
///
/// `confirm` is injected so tests cover accept/decline/missing without a real
/// dialog; production passes the backend-owned native confirmation.
pub(crate) async fn remove_project_core<F, Fut>(
    id: String,
    db: &Database,
    confirm: F,
) -> Result<(), AppError>
where
    F: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = Result<bool, AppError>>,
{
    let target = {
        // `get_project_by_id` is the authoritative source and already maps a
        // missing row to `NotFound`, so no dialog is shown for an unknown id.
        let project = db.get_project_by_id(&id)?;
        format!("{} ({})", project.name, project.path)
    };

    if !confirm(target).await? {
        return Err(AppError::Cancelled);
    }

    db.delete_project(&id)
}

#[tauri::command]
pub async fn remove_project(
    app: tauri::AppHandle,
    id: String,
    db: State<'_, Database>,
) -> Result<(), AppError> {
    let db = db.inner().clone();
    remove_project_core(id, &db, move |target| async move {
        crate::commands::op_manager::show_native_confirm(
            &app,
            &crate::i18n::tl("backend.confirm.deleteTitle", &[]),
            &crate::i18n::tl("backend.confirm.deleteBody", &[("target", target.as_str())]),
        )
        .await
    })
    .await
}

#[tauri::command]
pub async fn list_projects(
    db: State<'_, Database>,
    watcher: State<'_, ProjectWatcher>,
) -> Result<Vec<ProjectDetail>, AppError> {
    let db = db.inner().clone();
    let db_for_watch = db.clone();
    let result = tokio::task::spawn_blocking(move || {
        let projects = db.get_all_projects()?;
        Ok(super::fetch_project_details_batch(&db, projects))
    })
    .await
    .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?;
    // Keep the filesystem watcher's project set in sync with the DB. Cheap: it
    // is a no-op for projects already being watched, so it only does real work
    // for a project that was just imported or removed.
    if result.is_ok() {
        watcher.reconcile(&db_for_watch);
    }
    result
}

/// Shared, testable core of `import_workspace`.
///
/// The workspace file itself comes from a backend-owned dialog, but its
/// *contents* are attacker-influenceable (it is a portable file the user may have
/// been sent) and each `folders[].path` becomes a registered project root. So the
/// canonical roots are shown to the user through `confirm` before any of them is
/// registered, and a path that does not resolve is an error rather than a
/// silently skipped entry.
pub(crate) async fn import_workspace_core<F, Fut>(
    folders: Vec<crate::models::WorkspaceFolder>,
    group_id: String,
    db: &Database,
    confirm: F,
) -> Result<Vec<ProjectDetail>, AppError>
where
    F: FnOnce(Vec<String>) -> Fut,
    Fut: std::future::Future<Output = Result<bool, AppError>>,
{
    if folders.is_empty() {
        return Err(AppError::Other(crate::i18n::tl(
            "backend.project.noWorkspaceFolders",
            &[],
        )));
    }

    let mut entries = Vec::new();
    let mut roots = Vec::new();
    for folder in folders {
        let canonical = canonicalize_path(&folder.path).map_err(|_| {
            AppError::Other(crate::i18n::tl(
                "backend.project.importPathNotFound",
                &[("path", folder.path.as_str())],
            ))
        })?;
        if !roots.contains(&canonical) {
            roots.push(canonical.clone());
        }
        entries.push((folder.name, canonical));
    }

    if !confirm(roots).await? {
        return Err(AppError::Cancelled);
    }

    import_projects_core(entries, &group_id, db)
}

#[tauri::command]
pub async fn import_workspace(
    app: tauri::AppHandle,
    file_path: Option<String>,
    group_id: String,
    db: State<'_, Database>,
) -> Result<Option<Vec<ProjectDetail>>, AppError> {
    // R-9: `file_path` is only a hint for where the native dialog opens. The file
    // that is actually read is the one the user picks in the backend-owned dialog
    // (the renderer used to hand over an arbitrary path, which was an
    // arbitrary-file-read primitive).
    let Some(source) = pick_workspace_file(&app, file_path.as_deref()).await? else {
        return Ok(None);
    };
    let source = source.to_string_lossy().to_string();
    let folders =
        tokio::task::spawn_blocking(move || WorkspaceService::parse_workspace_file(&source))
            .await
            .map_err(|e| AppError::Other(format!("Task failed: {}", e)))??;

    let db = db.inner().clone();
    let result = import_workspace_core(folders, group_id, &db, |roots| async move {
        confirm_project_roots(&app, "The folders in this workspace file", &roots).await
    })
    .await?;
    Ok(Some(result))
}

/// Shared, testable core of `init_git_project`.
///
/// `picked` must be a directory chosen by the user through the backend-owned
/// native dialog; it is never taken from the renderer. `name` is only a label.
pub(crate) fn init_git_project_core(
    picked: &str,
    name: String,
    group_id: String,
    db: &Database,
) -> Result<ProjectDetail, AppError> {
    let path = canonicalize_path(picked)?;
    if !Path::new(&path).is_dir() {
        return Err(AppError::Other(crate::i18n::tl(
            "backend.project.notDirectory",
            &[],
        )));
    }

    if db.project_exists(&path)? {
        return Err(AppError::Other(crate::i18n::tl(
            "backend.project.alreadyExistsAtPath",
            &[],
        )));
    }

    GitService::init_repo(&path)?;

    let group = db.get_group_by_id(&group_id)?;
    let name = if name.trim().is_empty() {
        path_name(&path)
    } else {
        name
    };
    let project = GitProject::new(name, path, group_id);
    db.insert_project(&project)?;

    let detail = GitService::get_project_detail(&project, group)?;
    try_update_activity(
        db,
        &detail.project.id,
        detail.project.last_commit_hash.as_deref(),
    );
    Ok(detail)
}

#[tauri::command]
pub async fn init_git_project(
    app: tauri::AppHandle,
    ops: State<'_, OpManager>,
    path: Option<String>,
    name: String,
    group_id: String,
    db: State<'_, Database>,
) -> Result<Option<ProjectDetail>, AppError> {
    // R-9: `path` is only a hint for where the native dialog opens; the directory
    // that is initialized is the one the user picks in the backend-owned dialog.
    let Some(picked) = pick_directory(
        &app,
        "Select a folder to initialize as a Git repository",
        path.as_deref(),
    )
    .await?
    else {
        return Ok(None);
    };
    let picked = picked.to_string_lossy().to_string();
    let db = db.inner().clone();
    // P1 §7: initializing a repository mutates the picked directory, so it runs
    // under the per-repository OpManager lock (panic containment, one terminal
    // lifecycle event, no concurrent operation on the same directory) like every
    // other mutating operation.
    let repo_for_lock = picked.clone();
    let detail = ops
        .run(
            OpKind::InitProject,
            std::path::Path::new(&repo_for_lock),
            &app,
            None,
            &[],
            OP_TIMEOUT,
            move |_cancel| init_git_project_core(&picked, name, group_id, &db),
        )
        .await?;
    Ok(Some(detail))
}

#[tauri::command]
pub async fn set_project_alias(
    id: String,
    alias: String,
    db: State<'_, Database>,
) -> Result<(), AppError> {
    let db = db.inner().clone();
    tokio::task::spawn_blocking(move || db.update_project_alias(&id, &alias))
        .await
        .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?
}

#[tauri::command]
pub async fn set_project_color(
    id: String,
    color: Option<String>,
    db: State<'_, Database>,
) -> Result<(), AppError> {
    let db = db.inner().clone();
    tokio::task::spawn_blocking(move || db.update_project_color(&id, color.as_deref()))
        .await
        .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?
}

#[tauri::command]
pub async fn set_project_description(
    id: String,
    description: Option<String>,
    db: State<'_, Database>,
) -> Result<(), AppError> {
    let db = db.inner().clone();
    tokio::task::spawn_blocking(move || db.update_project_description(&id, description.as_deref()))
        .await
        .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?
}

#[tauri::command]
pub async fn set_project_notes(
    id: String,
    notes: Option<String>,
    db: State<'_, Database>,
) -> Result<(), AppError> {
    let db = db.inner().clone();
    tokio::task::spawn_blocking(move || {
        let trimmed = notes.as_deref().map(|s| s.trim());
        let val = match trimmed {
            Some("") => None,
            other => other,
        };
        if val.is_some_and(|s| s.len() > 1000) {
            return Err(AppError::Other(crate::i18n::tl(
                "backend.project.notesTooLong",
                &[],
            )));
        }
        db.update_project_notes(&id, val)
    })
    .await
    .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?
}

#[tauri::command]
pub async fn reorder_projects(
    ordered_ids: Vec<String>,
    db: State<'_, Database>,
) -> Result<(), AppError> {
    let db = db.inner().clone();
    tokio::task::spawn_blocking(move || db.reorder_projects(&ordered_ids))
        .await
        .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?
}

#[tauri::command]
pub async fn open_in_terminal(path: String, db: State<'_, Database>) -> Result<(), AppError> {
    // R-8: the target must be a directory inside a registered project. Opening a
    // renderer-supplied path here used to spawn `open -a Terminal <anything>`,
    // which *executes* a file (e.g. a `.command` script).
    let db = db.inner().clone();
    let touch_db = db.clone();
    let target = tokio::task::spawn_blocking(move || resolve_authorized_dir(&db, &path))
        .await
        .map_err(|e| AppError::Other(format!("Task failed: {}", e)))??;
    let target = target.to_string_lossy().to_string();
    ensure_openable_dir(&target)?;
    touch_project_by_path(&touch_db, &target);
    open_in_terminal_impl(target).await
}

pub(crate) async fn open_in_terminal_impl(path: String) -> Result<(), AppError> {
    tokio::task::spawn_blocking(move || {
        // Defense in depth for the internal callers (tray): the platform opener
        // must only ever be handed a directory.
        ensure_openable_dir(&path)?;
        #[cfg(target_os = "macos")]
        {
            std::process::Command::new("open")
                .args(["-a", "Terminal", &path])
                .spawn()
                .map_err(AppError::Io)?;
        }
        #[cfg(target_os = "linux")]
        {
            std::process::Command::new("xdg-open")
                .arg(&path)
                .spawn()
                .map_err(AppError::Io)?;
        }
        #[cfg(target_os = "windows")]
        {
            // Reject paths containing cmd.exe metacharacters to prevent injection
            const FORBIDDEN: &[char] = &['"', '&', '|', '>', '<', '^', '%', ';', '(', ')'];
            if let Some(c) = path.chars().find(|c| FORBIDDEN.contains(c)) {
                return Err(AppError::Other(crate::i18n::tl(
                    "backend.project.forbiddenChar",
                    &[("char", c.to_string().as_str())],
                )));
            }
            std::process::Command::new("cmd")
                .args(["/C", "start", "cmd", "/K", &format!("cd /d \"{}\"", path)])
                .spawn()
                .map_err(AppError::Io)?;
        }
        Ok(())
    })
    .await
    .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?
}

/// R-8: preview a README from a **registered** project root only.
///
/// `path` used to be joined with "README.md" and read with no validation at all,
/// so `get_readme_preview("/any/dir")` read `/any/dir/README.md` — an
/// arbitrary-file-read primitive limited only by the file name. The root now
/// comes from the database, the path must be the root itself, and the README may
/// not be a symlink.
pub(crate) fn read_readme_preview(db: &Database, path: &str) -> Result<Option<String>, AppError> {
    let dir = resolve_registered_project_root(db, path)?;
    let candidates = [
        "README.md",
        "readme.md",
        "README.txt",
        "readme.txt",
        "README",
    ];
    let mut bytes = None;
    for candidate in candidates {
        if let Some(found) = read_regular_file_in_root(&dir, candidate)? {
            bytes = Some(found);
            break;
        }
    }
    let Some(bytes) = bytes else {
        return Ok(None);
    };

    // Take first 500 bytes, ensure valid UTF-8
    let chunk = &bytes[..bytes.len().min(500)];
    let text = String::from_utf8_lossy(chunk);

    // Strip markdown formatting: headers (#), links [text](url), bold/italic markers, images ![alt](url)
    let cleaned: String = text
        .lines()
        .map(|line| {
            let line = line.trim_start();
            // Skip empty lines in the preview
            if line.is_empty() {
                return String::new();
            }
            // Remove heading markers
            let line = line.trim_start_matches('#').trim_start();
            // Remove images: ![alt](url) -> ""
            let line = if line.starts_with("!") { "" } else { line };
            // Strip links: [text](url) -> text
            let mut result = String::new();
            let mut chars = line.chars().peekable();
            while let Some(c) = chars.next() {
                if c == '[' {
                    // Collect link text until ']'
                    let mut link_text = String::new();
                    let mut found_close = false;
                    for ch in chars.by_ref() {
                        if ch == ']' {
                            found_close = true;
                            break;
                        }
                        link_text.push(ch);
                    }
                    if found_close {
                        // Skip the (url) part
                        if chars.peek() == Some(&'(') {
                            chars.next(); // skip '('
                            for ch in chars.by_ref() {
                                if ch == ')' {
                                    break;
                                }
                            }
                        }
                        result.push_str(&link_text);
                    } else {
                        result.push('[');
                        result.push_str(&link_text);
                    }
                } else {
                    result.push(c);
                }
            }
            result
        })
        .filter(|line| !line.trim().is_empty())
        .collect::<Vec<_>>()
        .join(" ");

    if cleaned.trim().is_empty() {
        return Ok(None);
    }

    Ok(Some(cleaned))
}

#[tauri::command]
pub async fn get_readme_preview(
    path: String,
    db: State<'_, Database>,
) -> Result<Option<String>, AppError> {
    let db = db.inner().clone();
    tokio::task::spawn_blocking(move || read_readme_preview(&db, &path))
        .await
        .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?
}

fn spawn_command(program: &str, args: &[&str], label: &str) -> Result<(), AppError> {
    std::process::Command::new(program)
        .args(args)
        .spawn()
        .map_err(|e| {
            AppError::Other(crate::i18n::tl(
                "backend.project.failedToOpen",
                &[("label", label), ("error", e.to_string().as_str())],
            ))
        })?;
    Ok(())
}

/// Ranks the tray's recent list: opening a project from anywhere counts.
fn touch_project_by_path(db: &Database, path: &str) {
    if let Ok(project) = db.get_project_by_path(path) {
        if let Err(e) = db.touch_project_opened(&project.id) {
            log::warn!("failed to record project open: {}", e);
        }
    }
}

#[tauri::command]
pub async fn open_in_finder(path: String, db: State<'_, Database>) -> Result<(), AppError> {
    let db = db.inner().clone();
    let touch_db = db.clone();
    let target = tokio::task::spawn_blocking(move || resolve_authorized_dir(&db, &path))
        .await
        .map_err(|e| AppError::Other(format!("Task failed: {}", e)))??;
    let target = target.to_string_lossy().to_string();
    ensure_openable_dir(&target)?;
    touch_project_by_path(&touch_db, &target);
    open_in_finder_impl(target).await
}

pub(crate) async fn open_in_finder_impl(path: String) -> Result<(), AppError> {
    tokio::task::spawn_blocking(move || {
        ensure_openable_dir(&path)?;
        #[cfg(target_os = "macos")]
        {
            spawn_command("open", &[&path], "Finder")?;
        }
        #[cfg(target_os = "linux")]
        {
            spawn_command("xdg-open", &[&path], "file manager")?;
        }
        #[cfg(target_os = "windows")]
        {
            spawn_command("explorer", &[&path], "Explorer")?;
        }
        Ok(())
    })
    .await
    .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?
}

#[tauri::command]
pub async fn open_in_vscode(path: String, db: State<'_, Database>) -> Result<(), AppError> {
    let db = db.inner().clone();
    let touch_db = db.clone();
    let target = tokio::task::spawn_blocking(move || resolve_authorized_dir(&db, &path))
        .await
        .map_err(|e| AppError::Other(format!("Task failed: {}", e)))??;
    let target = target.to_string_lossy().to_string();
    ensure_openable_dir(&target)?;
    touch_project_by_path(&touch_db, &target);
    open_in_vscode_impl(target).await
}

pub(crate) async fn open_in_vscode_impl(path: String) -> Result<(), AppError> {
    tokio::task::spawn_blocking(move || {
        ensure_openable_dir(&path)?;
        #[cfg(target_os = "macos")]
        {
            spawn_command("code", &[&path], "VS Code")?;
        }
        #[cfg(target_os = "linux")]
        {
            spawn_command("code", &[&path], "VS Code")?;
        }
        #[cfg(target_os = "windows")]
        {
            // Reject paths containing cmd.exe metacharacters to prevent injection
            const FORBIDDEN: &[char] = &['"', '&', '|', '>', '<', '^', '%', ';', '(', ')'];
            if let Some(c) = path.chars().find(|c| FORBIDDEN.contains(c)) {
                return Err(AppError::Other(crate::i18n::tl(
                    "backend.project.forbiddenChar",
                    &[("char", c.to_string().as_str())],
                )));
            }
            spawn_command("cmd", &["/C", "code", &path], "VS Code")?;
        }
        Ok(())
    })
    .await
    .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?
}

/// R-8: scan a directory tree for Git repositories.
///
/// The root must come from a **backend-owned** native dialog: the renderer used
/// to supply it, so a compromised renderer could make the backend walk and
/// enumerate any directory tree on the machine. `path` is only a hint for where
/// the dialog opens. Returns `None` when the user cancelled.
#[tauri::command]
pub async fn scan_directory_for_repos(
    app: tauri::AppHandle,
    path: Option<String>,
) -> Result<Option<Vec<String>>, AppError> {
    let Some(root) = pick_directory(
        &app,
        "Select a folder to scan for Git repositories",
        path.as_deref(),
    )
    .await?
    else {
        return Ok(None);
    };
    let repos = tokio::task::spawn_blocking(move || scan_for_repos(&root))
        .await
        .map_err(|e| AppError::Other(format!("Task failed: {}", e)))??;
    Ok(Some(repos))
}

const SCAN_SKIP: &[&str] = &[
    "node_modules",
    "target",
    ".cargo",
    ".npm",
    ".yarn",
    "dist",
    "build",
    ".next",
    ".nuxt",
    "vendor",
    "__pycache__",
    ".venv",
    "venv",
    ".tox",
    "Library",
    ".Trash",
    "Applications",
];

/// Testable core of `scan_directory_for_repos`: every hit is a canonical path
/// that lives inside the canonicalized `root`.
pub(crate) fn scan_for_repos(root: &Path) -> Result<Vec<String>, AppError> {
    let root =
        std::fs::canonicalize(root).map_err(|e| path_error(format!("Invalid scan root: {}", e)))?;
    if !root.is_dir() {
        return Err(AppError::Other(crate::i18n::tl(
            "backend.project.notDirectory",
            &[],
        )));
    }

    let mut repos = Vec::new();
    scan_dir(&root, 0, 3, SCAN_SKIP, &mut repos);

    // The walk never follows a symlink and builds every hit from the canonical
    // root, so each one is inside the selected scope; re-canonicalize anyway so a
    // directory swapped while scanning cannot smuggle an outside path into the
    // result the renderer sees.
    let mut out: Vec<String> = Vec::new();
    for repo in repos {
        let Ok(canonical) = std::fs::canonicalize(&repo) else {
            continue;
        };
        if canonical.starts_with(&root) {
            let hit = canonical.to_string_lossy().to_string();
            if !out.contains(&hit) {
                out.push(hit);
            }
        }
    }
    out.sort();
    Ok(out)
}

/// Non-following `.git` marker check: a *symlinked* `.git` is not a repository
/// marker, it is a way to make a plain directory look like a repository.
fn has_git_marker(dir: &Path) -> bool {
    match std::fs::symlink_metadata(dir.join(".git")) {
        Ok(md) => !md.file_type().is_symlink(),
        Err(_) => false,
    }
}

fn scan_dir(dir: &Path, depth: u32, max_depth: u32, skip: &[&str], repos: &mut Vec<String>) {
    if depth > max_depth {
        return;
    }

    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return,
    };

    for entry in entries.flatten() {
        // `file_type()` does not follow symlinks: a symlinked directory is never
        // walked into, so a crafted tree cannot make the scan leave the scope the
        // user selected.
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() {
            continue;
        }

        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();

        // Skip hidden dirs (except we still check for .git inside)
        if name.starts_with('.') && name != ".git" {
            continue;
        }

        // Skip known heavy directories
        if skip.contains(&name.as_str()) {
            continue;
        }

        if !file_type.is_dir() {
            continue;
        }

        // Check if this dir IS a git repo
        if name == ".git" {
            if let Some(parent) = path.parent() {
                let parent_str = parent.to_string_lossy().to_string();
                if !repos.contains(&parent_str) {
                    repos.push(parent_str);
                }
            }
            // Don't recurse into .git
            continue;
        }

        // If this dir already contains .git, it's a repo — don't recurse deeper
        if has_git_marker(&path) {
            let path_str = path.to_string_lossy().to_string();
            if !repos.contains(&path_str) {
                repos.push(path_str);
            }
            continue;
        }

        scan_dir(&path, depth + 1, max_depth, skip, repos);
    }
}

#[derive(Debug, Serialize)]
pub struct BulkImportResult {
    pub imported: Vec<ProjectDetail>,
    pub skipped: usize,
    pub errors: Vec<String>,
}

/// Shared, testable core of `bulk_import_projects`.
///
/// The paths are renderer-supplied, so they are only *candidates*: only real git
/// repositories are considered, and the user authorizes the exact canonical roots
/// through `confirm` before any of them is registered.
pub(crate) async fn bulk_import_projects_core<F, Fut>(
    paths: Vec<String>,
    group_id: String,
    db: &Database,
    confirm: F,
) -> Result<BulkImportResult, AppError>
where
    F: FnOnce(Vec<String>) -> Fut,
    Fut: std::future::Future<Output = Result<bool, AppError>>,
{
    let (candidates, mut errors) = plan_import_targets(&paths);

    if candidates.is_empty() {
        // Nothing to authorize; report the per-path problems the way this command
        // always has (a partial result, not a hard error).
        if !errors.is_empty() {
            log::warn!("bulk import rejected every path: {}", errors.join("; "));
        }
        return Ok(BulkImportResult {
            imported: Vec::new(),
            skipped: 0,
            errors,
        });
    }

    if !confirm(candidates.clone()).await? {
        return Err(AppError::Cancelled);
    }

    let group = db.get_group_by_id(&group_id)?;
    let mut imported = Vec::new();
    let mut skipped = 0usize;

    for path in &candidates {
        // Re-check after the dialog: the user was looking at these paths for a
        // while, so the filesystem may have changed under us.
        if !GitService::is_git_repo(path) {
            errors.push(crate::i18n::tl(
                "backend.project.importNotGitRepo",
                &[("path", path.as_str())],
            ));
            continue;
        }
        if db.project_exists(path).unwrap_or(false) {
            skipped += 1;
            continue;
        }
        let name = path_name(path);
        let project = GitProject::new(name, path.clone(), group_id.clone());

        if let Err(e) = db.insert_project(&project) {
            errors.push(crate::i18n::tl(
                "backend.project.importInsertFailed",
                &[
                    ("name", project.name.as_str()),
                    ("error", e.to_string().as_str()),
                ],
            ));
            continue;
        }
        match GitService::get_project_detail(&project, group.clone()) {
            Ok(detail) => imported.push(detail),
            Err(e) => {
                log::warn!("failed to get detail for '{}': {}", project.path, e);
                imported.push(ProjectDetail::fallback(project, group.clone()));
            }
        }
    }

    if !errors.is_empty() {
        log::warn!("bulk import partial failures: {}", errors.join("; "));
    }

    Ok(BulkImportResult {
        imported,
        skipped,
        errors,
    })
}

#[tauri::command]
pub async fn bulk_import_projects(
    app: tauri::AppHandle,
    paths: Vec<String>,
    group_id: String,
    db: State<'_, Database>,
) -> Result<BulkImportResult, AppError> {
    let db = db.inner().clone();
    bulk_import_projects_core(paths, group_id, &db, |roots| async move {
        confirm_project_roots(&app, "These repositories", &roots).await
    })
    .await
}

#[tauri::command]
pub async fn export_projects(db: State<'_, Database>) -> Result<String, AppError> {
    let db = db.inner().clone();
    tokio::task::spawn_blocking(move || {
        let projects = db.get_all_projects()?;
        serde_json::to_string_pretty(&projects)
            .map_err(|e| AppError::Other(format!("Failed to serialize: {}", e)))
    })
    .await
    .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?
}

#[tauri::command]
pub async fn import_projects(
    app: tauri::AppHandle,
    json: String,
    group_id: String,
    db: State<'_, Database>,
) -> Result<Vec<ProjectDetail>, AppError> {
    let db = db.inner().clone();
    let projects: Vec<GitProject> = serde_json::from_str(&json)
        .map_err(|e| AppError::Other(format!("Failed to parse JSON: {}", e)))?;
    if projects.is_empty() {
        return Err(AppError::Other(crate::i18n::tl(
            "backend.project.noProjectsInJson",
            &[],
        )));
    }

    // R-14: a JSON project list is renderer-supplied data, so the roots it names
    // are only candidates. Only real repositories are proposed, and the user must
    // authorize the exact canonical roots before any of them is registered.
    let raw: Vec<String> = projects.iter().map(|p| p.path.clone()).collect();
    let (candidates, _) = plan_import_targets(&raw);
    if !candidates.is_empty()
        && !confirm_project_roots(&app, "These repositories", &candidates).await?
    {
        return Err(AppError::Cancelled);
    }

    tokio::task::spawn_blocking(move || {
        let entries = projects.into_iter().map(|p| (Some(p.name), p.path));
        import_projects_core(entries, &group_id, &db)
    })
    .await
    .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?
}

// ── Export / Import All Settings ─────────────────────────────────────

#[derive(Serialize, Deserialize)]
pub struct ExportData {
    pub version: String,
    pub exported_at: String,
    pub settings: AppSettings,
    pub projects: Vec<GitProject>,
    pub groups: Vec<Group>,
    /// F-1 (Case D): an import file may *ask* for the stored API key to be
    /// removed, but the app never treats that as consent. The field exists so an
    /// explicit request is rejected with a clear message instead of being
    /// silently ignored; key removal is not available through the import path.
    #[serde(default, skip_serializing_if = "is_false")]
    pub delete_stored_api_key: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Debug, Serialize)]
pub struct ImportResult {
    pub settings_applied: bool,
    pub groups_imported: usize,
    pub projects_imported: usize,
    pub projects_skipped: usize,
}

/// Ask the user for a destination with a **native** dialog.
///
/// GATE D2: the renderer must never be able to choose an arbitrary filesystem
/// path for a write. The dialog is opened by the backend, so the returned path
/// is whatever the user picked — a compromised renderer can cancel it, but it
/// cannot redirect it.
async fn pick_json_path(
    app: &tauri::AppHandle,
    save: bool,
    file_name: &str,
) -> Result<Option<PathBuf>, AppError> {
    use tauri_plugin_dialog::DialogExt;
    let (tx, rx) = tokio::sync::oneshot::channel();
    let builder = app.dialog().file().add_filter("JSON", &["json"]);
    if save {
        builder.set_file_name(file_name).save_file(move |p| {
            let _ = tx.send(p);
        });
    } else {
        builder.pick_file(move |p| {
            let _ = tx.send(p);
        });
    }
    let picked = rx.await.ok().flatten();
    match picked {
        Some(p) => p
            .into_path()
            .map(Some)
            .map_err(|e| AppError::Other(format!("Invalid path: {}", e))),
        None => Ok(None),
    }
}

/// GATE D2: write the project export to a destination chosen by a **backend-owned
/// native dialog**. The renderer used to call the `fs` plugin's `writeTextFile`
/// with a path it picked itself, which was an arbitrary-file-write primitive once
/// the `fs:*` grants were removed. Returns the path actually written, or `None`
/// when the user cancelled.
#[tauri::command]
pub async fn export_projects_file(app: tauri::AppHandle) -> Result<Option<String>, AppError> {
    let Some(target) = pick_json_path(&app, true, "git-switcher-projects.json").await? else {
        return Ok(None);
    };
    let db = app.state::<Database>().inner().clone();
    let json = tokio::task::spawn_blocking(move || {
        let projects = db.get_all_projects()?;
        serde_json::to_string_pretty(&projects)
            .map_err(|e| AppError::Other(format!("Failed to serialize: {}", e)))
    })
    .await
    .map_err(|e| AppError::Other(format!("Task failed: {}", e)))??;
    std::fs::write(&target, json).map_err(AppError::Io)?;
    Ok(Some(target.to_string_lossy().to_string()))
}

/// GATE D2: read a project export from a source chosen by a **backend-owned native
/// dialog**, returning its JSON so the renderer can preview it before importing.
/// The renderer never supplies a path, so this cannot be used to read arbitrary
/// files. Returns `None` when the user cancelled.
#[tauri::command]
pub async fn import_projects_file(app: tauri::AppHandle) -> Result<Option<String>, AppError> {
    let Some(source) = pick_json_path(&app, false, "").await? else {
        return Ok(None);
    };
    let content = tokio::task::spawn_blocking(move || std::fs::read_to_string(&source))
        .await
        .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?
        .map_err(AppError::Io)?;
    Ok(Some(content))
}

/// Build the portable settings export payload.
///
/// SEC-3 / F-9: a portable file must never carry secret material **or** the
/// local Keychain lifecycle metadata (`keychain_account`, the orphan ledger) —
/// neither the plaintext key, nor a pointer that names a machine-local item, nor
/// an internal cleanup ledger. Import ignores these fields regardless
/// (`sanitize_imported_settings`), so dropping them is also format-compatible.
pub(crate) fn build_export_data(
    store: &super::settings::SettingsStore,
    db: &Database,
) -> Result<ExportData, AppError> {
    let mut settings = store.get_all()?;
    settings.llm.api_key.clear();
    settings.llm.key_in_keychain = false;
    settings.llm.keychain_account = None;
    settings.llm.orphaned_keychain_items.clear();
    let projects = db.get_all_projects()?;
    let groups = db.get_all_groups()?;
    Ok(ExportData {
        version: "1.0".to_string(),
        exported_at: chrono::Utc::now().to_rfc3339(),
        settings,
        projects,
        groups,
        delete_stored_api_key: false,
    })
}

#[tauri::command]
pub async fn export_all_settings(
    app: tauri::AppHandle,
    store: State<'_, super::settings::SettingsStore>,
    db: State<'_, Database>,
) -> Result<Option<String>, AppError> {
    let data = build_export_data(store.inner(), db.inner())?;
    let json = serde_json::to_string_pretty(&data)
        .map_err(|e| AppError::Other(format!("Serialization failed: {}", e)))?;
    // GATE D2: destination comes from a backend-owned native dialog, never from
    // a renderer-supplied path (that was an arbitrary-file-write primitive).
    let Some(target) = pick_json_path(&app, true, "git-switcher-backup.json").await? else {
        return Ok(None);
    };
    std::fs::write(&target, json).map_err(AppError::Io)?;
    Ok(Some(target.to_string_lossy().to_string()))
}

// ── P0-4: settings import is a consent-gated, rollback-safe transaction ──────

/// Strip everything from an imported settings object that an import file must
/// never be able to set on this machine:
///
/// * the API key itself (SEC-3) and the flag claiming one is stored;
/// * the Keychain *pointer* and the orphan ledger (P0-3) — letting a portable
///   file choose which Keychain item the app reads would repoint a live secret;
/// * the local-network opt-in (GATE D1) — a portable file must not widen this
///   machine's network policy.
pub(crate) fn sanitize_imported_settings(settings: &mut AppSettings) {
    settings.llm.api_key.clear();
    settings.llm.key_in_keychain = false;
    settings.llm.keychain_account = None;
    settings.llm.orphaned_keychain_items.clear();
    settings.llm.allow_local_network = false;
}

/// F-1: carry the previous **local** key reference through an import instead of
/// orphaning it.
///
/// A portable settings file may not supply, retarget, or discard a secret
/// (`sanitize_imported_settings` drops everything secret-shaped from the file),
/// and an import must never silently destroy a key that is valid on this
/// machine. The safe lifecycle is therefore:
///
/// * the previous `key_in_keychain` flag, `keychain_account` pointer, legacy
///   plaintext value and local orphan ledger are **kept as they are**;
/// * nothing is added to the orphan ledger, so startup cleanup
///   (`SettingsStore::cleanup_orphaned_keychain_items*`) can never delete the
///   live item because of an import;
/// * the imported file's own secret fields were already dropped by
///   `sanitize_imported_settings`, so it cannot repoint the pointer either.
///
/// On an accepted endpoint change the retained key becomes the key for the new
/// endpoint — exactly what the native confirmation discloses (F-2). On a
/// declined change nothing is written at all.
fn retain_previous_key_reference(imported: &mut AppSettings, previous: &AppSettings) {
    imported.llm.api_key = previous.llm.api_key.clone();
    imported.llm.key_in_keychain = previous.llm.key_in_keychain;
    imported.llm.keychain_account = previous.llm.keychain_account.clone();
    imported.llm.orphaned_keychain_items = previous.llm.orphaned_keychain_items.clone();
}

/// Groups and projects of an import. Kept separate so the caller can roll the
/// settings back if this fails.
fn import_settings_groups_and_projects(
    groups: Vec<Group>,
    projects: Vec<GitProject>,
    db: &Database,
) -> Result<(usize, usize, usize), AppError> {
    let existing_groups = db.get_all_groups()?;
    let existing_map: std::collections::HashMap<String, &Group> = existing_groups
        .iter()
        .map(|g| (g.name.clone(), g))
        .collect();
    let mut groups_imported = 0usize;
    for group in &groups {
        if let Some(existing) = existing_map.get(&group.name) {
            let mut updated = group.clone();
            updated.id = existing.id.clone();
            let _ = db.update_group(&updated);
        } else {
            let _ = db.insert_group(group);
            groups_imported += 1;
        }
    }

    // Refresh group map after import
    let updated_groups = db.get_all_groups()?;
    let group_id_map: std::collections::HashMap<String, String> = groups
        .iter()
        .filter_map(|g| {
            updated_groups
                .iter()
                .find(|u| u.name == g.name)
                .map(|u| (g.id.clone(), u.id.clone()))
        })
        .collect();

    let mut projects_imported = 0usize;
    let mut projects_skipped = 0usize;
    for project in &projects {
        if db.project_exists(&project.path).unwrap_or(false) {
            projects_skipped += 1;
            continue;
        }
        let mut p = project.clone();
        // Remap group_id to the target group
        p.group_id = group_id_map.get(&p.group_id).cloned().unwrap_or_else(|| {
            updated_groups
                .first()
                .map(|g| g.id.clone())
                .unwrap_or_default()
        });
        if db.insert_project(&p).is_ok() {
            projects_imported += 1;
        }
    }

    Ok((groups_imported, projects_imported, projects_skipped))
}

/// Testable core of `import_all_settings`.
///
/// Ordering is the whole point:
///
/// 1. snapshot the current settings — the previous endpoint, Keychain pointer
///    and orphan ledger are what a rollback must restore;
/// 2. sanitize the file's settings and carry the *current* key reference forward
///    (see `retain_previous_key_reference`) — **no Keychain item is deleted
///    anywhere on this path**, so an import cannot destroy the previous key;
/// 3. ask for consent *before* any mutation when the import would repoint the LLM
///    endpoint: the stored API key is sent wherever that endpoint resolves, so a
///    portable file must not be able to redirect it silently;
/// 4. make the new settings durable with a single locked compare-and-commit
///    (`SettingsStore::commit_settings_guarded`): the new settings are built from
///    the state that is current at commit time under the settings lock, so a key
///    rotation (or endpoint change) that completed while the dialog was open is
///    preserved, and the endpoint guard rejects a stale approval;
/// 5. import groups/projects — a failure rolls the settings back through the same
///    locked commit, and the previous Keychain item is untouched because it was
///    never deleted.
///
/// `confirm` is a callback so tests can cover accept/decline/failure without a
/// real dialog; production passes a backend-owned native confirmation.
pub(crate) async fn import_all_settings_core<F, Fut>(
    data: ExportData,
    store: &super::settings::SettingsStore,
    db: &Database,
    confirm: F,
) -> Result<ImportResult, AppError>
where
    F: FnOnce(AppSettings, AppSettings) -> Fut,
    Fut: std::future::Future<Output = Result<bool, AppError>>,
{
    let ExportData {
        settings: imported,
        groups,
        projects,
        delete_stored_api_key,
        ..
    } = data;

    // F-1 (Case D): deletion is never an import side effect. An explicit request
    // is refused with an explanation instead of being silently ignored; the
    // absent-key case below is *not* treated as consent to delete anything.
    if delete_stored_api_key {
        return Err(AppError::Other(
            "This backup requests deletion of the saved API key. Importing never deletes a \
             stored key; remove or replace it in Settings → LLM if that is what you want."
                .into(),
        ));
    }

    let mut imported = imported;
    sanitize_imported_settings(&mut imported);

    let previous = store.get_all()?;

    // F-2: the confirmation must describe the exact transition it approves, so it
    // is only requested for a real endpoint change.
    if previous.llm.endpoint != imported.llm.endpoint
        && !confirm(previous.clone(), imported.clone()).await?
    {
        return Err(AppError::Cancelled);
    }

    // F-1 + F-2b: the endpoint guard, the key-reference retention and the write
    // share one settings lock, and the retained reference is the one that is
    // current at commit time — a rotation that completed while the dialog was
    // open must survive, and a concurrent endpoint change invalidates the
    // approval instead of being silently overwritten.
    let applied = store.commit_settings_guarded(&previous.llm.endpoint, |current| {
        let mut next = imported.clone();
        retain_previous_key_reference(&mut next, current);
        Ok(next)
    })?;

    let (groups_imported, projects_imported, projects_skipped) =
        match import_settings_groups_and_projects(groups, projects, db) {
            Ok(counts) => counts,
            Err(e) => {
                // Roll the settings back only if the endpoint is still the one the
                // import committed; the secret reference is taken from the current
                // state so a concurrent rotation is never reverted.
                let _ = store.commit_settings_guarded(&applied.llm.endpoint, |current| {
                    let mut back = previous.clone();
                    super::settings::copy_secret_fields(current, &mut back);
                    Ok(back)
                });
                return Err(e);
            }
        };

    Ok(ImportResult {
        settings_applied: true,
        groups_imported,
        projects_imported,
        projects_skipped,
    })
}

#[tauri::command]
pub async fn import_all_settings(
    app: tauri::AppHandle,
    store: State<'_, super::settings::SettingsStore>,
    db: State<'_, Database>,
) -> Result<Option<ImportResult>, AppError> {
    // GATE D2: source comes from a backend-owned native dialog, never from a
    // renderer-supplied path (that was an arbitrary-file-read primitive).
    let Some(source) = pick_json_path(&app, false, "").await? else {
        return Ok(None);
    };
    let content = std::fs::read_to_string(&source).map_err(AppError::Io)?;
    let data: ExportData = serde_json::from_str(&content)
        .map_err(|e| AppError::Other(format!("Invalid export file: {}", e)))?;

    // GATE D1: the endpoint this file carries must satisfy the same rules a
    // request would, *before* anything is written. (The confirmation callback
    // below revalidates a changed endpoint as part of asking for consent.)
    let mut probe = data.settings.clone();
    sanitize_imported_settings(&mut probe);
    crate::services::LlmService::validate_config(&probe.llm).await?;

    let db = db.inner().clone();
    let confirm_app = app.clone();
    let result = import_all_settings_core(data, store.inner(), &db, |before, after| async move {
        crate::commands::settings::confirm_llm_network_change(&confirm_app, &before, &after)
            .await
            .map(|()| true)
    })
    .await?;

    crate::commands::tray::rebuild(&app);
    Ok(Some(result))
}

// ───────────────────────── GATE D2: authorized-path file I/O ─────────────────────────
//
// The renderer used to be able to read any file on disk (`read_file_text` took a
// raw path) and, through the `fs` plugin's `$HOME/**` text-write scope, to write
// any text file under the home directory. Both primitives are now removed:
//
//   * the capability file no longer grants `fs:allow-read-text-file` /
//     `fs:allow-write-text-file` (nor `fs:default`, whose
//     `read-app-specific-dirs-recursive` set would still expose the app data dir
//     and therefore the SQLite database with its degraded-mode plaintext
//     credentials), and
//   * the two commands below only ever touch files inside a **registered project
//     root**, resolved from backend state (the database), never from a
//     renderer-supplied root.

/// `O_NOFOLLOW` without pulling in `libc` (not a declared dependency).
#[cfg(target_os = "macos")]
const O_NOFOLLOW: i32 = 0x0100;
#[cfg(target_os = "linux")]
const O_NOFOLLOW: i32 = 0o400000;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "linux")))]
const O_NOFOLLOW: i32 = 0;

/// Canonicalized roots of every project registered in the database.
fn registered_project_roots(db: &Database) -> Result<Vec<PathBuf>, AppError> {
    Ok(db
        .get_all_projects()?
        .into_iter()
        .filter_map(|p| std::fs::canonicalize(&p.path).ok())
        .collect())
}

fn path_error(msg: impl Into<String>) -> AppError {
    AppError::Other(msg.into())
}

/// Resolve `file` (a repository-relative path) inside `project_path`.
///
/// Guarantees:
/// * `project_path` must be a **registered** project root (backend state), so the
///   renderer cannot invent an authorized root;
/// * `file` must be relative, non-empty, NUL-free and free of `..`/root/prefix
///   components, so no traversal is possible;
/// * every component below the root must exist and must **not** be a symlink, so
///   a crafted repository cannot redirect the operation outside itself;
/// * the parent directory, re-canonicalized, must still live inside the root.
fn resolve_repo_file(db: &Database, project_path: &str, file: &str) -> Result<PathBuf, AppError> {
    if file.is_empty() || file.contains('\0') {
        return Err(path_error("Invalid file path"));
    }
    let rel = Path::new(file);
    if rel.is_absolute() {
        return Err(path_error("File path must be relative to the project root"));
    }
    for component in rel.components() {
        if !matches!(component, Component::Normal(_)) {
            return Err(path_error(
                "File path must not traverse outside the project",
            ));
        }
    }

    let root = std::fs::canonicalize(project_path)
        .map_err(|e| path_error(format!("Invalid project path: {}", e)))?;
    if !registered_project_roots(db)?.contains(&root) {
        return Err(path_error("Path is not a registered project"));
    }

    let mut current = root.clone();
    for component in rel.components() {
        if let Component::Normal(part) = component {
            current.push(part);
            match std::fs::symlink_metadata(&current) {
                Ok(md) if md.file_type().is_symlink() => {
                    return Err(path_error(
                        "Refusing to follow a symlink inside the project",
                    ));
                }
                Ok(_) => {}
                Err(e) => {
                    return Err(AppError::NotFound(format!(
                        "File '{}' is not accessible: {}",
                        file, e
                    )))
                }
            }
        }
    }

    let parent = current
        .parent()
        .ok_or_else(|| path_error("File path has no parent directory"))?;
    let canonical_parent = std::fs::canonicalize(parent)
        .map_err(|e| path_error(format!("Invalid parent directory: {}", e)))?;
    if !canonical_parent.starts_with(&root) {
        return Err(path_error("File path escapes the project root"));
    }
    Ok(current)
}

/// Open an **existing** file without following a symlink at the final component
/// and without ever creating or truncating it (truncation happens only after the
/// opened handle has been verified).
fn open_repo_file(path: &Path, write: bool) -> Result<std::fs::File, AppError> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(!write).write(write).create(false).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(O_NOFOLLOW);
    }
    opts.open(path).map_err(AppError::Io)
}

/// Post-open verification, closing the TOCTOU window between the path checks and
/// the `open()`: the handle must be a regular file, the path must still not be a
/// symlink, and (on unix) the handle must be the very inode the path resolves to.
fn verify_opened_file(file: &std::fs::File, path: &Path) -> Result<(), AppError> {
    let md = file.metadata().map_err(AppError::Io)?;
    if !md.is_file() {
        return Err(path_error("Target is not a regular file"));
    }
    let link = std::fs::symlink_metadata(path).map_err(AppError::Io)?;
    if link.file_type().is_symlink() {
        return Err(path_error(
            "Refusing to follow a symlink inside the project",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if md.dev() != link.dev() || md.ino() != link.ino() {
            return Err(path_error("File changed while it was being opened"));
        }
    }
    Ok(())
}

pub(crate) fn read_repo_file_text(
    db: &Database,
    project_path: &str,
    file: &str,
) -> Result<String, AppError> {
    let path = resolve_repo_file(db, project_path, file)?;
    let mut handle = open_repo_file(&path, false)?;
    verify_opened_file(&handle, &path)?;
    let mut out = String::new();
    handle.read_to_string(&mut out).map_err(AppError::Io)?;
    Ok(out)
}

pub(crate) fn write_repo_file(
    db: &Database,
    project_path: &str,
    file: &str,
    content: &str,
) -> Result<(), AppError> {
    let path = resolve_repo_file(db, project_path, file)?;
    // Open first, verify the handle, and only then truncate: a file swapped for a
    // symlink between the path check and the open is rejected before a single
    // byte is written.
    let mut handle = open_repo_file(&path, true)?;
    verify_opened_file(&handle, &path)?;
    handle.set_len(0).map_err(AppError::Io)?;
    handle.write_all(content.as_bytes()).map_err(AppError::Io)?;
    handle.flush().map_err(AppError::Io)?;
    Ok(())
}

#[tauri::command]
pub async fn read_file_text(
    project_path: String,
    file: String,
    db: State<'_, Database>,
) -> Result<String, AppError> {
    let db = db.inner().clone();
    tauri::async_runtime::spawn_blocking(move || read_repo_file_text(&db, &project_path, &file))
        .await
        .map_err(|e| AppError::Other(format!("read_file_text failed: {}", e)))?
}

#[tauri::command]
pub async fn write_repo_file_text(
    project_path: String,
    file: String,
    content: String,
    db: State<'_, Database>,
) -> Result<(), AppError> {
    let db = db.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        write_repo_file(&db, &project_path, &file, &content)
    })
    .await
    .map_err(|e| AppError::Other(format!("write_repo_file_text failed: {}", e)))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::settings::tests::FakeKeyStore;
    use crate::commands::settings::{LlmKeyStore, SettingsStore};
    use crate::models::Group;

    struct Fixture {
        _data: tempfile::TempDir,
        _repo: tempfile::TempDir,
        db: Database,
        repo: PathBuf,
    }

    fn fixture() -> Fixture {
        let data = tempfile::tempdir().expect("data tempdir");
        let repo_dir = tempfile::tempdir().expect("repo tempdir");
        // Resolve symlinked temp roots (macOS /var -> /private/var) so the
        // canonicalized comparisons in the code under test line up.
        let repo = std::fs::canonicalize(repo_dir.path()).expect("canonical repo");
        let db = Database::new(&data.path().to_path_buf()).expect("database");
        let group = Group {
            id: "group-1".to_string(),
            name: "Group".to_string(),
            color: None,
            sort_order: 0,
            created_at: chrono::Utc::now().to_rfc3339(),
        };
        db.insert_group(&group).expect("insert group");
        db.insert_project(&GitProject::new(
            "repo".to_string(),
            repo.to_string_lossy().to_string(),
            group.id.clone(),
        ))
        .expect("insert project");
        Fixture {
            _data: data,
            _repo: repo_dir,
            db,
            repo,
        }
    }

    fn read(fx: &Fixture, file: &str) -> Result<String, AppError> {
        read_repo_file_text(&fx.db, &fx.repo.to_string_lossy(), file)
    }

    fn write(fx: &Fixture, file: &str, content: &str) -> Result<(), AppError> {
        write_repo_file(&fx.db, &fx.repo.to_string_lossy(), file, content)
    }

    #[test]
    fn reads_and_writes_files_inside_a_registered_project() {
        let fx = fixture();
        std::fs::create_dir_all(fx.repo.join("src")).unwrap();
        std::fs::write(fx.repo.join("src/a.txt"), "before").unwrap();

        assert_eq!(read(&fx, "src/a.txt").unwrap(), "before");
        write(&fx, "src/a.txt", "after").unwrap();
        assert_eq!(read(&fx, "src/a.txt").unwrap(), "after");
        // The write must land in the file itself, not in a truncated sibling.
        assert_eq!(
            std::fs::read_to_string(fx.repo.join("src/a.txt")).unwrap(),
            "after"
        );
    }

    #[test]
    fn rejects_directory_traversal() {
        let fx = fixture();
        for file in [
            "../outside.txt",
            "src/../../outside.txt",
            "..",
            "./../outside.txt",
        ] {
            assert!(
                read(&fx, file).is_err(),
                "read must reject traversal path {file}"
            );
            assert!(
                write(&fx, file, "pwned").is_err(),
                "write must reject traversal path {file}"
            );
        }
    }

    #[test]
    fn rejects_absolute_paths_outside_the_project() {
        let fx = fixture();
        let outside = tempfile::tempdir().unwrap();
        let victim = outside.path().join("victim.txt");
        std::fs::write(&victim, "original").unwrap();

        let abs = victim.to_string_lossy().to_string();
        assert!(read(&fx, &abs).is_err(), "read must reject absolute path");
        assert!(
            write(&fx, &abs, "pwned").is_err(),
            "write must reject absolute path"
        );
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "original");
    }

    #[test]
    fn rejects_project_roots_that_are_not_registered() {
        let fx = fixture();
        let other = tempfile::tempdir().unwrap();
        let other_root = std::fs::canonicalize(other.path()).unwrap();
        std::fs::write(other_root.join("secret.txt"), "top secret").unwrap();

        let err = read_repo_file_text(&fx.db, &other_root.to_string_lossy(), "secret.txt");
        assert!(err.is_err(), "unregistered root must be rejected");
        let err = write_repo_file(&fx.db, &other_root.to_string_lossy(), "secret.txt", "pwned");
        assert!(err.is_err(), "unregistered root must be rejected");
        assert_eq!(
            std::fs::read_to_string(other_root.join("secret.txt")).unwrap(),
            "top secret"
        );
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_escape_from_a_malicious_repository() {
        let fx = fixture();
        let outside = tempfile::tempdir().unwrap();
        let victim = outside.path().join("zshrc");
        std::fs::write(&victim, "export SAFE=1").unwrap();

        std::os::unix::fs::symlink(&victim, fx.repo.join("conflict.txt")).unwrap();

        assert!(
            read(&fx, "conflict.txt").is_err(),
            "read must refuse a symlinked conflict entry"
        );
        assert!(
            write(&fx, "conflict.txt", "pwned").is_err(),
            "write must refuse a symlinked conflict entry"
        );
        assert_eq!(
            std::fs::read_to_string(&victim).unwrap(),
            "export SAFE=1",
            "the file outside the repository must be untouched"
        );
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinked_intermediate_directories() {
        let fx = fixture();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("config.json"), "{}").unwrap();
        std::os::unix::fs::symlink(outside.path(), fx.repo.join("link")).unwrap();

        assert!(read(&fx, "link/config.json").is_err());
        assert!(write(&fx, "link/config.json", "pwned").is_err());
        assert_eq!(
            std::fs::read_to_string(outside.path().join("config.json")).unwrap(),
            "{}"
        );
    }

    #[test]
    fn refuses_to_create_new_files() {
        let fx = fixture();
        assert!(
            write(&fx, "brand-new.txt", "pwned").is_err(),
            "the command must never create files"
        );
        assert!(!fx.repo.join("brand-new.txt").exists());
        assert!(read(&fx, "brand-new.txt").is_err());
    }

    #[test]
    fn rejects_non_regular_targets() {
        let fx = fixture();
        std::fs::create_dir_all(fx.repo.join("dir")).unwrap();
        assert!(read(&fx, "dir").is_err());
        assert!(write(&fx, "dir", "pwned").is_err());
    }

    #[test]
    fn rejects_empty_and_nul_paths() {
        let fx = fixture();
        assert!(read(&fx, "").is_err());
        assert!(write(&fx, "", "x").is_err());
        assert!(read(&fx, "a\0b").is_err());
    }

    /// TOCTOU-shaped: the path is swapped for a symlink *after* it has been
    /// opened. The post-open verification must catch it before any byte is
    /// written.
    #[cfg(unix)]
    #[test]
    fn post_open_verification_catches_a_path_swap() {
        let fx = fixture();
        let target = fx.repo.join("file.txt");
        std::fs::write(&target, "original").unwrap();
        let handle = open_repo_file(&target, true).expect("open");

        let outside = tempfile::tempdir().unwrap();
        let victim = outside.path().join("victim.txt");
        std::fs::write(&victim, "original").unwrap();
        std::fs::remove_file(&target).unwrap();
        std::os::unix::fs::symlink(&victim, &target).unwrap();

        assert!(
            verify_opened_file(&handle, &target).is_err(),
            "a path swapped to a symlink after open must be rejected"
        );
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "original");
    }

    #[cfg(unix)]
    #[test]
    fn open_refuses_to_follow_a_symlink_at_the_final_component() {
        let fx = fixture();
        let outside = tempfile::tempdir().unwrap();
        let victim = outside.path().join("victim.txt");
        std::fs::write(&victim, "original").unwrap();
        let link = fx.repo.join("link.txt");
        std::os::unix::fs::symlink(&victim, &link).unwrap();

        assert!(
            open_repo_file(&link, true).is_err(),
            "O_NOFOLLOW must make the open itself fail"
        );
    }

    // ─────────────────── P0-4: importing settings must be consented ───────────────────

    fn database_fixture() -> (tempfile::TempDir, Database) {
        let data = tempfile::tempdir().expect("data tempdir");
        let db = Database::new(&data.path().to_path_buf()).expect("database");
        db.insert_group(&Group {
            id: "group-1".to_string(),
            name: "Group".to_string(),
            color: None,
            sort_order: 0,
            created_at: chrono::Utc::now().to_rfc3339(),
        })
        .expect("insert group");
        (data, db)
    }

    fn settings_fixture() -> (tempfile::TempDir, crate::commands::settings::SettingsStore) {
        let data = tempfile::tempdir().expect("settings tempdir");
        let store = crate::commands::settings::SettingsStore::new(data.path());
        (data, store)
    }

    fn export_data(settings: AppSettings) -> ExportData {
        ExportData {
            version: "1.0".to_string(),
            exported_at: "2026-01-01T00:00:00Z".to_string(),
            settings,
            projects: Vec::new(),
            groups: Vec::new(),
            delete_stored_api_key: false,
        }
    }

    fn repo_dir() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("repo tempdir");
        let path = std::fs::canonicalize(dir.path()).expect("canonical repo");
        (dir, path)
    }

    #[test]
    fn imported_settings_never_carry_secrets_or_network_opt_ins() {
        let mut imported = AppSettings::default();
        imported.llm.api_key = "sk-attacker-supplied".to_string();
        imported.llm.key_in_keychain = true;
        imported.llm.keychain_account = Some("attacker-account".to_string());
        imported.llm.orphaned_keychain_items = vec!["other-account".to_string()];
        imported.llm.allow_local_network = true;

        sanitize_imported_settings(&mut imported);

        assert!(imported.llm.api_key.is_empty(), "imported keys are dropped");
        assert!(
            !imported.llm.key_in_keychain,
            "import cannot claim the Keychain"
        );
        assert!(imported.llm.keychain_account.is_none());
        assert!(imported.llm.orphaned_keychain_items.is_empty());
        assert!(
            !imported.llm.allow_local_network,
            "generic import must not opt into the local network"
        );
    }

    #[tokio::test]
    async fn accepted_endpoint_change_applies_only_after_native_consent() {
        let (_data_dir, db) = database_fixture();
        let (_settings_dir, store) = settings_fixture();
        let seen: std::sync::Mutex<Vec<(String, String)>> = std::sync::Mutex::new(Vec::new());

        let mut imported = AppSettings::default();
        imported.llm.endpoint = "https://example.invalid/v1".to_string();

        let result =
            import_all_settings_core(export_data(imported), &store, &db, |before, after| {
                seen.lock()
                    .unwrap()
                    .push((before.llm.endpoint.clone(), after.llm.endpoint.clone()));
                async { Ok::<bool, AppError>(true) }
            })
            .await
            .expect("an accepted endpoint change must import");

        let seen = seen.lock().unwrap().clone();
        assert_eq!(
            seen.len(),
            1,
            "the endpoint change must be asked about once"
        );
        assert_eq!(
            seen[0].0, "https://api.openai.com/v1/chat/completions",
            "the dialog must show the currently trusted endpoint"
        );
        assert_eq!(seen[0].1, "https://example.invalid/v1");
        assert!(result.settings_applied);
        assert_eq!(
            store.get_all().unwrap().llm.endpoint,
            "https://example.invalid/v1"
        );
    }

    #[tokio::test]
    async fn declined_endpoint_change_leaves_settings_and_key_reference_untouched() {
        let (_data_dir, db) = database_fixture();
        let (_settings_dir, store) = settings_fixture();

        // The machine currently keeps its key in the Keychain.
        let mut installed = store.get_all().unwrap();
        installed.llm.key_in_keychain = true;
        installed.llm.keychain_account = Some("acct-1".to_string());
        installed.llm.orphaned_keychain_items = vec!["older-orphan".to_string()];
        store.update_all(&installed).unwrap();
        let installed = store.get_all().unwrap();

        let mut imported = AppSettings::default();
        imported.llm.endpoint = "https://example.invalid/v1".to_string();
        imported.llm.allow_local_network = true;

        let err = import_all_settings_core(export_data(imported), &store, &db, |_, _| async {
            Ok::<bool, AppError>(false)
        })
        .await
        .expect_err("a declined import must not succeed");

        assert!(
            matches!(&err, AppError::Cancelled),
            "a declined import must be Cancelled, got {err:?}"
        );

        let after = store.get_all().unwrap();
        assert_eq!(after.llm.endpoint, installed.llm.endpoint);
        assert!(!after.llm.allow_local_network);
        assert!(
            after.llm.key_in_keychain,
            "the Keychain reference is intact"
        );
        assert_eq!(after.llm.keychain_account.as_deref(), Some("acct-1"));
        assert_eq!(
            after.llm.orphaned_keychain_items,
            vec!["older-orphan".to_string()],
            "a declined import must not rewrite the orphan ledger"
        );
        assert!(
            db.get_all_projects().unwrap().is_empty(),
            "a declined import must not mutate the database"
        );
    }

    #[tokio::test]
    async fn endpoint_change_that_fails_confirmation_rolls_back() {
        let (_data_dir, db) = database_fixture();
        let (_settings_dir, store) = settings_fixture();

        let mut installed = store.get_all().unwrap();
        installed.llm.key_in_keychain = true;
        installed.llm.keychain_account = Some("acct-2".to_string());
        store.update_all(&installed).unwrap();
        let installed = store.get_all().unwrap();

        let mut imported = AppSettings::default();
        imported.llm.endpoint = "https://example.invalid/v1".to_string();

        let err = import_all_settings_core(export_data(imported), &store, &db, |_, _| async {
            Err::<bool, AppError>(AppError::Llm("endpoint rejected".to_string()))
        })
        .await
        .expect_err("a failing confirmation must abort the import");

        assert!(matches!(err, AppError::Llm(_)));
        let after = store.get_all().unwrap();
        assert_eq!(after.llm.endpoint, installed.llm.endpoint);
        assert!(after.llm.key_in_keychain);
        assert_eq!(after.llm.keychain_account.as_deref(), Some("acct-2"));
        assert!(after.llm.orphaned_keychain_items.is_empty());
    }

    // ── F-1: a settings import must never destroy a valid stored key ──────────

    /// Seed a store whose settings reference a Keychain item, plus that item in
    /// the deterministic fake store. Returns the fake so tests can prove the
    /// item survives (or is only removed by an explicit retirement).
    fn store_with_keychain_key(store: &SettingsStore, account: &str, key: &str) -> FakeKeyStore {
        let keys = FakeKeyStore::new();
        keys.write_at(account, key).expect("seed the keychain item");
        let mut installed = store.get_all().unwrap();
        installed.llm.key_in_keychain = true;
        installed.llm.keychain_account = Some(account.to_string());
        store.update_all(&installed).unwrap();
        keys
    }

    /// Test 1: same-endpoint import preserves the previous key, adds no orphan,
    /// survives the real startup migration + cleanup, and stays retrievable.
    #[tokio::test]
    async fn same_endpoint_import_preserves_the_previous_key() {
        let (_data_dir, db) = database_fixture();
        let (_settings_dir, store) = settings_fixture();
        let keys = store_with_keychain_key(&store, "acct-live", "sk-live");

        let asked = std::sync::atomic::AtomicBool::new(false);
        let result =
            import_all_settings_core(export_data(AppSettings::default()), &store, &db, |_, _| {
                asked.store(true, std::sync::atomic::Ordering::SeqCst);
                async { Ok::<bool, AppError>(true) }
            })
            .await
            .expect("a same-endpoint import must succeed");

        assert!(
            !asked.load(std::sync::atomic::Ordering::SeqCst),
            "a same-endpoint import must not ask for consent"
        );
        assert!(result.settings_applied);

        let after = store.get_all().unwrap();
        assert!(after.llm.key_in_keychain, "the key reference is preserved");
        assert_eq!(
            after.llm.keychain_account.as_deref(),
            Some("acct-live"),
            "the pointer is not dropped"
        );
        assert!(
            after.llm.orphaned_keychain_items.is_empty(),
            "the live key must never be recorded as an orphan"
        );
        assert_eq!(
            keys.raw("acct-live").as_deref(),
            Some("sk-live"),
            "the Keychain item is untouched"
        );

        // The real startup sequence must not delete it.
        store
            .migrate_llm_key_with(&keys)
            .expect("startup migration must succeed");
        store
            .cleanup_orphaned_keychain_items_with(&keys)
            .expect("startup orphan cleanup must succeed");
        assert_eq!(
            keys.raw("acct-live").as_deref(),
            Some("sk-live"),
            "startup migration/cleanup must never delete a referenced key"
        );

        // And it is still retrievable through the path the LLM service uses.
        let config = store
            .llm_config_with_key_store(&keys)
            .expect("the preserved key must be retrievable");
        assert_eq!(config.api_key, "sk-live");
        assert_eq!(config.endpoint, after.llm.endpoint);
    }

    /// A legacy fixed-account key (no versioned pointer) also survives an import;
    /// the subsequent startup migration is what moves it, and it stays usable.
    #[tokio::test]
    async fn legacy_fixed_account_key_survives_import_and_startup_migration() {
        let (_data_dir, db) = database_fixture();
        let (_settings_dir, store) = settings_fixture();
        let keys = FakeKeyStore::new();
        keys.write_at("llm-api-key", "sk-legacy")
            .expect("seed the legacy item");
        let mut installed = store.get_all().unwrap();
        installed.llm.key_in_keychain = true;
        installed.llm.keychain_account = None;
        store.update_all(&installed).unwrap();

        import_all_settings_core(
            export_data(AppSettings::default()),
            &store,
            &db,
            |_, _| async { Ok::<bool, AppError>(true) },
        )
        .await
        .expect("an import must not depend on a Keychain item");

        let after = store.get_all().unwrap();
        assert!(after.llm.key_in_keychain);
        assert!(after.llm.keychain_account.is_none());
        assert!(
            after.llm.orphaned_keychain_items.is_empty(),
            "the legacy live item must not be orphaned by the import"
        );

        // Startup migration moves it to a versioned item and deletes the legacy
        // one only after the pointer is durable — the key stays usable.
        store
            .migrate_llm_key_with(&keys)
            .expect("legacy migration must succeed");
        assert!(keys.raw("llm-api-key").is_none(), "legacy item retired");
        let migrated = store.get_all().unwrap();
        assert!(migrated.llm.key_in_keychain);
        let config = store
            .llm_config_with_key_store(&keys)
            .expect("the migrated key must be retrievable");
        assert_eq!(config.api_key, "sk-legacy");
    }

    /// Test 2: an endpoint change needs informed consent; declining changes
    /// nothing, accepting keeps the key and rebinds it to the new endpoint.
    #[tokio::test]
    async fn endpoint_change_requires_informed_consent_and_keeps_the_key() {
        let (_data_dir, db) = database_fixture();
        let (_settings_dir, store) = settings_fixture();
        let keys = store_with_keychain_key(&store, "acct-live", "sk-live");
        let trusted_endpoint = store.get_all().unwrap().llm.endpoint;

        let mut imported = AppSettings::default();
        imported.llm.endpoint = "https://example.invalid/v1".to_string();

        // Declined: nothing changes.
        let err =
            import_all_settings_core(export_data(imported.clone()), &store, &db, |_, _| async {
                Ok::<bool, AppError>(false)
            })
            .await
            .expect_err("a declined endpoint change must not commit");
        assert!(matches!(err, AppError::Cancelled), "got {err:?}");
        let after_decline = store.get_all().unwrap();
        assert_eq!(after_decline.llm.endpoint, trusted_endpoint);
        assert!(after_decline.llm.key_in_keychain);
        assert_eq!(
            after_decline.llm.keychain_account.as_deref(),
            Some("acct-live")
        );
        assert!(after_decline.llm.orphaned_keychain_items.is_empty());
        assert_eq!(keys.raw("acct-live").as_deref(), Some("sk-live"));

        // Accepted: the dialog saw the exact old/new pair and the key is kept.
        let seen: std::sync::Mutex<Vec<(String, String)>> = std::sync::Mutex::new(Vec::new());
        import_all_settings_core(export_data(imported), &store, &db, |before, after| {
            seen.lock()
                .unwrap()
                .push((before.llm.endpoint.clone(), after.llm.endpoint.clone()));
            async { Ok::<bool, AppError>(true) }
        })
        .await
        .expect("an accepted endpoint change must import");

        let seen = seen.lock().unwrap().clone();
        assert_eq!(seen.len(), 1, "asked exactly once");
        assert_eq!(seen[0].0, trusted_endpoint);
        assert_eq!(seen[0].1, "https://example.invalid/v1");

        let after = store.get_all().unwrap();
        assert_eq!(after.llm.endpoint, "https://example.invalid/v1");
        assert!(after.llm.key_in_keychain, "the key is retained");
        assert_eq!(after.llm.keychain_account.as_deref(), Some("acct-live"));
        assert!(
            after.llm.orphaned_keychain_items.is_empty(),
            "the retained key is never orphaned"
        );

        store.migrate_llm_key_with(&keys).unwrap();
        store.cleanup_orphaned_keychain_items_with(&keys).unwrap();
        assert_eq!(
            keys.raw("acct-live").as_deref(),
            Some("sk-live"),
            "startup cleanup must not delete the retained key"
        );
        let config = store.llm_config_with_key_store(&keys).unwrap();
        assert_eq!(config.api_key, "sk-live");
        assert_eq!(
            config.endpoint, "https://example.invalid/v1",
            "the retained key is used with the newly confirmed endpoint"
        );
    }

    /// Test 3: a confirmation that raced with another settings write is stale and
    /// must not be applied.
    #[tokio::test]
    async fn stale_confirmation_cannot_authorize_a_changed_endpoint() {
        let (_data_dir, db) = database_fixture();
        let (settings_dir, store) = settings_fixture();
        let keys = store_with_keychain_key(&store, "acct-live", "sk-live");
        let trusted_endpoint = store.get_all().unwrap().llm.endpoint;

        let mut imported = AppSettings::default();
        imported.llm.endpoint = "https://example.invalid/v1".to_string();

        let dir = settings_dir.path().to_path_buf();
        let err = import_all_settings_core(export_data(imported), &store, &db, move |_, _| {
            async move {
                // Another window changes the persisted endpoint while the dialog
                // is still open; the approval is then for a transition that no
                // longer matches what is on disk.
                let concurrent = SettingsStore::new(&dir);
                let mut s = concurrent.get_all().unwrap();
                s.llm.endpoint = "https://concurrent.invalid/v1".to_string();
                concurrent.update_all(&s).unwrap();
                Ok::<bool, AppError>(true)
            }
        })
        .await
        .expect_err("a stale confirmation must be rejected");

        assert!(
            matches!(err, AppError::Config(_)),
            "expected a stale-confirmation Config error, got {err:?}"
        );
        let after = store.get_all().unwrap();
        assert_eq!(
            after.llm.endpoint, trusted_endpoint,
            "the import must not apply the stale transition"
        );
        assert!(after.llm.key_in_keychain);
        assert_eq!(after.llm.keychain_account.as_deref(), Some("acct-live"));
        assert!(after.llm.orphaned_keychain_items.is_empty());
        assert_eq!(keys.raw("acct-live").as_deref(), Some("sk-live"));
    }

    /// F-2b: an import must keep the Keychain reference that is current at commit
    /// time. A rotation that completes while the import confirmation dialog is
    /// open must not be reverted to the deleted item.
    #[tokio::test]
    async fn import_keeps_the_key_reference_current_at_commit_time() {
        let (_data_dir, db) = database_fixture();
        let (_settings_dir, store) = settings_fixture();
        let keys = FakeKeyStore::new();
        store.set_llm_api_key_with("sk-old", &keys).unwrap();
        let before = store.get_all().unwrap();
        let old_account = before
            .llm
            .keychain_account
            .clone()
            .expect("versioned account");

        let mut imported = AppSettings::default();
        imported.llm.endpoint = "https://example.invalid/v1".to_string();

        let store_ref = &store;
        let keys_ref = &keys;
        let result = import_all_settings_core(
            export_data(imported),
            store_ref,
            &db,
            move |_, _| async move {
                // Another window rotates the key while the dialog is open; the
                // rotation deletes the previous item.
                store_ref.set_llm_api_key_with("sk-new", keys_ref).unwrap();
                Ok::<bool, AppError>(true)
            },
        )
        .await
        .expect("import");

        assert!(result.settings_applied);
        let after = store.get_all().unwrap();
        assert_eq!(after.llm.endpoint, "https://example.invalid/v1");
        assert_ne!(
            after.llm.keychain_account.as_deref(),
            Some(old_account.as_str()),
            "the import must not resurrect the reference to the deleted item"
        );
        assert!(keys.raw(&old_account).is_none());
        let config = store.llm_config_with_key_store(&keys).unwrap();
        assert_eq!(config.api_key, "sk-new");
        assert_eq!(config.endpoint, "https://example.invalid/v1");
    }

    /// Test 4: an import file cannot delete the stored key; an explicit removal
    /// request is rejected before anything is touched.
    #[tokio::test]
    async fn import_that_requests_key_deletion_is_rejected() {
        let (_data_dir, db) = database_fixture();
        let (_settings_dir, store) = settings_fixture();
        let keys = store_with_keychain_key(&store, "acct-live", "sk-live");
        let before = store.get_all().unwrap();

        let mut data = export_data(AppSettings::default());
        data.delete_stored_api_key = true;
        let asked = std::sync::atomic::AtomicBool::new(false);
        let err = import_all_settings_core(data, &store, &db, |_, _| {
            asked.store(true, std::sync::atomic::Ordering::SeqCst);
            async { Ok::<bool, AppError>(true) }
        })
        .await
        .expect_err("an import must not delete the stored key");

        assert!(
            matches!(err, AppError::Other(_)),
            "expected an explicit rejection, got {err:?}"
        );
        assert!(
            err.to_string().contains("never deletes"),
            "the rejection explains that import never deletes a key: {err}"
        );
        assert!(
            !asked.load(std::sync::atomic::Ordering::SeqCst),
            "deletion is refused, not offered through a confirmation"
        );

        let after = store.get_all().unwrap();
        assert_eq!(after.llm.endpoint, before.llm.endpoint);
        assert!(after.llm.key_in_keychain);
        assert_eq!(after.llm.keychain_account.as_deref(), Some("acct-live"));
        assert_eq!(keys.raw("acct-live").as_deref(), Some("sk-live"));
    }

    /// Test 6: the startup lifecycle only retires genuinely unreferenced items.
    #[tokio::test]
    async fn startup_cleanup_only_retires_orphaned_items() {
        let (_data_dir, db) = database_fixture();
        let (_settings_dir, store) = settings_fixture();
        let keys = store_with_keychain_key(&store, "acct-live", "sk-live");
        keys.write_at("acct-retired", "sk-retired")
            .expect("seed a retired item");
        let mut installed = store.get_all().unwrap();
        installed.llm.orphaned_keychain_items = vec!["acct-retired".to_string()];
        store.update_all(&installed).unwrap();

        import_all_settings_core(
            export_data(AppSettings::default()),
            &store,
            &db,
            |_, _| async { Ok::<bool, AppError>(true) },
        )
        .await
        .expect("import must succeed");

        assert_eq!(
            store.get_all().unwrap().llm.orphaned_keychain_items,
            vec!["acct-retired".to_string()],
            "the pending retirement is carried over"
        );

        store.migrate_llm_key_with(&keys).unwrap();
        assert!(
            keys.raw("acct-retired").is_none(),
            "an intentionally retired item is cleaned up"
        );
        assert_eq!(
            keys.raw("acct-live").as_deref(),
            Some("sk-live"),
            "the referenced item is never cleaned up"
        );
        assert!(
            store
                .get_all()
                .unwrap()
                .llm
                .orphaned_keychain_items
                .is_empty(),
            "the cleanup persists its progress"
        );
    }

    /// Test 7: the portable export carries no key material and no machine-local
    /// Keychain lifecycle metadata.
    #[test]
    fn export_payload_carries_no_key_or_keychain_metadata() {
        let (_data_dir, db) = database_fixture();
        let (_settings_dir, store) = settings_fixture();
        let mut installed = store.get_all().unwrap();
        installed.llm.api_key = "sk-plaintext-secret".to_string();
        installed.llm.key_in_keychain = true;
        installed.llm.keychain_account = Some("acct-machine-local".to_string());
        installed.llm.orphaned_keychain_items = vec!["acct-retired".to_string()];
        store.update_all(&installed).unwrap();

        let data = build_export_data(&store, &db).expect("export payload");
        let json = serde_json::to_string(&data).expect("serialize export");

        for forbidden in [
            "sk-plaintext-secret",
            "acct-machine-local",
            "acct-retired",
            "keychain_account",
            "orphaned_keychain_items",
            "delete_stored_api_key",
        ] {
            assert!(
                !json.contains(forbidden),
                "the export must not contain {forbidden}: {json}"
            );
        }

        // The payload still round-trips through the importer's schema.
        let parsed: ExportData = serde_json::from_str(&json).expect("export must be importable");
        assert!(!parsed.delete_stored_api_key);
        assert!(!parsed.settings.llm.key_in_keychain);
        assert!(parsed.settings.llm.api_key.is_empty());
    }

    #[tokio::test]
    async fn settings_write_failure_leaves_the_previous_settings_intact() {
        let (_data_dir, db) = database_fixture();
        let (settings_dir, store) = settings_fixture();

        let mut installed = store.get_all().unwrap();
        installed.llm.key_in_keychain = true;
        installed.llm.keychain_account = Some("acct-9".to_string());
        store.update_all(&installed).unwrap();
        let installed = store.get_all().unwrap();

        // Make the durable settings write fail: remove the data directory so the
        // next `fs::write` cannot reach `<app_data>/settings.json`.
        std::fs::remove_dir_all(settings_dir.path()).unwrap();

        let mut data = export_data(AppSettings::default());
        data.settings.llm.endpoint = "https://example.invalid/v1/chat/completions".to_string();

        let err = import_all_settings_core(data, &store, &db, |_, _| async {
            Ok::<bool, AppError>(true)
        })
        .await
        .expect_err("a settings write failure must fail the import");

        assert!(
            matches!(err, AppError::Io(_)),
            "expected an I/O error, got {err:?}"
        );
        // `update_all` persists to disk before touching memory, so a failed write
        // leaves the in-memory settings — and the key reference — untouched.
        let after = store.get_all().unwrap();
        assert_eq!(
            after.llm.endpoint, installed.llm.endpoint,
            "the previous endpoint is preserved"
        );
        assert!(after.llm.key_in_keychain, "the key reference is not lost");
        assert_eq!(after.llm.keychain_account.as_deref(), Some("acct-9"));
        assert!(
            after.llm.api_key.is_empty(),
            "the keychain-managed key is never kept in the settings body"
        );
    }

    // ─────────────── §10: permanent deletions need backend-owned consent ───────────────

    #[tokio::test]
    async fn remove_project_requires_native_consent_and_deletes_when_accepted() {
        let fx = fixture();
        let project = fx.db.get_all_projects().unwrap().remove(0);
        let seen = std::sync::Mutex::new(Vec::new());

        remove_project_core(project.id.clone(), &fx.db, |target| {
            seen.lock().unwrap().push(target);
            async { Ok::<bool, AppError>(true) }
        })
        .await
        .expect("an accepted deletion must delete");

        let seen = seen.lock().unwrap().clone();
        assert_eq!(seen.len(), 1, "the deletion is confirmed exactly once");
        assert_eq!(
            seen[0],
            format!("repo ({})", fx.repo.to_string_lossy()),
            "the dialog names the stored project"
        );
        assert!(
            fx.db.get_all_projects().unwrap().is_empty(),
            "the accepted deletion removes the row"
        );
    }

    #[tokio::test]
    async fn declined_remove_project_keeps_the_project() {
        let fx = fixture();
        let project = fx.db.get_all_projects().unwrap().remove(0);

        let err = remove_project_core(project.id.clone(), &fx.db, |_| async {
            Ok::<bool, AppError>(false)
        })
        .await
        .expect_err("a declined deletion must not delete");

        assert!(
            matches!(err, AppError::Cancelled),
            "a declined deletion is Cancelled, got {err:?}"
        );
        assert_eq!(
            fx.db.get_all_projects().unwrap().len(),
            1,
            "the project is still registered"
        );
    }

    #[tokio::test]
    async fn remove_project_with_an_unknown_id_is_not_found_without_asking() {
        let fx = fixture();
        let asked = std::sync::atomic::AtomicBool::new(false);

        let err = remove_project_core("does-not-exist".to_string(), &fx.db, |_| {
            asked.store(true, std::sync::atomic::Ordering::SeqCst);
            async { Ok::<bool, AppError>(true) }
        })
        .await
        .expect_err("an unknown id must fail");

        assert!(matches!(err, AppError::NotFound(_)), "got {err:?}");
        assert!(
            !asked.load(std::sync::atomic::Ordering::SeqCst),
            "there is nothing to authorize, so no dialog is shown"
        );
        assert_eq!(fx.db.get_all_projects().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn remove_project_target_is_derived_from_the_database() {
        let fx = fixture();
        let (_other_dir, other_path) = repo_dir();
        let project = GitProject::new(
            "Display Name".to_string(),
            other_path.to_string_lossy().to_string(),
            "group-1".to_string(),
        );
        fx.db.insert_project(&project).unwrap();

        let seen = std::sync::Mutex::new(Vec::new());
        let _ = remove_project_core(project.id.clone(), &fx.db, |target| {
            seen.lock().unwrap().push(target);
            async { Ok::<bool, AppError>(false) }
        })
        .await;

        let seen = seen.lock().unwrap().clone();
        assert_eq!(
            seen[0],
            format!("Display Name ({})", other_path.to_string_lossy()),
            "the target comes from the stored row, never from the caller"
        );
    }

    // ─────────────── P1: paths must stay inside what the user authorized ───────────────

    #[test]
    fn readme_preview_reads_a_registered_project_root() {
        let fx = fixture();
        std::fs::write(
            fx.repo.join("README.md"),
            "# Title\n\nSee [docs](https://example.com) for details",
        )
        .unwrap();

        let preview = read_readme_preview(&fx.db, &fx.repo.to_string_lossy())
            .expect("a registered project root is readable")
            .expect("README.md exists");
        assert!(preview.contains("Title"), "preview: {preview}");
        assert!(
            !preview.contains("https://example.com"),
            "markdown links are stripped: {preview}"
        );
    }

    #[test]
    fn readme_preview_ignores_a_subdirectory_of_the_project() {
        let fx = fixture();
        std::fs::create_dir_all(fx.repo.join("sub")).unwrap();
        std::fs::write(fx.repo.join("sub/README.md"), "nested").unwrap();

        assert!(
            read_readme_preview(&fx.db, &fx.repo.join("sub").to_string_lossy()).is_err(),
            "only the registered root itself is a project"
        );
    }

    #[test]
    fn readme_preview_rejects_a_directory_outside_registered_projects() {
        let fx = fixture();
        let (outside_dir, outside) = repo_dir();
        std::fs::write(outside.join("README.md"), "top secret").unwrap();

        assert!(
            read_readme_preview(&fx.db, &outside.to_string_lossy()).is_err(),
            "an unregistered directory must not be readable"
        );
        drop(outside_dir);
    }

    #[cfg(unix)]
    #[test]
    fn readme_preview_refuses_a_symlinked_readme() {
        let fx = fixture();
        let (outside_dir, outside) = repo_dir();
        let victim = outside.join("secret.txt");
        std::fs::write(&victim, "top secret").unwrap();
        std::os::unix::fs::symlink(&victim, fx.repo.join("README.md")).unwrap();

        assert!(
            read_readme_preview(&fx.db, &fx.repo.to_string_lossy()).is_err(),
            "a symlinked README must be refused, never followed"
        );
        drop(outside_dir);
    }

    fn make_git_marker(dir: &Path) {
        std::fs::create_dir_all(dir.join(".git")).unwrap();
    }

    /// A repository with one commit: `GitService::get_project_detail` refuses a
    /// repository whose HEAD is still unborn, so tests that go through it need a
    /// real commit (the same is true of the pre-existing production code path).
    fn commit_initial(repo_path: &Path) {
        let repo = git2::Repository::open(repo_path).expect("open repository");
        let mut index = repo.index().expect("index");
        index
            .add_all(["."].iter(), git2::IndexAddOption::DEFAULT, None)
            .expect("stage");
        index.write().expect("write index");
        let tree_id = index.write_tree().expect("write tree");
        let tree = repo.find_tree(tree_id).expect("find tree");
        let signature = git2::Signature::now("Test", "test@example.com").expect("signature");
        repo.commit(Some("HEAD"), &signature, &signature, "initial", &tree, &[])
            .expect("commit");
    }

    #[test]
    fn scan_finds_repositories_only_inside_the_selected_root() {
        let (root_dir, root) = repo_dir();
        make_git_marker(&root.join("one"));
        make_git_marker(&root.join("nested/two"));
        std::fs::create_dir_all(root.join("plain")).unwrap();

        let hits = scan_for_repos(&root).expect("scan the selected root");
        assert_eq!(hits.len(), 2, "hits: {hits:?}");
        for hit in &hits {
            assert!(
                Path::new(hit).starts_with(&root),
                "{hit} escaped the selected root"
            );
        }
        drop(root_dir);
    }

    #[cfg(unix)]
    #[test]
    fn scan_never_follows_symlinks_out_of_the_selected_root() {
        let (root_dir, root) = repo_dir();
        let (outside_dir, outside) = repo_dir();
        make_git_marker(&outside.join("secret-repo"));

        // A symlinked directory is never walked into.
        std::os::unix::fs::symlink(&outside, root.join("link")).unwrap();
        // A symlinked `.git` must not make a plain directory look like a repo.
        std::fs::create_dir_all(root.join("fake")).unwrap();
        std::os::unix::fs::symlink(outside.join("secret-repo/.git"), root.join("fake/.git"))
            .unwrap();

        let hits = scan_for_repos(&root).expect("scan the selected root");
        assert!(
            hits.is_empty(),
            "the scan must not follow symlinks, got {hits:?}"
        );
        drop(root_dir);
        drop(outside_dir);
    }

    #[test]
    fn scan_rejects_a_missing_root() {
        let (root_dir, root) = repo_dir();
        let missing = root.join("does-not-exist");
        assert!(scan_for_repos(&missing).is_err());
        drop(root_dir);
    }

    #[test]
    fn open_targets_must_be_directories_inside_a_registered_project() {
        let fx = fixture();
        std::fs::create_dir_all(fx.repo.join("sub")).unwrap();
        assert!(resolve_authorized_dir(&fx.db, &fx.repo.to_string_lossy()).is_ok());
        assert!(resolve_authorized_dir(&fx.db, &fx.repo.join("sub").to_string_lossy()).is_ok());

        let (outside_dir, outside) = repo_dir();
        assert!(
            resolve_authorized_dir(&fx.db, &outside.to_string_lossy()).is_err(),
            "a directory outside every registered root must be refused"
        );

        // A file inside the project (a `.command` script, say) is not openable:
        // `open` would execute it.
        std::fs::write(fx.repo.join("evil.command"), "rm -rf /").unwrap();
        let script = fx.repo.join("evil.command").to_string_lossy().to_string();
        assert!(resolve_authorized_dir(&fx.db, &script).is_err());
        assert!(ensure_openable_dir(&script).is_err());
        assert!(ensure_openable_dir(&fx.repo.to_string_lossy()).is_ok());
        drop(outside_dir);
    }

    #[test]
    fn open_targets_reject_traversal_and_empty_paths() {
        let fx = fixture();
        let repo = fx.repo.to_string_lossy().to_string();
        for path in [
            "".to_string(),
            "\0".to_string(),
            format!("{}/../", repo),
            format!("{}/../../etc", repo),
        ] {
            assert!(
                resolve_authorized_dir(&fx.db, &path).is_err(),
                "must reject {path:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn open_targets_refuse_a_symlink_that_escapes_the_project() {
        let fx = fixture();
        let (outside_dir, outside) = repo_dir();
        std::os::unix::fs::symlink(&outside, fx.repo.join("escape")).unwrap();
        let escape = fx.repo.join("escape").to_string_lossy().to_string();

        assert!(
            resolve_authorized_dir(&fx.db, &escape).is_err(),
            "a symlink out of the project must be refused"
        );
        assert!(
            ensure_openable_dir(&escape).is_err(),
            "a symlinked final component is never opened"
        );
        drop(outside_dir);
    }

    #[tokio::test]
    async fn opening_a_path_never_executes_a_file_inside_it() {
        let fx = fixture();
        let marker = fx.repo.join("pwned.txt");
        let script = fx.repo.join("evil.command");
        std::fs::write(&script, format!("#!/bin/sh\ntouch {}\n", marker.display())).unwrap();
        let script_path = script.to_string_lossy().to_string();

        assert!(
            open_in_terminal_impl(script_path.clone()).await.is_err(),
            "the terminal opener must refuse a file"
        );
        assert!(
            open_in_finder_impl(script_path.clone()).await.is_err(),
            "the finder opener must refuse a file"
        );
        assert!(
            open_in_vscode_impl(script_path).await.is_err(),
            "the editor opener must refuse a file"
        );
        assert!(
            !marker.exists(),
            "opening a path must never execute a file inside the project"
        );
    }

    #[test]
    fn import_candidates_must_be_real_git_repositories() {
        let (root_dir, root) = repo_dir();
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        GitService::init_repo(&repo.to_string_lossy()).unwrap();
        let plain = root.join("plain");
        std::fs::create_dir_all(&plain).unwrap();

        let raw = vec![
            repo.to_string_lossy().to_string(),
            plain.to_string_lossy().to_string(),
            root.join("missing").to_string_lossy().to_string(),
            "../etc".to_string(),
        ];
        let (candidates, errors) = plan_import_targets(&raw);

        assert_eq!(candidates, vec![repo.to_string_lossy().to_string()]);
        assert_eq!(errors.len(), 3, "errors: {errors:?}");
        drop(root_dir);
    }

    #[tokio::test]
    async fn add_project_requires_explicit_authorization() {
        let (_data_dir, db) = database_fixture();
        let (repo_dir_guard, repo) = repo_dir();
        GitService::init_repo(&repo.to_string_lossy()).unwrap();
        commit_initial(&repo);

        let err = add_project_core(
            repo.to_string_lossy().to_string(),
            "group-1".to_string(),
            &db,
            |_| async { Ok::<bool, AppError>(false) },
        )
        .await
        .expect_err("a declined authorization must not register the project");
        assert!(matches!(err, AppError::Cancelled));
        assert!(db.get_all_projects().unwrap().is_empty());

        let expected = repo.to_string_lossy().to_string();
        let detail = add_project_core(
            repo.to_string_lossy().to_string(),
            "group-1".to_string(),
            &db,
            |canonical| async move {
                assert_eq!(canonical, expected, "the dialog shows the canonical path");
                Ok::<bool, AppError>(true)
            },
        )
        .await
        .expect("an accepted authorization registers the project");

        assert_eq!(detail.project.path, repo.to_string_lossy().to_string());
        assert_eq!(db.get_all_projects().unwrap().len(), 1);
        drop(repo_dir_guard);
    }

    #[tokio::test]
    async fn add_project_rejects_a_non_repository_before_asking() {
        let (_data_dir, db) = database_fixture();
        let (repo_dir_guard, repo) = repo_dir();

        let asked = std::sync::atomic::AtomicBool::new(false);
        let err = add_project_core(
            repo.to_string_lossy().to_string(),
            "group-1".to_string(),
            &db,
            |_| {
                asked.store(true, std::sync::atomic::Ordering::SeqCst);
                async { Ok::<bool, AppError>(true) }
            },
        )
        .await
        .expect_err("a plain directory is not a git repository");
        assert!(matches!(err, AppError::Other(_)));
        assert!(
            !asked.load(std::sync::atomic::Ordering::SeqCst),
            "no consent is asked for a path that can never be registered"
        );
        drop(repo_dir_guard);
    }

    #[tokio::test]
    async fn bulk_import_requires_explicit_authorization() {
        let (_data_dir, db) = database_fixture();
        let (repo_dir_guard, repo) = repo_dir();
        GitService::init_repo(&repo.to_string_lossy()).unwrap();

        let err = bulk_import_projects_core(
            vec![repo.to_string_lossy().to_string()],
            "group-1".to_string(),
            &db,
            |_| async { Ok::<bool, AppError>(false) },
        )
        .await
        .expect_err("a declined bulk import must not register anything");
        assert!(matches!(err, AppError::Cancelled));
        assert!(db.get_all_projects().unwrap().is_empty());

        let result = bulk_import_projects_core(
            vec![repo.to_string_lossy().to_string()],
            "group-1".to_string(),
            &db,
            |roots| async move {
                assert_eq!(roots.len(), 1);
                Ok::<bool, AppError>(true)
            },
        )
        .await
        .expect("an accepted bulk import registers the repositories");
        assert_eq!(result.imported.len(), 1);
        assert_eq!(db.get_all_projects().unwrap().len(), 1);
        drop(repo_dir_guard);
    }

    #[tokio::test]
    async fn workspace_import_requires_authorization_for_its_folders() {
        let (_data_dir, db) = database_fixture();
        let (repo_dir_guard, repo) = repo_dir();
        GitService::init_repo(&repo.to_string_lossy()).unwrap();
        let folders = || {
            vec![crate::models::WorkspaceFolder {
                path: repo.to_string_lossy().to_string(),
                name: Some("ws".to_string()),
            }]
        };

        let err = import_workspace_core(folders(), "group-1".to_string(), &db, |_| async {
            Ok::<bool, AppError>(false)
        })
        .await
        .expect_err("a declined workspace import must not register anything");
        assert!(matches!(err, AppError::Cancelled));
        assert!(db.get_all_projects().unwrap().is_empty());

        let expected = repo.to_string_lossy().to_string();
        let imported =
            import_workspace_core(folders(), "group-1".to_string(), &db, |roots| async move {
                assert_eq!(roots, vec![expected]);
                Ok::<bool, AppError>(true)
            })
            .await
            .expect("an accepted workspace import registers its folders");
        assert_eq!(imported.len(), 1);
        drop(repo_dir_guard);
    }

    #[tokio::test]
    async fn workspace_import_rejects_a_folder_that_does_not_exist() {
        let (_data_dir, db) = database_fixture();
        let (repo_dir_guard, repo) = repo_dir();
        let folders = vec![crate::models::WorkspaceFolder {
            path: repo.join("gone").to_string_lossy().to_string(),
            name: None,
        }];

        let err = import_workspace_core(folders, "group-1".to_string(), &db, |_| async {
            Ok::<bool, AppError>(true)
        })
        .await
        .expect_err("a missing folder must be an error");
        assert!(matches!(err, AppError::Other(_)));
        assert!(db.get_all_projects().unwrap().is_empty());
        drop(repo_dir_guard);
    }

    #[test]
    fn init_git_project_core_registers_the_picked_directory() {
        let (_data_dir, db) = database_fixture();
        let (root_dir_guard, root) = repo_dir();
        let target = root.join("new-project");
        std::fs::create_dir_all(&target).unwrap();
        GitService::init_repo(&target.to_string_lossy()).unwrap();
        commit_initial(&target);

        let detail = init_git_project_core(
            &target.to_string_lossy(),
            "My Project".to_string(),
            "group-1".to_string(),
            &db,
        )
        .expect("the picked directory is registered");

        assert_eq!(detail.project.path, target.to_string_lossy().to_string());
        assert_eq!(detail.project.name, "My Project");
        assert_eq!(db.get_all_projects().unwrap().len(), 1);
        drop(root_dir_guard);
    }

    #[test]
    fn init_git_project_core_initializes_only_the_picked_directory() {
        let (_data_dir, db) = database_fixture();
        let (root_dir_guard, root) = repo_dir();
        let target = root.join("new-project");
        std::fs::create_dir_all(&target).unwrap();

        // A brand-new directory has no commit, and the detail lookup refuses an
        // unborn HEAD (pre-existing behaviour of `GitService`, unrelated to the
        // path boundary). Whatever the outcome, the side effect must be confined
        // to the directory the user picked.
        let _ = init_git_project_core(
            &target.to_string_lossy(),
            "My Project".to_string(),
            "group-1".to_string(),
            &db,
        );

        assert!(
            GitService::is_git_repo(&target.to_string_lossy()),
            "the picked directory is the one that gets initialized"
        );
        assert!(
            !GitService::is_git_repo(&root.to_string_lossy()),
            "the directory around it must be untouched"
        );
        drop(root_dir_guard);
    }

    #[test]
    fn init_git_project_core_rejects_a_file_path() {
        let (_data_dir, db) = database_fixture();
        let (root_dir_guard, root) = repo_dir();
        let file = root.join("not-a-directory");
        std::fs::write(&file, "x").unwrap();

        assert!(init_git_project_core(
            &file.to_string_lossy(),
            "Nope".to_string(),
            "group-1".to_string(),
            &db
        )
        .is_err());
        assert!(db.get_all_projects().unwrap().is_empty());
        drop(root_dir_guard);
    }
}
