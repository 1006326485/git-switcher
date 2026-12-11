use std::sync::Arc;
use tauri::{AppHandle, Emitter, Manager, State};

use crate::db::Database;
use crate::models::{
    BatchResult, BatchStart, BisectState, BlameLine, BranchCompareResult, BranchHealthReport,
    BranchInfo, CommitInfo, FileCommitEntry, FileDiffStats, GitFileEntry, GitStatus, LogEntry,
    MergeResult, ProjectDetail, ProjectDiffSummary, ProjectStats, ReflogEntry, RemoteInfo,
    StashInfo, SubmoduleInfo, TagInfo, WorktreeInfo,
};
use crate::services::GitService;
use crate::AppError;

use super::notifications::NotificationStore;
use super::op_tracker::ActiveOps;
use super::try_update_activity;

use crate::services::op_manager::{CancelToken, OpKind};
use crate::services::OpManager;
use std::time::Duration;

const OP_TIMEOUT: Duration = Duration::from_secs(600);

/// Run a mutating operation through the process-wide [`OpManager`], which
/// provides the per-repository lock, the single terminal lifecycle event, panic
/// containment and timeout handling. See `services/op_manager.rs`.
async fn run_op<T, F, P>(
    ops: &OpManager,
    kind: OpKind,
    path: P,
    app: &AppHandle,
    targets: &[String],
    f: F,
) -> Result<T, AppError>
where
    P: AsRef<str>,
    F: FnOnce(CancelToken) -> Result<T, AppError> + Send + 'static,
    T: Send + 'static,
{
    ops.run(
        kind,
        std::path::Path::new(path.as_ref()),
        app,
        None,
        targets,
        OP_TIMEOUT,
        f,
    )
    .await
}

/// Like [`run_op`], but binds the operation to the invoking window so that only
/// that window may cancel it. The label comes from the framework-injected
/// `WebviewWindow`, never from renderer-supplied command arguments.
async fn run_op_as<T, F, P>(
    ops: &OpManager,
    kind: OpKind,
    path: P,
    app: &AppHandle,
    window: &tauri::WebviewWindow,
    targets: &[String],
    f: F,
) -> Result<T, AppError>
where
    P: AsRef<str>,
    F: FnOnce(CancelToken) -> Result<T, AppError> + Send + 'static,
    T: Send + 'static,
{
    let owner = super::op_manager::window_owner_label(window);
    ops.run_owned(
        kind,
        std::path::Path::new(path.as_ref()),
        app,
        Some(&owner),
        None,
        targets,
        OP_TIMEOUT,
        f,
    )
    .await
}

/// Validate and canonicalize a repository path, ensuring it is a git repo.
fn validate_repo_path(path: &str) -> Result<std::path::PathBuf, AppError> {
    let canonical = std::fs::canonicalize(path)
        .map_err(|e| AppError::NotFound(format!("Invalid path '{}': {}", path, e)))?;
    if !GitService::is_git_repo(&canonical.to_string_lossy()) {
        return Err(AppError::NotFound(format!(
            "Not a git repository: {}",
            canonical.display()
        )));
    }
    Ok(canonical)
}

/// Validate that `path` is a **registered** project root (or inside one) and
/// that it is a git repository.
///
/// P1 §9: a registered-repository command must not accept an arbitrary
/// renderer-supplied absolute path. The authorized roots come from backend
/// state (the database), never from the renderer, so `path` can only name a
/// directory the user already registered.
pub(crate) fn validate_registered_repo_path(
    db: &Database,
    path: &str,
) -> Result<std::path::PathBuf, AppError> {
    let canonical = validate_repo_path(path)?;
    let roots: Vec<std::path::PathBuf> = db
        .get_all_projects()?
        .into_iter()
        .filter_map(|project| std::fs::canonicalize(&project.path).ok())
        .collect();
    if roots.iter().any(|root| canonical.starts_with(root)) {
        Ok(canonical)
    } else {
        Err(AppError::Other(format!(
            "Repository '{}' is not a registered project",
            canonical.display()
        )))
    }
}

fn get_project_detail_for_path(db: &Database, path: &str) -> Result<ProjectDetail, AppError> {
    let project = db.get_project_by_path(path)?;
    let group = db.get_project_group(&project.id)?;
    GitService::get_project_detail(&project, group)
}

fn project_name_from_path(path: &str) -> String {
    std::path::Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| path.to_string())
}

fn emit_notification(
    notifications: &NotificationStore,
    path: &str,
    event_type: &str,
    message: String,
) {
    let store = notifications.clone();
    let name = project_name_from_path(path);
    let et = event_type.to_string();
    tokio::task::spawn(async move {
        store.push(name, et, message).await;
    });
}

// ── GATE E2: backend-derived affected targets ────────────────────────────────
//
// `validate_targets` runs *before* the confirmation gate and rejects an empty or
// blank target list for every destructive `OpKind`. A destructive command may
// therefore neither pass `&[]` nor pass a renderer-supplied *list*: the blast
// radius a user confirms has to be the one the backend computed from repository
// state.
//
// Each helper below resolves targets from `GitService`/libgit2 state. When a
// kind genuinely cannot enumerate anything finer than "this repository", the
// canonical repository path is the single target — never an empty list.

/// The single canonical repository path, used when a destructive operation's
/// blast radius cannot be enumerated more precisely than "this repository".
fn repo_scope(canonical: &std::path::Path) -> Vec<String> {
    vec![canonical.to_string_lossy().to_string()]
}

/// Reject a renderer-supplied file path that could escape the repository.
///
/// `GitService::resolve_conflict_ours|theirs` hands the path straight to
/// `git checkout --ours <file>` + `git add <file>`, and
/// `GitService::discard_file` joins it onto the repository root, so an absolute
/// path or a `..` component would let the renderer overwrite a file outside the
/// repository. Returns the normalised repository-relative path.
fn resolve_repo_relative(canonical: &std::path::Path, file: &str) -> Result<String, AppError> {
    use std::path::Component;
    let candidate = std::path::Path::new(file);
    if candidate.is_absolute() {
        return Err(AppError::NotFound(format!(
            "'{}' must be a path relative to the repository",
            file
        )));
    }
    let mut normalized = std::path::PathBuf::new();
    for component in candidate.components() {
        match component {
            Component::Normal(part) => normalized.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(AppError::NotFound(format!(
                    "'{}' escapes the repository",
                    file
                )));
            }
        }
    }
    if normalized.as_os_str().is_empty() {
        return Err(AppError::NotFound(format!("'{}' is not a file", file)));
    }
    // Defence in depth: when the target already exists on disk its real path
    // must still be inside the repository (this also catches symlink escapes).
    if let Ok(real) = std::fs::canonicalize(canonical.join(&normalized)) {
        if !real.starts_with(canonical) {
            return Err(AppError::NotFound(format!(
                "'{}' escapes the repository",
                file
            )));
        }
    }
    Ok(normalized.to_string_lossy().to_string())
}

/// Target for a branch-scoped destructive operation, resolved against the
/// repository's own branch list rather than trusted from the renderer.
fn branch_target(canonical: &std::path::Path, name: &str) -> Result<Vec<String>, AppError> {
    let repo = GitService::open_repo(&canonical.to_string_lossy())?;
    let branches = GitService::get_branches(&repo)?;
    match branches.iter().find(|b| b.name == name && !b.is_tag) {
        Some(branch) => Ok(vec![branch.name.clone()]),
        None => Err(AppError::NotFound(format!("No such branch: {}", name))),
    }
}

/// Target for a remote-branch deletion, resolved against the repository's own
/// remote-tracking refs.
fn remote_branch_target(
    canonical: &std::path::Path,
    remote: &str,
    branch: &str,
) -> Result<Vec<String>, AppError> {
    let repo = GitService::open_repo(&canonical.to_string_lossy())?;
    let branches = GitService::get_branches(&repo)?;
    let wanted = format!("{}/{}", remote, branch);
    match branches
        .iter()
        .find(|b| b.is_remote && (b.name == wanted || b.name == branch))
    {
        Some(found) => Ok(vec![found.name.clone()]),
        None => Err(AppError::NotFound(format!(
            "No such remote branch: {}",
            wanted
        ))),
    }
}

/// Target for a commit-scoped destructive operation: the revision the renderer
/// named is resolved to a real object id in this repository, and *that* is what
/// the confirmation dialog shows.
fn commit_target(canonical: &std::path::Path, rev: &str) -> Result<Vec<String>, AppError> {
    let repo = GitService::open_repo(&canonical.to_string_lossy())?;
    let object = repo
        .revparse_single(rev)
        .map_err(|e| AppError::NotFound(format!("No such commit '{}': {}", rev, e)))?;
    let commit = object
        .peel_to_commit()
        .map_err(|e| AppError::NotFound(format!("'{}' is not a commit: {}", rev, e)))?;
    Ok(vec![commit.id().to_string()])
}

/// Targets for an operation that rewrites the last `count` commits: the commit
/// ids are read from `HEAD`'s own history.
fn commit_range_targets(
    canonical: &std::path::Path,
    count: usize,
) -> Result<Vec<String>, AppError> {
    let repo = GitService::open_repo(&canonical.to_string_lossy())?;
    let head = repo
        .head()
        .map_err(|e| AppError::Git(format!("No HEAD: {}", e)))?;
    let mut walk = repo
        .revwalk()
        .map_err(|e| AppError::Git(format!("Failed to walk history: {}", e)))?;
    walk.push(
        head.target()
            .ok_or_else(|| AppError::Git("HEAD does not point at a commit".to_string()))?,
    )
    .map_err(|e| AppError::Git(format!("Failed to walk history: {}", e)))?;
    let mut targets = Vec::new();
    for oid in walk.take(count) {
        let oid = oid.map_err(|e| AppError::Git(format!("Failed to walk history: {}", e)))?;
        targets.push(oid.to_string());
    }
    if targets.is_empty() {
        return Err(AppError::InvalidTargets(
            "the repository has no commits to rewrite".to_string(),
        ));
    }
    Ok(targets)
}

/// Targets for `delete_merged_branches`: every local, non-current branch the
/// repository itself reports as merged into `HEAD`.
fn merged_branch_targets(canonical: &std::path::Path) -> Result<Vec<String>, AppError> {
    let repo = GitService::open_repo(&canonical.to_string_lossy())?;
    let branches = GitService::get_branches(&repo)?;
    let targets: Vec<String> = branches
        .into_iter()
        .filter(|b| b.is_merged && !b.is_current && !b.is_remote && !b.is_tag)
        .map(|b| b.name)
        .collect();
    if targets.is_empty() {
        return Err(AppError::InvalidTargets(
            "the repository reports no merged local branches to delete".to_string(),
        ));
    }
    Ok(targets)
}

/// Targets for `git_prune_worktrees`: the worktrees the repository itself marks
/// prunable.
fn prunable_worktree_targets(canonical: &std::path::Path) -> Result<Vec<String>, AppError> {
    let worktrees = GitService::list_worktrees(&canonical.to_string_lossy())?;
    let targets: Vec<String> = worktrees
        .into_iter()
        .filter(|w| w.is_prunable)
        .map(|w| w.name)
        .collect();
    if targets.is_empty() {
        // Nothing is prunable: the repository itself is the only honest scope.
        return Ok(repo_scope(canonical));
    }
    Ok(targets)
}

/// Target for a remote-scoped destructive operation, resolved against the
/// repository's own remote list.
fn remote_target(canonical: &std::path::Path, name: &str) -> Result<Vec<String>, AppError> {
    let remotes = GitService::list_remotes(&canonical.to_string_lossy())?;
    match remotes.iter().find(|r| r.name == name) {
        Some(remote) => Ok(vec![remote.name.clone()]),
        None => Err(AppError::NotFound(format!("No such remote: {}", name))),
    }
}

/// Target for a force push: the local branch actually being pushed, resolved
/// from `HEAD` when the renderer did not name one.
fn push_branch_target(
    canonical: &std::path::Path,
    branch: Option<&str>,
) -> Result<Vec<String>, AppError> {
    match branch {
        Some(name) => branch_target(canonical, name),
        None => {
            let repo = GitService::open_repo(&canonical.to_string_lossy())?;
            let head = repo
                .head()
                .map_err(|e| AppError::Git(format!("No HEAD: {}", e)))?;
            let name = head
                .shorthand()
                .ok_or_else(|| AppError::Git("HEAD is detached".to_string()))?;
            branch_target(canonical, name)
        }
    }
}

/// Target for a stash-scoped destructive operation, resolved against the
/// repository's own stash list.
fn stash_target(canonical: &std::path::Path, index: usize) -> Result<Vec<String>, AppError> {
    let stashes = GitService::get_stash_list(&canonical.to_string_lossy())?;
    match stashes.iter().find(|s| s.index == index) {
        Some(stash) => Ok(vec![format!("stash@{{{}}}", stash.index)]),
        None => Err(AppError::NotFound(format!(
            "No such stash entry: {}",
            index
        ))),
    }
}

/// Target for `git_discard_file`: the file must actually be dirty in the
/// working tree, and the spelling shown to the user is the repository's own.
fn dirty_file_target(canonical: &std::path::Path, file: &str) -> Result<Vec<String>, AppError> {
    let relative = resolve_repo_relative(canonical, file)?;
    let entries = GitService::get_file_list(&canonical.to_string_lossy())?;
    match entries.iter().find(|e| e.path == relative) {
        Some(entry) => Ok(vec![entry.path.clone()]),
        None => Err(AppError::NotFound(format!(
            "'{}' has no uncommitted changes in the working tree",
            relative
        ))),
    }
}

/// Target for `git_resolve_conflict`: the file must actually be an unresolved
/// conflict in this repository.
fn conflict_file_target(canonical: &std::path::Path, file: &str) -> Result<Vec<String>, AppError> {
    let relative = resolve_repo_relative(canonical, file)?;
    let conflicts = GitService::list_conflicts(&canonical.to_string_lossy())?;
    match conflicts.iter().find(|c| **c == relative) {
        Some(found) => Ok(vec![found.clone()]),
        None => Err(AppError::NotFound(format!(
            "'{}' is not an unresolved conflict in this repository",
            relative
        ))),
    }
}

/// Targets for `git_clean_execute`, derived exactly as `preview_clean` reports
/// them so the confirmation dialog and the executed set cannot diverge.
fn clean_targets(
    canonical: &std::path::Path,
    include_ignored: bool,
) -> Result<Vec<String>, AppError> {
    let derived = crate::services::op_manager::derive_targets_from_repo(
        OpKind::Clean,
        canonical,
        include_ignored,
    )?;
    if derived.is_empty() {
        // Nothing to delete, but a destructive kind still may not be authorised
        // against an empty list — the repository is the honest scope.
        return Ok(repo_scope(canonical));
    }
    Ok(derived)
}

/// Targets for `git_apply_patch`: the file paths the patch itself names,
/// confined to the repository. A patch that names no usable path still gets a
/// non-empty scope (the repository), because a destructive kind may never be
/// authorised against an empty list.
fn patch_targets(
    canonical: &std::path::Path,
    patch_content: &str,
) -> Result<Vec<String>, AppError> {
    let mut targets: Vec<String> = Vec::new();
    for line in patch_content.lines() {
        let candidate = if let Some(rest) = line.strip_prefix("+++ ") {
            rest.split('\t').next().unwrap_or(rest)
        } else if let Some(rest) = line.strip_prefix("--- ") {
            rest.split('\t').next().unwrap_or(rest)
        } else {
            continue;
        };
        // `--- a/foo` / `+++ b/foo`; `/dev/null` marks a creation or deletion.
        let candidate = candidate
            .strip_prefix("a/")
            .or_else(|| candidate.strip_prefix("b/"))
            .unwrap_or(candidate);
        if candidate == "/dev/null" || candidate.trim().is_empty() {
            continue;
        }
        // Reject anything that escapes the repository rather than silently
        // dropping it: a patch that writes outside the worktree must not run.
        let resolved = resolve_repo_relative(canonical, candidate)?;
        if !targets.contains(&resolved) {
            targets.push(resolved);
        }
    }
    if targets.is_empty() {
        return Ok(repo_scope(canonical));
    }
    Ok(targets)
}

/// Run an operation through the [`OpManager`] with an explicit
/// [`RunOptions`], so a worker that cannot observe the cancel token can be
/// declared non-cancellable instead of pretending otherwise.
async fn run_op_opts<T, F>(
    ops: &OpManager,
    app: &AppHandle,
    opts: crate::services::op_manager::RunOptions,
    f: F,
) -> Result<T, AppError>
where
    F: FnOnce(CancelToken) -> Result<T, AppError> + Send + 'static,
    T: Send + 'static,
{
    ops.run_with_env(
        opts,
        Arc::new(crate::services::op_manager::AppEnv::new(app.clone())),
        f,
    )
    .await
}

// ── Libgit2-backed commands (async via spawn_blocking) ────────────────

#[tauri::command]
pub async fn get_branches(
    db: State<'_, Database>,
    path: String,
) -> Result<Vec<BranchInfo>, AppError> {
    let path = validate_registered_repo_path(&db, &path)?
        .to_string_lossy()
        .to_string();
    tokio::task::spawn_blocking(move || -> Result<Vec<BranchInfo>, AppError> {
        let repo = git2::Repository::open(&path)
            .map_err(|e| AppError::Git(format!("Failed to open repo: {}", e)))?;
        GitService::get_branches(&repo)
    })
    .await
    .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?
}

#[tauri::command]
pub async fn switch_branch(
    path: String,
    branch: String,
    db: State<'_, Database>,
    app: AppHandle,
    notifications: State<'_, NotificationStore>,
    ops: State<'_, OpManager>,
) -> Result<ProjectDetail, AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    // GATE E2: switching rewrites the working tree, so it is confirmation
    // gated and takes the repository lock. The affected branch is resolved
    // against the repository's own branch list, never trusted from the renderer.
    let canonical = validate_repo_path(&path)?;
    let targets = branch_target(&canonical, &branch)?;

    let db = db.inner().clone();
    let path_clone = path.clone();
    let branch_clone = branch.clone();

    let result = run_op(
        &ops,
        OpKind::Switch,
        path.clone(),
        &app,
        &targets,
        move |_cancel| -> Result<ProjectDetail, AppError> {
            GitService::switch_branch(&path_clone, &branch_clone)?;
            let detail = get_project_detail_for_path(&db, &path_clone)?;
            try_update_activity(
                &db,
                &detail.project.id,
                detail.project.last_commit_hash.as_deref(),
            );
            Ok(detail)
        },
    )
    .await;

    match &result {
        Ok(_) => emit_notification(
            &notifications,
            &path,
            "info",
            format!("Switched to branch '{}'", branch),
        ),
        Err(e) => emit_notification(
            &notifications,
            &path,
            "error",
            format!("Failed to switch to '{}': {}", branch, e),
        ),
    }
    result
}

#[tauri::command]
pub async fn get_status(db: State<'_, Database>, path: String) -> Result<GitStatus, AppError> {
    let path = validate_registered_repo_path(&db, &path)?
        .to_string_lossy()
        .to_string();
    tokio::task::spawn_blocking(move || -> Result<GitStatus, AppError> {
        let repo = git2::Repository::open(&path)
            .map_err(|e| AppError::Git(format!("Failed to open repo: {}", e)))?;
        GitService::get_status(&repo)
    })
    .await
    .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?
}

#[tauri::command]
pub async fn refresh_project(
    path: String,
    db: State<'_, Database>,
) -> Result<ProjectDetail, AppError> {
    let path = validate_registered_repo_path(&db, &path)?
        .to_string_lossy()
        .to_string();
    let db = db.inner().clone();
    tokio::task::spawn_blocking(move || -> Result<ProjectDetail, AppError> {
        let project = db.get_project_by_path(&path)?;
        let group = db.get_project_group(&project.id)?;
        let detail = GitService::get_project_detail(&project, group)?;
        try_update_activity(
            &db,
            &detail.project.id,
            detail.project.last_commit_hash.as_deref(),
        );
        Ok(detail)
    })
    .await
    .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?
}

#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn git_get_log(
    db: State<'_, Database>,
    path: String,
    limit: Option<usize>,
    offset: Option<usize>,
    author: Option<String>,
    message_contains: Option<String>,
    since: Option<i64>,
    until: Option<i64>,
) -> Result<Vec<CommitInfo>, AppError> {
    let path = validate_registered_repo_path(&db, &path)?
        .to_string_lossy()
        .to_string();
    tokio::task::spawn_blocking(move || -> Result<Vec<CommitInfo>, AppError> {
        GitService::get_log(
            &path,
            offset.unwrap_or(0),
            limit.unwrap_or(50),
            author.as_deref(),
            message_contains.as_deref(),
            since,
            until,
        )
    })
    .await
    .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?
}

#[tauri::command]
pub async fn git_get_files(
    db: State<'_, Database>,
    path: String,
) -> Result<Vec<GitFileEntry>, AppError> {
    let path = validate_registered_repo_path(&db, &path)?
        .to_string_lossy()
        .to_string();
    tokio::task::spawn_blocking(move || -> Result<Vec<GitFileEntry>, AppError> {
        GitService::get_file_list(&path)
    })
    .await
    .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?
}

#[tauri::command]
pub async fn git_stage_file(
    db: State<'_, Database>,
    path: String,
    file: String,
    app: AppHandle,
    ops: State<'_, OpManager>,
) -> Result<(), AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    let file = resolve_repo_relative(&_authorized_root, &file)?;
    run_op(
        &ops,
        OpKind::StageFile,
        path.clone(),
        &app,
        &[],
        move |_cancel| GitService::stage_file(&path, &file),
    )
    .await
}

#[tauri::command]
pub async fn git_unstage_file(
    db: State<'_, Database>,
    path: String,
    file: String,
    app: AppHandle,
    ops: State<'_, OpManager>,
) -> Result<(), AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    let file = resolve_repo_relative(&_authorized_root, &file)?;
    run_op(
        &ops,
        OpKind::UnstageFile,
        path.clone(),
        &app,
        &[],
        move |_cancel| GitService::unstage_file(&path, &file),
    )
    .await
}

#[tauri::command]
pub async fn git_discard_file(
    db: State<'_, Database>,
    path: String,
    file: String,
    app: AppHandle,
    ops: State<'_, OpManager>,
) -> Result<(), AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    // GATE E2: discarding overwrites worktree content, so it needs the
    // confirmation gate and the repository lock. The affected file is resolved
    // from `git status` and confined to the repository — a renderer cannot name
    // a path outside it, nor a file that is not actually dirty.
    let canonical = validate_repo_path(&path)?;
    let targets = dirty_file_target(&canonical, &file)?;
    let safe_file = targets[0].clone();
    run_op(
        &ops,
        OpKind::DiscardFile,
        path.clone(),
        &app,
        &targets,
        move |_cancel| GitService::discard_file(&path, &safe_file),
    )
    .await
}

#[tauri::command]
pub async fn git_stage_all(
    db: State<'_, Database>,
    path: String,
    app: AppHandle,
    ops: State<'_, OpManager>,
) -> Result<(), AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    run_op(
        &ops,
        OpKind::StageAll,
        path.clone(),
        &app,
        &[],
        move |_cancel| GitService::stage_all(&path),
    )
    .await
}

#[tauri::command]
pub async fn git_unstage_all(
    db: State<'_, Database>,
    path: String,
    app: AppHandle,
    ops: State<'_, OpManager>,
) -> Result<(), AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    run_op(
        &ops,
        OpKind::UnstageAll,
        path.clone(),
        &app,
        &[],
        move |_cancel| GitService::unstage_all(&path),
    )
    .await
}

#[tauri::command]
pub async fn git_get_staged_diff(
    db: State<'_, Database>,
    path: String,
) -> Result<String, AppError> {
    let path = validate_registered_repo_path(&db, &path)?
        .to_string_lossy()
        .to_string();
    tokio::task::spawn_blocking(move || -> Result<String, AppError> {
        GitService::get_staged_diff(&path)
    })
    .await
    .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?
}

#[tauri::command]
pub async fn git_commit(
    path: String,
    message: String,
    db: State<'_, Database>,
    app: AppHandle,
    notifications: State<'_, NotificationStore>,
    ops: State<'_, OpManager>,
) -> Result<String, AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    let db = db.inner().clone();
    let path_clone = path.clone();
    let msg_clone = message.clone();

    let result = run_op(
        &ops,
        OpKind::Commit,
        path.clone(),
        &app,
        &[],
        move |_cancel| -> Result<String, AppError> {
            let hash = GitService::commit(&path_clone, &msg_clone)?;
            if let Ok(project) = db.get_project_by_path(&path_clone) {
                try_update_activity(&db, &project.id, Some(hash.as_str()));
            }
            Ok(hash)
        },
    )
    .await;

    match &result {
        Ok(_) => emit_notification(
            &notifications,
            &path,
            "info",
            format!("Committed: {}", message.lines().next().unwrap_or("")),
        ),
        Err(e) => emit_notification(
            &notifications,
            &path,
            "error",
            format!("Commit failed: {}", e),
        ),
    }
    result
}

#[tauri::command]
pub async fn git_stash(
    db: State<'_, Database>,
    path: String,
    message: Option<String>,
    include_untracked: Option<bool>,
    app: AppHandle,
    notifications: State<'_, NotificationStore>,
    ops: State<'_, OpManager>,
) -> Result<String, AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    let path_fn = path.clone();
    let result = run_op(
        &ops,
        OpKind::Stash,
        path.clone(),
        &app,
        &[],
        move |_cancel| {
            GitService::stash(
                &path_fn,
                message.as_deref(),
                include_untracked.unwrap_or(false),
            )
        },
    )
    .await;

    match &result {
        Ok(_) => emit_notification(&notifications, &path, "stash", "Stash created".to_string()),
        Err(e) => emit_notification(
            &notifications,
            &path,
            "error",
            format!("Stash failed: {}", e),
        ),
    }
    result
}

#[tauri::command]
pub async fn git_stash_apply(
    db: State<'_, Database>,
    path: String,
    index: usize,
    app: AppHandle,
    notifications: State<'_, NotificationStore>,
    ops: State<'_, OpManager>,
) -> Result<String, AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    let path_fn = path.clone();
    let result = run_op(
        &ops,
        OpKind::StashApply,
        path.clone(),
        &app,
        &[],
        move |_cancel| GitService::stash_apply(&path_fn, index),
    )
    .await;

    match &result {
        Ok(_) => emit_notification(
            &notifications,
            &path,
            "stash",
            format!("Stash #{} applied", index),
        ),
        Err(e) => emit_notification(
            &notifications,
            &path,
            "error",
            format!("Stash apply failed: {}", e),
        ),
    }
    result
}

#[tauri::command]
pub async fn create_branch(
    db: State<'_, Database>,
    path: String,
    name: String,
    from_branch: Option<String>,
    app: AppHandle,
    ops: State<'_, OpManager>,
) -> Result<(), AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    run_op(
        &ops,
        OpKind::CreateBranch,
        path.clone(),
        &app,
        &[],
        move |_cancel| GitService::create_branch(&path, &name, from_branch.as_deref()),
    )
    .await
}

#[tauri::command]
pub async fn delete_branch(
    db: State<'_, Database>,
    path: String,
    name: String,
    force: Option<bool>,
    app: AppHandle,
    ops: State<'_, OpManager>,
) -> Result<(), AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    let force = force.unwrap_or(false);
    let targets = vec![name.clone()];
    let path_for_fn = path.clone();
    // `GitService::delete_branch` takes no cancel flag, so declare the op
    // non-cancellable instead of pretending the token is observed.
    run_op_opts(
        &ops,
        &app,
        crate::services::op_manager::RunOptions::new(OpKind::DeleteBranch, path.clone())
            .targets(&targets)
            .timeout(OP_TIMEOUT)
            .non_cancellable(),
        move |_cancel| GitService::delete_branch(&path_for_fn, &name, force),
    )
    .await
}

#[tauri::command]
pub async fn merge_branch(
    db: State<'_, Database>,
    path: String,
    branch: String,
    strategy: Option<String>,
    app: AppHandle,
    notifications: State<'_, NotificationStore>,
    ops: State<'_, OpManager>,
) -> Result<MergeResult, AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    let strategy_clone = strategy.unwrap_or_else(|| "default".to_string());

    let branch_fn = branch.clone();
    let path_fn = path.clone();
    let result = run_op(
        &ops,
        OpKind::Merge,
        path.clone(),
        &app,
        &[],
        move |_cancel| GitService::merge_with_strategy(&path_fn, &branch_fn, &strategy_clone),
    )
    .await;

    match &result {
        Ok(r) if r.success => emit_notification(
            &notifications,
            &path,
            "info",
            format!("Merged branch '{}'", branch),
        ),
        Ok(r) => emit_notification(
            &notifications,
            &path,
            "error",
            format!("Merge of '{}' failed: {}", branch, r.message),
        ),
        Err(e) => emit_notification(
            &notifications,
            &path,
            "error",
            format!("Merge of '{}' failed: {}", branch, e),
        ),
    }
    result
}

#[tauri::command]
pub async fn git_cherry_pick(
    db: State<'_, Database>,
    path: String,
    commit_hash: String,
    app: AppHandle,
    notifications: State<'_, NotificationStore>,
    ops: State<'_, OpManager>,
) -> Result<MergeResult, AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    let canonical = validate_repo_path(&path)?;
    let targets = commit_target(&canonical, &commit_hash)?;

    let commit_hash_fn = commit_hash.clone();
    let path_fn = path.clone();
    let result = run_op(
        &ops,
        OpKind::CherryPick,
        path.clone(),
        &app,
        &targets,
        move |_cancel| GitService::cherry_pick(&path_fn, &commit_hash_fn),
    )
    .await;

    match &result {
        Ok(r) if r.success => emit_notification(
            &notifications,
            &path,
            "info",
            format!("Cherry-picked {}", &commit_hash[..7.min(commit_hash.len())]),
        ),
        Ok(r) => emit_notification(
            &notifications,
            &path,
            "error",
            format!("Cherry-pick failed: {}", r.message),
        ),
        Err(e) => emit_notification(
            &notifications,
            &path,
            "error",
            format!("Cherry-pick failed: {}", e),
        ),
    }
    result
}

#[tauri::command]
pub async fn git_cherry_pick_range(
    db: State<'_, Database>,
    path: String,
    from: String,
    to: String,
    app: AppHandle,
    notifications: State<'_, NotificationStore>,
    ops: State<'_, OpManager>,
) -> Result<MergeResult, AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    let canonical = validate_repo_path(&path)?;
    let mut targets = commit_target(&canonical, &from)?;
    targets.extend(commit_target(&canonical, &to)?);

    let path_fn = path.clone();
    let result = run_op(
        &ops,
        OpKind::CherryPickRange,
        path.clone(),
        &app,
        &targets,
        move |_cancel| GitService::cherry_pick_range(&path_fn, &from, &to),
    )
    .await;

    match &result {
        Ok(r) if r.success => emit_notification(&notifications, &path, "info", r.message.clone()),
        Ok(r) => emit_notification(
            &notifications,
            &path,
            "error",
            format!("Cherry-pick range failed: {}", r.message),
        ),
        Err(e) => emit_notification(
            &notifications,
            &path,
            "error",
            format!("Cherry-pick range failed: {}", e),
        ),
    }
    result
}

#[tauri::command]
pub async fn git_rebase(
    db: State<'_, Database>,
    path: String,
    onto_branch: String,
    app: AppHandle,
    notifications: State<'_, NotificationStore>,
    ops: State<'_, OpManager>,
) -> Result<MergeResult, AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    let canonical = validate_repo_path(&path)?;
    let targets = branch_target(&canonical, &onto_branch)?;

    let onto_branch_fn = onto_branch.clone();
    let path_fn = path.clone();
    let result = run_op(
        &ops,
        OpKind::Rebase,
        path.clone(),
        &app,
        &targets,
        move |_cancel| GitService::rebase(&path_fn, &onto_branch_fn),
    )
    .await;

    match &result {
        Ok(r) if r.success => emit_notification(
            &notifications,
            &path,
            "info",
            format!("Rebased onto '{}'", onto_branch),
        ),
        Ok(r) => emit_notification(
            &notifications,
            &path,
            "error",
            format!("Rebase onto '{}' failed: {}", onto_branch, r.message),
        ),
        Err(e) => emit_notification(
            &notifications,
            &path,
            "error",
            format!("Rebase onto '{}' failed: {}", onto_branch, e),
        ),
    }
    result
}

#[tauri::command]
pub async fn git_reword_commit(
    db: State<'_, Database>,
    path: String,
    commit_hash: String,
    new_message: String,
    app: AppHandle,
    notifications: State<'_, NotificationStore>,
    ops: State<'_, OpManager>,
) -> Result<String, AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    let canonical = validate_repo_path(&path)?;
    let targets = commit_target(&canonical, &commit_hash)?;

    let path_fn = path.clone();
    let result = run_op(
        &ops,
        OpKind::Reword,
        path.clone(),
        &app,
        &targets,
        move |_cancel| GitService::reword_commit(&path_fn, &commit_hash, &new_message),
    )
    .await;

    match &result {
        Ok(msg) => emit_notification(&notifications, &path, "info", msg.clone()),
        Err(e) => emit_notification(
            &notifications,
            &path,
            "error",
            format!("Reword failed: {}", e),
        ),
    }
    result
}

#[tauri::command]
pub async fn git_drop_commit(
    db: State<'_, Database>,
    path: String,
    commit_hash: String,
    app: AppHandle,
    notifications: State<'_, NotificationStore>,
    ops: State<'_, OpManager>,
) -> Result<String, AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    let canonical = validate_repo_path(&path)?;
    let targets = commit_target(&canonical, &commit_hash)?;

    let path_fn = path.clone();
    let result = run_op(
        &ops,
        OpKind::Drop,
        path.clone(),
        &app,
        &targets,
        move |_cancel| GitService::drop_commit(&path_fn, &commit_hash),
    )
    .await;

    match &result {
        Ok(msg) => emit_notification(&notifications, &path, "info", msg.clone()),
        Err(e) => emit_notification(
            &notifications,
            &path,
            "error",
            format!("Drop failed: {}", e),
        ),
    }
    result
}

/// Route a whole-repository destructive lifecycle step (abort / continue /
/// skip / bisect / remote config) through the [`OpManager`].
///
/// These steps cannot enumerate anything finer than the repository itself, so
/// the canonical repository path is the single affected target — never an empty
/// list, which `validate_targets` rejects before the confirmation gate.
async fn run_repo_scoped_op<F>(
    ops: &OpManager,
    kind: OpKind,
    path: &str,
    app: &AppHandle,
    notifications: &NotificationStore,
    label: &str,
    f: F,
) -> Result<String, AppError>
where
    F: FnOnce(&str) -> Result<String, AppError> + Send + 'static,
{
    let canonical = validate_repo_path(path)?;
    let targets = repo_scope(&canonical);
    let path_owned = path.to_string();
    let result = run_op(ops, kind, path, app, &targets, move |_cancel| {
        f(&path_owned)
    })
    .await;
    match &result {
        Ok(msg) => emit_notification(notifications, path, "info", msg.clone()),
        Err(e) => emit_notification(
            notifications,
            path,
            "error",
            format!("{} failed: {}", label, e),
        ),
    }
    result
}

#[tauri::command]
pub async fn git_revert_commit(
    db: State<'_, Database>,
    path: String,
    commit_hash: String,
    app: AppHandle,
    notifications: State<'_, NotificationStore>,
    ops: State<'_, OpManager>,
) -> Result<MergeResult, AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    let canonical = validate_repo_path(&path)?;
    let targets = commit_target(&canonical, &commit_hash)?;

    let commit_hash_fn = commit_hash.clone();
    let path_fn = path.clone();
    let result = run_op(
        &ops,
        OpKind::Revert,
        path.clone(),
        &app,
        &targets,
        move |_cancel| GitService::revert_commit(&path_fn, &commit_hash_fn),
    )
    .await;

    match &result {
        Ok(r) if r.success => emit_notification(
            &notifications,
            &path,
            "info",
            format!("Reverted {}", &commit_hash[..7.min(commit_hash.len())]),
        ),
        Ok(r) => emit_notification(
            &notifications,
            &path,
            "error",
            // A conflicted revert is NOT a completed revert: git left REVERT_HEAD
            // and conflict markers behind. Reporting it as a finished operation
            // hides recoverable state from the user.
            format!(
                "Revert stopped: {} — resolve the conflicts, then continue or abort the revert.",
                r.message
            ),
        ),
        Err(e) => emit_notification(
            &notifications,
            &path,
            "error",
            format!("Revert failed: {}", e),
        ),
    }
    result
}

#[tauri::command]
pub async fn git_amend_commit(
    db: State<'_, Database>,
    path: String,
    message: Option<String>,
    app: AppHandle,
    notifications: State<'_, NotificationStore>,
    ops: State<'_, OpManager>,
) -> Result<String, AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    // Amending rewrites HEAD, so the affected target is the repository's own
    // HEAD commit id — not anything the renderer supplied.
    let canonical = validate_repo_path(&path)?;
    let targets = commit_target(&canonical, "HEAD")?;

    let path_fn = path.clone();
    let result = run_op(
        &ops,
        OpKind::Amend,
        path.clone(),
        &app,
        &targets,
        move |_cancel| GitService::amend_commit(&path_fn, message.as_deref()),
    )
    .await;

    match &result {
        Ok(msg) => emit_notification(&notifications, &path, "info", msg.clone()),
        Err(e) => emit_notification(
            &notifications,
            &path,
            "error",
            format!("Amend failed: {}", e),
        ),
    }
    result
}

#[tauri::command]
pub async fn git_operation_state(
    db: State<'_, Database>,
    path: String,
) -> Result<String, AppError> {
    let path = validate_registered_repo_path(&db, &path)?
        .to_string_lossy()
        .to_string();
    tokio::task::spawn_blocking(move || GitService::operation_state(&path))
        .await
        .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?
}

#[tauri::command]
pub async fn git_rebase_continue(
    db: State<'_, Database>,
    path: String,
    app: AppHandle,
    notifications: State<'_, NotificationStore>,
    ops: State<'_, OpManager>,
) -> Result<String, AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    run_repo_scoped_op(
        &ops,
        OpKind::RebaseContinue,
        &path,
        &app,
        &notifications,
        "Rebase continue",
        GitService::continue_rebase,
    )
    .await
}

#[tauri::command]
pub async fn git_rebase_skip(
    db: State<'_, Database>,
    path: String,
    app: AppHandle,
    notifications: State<'_, NotificationStore>,
    ops: State<'_, OpManager>,
) -> Result<String, AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    run_repo_scoped_op(
        &ops,
        OpKind::RebaseSkip,
        &path,
        &app,
        &notifications,
        "Rebase skip",
        GitService::skip_rebase,
    )
    .await
}

#[tauri::command]
pub async fn git_rebase_abort(
    db: State<'_, Database>,
    path: String,
    app: AppHandle,
    notifications: State<'_, NotificationStore>,
    ops: State<'_, OpManager>,
) -> Result<String, AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    run_repo_scoped_op(
        &ops,
        OpKind::RebaseAbort,
        &path,
        &app,
        &notifications,
        "Rebase abort",
        GitService::abort_rebase,
    )
    .await
}

#[tauri::command]
pub async fn git_revert_continue(
    db: State<'_, Database>,
    path: String,
    app: AppHandle,
    notifications: State<'_, NotificationStore>,
    ops: State<'_, OpManager>,
) -> Result<String, AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    run_repo_scoped_op(
        &ops,
        OpKind::RevertContinue,
        &path,
        &app,
        &notifications,
        "Revert continue",
        GitService::continue_revert,
    )
    .await
}

#[tauri::command]
pub async fn git_revert_abort(
    db: State<'_, Database>,
    path: String,
    app: AppHandle,
    notifications: State<'_, NotificationStore>,
    ops: State<'_, OpManager>,
) -> Result<String, AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    run_repo_scoped_op(
        &ops,
        OpKind::RevertAbort,
        &path,
        &app,
        &notifications,
        "Revert abort",
        GitService::abort_revert,
    )
    .await
}

#[tauri::command]
pub async fn git_delete_remote_branch(
    db: State<'_, Database>,
    path: String,
    remote: String,
    branch: String,
    app: AppHandle,
    notifications: State<'_, NotificationStore>,
    ops: State<'_, OpManager>,
) -> Result<String, AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    // GATE E2: this command previously had no confirmation at all. The affected
    // ref is resolved against the repository's own remote-tracking refs.
    let canonical = validate_repo_path(&path)?;
    let targets = remote_branch_target(&canonical, &remote, &branch)?;

    let path_fn = path.clone();
    let result = run_op(
        &ops,
        OpKind::DeleteRemoteBranch,
        path.clone(),
        &app,
        &targets,
        move |_cancel| GitService::delete_remote_branch(&path_fn, &remote, &branch),
    )
    .await;

    match &result {
        Ok(msg) => emit_notification(&notifications, &path, "info", msg.clone()),
        Err(e) => emit_notification(
            &notifications,
            &path,
            "error",
            format!("Remote branch deletion failed: {}", e),
        ),
    }
    result
}

#[tauri::command]
pub async fn git_reset(
    db: State<'_, Database>,
    path: String,
    target: String,
    mode: String,
    app: AppHandle,
    ops: State<'_, OpManager>,
    notifications: State<'_, NotificationStore>,
) -> Result<String, AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    let targets = vec![target.clone()];
    let result = {
        let path_clone = path.clone();
        let target_clone = target.clone();
        let mode_clone = mode.clone();
        // `GitService::git_reset` takes no cancel flag — declare the operation
        // non-cancellable rather than pretending the token is observed.
        run_op_opts(
            &ops,
            &app,
            crate::services::op_manager::RunOptions::new(OpKind::Reset, path.clone())
                .targets(&targets)
                .timeout(OP_TIMEOUT)
                .non_cancellable(),
            move |_cancel| {
                let _canonical = validate_repo_path(&path_clone)?;
                GitService::git_reset(&path_clone, &target_clone, &mode_clone)
            },
        )
        .await
    };
    match &result {
        Ok(msg) => emit_notification(&notifications, &path, "info", msg.clone()),
        Err(e) => emit_notification(
            &notifications,
            &path,
            "error",
            format!("Reset failed: {}", e),
        ),
    }
    result
}

#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn git_push(
    db: State<'_, Database>,
    path: String,
    branch: Option<String>,
    force_with_lease: Option<bool>,
    window: tauri::WebviewWindow,
    app: AppHandle,
    ops: State<'_, OpManager>,
    notifications: State<'_, NotificationStore>,
) -> Result<String, AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    let force = force_with_lease.unwrap_or(false);
    // A forced push rewrites remote history, so it requires confirmation; an
    // ordinary push does not.
    let kind = if force {
        OpKind::ForcePush
    } else {
        OpKind::Push
    };
    // `ForcePush` is a destructive kind, so `validate_targets` rejects an empty
    // target list before the confirmation gate. Resolve the branch that is
    // actually being rewritten from repository state.
    let targets = if force {
        let canonical = validate_repo_path(&path)?;
        push_branch_target(&canonical, branch.as_deref())?
    } else {
        Vec::new()
    };
    let result = {
        let path_clone = path.clone();
        run_op_as(
            &ops,
            kind,
            path.clone(),
            &app,
            &window,
            &targets,
            move |cancel| {
                let _canonical = validate_repo_path(&path_clone)?;
                GitService::push(&path_clone, branch.as_deref(), force, Some(cancel.flag()))
            },
        )
        .await
    };
    match &result {
        Ok(_) => emit_notification(&notifications, &path, "push", "Push successful".to_string()),
        Err(e) => emit_notification(
            &notifications,
            &path,
            "error",
            format!("Push failed: {}", e),
        ),
    }
    result
}

#[tauri::command]
pub async fn git_pull(
    db: State<'_, Database>,
    path: String,
    window: tauri::WebviewWindow,
    app: AppHandle,
    ops: State<'_, OpManager>,
    notifications: State<'_, NotificationStore>,
) -> Result<String, AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    let result = {
        let path_clone = path.clone();
        run_op_as(
            &ops,
            OpKind::Pull,
            path.clone(),
            &app,
            &window,
            &[],
            move |cancel| {
                let _canonical = validate_repo_path(&path_clone)?;
                GitService::pull(&path_clone, Some(cancel.flag()))
            },
        )
        .await
    };
    match &result {
        Ok(_) => emit_notification(&notifications, &path, "pull", "Pull successful".to_string()),
        Err(e) => emit_notification(
            &notifications,
            &path,
            "error",
            format!("Pull failed: {}", e),
        ),
    }
    result
}

#[tauri::command]
pub async fn git_fetch(
    db: State<'_, Database>,
    path: String,
    window: tauri::WebviewWindow,
    app: AppHandle,
    ops: State<'_, OpManager>,
    notifications: State<'_, NotificationStore>,
) -> Result<String, AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    let result = {
        let path_clone = path.clone();
        run_op_as(
            &ops,
            OpKind::Fetch,
            path.clone(),
            &app,
            &window,
            &[],
            move |cancel| {
                let _canonical = validate_repo_path(&path_clone)?;
                GitService::fetch(&path_clone, Some(cancel.flag()))
            },
        )
        .await
    };
    match &result {
        Ok(_) => emit_notification(
            &notifications,
            &path,
            "fetch",
            "Fetch successful".to_string(),
        ),
        Err(e) => emit_notification(
            &notifications,
            &path,
            "error",
            format!("Fetch failed: {}", e),
        ),
    }
    result
}

#[tauri::command]
pub async fn git_stash_pop(
    db: State<'_, Database>,
    path: String,
    index: Option<usize>,
    app: AppHandle,
    notifications: State<'_, NotificationStore>,
    ops: State<'_, OpManager>,
) -> Result<String, AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    // GATE E2: popping can drop the stash entry on conflict, so it is
    // confirmation gated. The affected entry comes from the repository's own
    // stash list.
    let canonical = validate_repo_path(&path)?;
    let targets = stash_target(&canonical, index.unwrap_or(0))?;

    let path_fn = path.clone();
    let result = run_op(
        &ops,
        OpKind::StashPop,
        path.clone(),
        &app,
        &targets,
        move |_cancel| match index {
            Some(i) => GitService::stash_pop_at(&path_fn, i),
            None => GitService::stash_pop(&path_fn),
        },
    )
    .await;

    match &result {
        Ok(_) => emit_notification(&notifications, &path, "stash", "Stash popped".to_string()),
        Err(e) => emit_notification(
            &notifications,
            &path,
            "error",
            format!("Stash pop failed: {}", e),
        ),
    }
    result
}

#[tauri::command]
pub async fn git_stash_show(
    db: State<'_, Database>,
    path: String,
    index: usize,
) -> Result<String, AppError> {
    let path = validate_registered_repo_path(&db, &path)?
        .to_string_lossy()
        .to_string();
    tokio::task::spawn_blocking(move || GitService::stash_show(&path, index))
        .await
        .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?
}

#[tauri::command]
pub async fn git_stash_list(
    db: State<'_, Database>,
    path: String,
) -> Result<Vec<StashInfo>, AppError> {
    let path = validate_registered_repo_path(&db, &path)?
        .to_string_lossy()
        .to_string();
    tokio::task::spawn_blocking(move || GitService::get_stash_list(&path))
        .await
        .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?
}

#[tauri::command]
pub async fn git_stash_drop(
    db: State<'_, Database>,
    path: String,
    index: usize,
    app: AppHandle,
    ops: State<'_, OpManager>,
    notifications: State<'_, NotificationStore>,
) -> Result<(), AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    let targets = vec![format!("stash@{{{}}}", index)];
    let result = {
        let path_clone = path.clone();
        run_op_opts(
            &ops,
            &app,
            crate::services::op_manager::RunOptions::new(OpKind::StashDrop, path.clone())
                .targets(&targets)
                .timeout(OP_TIMEOUT)
                .non_cancellable(),
            move |_cancel| GitService::stash_drop(&path_clone, index),
        )
        .await
    };
    match &result {
        Ok(_) => emit_notification(
            &notifications,
            &path,
            "stash",
            format!("Stash #{} dropped", index),
        ),
        Err(e) => emit_notification(
            &notifications,
            &path,
            "error",
            format!("Stash drop failed: {}", e),
        ),
    }
    result
}

#[tauri::command]
pub async fn git_list_tags(
    db: State<'_, Database>,
    path: String,
) -> Result<Vec<TagInfo>, AppError> {
    let path = validate_registered_repo_path(&db, &path)?
        .to_string_lossy()
        .to_string();
    tokio::task::spawn_blocking(move || GitService::list_tags(&path))
        .await
        .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?
}

#[tauri::command]
pub async fn git_create_tag(
    db: State<'_, Database>,
    path: String,
    name: String,
    message: Option<String>,
    app: AppHandle,
    ops: State<'_, OpManager>,
) -> Result<(), AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    run_op(
        &ops,
        OpKind::TagCreate,
        path.clone(),
        &app,
        &[],
        move |_cancel| GitService::create_tag(&path, &name, message.as_deref(), None),
    )
    .await
}

#[tauri::command]
pub async fn git_delete_tag(
    db: State<'_, Database>,
    path: String,
    name: String,
    app: AppHandle,
    ops: State<'_, OpManager>,
) -> Result<(), AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    let targets = vec![name.clone()];
    let path_for_fn = path.clone();
    // `GitService::delete_tag` takes no cancel flag — non-cancellable.
    run_op_opts(
        &ops,
        &app,
        crate::services::op_manager::RunOptions::new(OpKind::DeleteTag, path.clone())
            .targets(&targets)
            .timeout(OP_TIMEOUT)
            .non_cancellable(),
        move |_cancel| GitService::delete_tag(&path_for_fn, &name),
    )
    .await
}

#[tauri::command]
pub async fn git_push_tag(
    db: State<'_, Database>,
    path: String,
    name: String,
    remote: Option<String>,
    app: AppHandle,
    ops: State<'_, OpManager>,
) -> Result<(), AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    run_op(
        &ops,
        OpKind::TagPush,
        path.clone(),
        &app,
        &[],
        move |_cancel| GitService::push_tag(&path, &name, remote.as_deref()),
    )
    .await
}

// ── Remote management ────────────────────────────────────────────────

#[tauri::command]
pub async fn git_list_remotes(
    db: State<'_, Database>,
    path: String,
) -> Result<Vec<RemoteInfo>, AppError> {
    let path = validate_registered_repo_path(&db, &path)?
        .to_string_lossy()
        .to_string();
    tokio::task::spawn_blocking(move || GitService::list_remotes(&path))
        .await
        .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?
}

#[tauri::command]
pub async fn git_add_remote(
    db: State<'_, Database>,
    path: String,
    name: String,
    url: String,
    app: AppHandle,
    ops: State<'_, OpManager>,
) -> Result<(), AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    run_op(
        &ops,
        OpKind::RemoteAdd,
        path.clone(),
        &app,
        &[],
        move |_cancel| GitService::add_remote(&path, &name, &url),
    )
    .await
}

#[tauri::command]
pub async fn git_remove_remote(
    db: State<'_, Database>,
    path: String,
    name: String,
    app: AppHandle,
    ops: State<'_, OpManager>,
) -> Result<(), AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    // GATE E2: removing a remote destroys tracking configuration, so it is
    // confirmation gated and its target comes from the repository's own list.
    let canonical = validate_repo_path(&path)?;
    let targets = remote_target(&canonical, &name)?;
    run_op(
        &ops,
        OpKind::RemoteRemove,
        path.clone(),
        &app,
        &targets,
        move |_cancel| GitService::remove_remote(&path, &name),
    )
    .await
}

#[tauri::command]
pub async fn git_set_remote_url(
    db: State<'_, Database>,
    path: String,
    name: String,
    url: String,
    app: AppHandle,
    ops: State<'_, OpManager>,
) -> Result<(), AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    // GATE E2: a wrong URL silently redirects pushes, so this is confirmation
    // gated and its target comes from the repository's own remote list.
    let canonical = validate_repo_path(&path)?;
    let targets = remote_target(&canonical, &name)?;
    run_op(
        &ops,
        OpKind::RemoteSetUrl,
        path.clone(),
        &app,
        &targets,
        move |_cancel| GitService::set_remote_url(&path, &name, &url),
    )
    .await
}

// ── Batch operations: non-blocking, results stream via events ──────────

/// One repository, one operation. The batch runners drive this per project so
/// `batch-result` streams out as each repo settles.
type BatchOperation = fn(&str) -> Result<String, AppError>;
type StatusFilter = fn(&GitStatus) -> bool;

/// Success/failure tallies for one batch run, used for tray feedback.
pub(crate) struct BatchOutcome {
    pub ok: usize,
    pub failed: usize,
}

/// Announces the start of a batch so the UI can render "0 / total" right away
/// instead of a bare spinner with no denominator.
fn emit_batch_start(app: &AppHandle, label: &str, total: usize) {
    let payload = BatchStart {
        label: label.to_string(),
        total,
    };
    if let Err(e) = app.emit("batch-start", &payload) {
        log::error!("failed to emit batch-start: {}", e);
    }
}

fn emit_batch_done(app: &AppHandle, label: &str) {
    if let Err(e) = app.emit("batch-done", label) {
        log::error!("failed to emit batch-done: {}", e);
    }
}

/// GATE E5: run one operation across many repositories under a **single**
/// multi-repository operation.
///
/// * the repository set is supplied by the caller and must come from backend
///   state (the database), never from renderer-supplied targets;
/// * `OpManager::run_multi_with_env` canonicalises, sorts and de-duplicates the
///   repositories before taking their locks, so two overlapping batches can
///   never deadlock;
/// * the worker calls `GitService` directly — re-entering `OpManager::run`
///   from inside a worker is rejected by `nested_run_check`;
/// * every repository reports its own `batch-result`, and the tallies are
///   returned so a partial failure is never reported as total success.
async fn run_batch_locked(
    ops: &OpManager,
    app: &AppHandle,
    kind: OpKind,
    label: &str,
    paths: Vec<String>,
    op: BatchOperation,
) -> Result<BatchOutcome, AppError> {
    if paths.is_empty() {
        // Still announce an empty batch: 0/0 is a definite answer, and the UI
        // otherwise sits on its "starting" state until the safety timeout.
        emit_batch_start(app, label, 0);
        emit_batch_done(app, label);
        return Ok(BatchOutcome { ok: 0, failed: 0 });
    }

    emit_batch_start(app, label, paths.len());

    let repos: Vec<std::path::PathBuf> = paths.iter().map(std::path::PathBuf::from).collect();
    // Batch kinds are confirmation gated, so `validate_targets` rejects an
    // empty list. The affected targets are the repositories themselves.
    let targets: Vec<String> = paths.clone();
    let app_for_worker = app.clone();
    let label_owned = label.to_string();

    let result = ops
        .run_multi_with_env(
            kind,
            &repos,
            Arc::new(crate::services::op_manager::AppEnv::new(app.clone())),
            None,
            &targets,
            OP_TIMEOUT,
            // The batch worker fans out over `GitService::*_single`, none of
            // which observe a cancel token. Declare that honestly.
            false,
            move |_cancel| {
                // Shared with the streaming callback: the runner owns the loop,
                // we only get an FnMut hook per completion, so the tallies live
                // behind a RefCell.
                let outcome = std::cell::RefCell::new(BatchOutcome { ok: 0, failed: 0 });
                let outcome_ref = &outcome;

                GitService::run_batch_streaming(
                    &paths,
                    move |path: String| op(&path),
                    move |name, result| {
                        {
                            let mut tallies = outcome_ref.borrow_mut();
                            if result.is_ok() {
                                tallies.ok += 1;
                            } else {
                                tallies.failed += 1;
                            }
                        }
                        let batch_result = BatchResult {
                            project_name: name,
                            success: result.is_ok(),
                            message: result.unwrap_or_else(|e| e.to_string()),
                        };
                        if let Err(e) = app_for_worker.emit("batch-result", &batch_result) {
                            log::error!(
                                "failed to emit batch-result for {} batch: {}",
                                label_owned,
                                e
                            );
                        }
                    },
                );

                Ok(outcome.into_inner())
            },
        )
        .await;

    emit_batch_done(app, label);
    result
}

/// The repository set for a batch run, always derived from the database.
fn batch_paths(db: &Database, group_id: Option<&str>) -> Result<Vec<String>, AppError> {
    let projects = match group_id {
        Some(gid) => db.get_projects_in_group(gid)?,
        None => db.get_all_projects()?,
    };
    Ok(projects.iter().map(|p| p.path.clone()).collect())
}

/// The repository set for a filtered batch run, derived from the database and
/// then narrowed by each repository's own status.
fn batch_paths_filtered(
    db: &Database,
    group_id: Option<&str>,
    filter: StatusFilter,
) -> Result<Vec<String>, AppError> {
    let mut filtered = Vec::new();
    for path in batch_paths(db, group_id)? {
        let keep = match GitService::open_repo(&path) {
            Ok(repo) => match GitService::get_status(&repo) {
                Ok(s) => filter(&s),
                Err(_) => false,
            },
            Err(_) => false,
        };
        if keep {
            filtered.push(path);
        }
    }
    Ok(filtered)
}

fn behind_filter(s: &GitStatus) -> bool {
    s.behind > 0
}
fn ahead_filter(s: &GitStatus) -> bool {
    s.ahead > 0
}

/// Maps a batch label onto the operation kind that gates it. Fetching is
/// lock-only (it destroys nothing); every other batch mutates remote or local
/// history across many repositories and is therefore confirmation gated.
fn batch_kind_for_label(label: &str) -> OpKind {
    match label {
        "fetch" | "fetch_all" => OpKind::Fetch,
        "pull" | "pull_all" => OpKind::Batch(crate::services::op_manager::BatchKind::PullAll),
        "pull_behind" => OpKind::Batch(crate::services::op_manager::BatchKind::PullBehind),
        "push" | "push_all" => OpKind::Batch(crate::services::op_manager::BatchKind::PushAll),
        "push_ahead" => OpKind::Batch(crate::services::op_manager::BatchKind::PushAhead),
        _ => OpKind::Batch(crate::services::op_manager::BatchKind::SyncAll),
    }
}

/// Synchronous batch runner used by the tray. The `OpManager` is taken from
/// managed state so callers keep the historical signature.
pub(crate) fn run_batch_sync(
    app: &AppHandle,
    db: &Database,
    label: &str,
    group_id: Option<&str>,
    op: BatchOperation,
) -> Result<BatchOutcome, AppError> {
    let ops = app.state::<OpManager>().inner().clone();
    let paths = batch_paths(db, group_id)?;
    let kind = batch_kind_for_label(label);
    tauri::async_runtime::block_on(run_batch_locked(&ops, app, kind, label, paths, op))
}

#[tauri::command]
pub async fn fetch_all(
    app: AppHandle,
    db: State<'_, Database>,
    ops: State<'_, OpManager>,
    group_id: Option<String>,
) -> Result<(), AppError> {
    let paths = batch_paths(db.inner(), group_id.as_deref())?;
    run_batch_locked(
        &ops,
        &app,
        OpKind::Fetch,
        "fetch",
        paths,
        GitService::fetch_single,
    )
    .await
    .map(|_| ())
}

/// Auto-fetch all projects on launch. Skips recently fetched repos.
/// Runs in the background — does not block the UI.
#[tauri::command]
pub async fn git_auto_fetch_all(
    app: AppHandle,
    db: State<'_, Database>,
    ops: State<'_, OpManager>,
) -> Result<(), AppError> {
    let paths = batch_paths(db.inner(), None)?;
    if paths.is_empty() {
        let _ = app.emit("auto-fetch-done", 0u32);
        return Ok(());
    }

    let repos: Vec<std::path::PathBuf> = paths.iter().map(std::path::PathBuf::from).collect();
    let app_for_worker = app.clone();
    let paths_for_worker = paths.clone();
    // Fetching destroys nothing, so this is lock-only — it must not put a
    // confirmation dialog in front of the user on every launch.
    ops.run_multi_with_env(
        OpKind::Fetch,
        &repos,
        Arc::new(crate::services::op_manager::AppEnv::new(app.clone())),
        None,
        &paths,
        OP_TIMEOUT,
        false,
        move |_cancel| {
            let results = GitService::auto_fetch_all(&paths_for_worker);
            let count = results.len() as u32;
            for (name, result) in &results {
                if let Err(e) = result {
                    log::warn!("auto-fetch failed for {}: {}", name, e);
                }
            }
            let _ = app_for_worker.emit("auto-fetch-done", count);
            Ok(())
        },
    )
    .await
}

#[tauri::command]
pub async fn pull_all(
    app: AppHandle,
    db: State<'_, Database>,
    ops: State<'_, OpManager>,
    group_id: Option<String>,
) -> Result<(), AppError> {
    let paths = batch_paths(db.inner(), group_id.as_deref())?;
    run_batch_locked(
        &ops,
        &app,
        OpKind::Batch(crate::services::op_manager::BatchKind::PullAll),
        "pull",
        paths,
        GitService::pull_single,
    )
    .await
    .map(|_| ())
}

#[tauri::command]
pub async fn push_all(
    app: AppHandle,
    db: State<'_, Database>,
    ops: State<'_, OpManager>,
    group_id: Option<String>,
) -> Result<(), AppError> {
    let paths = batch_paths(db.inner(), group_id.as_deref())?;
    run_batch_locked(
        &ops,
        &app,
        OpKind::Batch(crate::services::op_manager::BatchKind::PushAll),
        "push",
        paths,
        GitService::push_single,
    )
    .await
    .map(|_| ())
}

#[tauri::command]
pub async fn pull_behind(
    app: AppHandle,
    db: State<'_, Database>,
    ops: State<'_, OpManager>,
    group_id: Option<String>,
) -> Result<(), AppError> {
    let paths = batch_paths_filtered(db.inner(), group_id.as_deref(), behind_filter)?;
    run_batch_locked(
        &ops,
        &app,
        OpKind::Batch(crate::services::op_manager::BatchKind::PullBehind),
        "pull_behind",
        paths,
        GitService::pull_single,
    )
    .await
    .map(|_| ())
}

#[tauri::command]
pub async fn push_ahead(
    app: AppHandle,
    db: State<'_, Database>,
    ops: State<'_, OpManager>,
    group_id: Option<String>,
) -> Result<(), AppError> {
    let paths = batch_paths_filtered(db.inner(), group_id.as_deref(), ahead_filter)?;
    run_batch_locked(
        &ops,
        &app,
        OpKind::Batch(crate::services::op_manager::BatchKind::PushAhead),
        "push_ahead",
        paths,
        GitService::push_single,
    )
    .await
    .map(|_| ())
}

// ── Sync operations ──────────────────────────────────────────────────────

#[tauri::command]
pub async fn sync_project(
    db: State<'_, Database>,
    path: String,
    window: tauri::WebviewWindow,
    app: AppHandle,
    notifications: State<'_, NotificationStore>,
    ops: State<'_, OpManager>,
) -> Result<String, AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    // GATE E2 (OPS-1): the previous implementation registered the operation in
    // the legacy `ActiveOps` map and then `?`-returned on failure, leaving a
    // stale entry and emitting no terminal event. Routing through `OpManager`
    // makes exactly one terminal event and a released lock unavoidable.
    let _canonical = validate_repo_path(&path)?;

    let path_clone = path.clone();
    let result = run_op_as(
        &ops,
        OpKind::Sync,
        path.clone(),
        &app,
        &window,
        &[],
        move |cancel| {
            let _canonical = validate_repo_path(&path_clone)?;

            // Step 1: Fetch
            GitService::fetch(&path_clone, Some(cancel.flag()))?;

            // Step 2: Check status to decide pull or push
            let repo = git2::Repository::open(&path_clone)
                .map_err(|e| AppError::Git(format!("Failed to open repo: {}", e)))?;
            let status = GitService::get_status(&repo)?;

            if status.behind > 0 {
                let msg = GitService::pull(&path_clone, Some(cancel.flag()))?;
                Ok(format!("Fetched and pulled: {}", msg))
            } else if status.ahead > 0 {
                let msg = GitService::push(&path_clone, None, false, Some(cancel.flag()))?;
                Ok(format!("Fetched and pushed: {}", msg))
            } else {
                Ok("Fetched: already up to date".to_string())
            }
        },
    )
    .await;

    match &result {
        Ok(msg) => emit_notification(&notifications, &path, "info", format!("Sync: {}", msg)),
        Err(e) => emit_notification(
            &notifications,
            &path,
            "error",
            format!("Sync failed: {}", e),
        ),
    }
    result
}

#[tauri::command]
pub async fn sync_all(
    app: AppHandle,
    db: State<'_, Database>,
    ops: State<'_, OpManager>,
    group_id: Option<String>,
) -> Result<(), AppError> {
    let paths = batch_paths(db.inner(), group_id.as_deref())?;
    run_batch_locked(
        &ops,
        &app,
        OpKind::Batch(crate::services::op_manager::BatchKind::SyncAll),
        "sync",
        paths,
        GitService::sync_single,
    )
    .await
    .map(|_| ())
}

// ── Cancellation ──────────────────────────────────────────────────────

#[tauri::command]
pub async fn cancel_git_op(
    id: u64,
    window: tauri::WebviewWindow,
    active_ops: State<'_, ActiveOps>,
    ops: State<'_, OpManager>,
) -> Result<crate::services::op_manager::CancelOutcome, AppError> {
    use crate::services::op_manager::CancelOutcome;

    // The requesting window is identified by the framework-injected webview
    // label — never by a renderer-supplied argument. Operations started by a
    // cancellable command are bound to that label, so a request from any other
    // window is refused with `not_owner` before anything is signalled.
    let owner = super::op_manager::window_owner_label(&window);
    let outcome = ops.cancel_owned(id, Some(&owner));

    // The legacy flag map (still used by the batch commands) is only touched
    // once the request has been authorised: flipping it before the ownership
    // check would let a foreign window stop a run it does not own.
    if matches!(
        outcome,
        CancelOutcome::Signalled | CancelOutcome::AlreadySignalled
    ) {
        if let Some(flag) = active_ops.get(&id) {
            flag.store(false, std::sync::atomic::Ordering::SeqCst);
        }
    }

    // The outcome is returned verbatim so the UI can tell "signalled" from
    // "already terminal", "not cancellable" or "not owner" instead of always
    // claiming success.
    Ok(outcome)
}

#[tauri::command]
pub async fn get_file_diff(
    db: State<'_, Database>,
    path: String,
    file_path: String,
    staged: Option<bool>,
) -> Result<String, AppError> {
    let path = validate_registered_repo_path(&db, &path)?
        .to_string_lossy()
        .to_string();
    let file_path = resolve_repo_relative(std::path::Path::new(&path), &file_path)?;
    tokio::task::spawn_blocking(move || {
        GitService::get_file_diff(&path, &file_path, staged.unwrap_or(false))
    })
    .await
    .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?
}

#[tauri::command]
pub async fn get_file_diff_stats(
    db: State<'_, Database>,
    path: String,
    file_path: String,
    staged: Option<bool>,
) -> Result<FileDiffStats, AppError> {
    let path = validate_registered_repo_path(&db, &path)?
        .to_string_lossy()
        .to_string();
    let file_path = resolve_repo_relative(std::path::Path::new(&path), &file_path)?;
    tokio::task::spawn_blocking(move || {
        let (additions, deletions) =
            GitService::get_file_diff_stats(&path, &file_path, staged.unwrap_or(false))?;
        Ok(FileDiffStats {
            additions,
            deletions,
        })
    })
    .await
    .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?
}

#[tauri::command]
pub async fn git_list_conflicts(
    db: State<'_, Database>,
    path: String,
) -> Result<Vec<String>, AppError> {
    let path = validate_registered_repo_path(&db, &path)?
        .to_string_lossy()
        .to_string();
    tokio::task::spawn_blocking(move || GitService::list_conflicts(&path))
        .await
        .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?
}

#[tauri::command]
pub async fn git_resolve_conflict(
    db: State<'_, Database>,
    path: String,
    file_path: String,
    resolution: String,
    app: AppHandle,
    ops: State<'_, OpManager>,
) -> Result<(), AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    // GATE E2: this runs `git checkout --ours|--theirs <file>` followed by
    // `git add <file>` on a renderer-supplied path, overwriting both the
    // worktree and the index. It is now confirmation gated, and the path is
    // confined to the repository and checked against the repository's own
    // conflict list before anything runs.
    let canonical = validate_repo_path(&path)?;
    let targets = conflict_file_target(&canonical, &file_path)?;
    let resolved = targets[0].clone();

    run_op(
        &ops,
        OpKind::ResolveConflict,
        path.clone(),
        &app,
        &targets,
        move |_cancel| match resolution.as_str() {
            "ours" => GitService::resolve_conflict_ours(&path, &resolved),
            "theirs" => GitService::resolve_conflict_theirs(&path, &resolved),
            other => Err(AppError::Git(format!("Unknown resolution: {}", other))),
        },
    )
    .await
}

#[tauri::command]
pub async fn git_abort_merge(
    db: State<'_, Database>,
    path: String,
    app: AppHandle,
    notifications: State<'_, NotificationStore>,
    ops: State<'_, OpManager>,
) -> Result<String, AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    run_repo_scoped_op(
        &ops,
        OpKind::AbortMerge,
        &path,
        &app,
        &notifications,
        "Merge abort",
        GitService::abort_merge,
    )
    .await
}

#[tauri::command]
pub async fn git_abort_cherry_pick(
    db: State<'_, Database>,
    path: String,
    app: AppHandle,
    notifications: State<'_, NotificationStore>,
    ops: State<'_, OpManager>,
) -> Result<String, AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    run_repo_scoped_op(
        &ops,
        OpKind::AbortCherryPick,
        &path,
        &app,
        &notifications,
        "Cherry-pick abort",
        GitService::abort_cherry_pick,
    )
    .await
}

#[tauri::command]
pub async fn git_merge_continue(
    db: State<'_, Database>,
    path: String,
    app: AppHandle,
    notifications: State<'_, NotificationStore>,
    ops: State<'_, OpManager>,
) -> Result<String, AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    run_repo_scoped_op(
        &ops,
        OpKind::MergeContinue,
        &path,
        &app,
        &notifications,
        "Merge continue",
        GitService::merge_continue,
    )
    .await
}

#[tauri::command]
pub async fn git_cherry_pick_continue(
    db: State<'_, Database>,
    path: String,
    app: AppHandle,
    notifications: State<'_, NotificationStore>,
    ops: State<'_, OpManager>,
) -> Result<String, AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    run_repo_scoped_op(
        &ops,
        OpKind::CherryPickContinue,
        &path,
        &app,
        &notifications,
        "Cherry-pick continue",
        GitService::cherry_pick_continue,
    )
    .await
}

#[tauri::command]
pub async fn git_clean_preview(
    db: State<'_, Database>,
    path: String,
    include_ignored: Option<bool>,
) -> Result<Vec<String>, AppError> {
    let path = validate_registered_repo_path(&db, &path)?
        .to_string_lossy()
        .to_string();
    tokio::task::spawn_blocking(move || {
        GitService::preview_clean(&path, include_ignored.unwrap_or(false))
    })
    .await
    .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?
}

#[tauri::command]
pub async fn git_clean_execute(
    db: State<'_, Database>,
    path: String,
    include_ignored: Option<bool>,
    app: AppHandle,
    ops: State<'_, OpManager>,
) -> Result<Vec<String>, AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    // GATE E2: this used to pass an empty target list, which `validate_targets`
    // rejects before the confirmation gate — the command failed closed and could
    // never run. The affected files now come from the same backend preview the
    // user was shown.
    let canonical = validate_repo_path(&path)?;
    let targets = clean_targets(&canonical, include_ignored.unwrap_or(false))?;

    let path_for_fn = path.clone();
    run_op(
        &ops,
        OpKind::Clean,
        path.clone(),
        &app,
        &targets,
        move |_cancel| GitService::execute_clean(&path_for_fn, include_ignored.unwrap_or(false)),
    )
    .await
}

#[tauri::command]
pub async fn git_create_patch(
    db: State<'_, Database>,
    path: String,
    commit_hash: String,
) -> Result<String, AppError> {
    let path = validate_registered_repo_path(&db, &path)?
        .to_string_lossy()
        .to_string();
    tokio::task::spawn_blocking(move || GitService::create_patch(&path, &commit_hash))
        .await
        .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?
}

#[tauri::command]
pub async fn git_check_patch(
    db: State<'_, Database>,
    path: String,
    patch_content: String,
) -> Result<String, AppError> {
    let path = validate_registered_repo_path(&db, &path)?
        .to_string_lossy()
        .to_string();
    tokio::task::spawn_blocking(move || GitService::check_patch(&path, &patch_content))
        .await
        .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?
}

#[tauri::command]
pub async fn git_apply_patch(
    db: State<'_, Database>,
    path: String,
    patch_content: String,
    app: AppHandle,
    ops: State<'_, OpManager>,
) -> Result<String, AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    // GATE E2: applying a patch rewrites worktree content and can create
    // conflicts, so it is confirmation gated. The affected files are the paths
    // named by the patch itself, never an empty list.
    let canonical = validate_repo_path(&path)?;
    let targets = patch_targets(&canonical, &patch_content)?;

    run_op(
        &ops,
        OpKind::ApplyPatch,
        path.clone(),
        &app,
        &targets,
        move |_cancel| GitService::apply_patch(&path, &patch_content),
    )
    .await
}

#[tauri::command]
pub async fn git_bisect_start(
    db: State<'_, Database>,
    path: String,
    good: String,
    bad: String,
    app: AppHandle,
    ops: State<'_, OpManager>,
) -> Result<BisectState, AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    // GATE E2: `bisect start` checks out commits and moves HEAD, so it is
    // confirmation gated on the two revisions it was given.
    let canonical = validate_repo_path(&path)?;
    let mut targets = commit_target(&canonical, &good)?;
    targets.extend(commit_target(&canonical, &bad)?);

    run_op(
        &ops,
        OpKind::BisectStart,
        path.clone(),
        &app,
        &targets,
        move |_cancel| GitService::bisect_start(&path, &good, &bad),
    )
    .await
}

#[tauri::command]
pub async fn git_bisect_good(
    db: State<'_, Database>,
    path: String,
    app: AppHandle,
    ops: State<'_, OpManager>,
) -> Result<BisectState, AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    let canonical = validate_repo_path(&path)?;
    let targets = repo_scope(&canonical);
    run_op(
        &ops,
        OpKind::BisectGood,
        path.clone(),
        &app,
        &targets,
        move |_cancel| GitService::bisect_good(&path),
    )
    .await
}

#[tauri::command]
pub async fn git_bisect_bad(
    db: State<'_, Database>,
    path: String,
    app: AppHandle,
    ops: State<'_, OpManager>,
) -> Result<BisectState, AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    let canonical = validate_repo_path(&path)?;
    let targets = repo_scope(&canonical);
    run_op(
        &ops,
        OpKind::BisectBad,
        path.clone(),
        &app,
        &targets,
        move |_cancel| GitService::bisect_bad(&path),
    )
    .await
}

#[tauri::command]
pub async fn git_bisect_reset(
    db: State<'_, Database>,
    path: String,
    app: AppHandle,
    ops: State<'_, OpManager>,
) -> Result<(), AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    // GATE E2: `bisect reset` runs `git reset --hard`, discarding uncommitted
    // work, so it is confirmation gated.
    let canonical = validate_repo_path(&path)?;
    let targets = repo_scope(&canonical);
    run_op(
        &ops,
        OpKind::BisectReset,
        path.clone(),
        &app,
        &targets,
        move |_cancel| GitService::bisect_reset(&path),
    )
    .await
}

#[tauri::command]
pub async fn git_bisect_status(
    db: State<'_, Database>,
    path: String,
) -> Result<Option<BisectState>, AppError> {
    let path = validate_registered_repo_path(&db, &path)?
        .to_string_lossy()
        .to_string();
    tokio::task::spawn_blocking(move || GitService::bisect_status(&path))
        .await
        .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?
}

#[tauri::command]
pub async fn git_log(
    db: State<'_, Database>,
    path: String,
    max_count: Option<usize>,
) -> Result<Vec<LogEntry>, AppError> {
    let path = validate_registered_repo_path(&db, &path)?
        .to_string_lossy()
        .to_string();
    tokio::task::spawn_blocking(move || GitService::get_commit_log(&path, max_count))
        .await
        .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?
}

#[tauri::command]
pub async fn git_file_history(
    db: State<'_, Database>,
    path: String,
    file_path: String,
    max_count: Option<usize>,
) -> Result<Vec<FileCommitEntry>, AppError> {
    let path = validate_registered_repo_path(&db, &path)?
        .to_string_lossy()
        .to_string();
    let file_path = resolve_repo_relative(std::path::Path::new(&path), &file_path)?;
    tokio::task::spawn_blocking(move || GitService::file_history(&path, &file_path, max_count))
        .await
        .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?
}
#[tauri::command]
pub async fn blame_file(
    db: State<'_, Database>,
    path: String,
    file_path: String,
) -> Result<Vec<BlameLine>, AppError> {
    let path = validate_registered_repo_path(&db, &path)?
        .to_string_lossy()
        .to_string();
    let file_path = resolve_repo_relative(std::path::Path::new(&path), &file_path)?;
    tokio::task::spawn_blocking(move || GitService::blame_file(&path, &file_path))
        .await
        .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?
}

// ── Worktree management ──────────────────────────────────────────────────

#[tauri::command]
pub async fn git_list_worktrees(
    db: State<'_, Database>,
    path: String,
) -> Result<Vec<WorktreeInfo>, AppError> {
    let path = validate_registered_repo_path(&db, &path)?
        .to_string_lossy()
        .to_string();
    tokio::task::spawn_blocking(move || GitService::list_worktrees(&path))
        .await
        .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?
}

#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn git_add_worktree(
    db: State<'_, Database>,
    path: String,
    name: String,
    branch: Option<String>,
    create_branch: Option<bool>,
    app: AppHandle,
    notifications: State<'_, NotificationStore>,
    ops: State<'_, OpManager>,
) -> Result<WorktreeInfo, AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    let name_for_notification = name.clone();
    let path_fn = path.clone();
    let result = run_op(
        &ops,
        OpKind::AddWorktree,
        path.clone(),
        &app,
        &[],
        move |_cancel| {
            GitService::add_worktree(
                &path_fn,
                &name,
                branch.as_deref(),
                create_branch.unwrap_or(false),
            )
        },
    )
    .await;

    match &result {
        Ok(_) => emit_notification(
            &notifications,
            &path,
            "info",
            format!("Worktree '{}' created", name_for_notification),
        ),
        Err(e) => emit_notification(
            &notifications,
            &path,
            "error",
            format!("Worktree creation failed: {}", e),
        ),
    }
    result
}

#[tauri::command]
pub async fn git_remove_worktree(
    db: State<'_, Database>,
    path: String,
    name: String,
    app: AppHandle,
    ops: State<'_, OpManager>,
    notifications: State<'_, NotificationStore>,
) -> Result<(), AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    let display = name.clone();
    let targets = vec![name.clone()];
    let result = {
        let path_clone = path.clone();
        let name_clone = name.clone();
        // `GitService::remove_worktree` takes no cancel flag — non-cancellable.
        run_op_opts(
            &ops,
            &app,
            crate::services::op_manager::RunOptions::new(OpKind::RemoveWorktree, path.clone())
                .targets(&targets)
                .timeout(OP_TIMEOUT)
                .non_cancellable(),
            move |_cancel| GitService::remove_worktree(&path_clone, &name_clone),
        )
        .await
    };
    match &result {
        Ok(_) => emit_notification(
            &notifications,
            &path,
            "info",
            format!("Worktree '{}' removed", display),
        ),
        Err(e) => emit_notification(
            &notifications,
            &path,
            "error",
            format!("Worktree removal failed: {}", e),
        ),
    }
    result
}

#[tauri::command]
pub async fn git_prune_worktrees(
    db: State<'_, Database>,
    path: String,
    app: AppHandle,
    notifications: State<'_, NotificationStore>,
    ops: State<'_, OpManager>,
) -> Result<Vec<String>, AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    // GATE E2: pruning deletes worktree administrative entries, so it is
    // confirmation gated and its targets come from the repository's own
    // prunable-worktree list.
    let canonical = validate_repo_path(&path)?;
    let targets = prunable_worktree_targets(&canonical)?;

    let path_fn = path.clone();
    let result = run_op(
        &ops,
        OpKind::PruneWorktrees,
        path.clone(),
        &app,
        &targets,
        move |_cancel| GitService::prune_worktrees(&path_fn),
    )
    .await;

    match &result {
        Ok(pruned) => {
            if !pruned.is_empty() {
                emit_notification(
                    &notifications,
                    &path,
                    "info",
                    format!("Pruned {} worktree(s)", pruned.len()),
                );
            }
        }
        Err(e) => emit_notification(
            &notifications,
            &path,
            "error",
            format!("Worktree prune failed: {}", e),
        ),
    }
    result
}

// ── Submodule management ───────────────────────────────────────────────

#[tauri::command]
pub async fn git_list_submodules(
    db: State<'_, Database>,
    path: String,
) -> Result<Vec<SubmoduleInfo>, AppError> {
    let path = validate_registered_repo_path(&db, &path)?
        .to_string_lossy()
        .to_string();
    tokio::task::spawn_blocking(move || GitService::list_submodules(&path))
        .await
        .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?
}

#[tauri::command]
pub async fn git_update_submodule(
    db: State<'_, Database>,
    path: String,
    name: String,
    app: AppHandle,
    notifications: State<'_, NotificationStore>,
    ops: State<'_, OpManager>,
) -> Result<String, AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    let display = name.clone();
    let path_fn = path.clone();
    let result = run_op(
        &ops,
        OpKind::UpdateSubmodule,
        path.clone(),
        &app,
        &[],
        move |_cancel| GitService::update_submodule(&path_fn, &name),
    )
    .await;

    match &result {
        Ok(_) => emit_notification(
            &notifications,
            &path,
            "info",
            format!("Submodule '{}' updated", display),
        ),
        Err(e) => emit_notification(
            &notifications,
            &path,
            "error",
            format!("Submodule update failed: {}", e),
        ),
    }
    result
}

#[tauri::command]
pub async fn git_init_submodules(
    db: State<'_, Database>,
    path: String,
    app: AppHandle,
    notifications: State<'_, NotificationStore>,
    ops: State<'_, OpManager>,
) -> Result<String, AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    let path_fn = path.clone();
    let result = run_op(
        &ops,
        OpKind::InitSubmodules,
        path.clone(),
        &app,
        &[],
        move |_cancel| GitService::init_submodules(&path_fn),
    )
    .await;

    match &result {
        Ok(_) => emit_notification(
            &notifications,
            &path,
            "info",
            "Submodules initialized".to_string(),
        ),
        Err(e) => emit_notification(
            &notifications,
            &path,
            "error",
            format!("Submodule init failed: {}", e),
        ),
    }
    result
}

// ── Branch health ─────────────────────────────────────────────────────

#[tauri::command]
pub async fn analyze_branch_health(
    db: State<'_, Database>,
    path: String,
) -> Result<BranchHealthReport, AppError> {
    let path = validate_registered_repo_path(&db, &path)?
        .to_string_lossy()
        .to_string();
    tokio::task::spawn_blocking(move || GitService::analyze_branch_health(&path))
        .await
        .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?
}

#[tauri::command]
pub async fn delete_merged_branches(
    db: State<'_, Database>,
    path: String,
    branches: Vec<String>,
    app: AppHandle,
    ops: State<'_, OpManager>,
) -> Result<Vec<BatchResult>, AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    // GATE E2: the affected set used to be the renderer's list verbatim. It is
    // now validated against the repository's own merged-branch set, so a
    // renderer cannot name the current branch or an unmerged branch.
    let canonical = validate_repo_path(&path)?;
    let derived = merged_branch_targets(&canonical)?;
    let targets: Vec<String> = if branches.is_empty() {
        derived.clone()
    } else {
        for branch in &branches {
            if !derived.contains(branch) {
                return Err(AppError::NotFound(format!(
                    "Branch '{}' is not a merged local branch in this repository",
                    branch
                )));
            }
        }
        branches.clone()
    };
    let to_delete = targets.clone();
    let path_for_fn = path.clone();
    // `GitService::delete_merged_branches` takes no cancel flag — non-cancellable.
    run_op_opts(
        &ops,
        &app,
        crate::services::op_manager::RunOptions::new(OpKind::DeleteMergedBranches, path.clone())
            .targets(&targets)
            .timeout(OP_TIMEOUT)
            .non_cancellable(),
        move |_cancel| {
            let results = GitService::delete_merged_branches(&path_for_fn, &to_delete);
            Ok(results
                .into_iter()
                .map(|(name, result)| BatchResult {
                    project_name: name,
                    success: result.is_ok(),
                    message: result.unwrap_or_else(|e| e.to_string()),
                })
                .collect())
        },
    )
    .await
}

// ── Branch comparison ─────────────────────────────────────────────────

#[tauri::command]
pub async fn git_squash_commits(
    db: State<'_, Database>,
    path: String,
    n: usize,
    message: Option<String>,
    app: AppHandle,
    ops: State<'_, OpManager>,
) -> Result<MergeResult, AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    // GATE E2: squashing rewrites the last `n` commits, so it is confirmation
    // gated on the commit ids that will actually be rewritten.
    let canonical = validate_repo_path(&path)?;
    let targets = commit_range_targets(&canonical, n)?;
    run_op(
        &ops,
        OpKind::Squash,
        path.clone(),
        &app,
        &targets,
        move |_cancel| GitService::squash_last_n(&path, n, message.as_deref()),
    )
    .await
}

#[tauri::command]
pub async fn git_compare_branches(
    db: State<'_, Database>,
    path: String,
    branch_a: String,
    branch_b: String,
) -> Result<BranchCompareResult, AppError> {
    let path = validate_registered_repo_path(&db, &path)?
        .to_string_lossy()
        .to_string();
    tokio::task::spawn_blocking(move || GitService::compare_branches(&path, &branch_a, &branch_b))
        .await
        .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?
}

#[tauri::command]
pub async fn git_quick_diff_all(
    db: State<'_, Database>,
) -> Result<Vec<ProjectDiffSummary>, AppError> {
    let db = db.inner().clone();
    tokio::task::spawn_blocking(move || -> Result<Vec<ProjectDiffSummary>, AppError> {
        let projects = db.get_all_projects()?;
        let mut summaries = Vec::new();

        for project in &projects {
            let repo = match git2::Repository::open(&project.path) {
                Ok(r) => r,
                Err(_) => continue,
            };
            let status = match GitService::get_status(&repo) {
                Ok(s) => s,
                Err(_) => continue,
            };
            let total_changes = status.modified + status.staged + status.untracked;
            if total_changes == 0 {
                continue;
            }

            let files = match GitService::get_file_list(&project.path) {
                Ok(f) => f,
                Err(_) => continue,
            };

            let file_names: Vec<String> = files.iter().take(20).map(|f| f.path.clone()).collect();
            let files_changed = files.len();

            // Approximate additions/deletions from file count (lightweight)
            let additions = status.staged as usize + status.untracked as usize;
            let deletions = status.modified as usize;

            let current_branch = repo
                .head()
                .ok()
                .and_then(|h| h.shorthand().map(|s| s.to_string()))
                .unwrap_or_else(|| "unknown".to_string());

            summaries.push(ProjectDiffSummary {
                project_name: project
                    .alias
                    .clone()
                    .unwrap_or_else(|| project.name.clone()),
                project_id: project.id.clone(),
                path: project.path.clone(),
                additions,
                deletions,
                files_changed,
                files: file_names,
                current_branch,
            });
        }

        // Sort by most changes first
        summaries.sort_by(|a, b| {
            let a_total = a.files_changed + a.additions + a.deletions;
            let b_total = b.files_changed + b.additions + b.deletions;
            b_total.cmp(&a_total)
        });

        Ok(summaries)
    })
    .await
    .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?
}

#[tauri::command]
pub async fn get_project_stats(
    db: State<'_, Database>,
    path: String,
) -> Result<ProjectStats, AppError> {
    let path = validate_registered_repo_path(&db, &path)?
        .to_string_lossy()
        .to_string();
    tokio::task::spawn_blocking(move || GitService::get_project_stats(&path))
        .await
        .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?
}

// ── Gitignore management ──────────────────────────────────────────────

#[derive(Clone, serde::Serialize)]
pub struct GitignoreTemplate {
    pub name: String,
    pub content: String,
}

#[tauri::command]
pub async fn get_gitignore(
    db: State<'_, Database>,
    path: String,
) -> Result<Option<String>, AppError> {
    // GATE E2: this read an unvalidated renderer path, so it could disclose the
    // contents of `<anywhere>/.gitignore`. Validate it exactly as
    // `save_gitignore` does, and refuse to follow a symlinked `.gitignore`
    // (which would disclose an arbitrary file such as ~/.ssh/authorized_keys).
    let canonical = validate_registered_repo_path(&db, &path)?;
    let gitignore_path = canonical.join(".gitignore");
    match read_regular_file_no_follow(&gitignore_path) {
        Ok(content) => Ok(Some(content)),
        Err(AppError::NotFound(_)) => Ok(None),
        Err(e) => Err(e),
    }
}

// ── index.lock diagnostic (read-only) ────────────────────────────────
//
// P0-2: Git Switcher never deletes, renames or truncates `.git/index.lock`.
// An external Git client (IDE, terminal, hook, `GIT_DIR=/repo/.git git ...`)
// is invisible to any process-name/argv scan, so an automated "stale lock"
// removal can race with a live writer and corrupt the index. This command is
// a pure diagnostic that explains the manual recovery procedure instead.

/// Report the repository's `index.lock` without modifying anything.
#[tauri::command]
pub async fn git_index_lock_status(
    db: State<'_, Database>,
    path: String,
) -> Result<crate::services::git_service::IndexLockDiagnostic, AppError> {
    let canonical = validate_registered_repo_path(&db, &path)?;
    tokio::task::spawn_blocking(move || GitService::index_lock_status(&canonical.to_string_lossy()))
        .await
        .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?
}

#[tauri::command]
pub async fn save_gitignore(
    app: AppHandle,
    ops: State<'_, OpManager>,
    db: State<'_, Database>,
    path: String,
    content: String,
) -> Result<(), AppError> {
    // Without this check the renderer-supplied `path` could write a `.gitignore`
    // into any directory on the filesystem.
    let canonical = validate_registered_repo_path(&db, &path)?;
    // P1: a repository mutation, so it runs under the per-repository OpManager
    // lock instead of racing a concurrent git operation. It is a fast local
    // write, hence non-cancellable (see `OpKind::cancellation_class`).
    run_op(
        &ops,
        OpKind::SaveGitignore,
        canonical.to_string_lossy().to_string(),
        &app,
        &[],
        move |_cancel| {
            // Atomic replace that never follows a symlink planted at the final
            // component: the temp file is renamed over the directory entry, so
            // the write can only ever create/replace `.gitignore` inside this
            // repository.
            write_file_atomically_no_follow(&canonical.join(".gitignore"), &content)
        },
    )
    .await
}

#[tauri::command]
pub async fn get_gitignore_templates() -> Result<Vec<GitignoreTemplate>, AppError> {
    Ok(vec![
        GitignoreTemplate {
            name: "Node.js".to_string(),
            content: "\
node_modules/
dist/
build/
.env
.env.local
.env.*.local
npm-debug.log*
yarn-debug.log*
yarn-error.log*
pnpm-debug.log*
.npm
.eslintcache
*.tsbuildinfo
.next/
.nuxt/
.cache/
coverage/
"
            .to_string(),
        },
        GitignoreTemplate {
            name: "Rust".to_string(),
            content: "\
/target/
Cargo.lock
**/*.rs.bk
*.pdb
.idea/
.vscode/
*.swp
*.swo
"
            .to_string(),
        },
        GitignoreTemplate {
            name: "Python".to_string(),
            content: "\
__pycache__/
*.py[cod]
*$py.class
*.egg-info/
dist/
build/
.eggs/
*.egg
.venv/
venv/
.env
.mypy_cache/
.pytest_cache/
.ruff_cache/
.tox/
.coverage
htmlcov/
*.log
"
            .to_string(),
        },
        GitignoreTemplate {
            name: "macOS".to_string(),
            content: "\
.DS_Store
.AppleDouble
.LSOverride
._*
.Spotlight-V100
.Trashes
.fseventsd
.TemporaryItems
.VolumeIcon.icns
.com.apple.timemachine.donotpresent
.AppleDB
.AppleDesktop
Network Trash Folder
Temporary Items
.apdisk
"
            .to_string(),
        },
        GitignoreTemplate {
            name: "IDE / Editor".to_string(),
            content: "\
.vscode/
!.vscode/settings.json
!.vscode/tasks.json
!.vscode/launch.json
!.vscode/extensions.json
.idea/
*.suo
*.ntvs*
*.njsproj
*.sln
*.sw?
*~
*.swp
*.swo
.project
.classpath
.settings/
*.iml
out/
"
            .to_string(),
        },
        GitignoreTemplate {
            name: "Go".to_string(),
            content: "\
*.exe
*.exe~
*.dll
*.so
*.dylib
*.test
*.out
vendor/
go.work
go.work.sum
"
            .to_string(),
        },
        GitignoreTemplate {
            name: "Java / Kotlin".to_string(),
            content: "\
*.class
*.jar
*.war
*.ear
*.nar
.gradle/
build/
!gradle/wrapper/gradle-wrapper.jar
.settings/
.classpath
.project
.idea/
*.iml
out/
target/
*.log
"
            .to_string(),
        },
    ])
}

#[tauri::command]
pub async fn git_get_reflog(
    db: State<'_, Database>,
    path: String,
    max_count: Option<usize>,
) -> Result<Vec<ReflogEntry>, AppError> {
    let path = validate_registered_repo_path(&db, &path)?
        .to_string_lossy()
        .to_string();
    tokio::task::spawn_blocking(move || GitService::get_reflog(&path, max_count))
        .await
        .map_err(|e| AppError::Other(format!("Task failed: {}", e)))?
}

#[tauri::command]
pub async fn git_checkout_commit(
    db: State<'_, Database>,
    path: String,
    hash: String,
    app: AppHandle,
    ops: State<'_, OpManager>,
) -> Result<(), AppError> {
    // F-6: a renderer-supplied repository must be a registered project.
    let _authorized_root = validate_registered_repo_path(&db, &path)?;
    // GATE E2: checking a commit out moves HEAD and rewrites the worktree, so
    // it is confirmation gated on the commit id resolved from repository state.
    let canonical = validate_repo_path(&path)?;
    let targets = commit_target(&canonical, &hash)?;
    run_op(
        &ops,
        OpKind::CheckoutCommit,
        path.clone(),
        &app,
        &targets,
        move |_cancel| GitService::checkout_commit(&path, &hash),
    )
    .await
}

// ── Archive export ────────────────────────────────────────────────────
//
// P0-1: the renderer no longer supplies an output path. The backend opens a
// native save dialog, validates the chosen destination, generates the archive
// into a private temporary directory *inside* the destination directory, and
// only then publishes it — with an explicit overwrite consent and an identity
// re-check so a file swapped after selection is never clobbered.

/// Identity of a file observed when the user selected it. Used to prove the
/// destination has not been replaced between selection and publication.
#[derive(Clone, Debug)]
struct FileIdentity {
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[allow(dead_code)]
    len: u64,
    #[allow(dead_code)]
    modified: Option<std::time::SystemTime>,
}

impl FileIdentity {
    fn of(meta: &std::fs::Metadata) -> Self {
        Self {
            #[cfg(unix)]
            dev: {
                use std::os::unix::fs::MetadataExt;
                meta.dev()
            },
            #[cfg(unix)]
            ino: {
                use std::os::unix::fs::MetadataExt;
                meta.ino()
            },
            len: meta.len(),
            modified: meta.modified().ok(),
        }
    }

    fn matches(&self, meta: &std::fs::Metadata) -> bool {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            self.dev == meta.dev() && self.ino == meta.ino()
        }
        #[cfg(not(unix))]
        {
            self.len == meta.len() && self.modified == meta.modified().ok()
        }
    }
}

/// A destination that passed validation. `existing` carries the identity of an
/// already-present file so overwriting it needs explicit consent *and* proof
/// that it is still the same file at publication time.
#[derive(Debug)]
struct ArchiveDestination {
    path: std::path::PathBuf,
    existing: Option<FileIdentity>,
}

/// Export the repository at `path` to an archive the user picks in a
/// **backend-owned native save dialog**.
///
/// Returns `Ok(None)` when the user cancels the dialog. The renderer cannot
/// name the destination: `create_archive` takes no output-path argument at all,
/// so a compromised webview can only cancel the dialog.
#[tauri::command]
pub async fn create_archive(
    app: tauri::AppHandle,
    db: State<'_, Database>,
    path: String,
    format: String,
    ref_name: Option<String>,
) -> Result<Option<String>, AppError> {
    if format != "zip" && format != "tar.gz" {
        return Err(AppError::Other(format!(
            "Unsupported archive format: {}",
            format
        )));
    }

    let canonical_repo = validate_registered_repo_path(&db, &path)?;

    let ref_to_use = ref_name.unwrap_or_else(|| "HEAD".to_string());
    let suggested = suggested_archive_name(&canonical_repo, &ref_to_use, &format);

    let Some(picked) = pick_archive_destination(&app, &format, &suggested, &canonical_repo).await?
    else {
        return Ok(None);
    };

    let dest = validate_archive_destination(&picked.to_string_lossy(), &canonical_repo)?;

    // Existing destination: ask for explicit, native overwrite consent. The
    // save panel also warns, but that consent is not observable by the backend,
    // so we require our own.
    let overwrite = match dest.existing.clone() {
        None => None,
        Some(identity) => {
            let body = crate::i18n::tl(
                "backend.archive.overwriteBody",
                &[("path", &dest.path.to_string_lossy())],
            );
            let confirmed = crate::commands::op_manager::show_native_confirm(
                &app,
                &crate::i18n::tl("backend.archive.overwriteTitle", &[]),
                &body,
            )
            .await?;
            if !confirmed {
                return Err(AppError::Cancelled);
            }
            Some(identity)
        }
    };

    let repo = path.clone();
    let dest_path = dest.path.clone();
    let format_for_task = format.clone();
    let ref_for_task = ref_to_use.clone();
    tokio::task::spawn_blocking(move || {
        generate_and_publish_archive(
            &repo,
            &format_for_task,
            &ref_for_task,
            &dest_path,
            overwrite,
        )
    })
    .await
    .map_err(|e| AppError::Other(format!("Task failed: {}", e)))??;

    Ok(Some(dest.path.to_string_lossy().to_string()))
}

/// Ask for the archive destination with a native save dialog owned by the
/// backend. Mirrors `projects::pick_json_path`: the renderer can cancel but
/// cannot redirect the result.
async fn pick_archive_destination(
    app: &tauri::AppHandle,
    format: &str,
    suggested: &str,
    canonical_repo: &std::path::Path,
) -> Result<Option<std::path::PathBuf>, AppError> {
    use tauri_plugin_dialog::DialogExt;
    let (tx, rx) = tokio::sync::oneshot::channel();
    let mut dialog = app.dialog().file();
    dialog = if format == "zip" {
        dialog.add_filter("ZIP", &["zip"])
    } else {
        dialog.add_filter("TAR.GZ", &["tar.gz", "tgz"])
    };
    let start_dir = dirs::download_dir()
        .filter(|dir| dir.is_dir())
        .or_else(|| canonical_repo.parent().map(|p| p.to_path_buf()));
    if let Some(dir) = start_dir {
        dialog = dialog.set_directory(dir);
    }
    dialog
        .set_file_name(suggested.to_string())
        .save_file(move |picked| {
            let _ = tx.send(picked);
        });
    let picked = rx.await.ok().flatten();
    match picked {
        Some(path) => path
            .into_path()
            .map(Some)
            .map_err(|e| AppError::Other(format!("Invalid path: {}", e))),
        None => Ok(None),
    }
}

fn suggested_archive_name(repo: &std::path::Path, ref_name: &str, format: &str) -> String {
    let sanitize = |value: &str| -> String {
        let cleaned: String = value
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '-'
                }
            })
            .collect();
        if cleaned.is_empty() {
            "repository".to_string()
        } else {
            cleaned
        }
    };
    let repo_name = repo
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("repository");
    let extension = if format == "zip" { "zip" } else { "tar.gz" };
    format!(
        "{}-{}.{}",
        sanitize(repo_name),
        sanitize(ref_name),
        extension
    )
}

/// Validate a destination that came from the native dialog.
///
/// Rules: absolute, no `..`, parent must exist and be a directory, the parent
/// must not be redirected by a symlinked ancestor (macOS firmlinks such as
/// `/tmp` → `/private/tmp` are the sole exception), the final component must
/// not be a symlink or directory, and the result must not land inside `.git`.
fn validate_archive_destination(
    output_path: &str,
    canonical_repo: &std::path::Path,
) -> Result<ArchiveDestination, AppError> {
    let raw = std::path::Path::new(output_path);
    if output_path.trim().is_empty() {
        return Err(AppError::Other(
            "Archive output path must not be empty".to_string(),
        ));
    }
    if !raw.is_absolute() {
        return Err(AppError::Other(format!(
            "Archive output path must be absolute: {}",
            output_path
        )));
    }
    if raw
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(AppError::Other(format!(
            "Archive output path must not contain '..': {}",
            output_path
        )));
    }

    let file_name = raw
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty() && *n != "." && *n != "..")
        .ok_or_else(|| {
            AppError::Other(format!(
                "Archive output path must name a file: {}",
                output_path
            ))
        })?;
    if file_name.contains('/') || file_name.contains('\0') {
        return Err(AppError::Other(format!(
            "Archive output path has an invalid file name: {}",
            output_path
        )));
    }

    let parent = raw.parent().ok_or_else(|| {
        AppError::Other(format!(
            "Archive output path has no parent directory: {}",
            output_path
        ))
    })?;
    // Canonicalizing the parent resolves symlinks, so the write cannot be
    // redirected by a planted directory symlink. We additionally reject a
    // parent that only resolves because an ancestor is a symlink.
    let canonical_parent = std::fs::canonicalize(parent).map_err(|e| {
        AppError::Other(format!(
            "Archive output directory '{}' does not exist or is not accessible: {}",
            parent.display(),
            e
        ))
    })?;
    if !canonical_parent.is_dir() {
        return Err(AppError::Other(format!(
            "Archive output parent '{}' is not a directory",
            canonical_parent.display()
        )));
    }
    if parent_redirects_via_symlink(parent, &canonical_parent) {
        return Err(AppError::Other(format!(
            "Archive output directory '{}' escapes through a symlinked directory",
            parent.display()
        )));
    }

    let resolved = canonical_parent.join(file_name);
    let mut existing = None;
    match std::fs::symlink_metadata(&resolved) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(AppError::Other(format!(
                    "Archive output '{}' is a symlink; refusing to write through it",
                    resolved.display()
                )));
            }
            if meta.is_dir() {
                return Err(AppError::Other(format!(
                    "Archive output '{}' is a directory",
                    resolved.display()
                )));
            }
            if !meta.is_file() {
                return Err(AppError::Other(format!(
                    "Archive output '{}' is not a regular file",
                    resolved.display()
                )));
            }
            existing = Some(FileIdentity::of(&meta));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(AppError::Io(e)),
    }

    // Never let an archive clobber git's own state.
    let git_dir = std::fs::canonicalize(canonical_repo.join(".git"))
        .unwrap_or_else(|_| canonical_repo.join(".git"));
    if resolved.starts_with(&git_dir) {
        return Err(AppError::Other(format!(
            "Archive output '{}' is inside the repository's .git directory",
            resolved.display()
        )));
    }

    Ok(ArchiveDestination {
        path: resolved,
        existing,
    })
}

/// True when `canonical` differs from the lexical `parent` for any reason other
/// than macOS firmlink resolution (`/tmp`, `/var`, `/etc` → `/private/...`).
fn parent_redirects_via_symlink(parent: &std::path::Path, canonical: &std::path::Path) -> bool {
    if parent == canonical {
        return false;
    }
    if let Ok(relative) = parent.strip_prefix(std::path::MAIN_SEPARATOR_STR) {
        if !relative.as_os_str().is_empty() {
            let firmlinked = std::path::Path::new("/private").join(relative);
            if canonical == firmlinked {
                return false;
            }
        }
    }
    true
}

/// Generate the archive into a private staging directory inside the
/// destination directory and publish it atomically.
///
/// * No destination existed when it was selected → `hard_link` publishes
///   without ever replacing a file that appeared in the meantime (EEXIST).
/// * The user consented to overwrite an existing file → the file identity is
///   re-checked immediately before the atomic `rename`, so a swapped file is
///   never clobbered.
///
/// The staging `TempDir` removes every incomplete artifact on all failure
/// paths (drop guard).
fn generate_and_publish_archive(
    repo: &str,
    format: &str,
    ref_name: &str,
    destination: &std::path::Path,
    overwrite: Option<FileIdentity>,
) -> Result<(), AppError> {
    let parent = destination.parent().ok_or_else(|| {
        AppError::Other("archive destination has no parent directory".to_string())
    })?;
    // Mode 0700 and same filesystem: the archive is generated where it will be
    // published, so the publish is an atomic rename, and no other local user
    // can plant a symlink in the staging directory.
    let temp_dir = tempfile::Builder::new()
        .prefix(".git-switcher-archive-")
        .tempdir_in(parent)
        .map_err(|e| {
            AppError::Other(format!(
                "Failed to create a temporary directory in '{}': {}",
                parent.display(),
                e
            ))
        })?;
    let extension = if format == "zip" { "zip" } else { "tar.gz" };
    let temp_file = temp_dir.path().join(format!("archive.{}", extension));
    let temp_file_str = temp_file.to_string_lossy().to_string();

    // Route through the shared git runner: anti-hang env, timeout, contextual errors.
    GitService::run_cli(
        repo,
        &[
            "archive",
            "--format",
            format,
            "--output",
            &temp_file_str,
            ref_name,
        ],
        300,
        "git archive",
    )?;

    let meta = std::fs::symlink_metadata(&temp_file).map_err(|e| {
        AppError::Other(format!(
            "git archive did not produce '{}': {}",
            temp_file.display(),
            e
        ))
    })?;
    if !meta.is_file() || meta.len() == 0 {
        return Err(AppError::Other(format!(
            "git archive produced an empty or invalid archive at '{}'",
            temp_file.display()
        )));
    }
    if let Ok(file) = std::fs::File::open(&temp_file) {
        let _ = file.sync_all();
    }

    match overwrite {
        None => match std::fs::hard_link(&temp_file, destination) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                return Err(AppError::Other(format!(
                    "Archive destination '{}' appeared after it was selected; refusing to overwrite it",
                    destination.display()
                )));
            }
            Err(e) => return Err(AppError::Io(e)),
        },
        Some(identity) => {
            let current = std::fs::symlink_metadata(destination).map_err(|e| {
                AppError::Other(format!(
                    "Archive destination '{}' disappeared before it could be replaced: {}",
                    destination.display(),
                    e
                ))
            })?;
            if current.file_type().is_symlink() || !current.is_file() {
                return Err(AppError::Other(format!(
                    "Archive destination '{}' changed type after it was selected; refusing to overwrite it",
                    destination.display()
                )));
            }
            if !identity.matches(&current) {
                return Err(AppError::Other(format!(
                    "Archive destination '{}' changed after it was selected; refusing to overwrite it",
                    destination.display()
                )));
            }
            std::fs::rename(&temp_file, destination)?;
        }
    }
    // `temp_dir` drops here; the staging directory (and any incomplete archive
    // left by a failure above) is removed with it.
    Ok(())
}

// ── Git Hooks Management ──────────────────────────────────────────────

#[derive(Clone, serde::Serialize)]
pub struct GitHook {
    pub name: String,
    pub path: String,
    pub active: bool,
    pub content: Option<String>,
}

#[tauri::command]
pub async fn list_hooks(db: State<'_, Database>, path: String) -> Result<Vec<GitHook>, AppError> {
    // The renderer path was previously used raw, so `list_hooks("/")` could
    // enumerate `<anywhere>/.git/hooks`. It must be a registered repository.
    let canonical = validate_registered_repo_path(&db, &path)?;
    let hooks_dir = canonical.join(".git").join("hooks");
    if !hooks_dir.exists() {
        return Ok(Vec::new());
    }
    let entries = std::fs::read_dir(&hooks_dir)?;
    let mut hooks = Vec::new();
    let sample_suffix = ".sample";
    for entry in entries.flatten() {
        // `file_type()` comes from the directory entry and never follows a
        // symlink, so a symlinked hook is not listed as an executable hook.
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(_) => continue,
        };
        if file_type.is_symlink() || file_type.is_dir() {
            continue;
        }
        let file_name = entry.file_name().to_string_lossy().to_string();
        // Skip directories and non-hook files (.sample files are handled below)
        if file_name.starts_with('.') || file_name.ends_with(".sample") {
            // Check if this is a .sample file — the base name is a hook
            if let Some(base_name) = file_name.strip_suffix(sample_suffix) {
                let active_path = hooks_dir.join(base_name);
                // Only list as disabled if the active version doesn't exist
                if !active_path.exists() {
                    hooks.push(GitHook {
                        name: base_name.to_string(),
                        path: entry.path().to_string_lossy().to_string(),
                        active: false,
                        content: None,
                    });
                }
            }
            continue;
        }
        // Check if the file is executable (active hook)
        hooks.push(GitHook {
            name: file_name.clone(),
            path: entry.path().to_string_lossy().to_string(),
            active: true,
            content: None,
        });
    }
    hooks.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(hooks)
}

/// Reject hook names that would escape `.git/hooks`.
///
/// `hooks_dir.join(name)` with an unsanitized `name` is a path-traversal
/// primitive: `name = "../../../Users/me/.ssh/authorized_keys"` lets
/// `toggle_hook(active: false)` rename an arbitrary file to `<file>.sample`.
fn sanitize_hook_name(name: &str) -> Result<&str, AppError> {
    if name.is_empty() || name.len() > 128 {
        return Err(AppError::Other(format!(
            "Invalid hook name '{}': must be 1–128 characters",
            name
        )));
    }
    if name.contains('/') || name.contains('\\') || name.contains('\0') {
        return Err(AppError::Other(format!(
            "Invalid hook name '{}': path separators are not allowed",
            name
        )));
    }
    if name.starts_with('.') || name.contains("..") {
        return Err(AppError::Other(format!(
            "Invalid hook name '{}': relative path segments are not allowed",
            name
        )));
    }
    if std::path::Path::new(name).components().count() != 1 {
        return Err(AppError::Other(format!(
            "Invalid hook name '{}': must be a single path component",
            name
        )));
    }
    Ok(name)
}

/// Resolve `.git/hooks/<name>` and prove the result really is inside the
/// canonicalized hooks directory (defence in depth against symlinked parents).
fn resolve_hook_path(
    hooks_dir: &std::path::Path,
    name: &str,
) -> Result<std::path::PathBuf, AppError> {
    let name = sanitize_hook_name(name)?;
    // A symlinked `.git/hooks` directory would make every "validated" hook path
    // point outside the repository. Refuse instead of canonicalizing through it.
    let dir_meta = std::fs::symlink_metadata(hooks_dir).map_err(|e| {
        AppError::Other(format!(
            "Hooks directory '{}' is not accessible: {}",
            hooks_dir.display(),
            e
        ))
    })?;
    if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
        return Err(AppError::Other(format!(
            "Hooks directory '{}' is a symlink or not a directory",
            hooks_dir.display()
        )));
    }
    let canonical_hooks = std::fs::canonicalize(hooks_dir).map_err(|e| {
        AppError::Other(format!(
            "Hooks directory '{}' is not accessible: {}",
            hooks_dir.display(),
            e
        ))
    })?;
    let resolved = canonical_hooks.join(name);
    if resolved.parent() != Some(canonical_hooks.as_path()) {
        return Err(AppError::Other(format!(
            "Hook name '{}' escapes the hooks directory",
            name
        )));
    }
    Ok(resolved)
}

/// Refuse a final-component symlink (or anything that is not a regular file or
/// absent) before a read or rename touches it.
fn reject_symlink_final_component(path: &std::path::Path, what: &str) -> Result<(), AppError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(AppError::Other(format!(
            "Refusing to use {} '{}': it is a symlink",
            what,
            path.display()
        ))),
        Ok(meta) if !meta.is_file() => Err(AppError::Other(format!(
            "Refusing to use {} '{}': it is not a regular file",
            what,
            path.display()
        ))),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(AppError::Io(e)),
    }
}

#[tauri::command]
pub async fn toggle_hook(
    app: AppHandle,
    ops: State<'_, OpManager>,
    db: State<'_, Database>,
    path: String,
    name: String,
    active: bool,
) -> Result<(), AppError> {
    let repo = validate_registered_repo_path(&db, &path)?;
    // P1: the rename mutates `.git/`, so it holds the per-repository OpManager
    // lock. Fast local rename ⇒ non-cancellable.
    run_op(
        &ops,
        OpKind::ToggleHook,
        repo.to_string_lossy().to_string(),
        &app,
        &[],
        move |_cancel| {
            let hooks_dir = repo.join(".git").join("hooks");
            let active_path = resolve_hook_path(&hooks_dir, &name)?;
            let sample_path = resolve_hook_path(&hooks_dir, &format!("{}.sample", name))?;
            // Renaming does not follow a final-component symlink, but a
            // symlinked hook is never something this application created;
            // refuse rather than renaming/overwriting it.
            reject_symlink_final_component(&active_path, "hook")?;
            reject_symlink_final_component(&sample_path, "hook sample")?;

            if active {
                // Enable: rename .sample → active
                if sample_path.exists() && !active_path.exists() {
                    std::fs::rename(&sample_path, &active_path)?;
                }
            } else {
                // Disable: rename active → .sample
                if active_path.exists() && !sample_path.exists() {
                    std::fs::rename(&active_path, &sample_path)?;
                }
            }
            Ok(())
        },
    )
    .await
}

#[tauri::command]
pub async fn get_hook_content(
    db: State<'_, Database>,
    path: String,
    name: String,
) -> Result<String, AppError> {
    let repo = validate_registered_repo_path(&db, &path)?;
    let hooks_dir = repo.join(".git").join("hooks");
    let active_path = resolve_hook_path(&hooks_dir, &name)?;
    let sample_path = resolve_hook_path(&hooks_dir, &format!("{}.sample", name))?;

    // A hook may be a symlink planted by a malicious repository; reading it
    // would disclose an arbitrary file to the renderer.
    if active_path.exists() {
        read_regular_file_no_follow(&active_path)
    } else if sample_path.exists() {
        read_regular_file_no_follow(&sample_path)
    } else {
        Err(AppError::NotFound(format!("Hook '{}' not found", name)))
    }
}

/// Read a regular file without following a final-component symlink.
///
/// `lstat` → `open` → `fstat` and compare identity: if the path was swapped for
/// a symlink between the check and the open, the opened file's dev/ino no
/// longer matches the `lstat`ed one and the read is refused. This narrows the
/// TOCTOU window to the kernel's `open`, which cannot be closed with `std` on
/// every platform without `O_NOFOLLOW`.
fn read_regular_file_no_follow(path: &std::path::Path) -> Result<String, AppError> {
    use std::io::Read;

    let link_meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(AppError::NotFound(format!(
                "File '{}' does not exist",
                path.display()
            )));
        }
        Err(e) => return Err(AppError::Io(e)),
    };
    if link_meta.file_type().is_symlink() {
        return Err(AppError::Other(format!(
            "Refusing to read '{}': it is a symlink",
            path.display()
        )));
    }
    if !link_meta.is_file() {
        return Err(AppError::Other(format!(
            "Refusing to read '{}': it is not a regular file",
            path.display()
        )));
    }
    let file = std::fs::File::open(path)?;
    let meta = file.metadata()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.dev() != link_meta.dev() || meta.ino() != link_meta.ino() {
            return Err(AppError::Other(format!(
                "Refusing to read '{}': the file changed while it was being opened",
                path.display()
            )));
        }
    }
    let mut content = String::new();
    let mut reader = file;
    reader
        .by_ref()
        .take(8 * 1024 * 1024)
        .read_to_string(&mut content)?;
    Ok(content)
}

/// Atomically write `content` to `path` without following a final-component
/// symlink.
///
/// The content is written to a private temp file in the same directory and
/// `rename`d over the destination. `rename` replaces the directory entry, so
/// it can never follow a symlink into another file. An existing symlink is
/// rejected explicitly rather than silently replaced.
fn write_file_atomically_no_follow(path: &std::path::Path, content: &str) -> Result<(), AppError> {
    use std::io::Write;

    reject_symlink_final_component(path, "file")?;
    let parent = path.parent().ok_or_else(|| {
        AppError::Other(format!("Path '{}' has no parent directory", path.display()))
    })?;
    let mut temp = tempfile::Builder::new()
        .prefix(".git-switcher-write-")
        .tempfile_in(parent)
        .map_err(|e| {
            AppError::Other(format!(
                "Failed to create a temporary file in '{}': {}",
                parent.display(),
                e
            ))
        })?;
    temp.write_all(content.as_bytes())?;
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|e| AppError::Io(e.error))?;
    Ok(())
}

// ── GATE E2/E5 structural verification ────────────────────────────────
//
// These are not happy-path tests: Tauri commands need an `AppHandle`, which
// cannot be constructed in a unit test. Instead they pin the *routing*
// invariant directly in the compiled source — a regression that removes a
// gate changes `include_str!` and fails the build's test run.
#[cfg(test)]
mod gate_e2_tests {
    use super::*;

    const SRC: &str = include_str!("git.rs");

    /// Extract the source span of a command from its signature to the next
    /// `#[tauri::command]` marker (or EOF), so the checks below cannot be
    /// satisfied by a call that lives in a different function.
    fn command_body(name: &str) -> String {
        let marker = format!("pub async fn {}(", name);
        let start = SRC
            .find(&marker)
            .unwrap_or_else(|| panic!("command {} not found", name));
        let next = SRC[start + marker.len()..]
            .find("#[tauri::command]")
            .map(|off| start + marker.len() + off)
            .unwrap_or(SRC.len());
        SRC[start..next].to_string()
    }

    fn asserts_routed(name: &str) {
        let body = command_body(name);
        assert!(
            [
                "run_op(",
                "run_op_opts(",
                "run_repo_scoped_op(",
                "run_batch_locked(",
                "run_op_as("
            ]
            .iter()
            .any(|needle| body.contains(needle)),
            "{} bypasses OpManager — no routing helper in its body",
            name
        );
    }

    #[test]
    fn every_destructive_git_command_routes_through_op_manager() {
        // The full destructive set from P0_COMMAND_SECURITY_INVENTORY.md plus
        // the audit's unrouted finds (resolve-conflict, squash, continue/abort).
        for name in [
            "git_discard_file",
            "git_apply_patch",
            "git_squash_commits",
            "git_cherry_pick",
            "git_cherry_pick_range",
            "git_rebase",
            "git_reword_commit",
            "git_drop_commit",
            "git_revert_commit",
            "git_amend_commit",
            "git_delete_remote_branch",
            "git_checkout_commit",
            "git_resolve_conflict",
            "git_abort_merge",
            "git_abort_cherry_pick",
            "git_merge_continue",
            "git_cherry_pick_continue",
            "git_rebase_continue",
            "git_rebase_skip",
            "git_rebase_abort",
            "git_revert_continue",
            "git_revert_abort",
            "git_bisect_start",
            "git_bisect_good",
            "git_bisect_bad",
            "git_bisect_reset",
            "git_prune_worktrees",
            "git_remove_remote",
            "git_set_remote_url",
            "git_stash_pop",
            "switch_branch",
            "git_add_worktree",
            "git_update_submodule",
            "git_init_submodules",
            "git_create_tag",
            "git_push_tag",
            "git_add_remote",
            "git_commit",
            "git_stage_file",
            "git_unstage_file",
            "git_stage_all",
            "git_unstage_all",
            "create_branch",
            "delete_branch",
            "delete_merged_branches",
            "git_reset",
            "git_clean_execute",
            "git_delete_tag",
            "git_remove_worktree",
            "git_push",
            "git_pull",
            "git_fetch",
            "git_stash_drop",
            "sync_project",
        ] {
            asserts_routed(name);
        }
    }

    #[test]
    fn no_legacy_run_tracked_op_lifecycle_remains() {
        // This test's own source mentions the symbol three times, so slice
        // the source to before the test module before checking. The legacy
        // helper must have zero call sites in production code.
        let production_src = SRC.split("#[cfg(test)]\nmod gate_e2_tests").next().unwrap();
        assert!(
            !production_src.contains("run_tracked_op"),
            "legacy run_tracked_op (no lock, no backend gate, ?-before-cleanup) must be gone"
        );
    }

    #[test]
    fn every_batch_command_uses_the_locked_multi_repo_runner() {
        for name in [
            "fetch_all",
            "pull_all",
            "push_all",
            "pull_behind",
            "push_ahead",
            "sync_all",
        ] {
            let body = command_body(name);
            assert!(
                body.contains("run_batch_locked("),
                "batch command {} does not acquire multi-repo locks",
                name
            );
        }
        // git_auto_fetch_all is lock-only (fetch destroys nothing) so it
        // bypasses the confirmation wrapper but still takes the multi-repo
        // lock via the core runner. That is an intentional, safe exception.
        let auto = command_body("git_auto_fetch_all");
        assert!(
            auto.contains("run_multi_with_env("),
            "git_auto_fetch_all must still take multi-repo locks"
        );
    }

    #[test]
    fn cancel_git_op_returns_the_real_cancel_outcome() {
        let body = command_body("cancel_git_op");
        assert!(
            body.contains("cancel_owned("),
            "cancel_git_op must surface the real CancelOutcome, not unconditional Ok(())"
        );
        let signature = command_signature("cancel_git_op");
        assert!(
            signature.contains("window: tauri::WebviewWindow"),
            "cancel_git_op must identify the caller from the framework-injected window"
        );
        assert!(
            !signature.contains("owner") && !signature.contains("window_label"),
            "cancel_git_op must not accept a renderer-supplied owner or window label"
        );
        // P0-6: ownership is decided before anything is signalled. Flipping the
        // legacy flag first would let a foreign window stop a run it does not
        // own even though the OpManager then reports `not_owner`.
        let owned = body.find("cancel_owned(").expect("cancel_owned call");
        let legacy = body.find("active_ops.get(").expect("legacy flag store");
        assert!(
            owned < legacy,
            "the legacy cancel flag must not be flipped before ownership is checked"
        );
    }

    #[test]
    fn cancellable_commands_bind_the_operation_to_the_invoking_window() {
        // P0-6: the only kinds advertised as cancellable are Push/ForcePush/
        // Pull/Fetch/Sync, and every command that starts one binds the
        // operation to the framework-verified window label, so a cancel request
        // from another window is refused instead of trusted.
        for name in ["git_push", "git_pull", "git_fetch", "sync_project"] {
            let signature = command_signature(name);
            assert!(
                signature.contains("window: tauri::WebviewWindow"),
                "{} must bind the operation to the invoking window",
                name
            );
            assert!(
                !signature.contains("owner"),
                "{} must not accept a renderer-supplied owner",
                name
            );
            let body = command_body(name);
            assert!(
                body.contains("run_op_as("),
                "{} must run through the owner-bound runner",
                name
            );
        }
        let production_src = SRC.split("#[cfg(test)]\nmod gate_e2_tests").next().unwrap();
        assert!(
            production_src.contains("window_owner_label("),
            "the owner label must come from the framework-supplied window"
        );
        assert!(
            production_src.contains("cancel_owned("),
            "cancellation must go through the ownership-checked entry point"
        );
    }

    /// Signature of a command, from `pub async fn name(` through the closing
    /// paren of its parameter list. Helper functions that follow the command
    /// are deliberately excluded, so "the command cannot receive X" is checked
    /// against the real IPC surface only.
    fn command_signature(name: &str) -> String {
        let marker = format!("pub async fn {}(", name);
        let start = SRC
            .find(&marker)
            .unwrap_or_else(|| panic!("command {} not found", name));
        let rest = &SRC[start..];
        let end = rest.find(')').expect("unterminated signature");
        rest[..=end].to_string()
    }

    #[test]
    fn create_archive_cannot_receive_a_renderer_destination() {
        // P0-1: the renderer must not be able to name an archive destination.
        // The only destination is the one returned by the backend's native
        // save dialog.
        let signature = command_signature("create_archive");
        for forbidden in ["output_path", "outputPath", "destination", "dest"] {
            assert!(
                !signature.contains(forbidden),
                "create_archive signature must not accept a renderer destination ({})",
                forbidden
            );
        }
        let body = command_body("create_archive");
        assert!(
            body.contains("pick_archive_destination("),
            "create_archive must obtain the destination from the native save dialog"
        );
        assert!(
            body.contains("validate_archive_destination("),
            "create_archive must validate the dialog-selected destination"
        );
        assert!(
            body.contains("generate_and_publish_archive("),
            "create_archive must publish through the staged generator"
        );
    }

    #[test]
    fn archive_destination_validation_rejects_traversal_and_symlinks() {
        // Behavioral, real filesystem. Covered in depth by `mod archive_tests`;
        // this pins the cheap traversal rejections.
        let repo = std::path::Path::new("/tmp/example-repo");
        for bad in ["", "relative.zip", "../escape.zip", "/tmp/a/../b.zip"] {
            assert!(
                validate_archive_destination(bad, repo).is_err(),
                "archive destination {:?} must be rejected",
                bad
            );
        }
    }

    #[test]
    fn hook_and_gitignore_commands_validate_renderer_input() {
        for name in [
            "toggle_hook",
            "get_hook_content",
            "list_hooks",
            "get_gitignore",
            "save_gitignore",
        ] {
            let body = command_body(name);
            assert!(
                body.contains("validate_registered_repo_path("),
                "{} must validate its repo path against registered roots",
                name
            );
        }
        assert!(
            command_body("toggle_hook").contains("resolve_hook_path("),
            "toggle_hook must sanitize the hook name"
        );
        assert!(
            command_body("get_hook_content").contains("read_regular_file_no_follow("),
            "get_hook_content must not follow a symlinked hook"
        );
        assert!(
            command_body("save_gitignore").contains("write_file_atomically_no_follow("),
            "save_gitignore must not follow a symlinked .gitignore"
        );
    }

    #[test]
    fn sanitize_hook_name_rejects_traversal_and_separators() {
        for bad in [
            "../pre-commit",
            "a/b",
            "a\\b",
            ".hidden",
            "a..b",
            "",
            "x\0y",
        ] {
            assert!(
                sanitize_hook_name(bad).is_err(),
                "hook name {:?} must be rejected",
                bad
            );
        }
        assert!(sanitize_hook_name("pre-commit").is_ok());
        assert!(sanitize_hook_name("pre-commit.sample").is_ok());
    }

    #[test]
    fn index_lock_is_diagnostic_only() {
        let body = command_body("git_index_lock_status");
        assert!(
            body.contains("GitService::index_lock_status"),
            "git_index_lock_status must delegate to the read-only diagnostic"
        );
        // P0-2: no command, no helper, no production call may delete a lock.
        let production_src = SRC.split("#[cfg(test)]\nmod gate_e2_tests").next().unwrap();
        assert!(
            !production_src.contains(concat!("pub async fn git_clear_stale_", "index_lock")),
            "the lock-deleting command must be removed from the registry"
        );
        assert!(
            !production_src.contains(concat!("GitService::clear_stale_", "index_lock")),
            "no production call may reach a lock-deleting helper"
        );
    }
}

// ── Archive export behavioral tests ───────────────────────────────────
//
// These use real temporary git repositories, real `git archive` invocations
// and a real filesystem. Source-regex assertions elsewhere do not count as
// behavioural proof; these do.
#[cfg(test)]
mod archive_tests {
    use super::*;
    use std::path::{Path, PathBuf};

    struct TestRepo {
        dir: tempfile::TempDir,
    }

    impl TestRepo {
        fn new() -> Self {
            let dir = tempfile::tempdir().expect("create repo dir");
            let repo = Self { dir };
            repo.git(&["init", "-q", "-b", "main"]);
            repo.git(&["config", "user.email", "test@example.invalid"]);
            repo.git(&["config", "user.name", "Git Switcher Test"]);
            std::fs::write(repo.dir.path().join("tracked.txt"), "hello\n")
                .expect("write tracked file");
            repo.git(&["add", "tracked.txt"]);
            repo.git(&["commit", "-q", "-m", "initial"]);
            repo
        }

        fn path(&self) -> &str {
            self.dir.path().to_str().expect("utf8 repo path")
        }

        fn canonical(&self) -> PathBuf {
            std::fs::canonicalize(self.dir.path()).expect("canonical repo")
        }

        fn git_dir(&self) -> PathBuf {
            self.canonical().join(".git")
        }

        fn git(&self, args: &[&str]) -> String {
            let out = std::process::Command::new("git")
                .current_dir(self.dir.path())
                .args(args)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_SYSTEM", "/dev/null")
                .env("GIT_TERMINAL_PROMPT", "0")
                .output()
                .unwrap_or_else(|e| panic!("spawn git {:?}: {}", args, e));
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).to_string()
        }
    }

    /// Run the exact pipeline `create_archive` runs after the dialog returns.
    fn export(
        repo: &TestRepo,
        format: &str,
        ref_name: &str,
        destination: &Path,
        overwrite: Option<FileIdentity>,
    ) -> Result<PathBuf, AppError> {
        let validated = validate_archive_destination(
            destination.to_str().expect("utf8 destination"),
            &repo.canonical(),
        )?;
        generate_and_publish_archive(repo.path(), format, ref_name, &validated.path, overwrite)?;
        Ok(validated.path)
    }

    fn staging_leftovers(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .expect("read destination dir")
            .filter_map(|entry| {
                let entry = entry.ok()?;
                let name = entry.file_name().to_string_lossy().to_string();
                name.starts_with(".git-switcher-archive-").then_some(name)
            })
            .collect()
    }

    #[test]
    fn exports_zip_to_an_external_destination() {
        let repo = TestRepo::new();
        let out = tempfile::tempdir().expect("destination dir");
        let destination = out.path().join("export.zip");

        let published = export(&repo, "zip", "HEAD", &destination, None).expect("export");
        assert!(published.is_file(), "archive must be published");
        let bytes = std::fs::read(&published).expect("read archive");
        assert!(
            bytes.starts_with(b"PK\x03\x04"),
            "zip archive must have a zip header"
        );
        assert!(
            staging_leftovers(out.path()).is_empty(),
            "staging must be cleaned"
        );
    }

    #[test]
    fn exports_tar_gz_to_an_external_destination() {
        let repo = TestRepo::new();
        let out = tempfile::tempdir().expect("destination dir");
        let destination = out.path().join("export.tar.gz");

        let published = export(&repo, "tar.gz", "HEAD", &destination, None).expect("export");
        let bytes = std::fs::read(&published).expect("read archive");
        assert_eq!(&bytes[..2], &[0x1f, 0x8b], "gzip header expected");
        assert!(
            staging_leftovers(out.path()).is_empty(),
            "staging must be cleaned"
        );
    }

    #[test]
    fn existing_destination_is_not_silently_overwritten() {
        let repo = TestRepo::new();
        let out = tempfile::tempdir().expect("destination dir");
        let destination = out.path().join("existing.zip");
        std::fs::write(&destination, b"do not clobber").expect("seed destination");

        let err = export(&repo, "zip", "HEAD", &destination, None).expect_err("must refuse");
        assert!(
            err.to_string().contains("refusing to overwrite"),
            "unexpected error: {}",
            err
        );
        assert_eq!(
            std::fs::read(&destination).expect("read destination"),
            b"do not clobber",
            "existing destination must be untouched"
        );
        assert!(
            staging_leftovers(out.path()).is_empty(),
            "staging must be cleaned"
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlink_destination_is_refused() {
        let repo = TestRepo::new();
        let out = tempfile::tempdir().expect("destination dir");
        let target = out.path().join("real-file.zip");
        std::fs::write(&target, b"original").expect("seed target");
        let link = out.path().join("link.zip");
        std::os::unix::fs::symlink(&target, &link).expect("create symlink");

        let err = validate_archive_destination(link.to_str().unwrap(), &repo.canonical())
            .expect_err("symlink destination must be refused");
        assert!(
            err.to_string().contains("symlink"),
            "unexpected error: {}",
            err
        );
        let err = export(&repo, "zip", "HEAD", &link, None).expect_err("must refuse");
        assert!(
            err.to_string().contains("symlink"),
            "unexpected error: {}",
            err
        );
        assert_eq!(
            std::fs::read(&target).expect("read target"),
            b"original",
            "symlink target must be untouched"
        );
    }

    #[cfg(unix)]
    #[test]
    fn parent_directory_symlink_escape_is_refused() {
        let repo = TestRepo::new();
        let out = tempfile::tempdir().expect("destination dir");
        let outside = tempfile::tempdir().expect("outside dir");
        let link_dir = out.path().join("redirected");
        std::os::unix::fs::symlink(outside.path(), &link_dir).expect("create dir symlink");

        let err = validate_archive_destination(
            link_dir.join("archive.zip").to_str().unwrap(),
            &repo.canonical(),
        )
        .expect_err("parent symlink must be refused");
        assert!(
            err.to_string().contains("symlinked directory"),
            "unexpected error: {}",
            err
        );
        assert!(
            std::fs::read_dir(outside.path())
                .expect("read outside")
                .next()
                .is_none(),
            "nothing may be written through the symlinked parent"
        );
    }

    #[test]
    fn invalid_archive_generation_leaves_existing_destination_untouched() {
        let repo = TestRepo::new();
        let out = tempfile::tempdir().expect("destination dir");
        let destination = out.path().join("existing.zip");
        std::fs::write(&destination, b"original").expect("seed destination");
        let validated =
            validate_archive_destination(destination.to_str().unwrap(), &repo.canonical())
                .expect("validate");
        let identity = validated.existing.clone().expect("existing identity");

        // The ref does not exist, so `git archive` fails after the staging
        // directory (and its partial output) already exists.
        let err = generate_and_publish_archive(
            repo.path(),
            "zip",
            "refs/heads/does-not-exist",
            &validated.path,
            Some(identity),
        )
        .expect_err("invalid ref must fail");
        assert!(
            err.to_string().contains("git archive"),
            "unexpected error: {}",
            err
        );
        assert_eq!(
            std::fs::read(&destination).expect("read destination"),
            b"original",
            "existing destination must be untouched after a failed generation"
        );
        assert!(
            staging_leftovers(out.path()).is_empty(),
            "staging must be cleaned"
        );
    }

    #[test]
    fn destination_changed_after_selection_is_not_overwritten() {
        let repo = TestRepo::new();
        let out = tempfile::tempdir().expect("destination dir");
        let destination = out.path().join("existing.zip");
        std::fs::write(&destination, b"original").expect("seed destination");
        let validated =
            validate_archive_destination(destination.to_str().unwrap(), &repo.canonical())
                .expect("validate");
        let identity = validated.existing.clone().expect("existing identity");

        // Simulate a file swapped in after the user consented: same path, new
        // inode. The identity re-check must refuse.
        std::fs::remove_file(&destination).expect("remove original");
        std::fs::write(&destination, b"replacement").expect("swap destination");

        let err = generate_and_publish_archive(
            repo.path(),
            "zip",
            "HEAD",
            &validated.path,
            Some(identity),
        )
        .expect_err("swapped destination must be refused");
        assert!(
            err.to_string().contains("changed after it was selected"),
            "unexpected error: {}",
            err
        );
        assert_eq!(
            std::fs::read(&destination).expect("read destination"),
            b"replacement",
            "the swapped file must not be overwritten"
        );
        assert!(
            staging_leftovers(out.path()).is_empty(),
            "staging must be cleaned"
        );
    }

    #[test]
    fn destination_inside_git_directory_is_rejected() {
        let repo = TestRepo::new();
        let destination = repo.git_dir().join("archive.zip");
        let err = validate_archive_destination(destination.to_str().unwrap(), &repo.canonical())
            .expect_err("destination inside .git must be rejected");
        assert!(
            err.to_string().contains(".git"),
            "unexpected error: {}",
            err
        );
    }

    #[test]
    fn destination_with_missing_parent_is_rejected() {
        let repo = TestRepo::new();
        let out = tempfile::tempdir().expect("destination dir");
        let destination = out.path().join("missing").join("archive.zip");
        let err = validate_archive_destination(destination.to_str().unwrap(), &repo.canonical())
            .expect_err("missing parent must be rejected");
        assert!(
            err.to_string().contains("does not exist"),
            "unexpected error: {}",
            err
        );
    }
}

// ── Filesystem authorization boundary tests (hooks / .gitignore / roots) ──
//
// Behavioral tests over real temporary repositories, real symlinks and a real
// SQLite database. They exercise the same helpers the commands call; the
// `#[tauri::command]` wrappers only add the framework-injected `State`.
#[cfg(test)]
mod path_boundary_tests {
    use super::*;
    use std::path::{Path, PathBuf};

    fn init_repo(dir: &Path) {
        for args in [
            vec!["init", "-q", "-b", "main"],
            vec!["config", "user.email", "test@example.invalid"],
            vec!["config", "user.name", "Git Switcher Test"],
        ] {
            let out = std::process::Command::new("git")
                .current_dir(dir)
                .args(&args)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_SYSTEM", "/dev/null")
                .output()
                .unwrap_or_else(|e| panic!("spawn git {:?}: {}", args, e));
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        }
        std::fs::write(dir.join("tracked.txt"), "hello\n").expect("write tracked file");
        for args in [
            vec!["add", "tracked.txt"],
            vec!["commit", "-q", "-m", "initial"],
        ] {
            let out = std::process::Command::new("git")
                .current_dir(dir)
                .args(&args)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_SYSTEM", "/dev/null")
                .output()
                .expect("spawn git");
            assert!(out.status.success(), "git {:?} failed", args);
        }
    }

    struct RegisteredRepo {
        _repo: tempfile::TempDir,
        _db_dir: tempfile::TempDir,
        db: Database,
        canonical: PathBuf,
    }

    impl RegisteredRepo {
        fn new() -> Self {
            let repo = tempfile::tempdir().expect("repo dir");
            init_repo(repo.path());
            let db_dir = tempfile::tempdir().expect("db dir");
            let db = Database::new(&db_dir.path().to_path_buf()).expect("create database");
            let group = crate::models::Group {
                id: uuid::Uuid::new_v4().to_string(),
                name: "default".to_string(),
                color: None,
                sort_order: 0,
                created_at: chrono::Utc::now().to_rfc3339(),
            };
            db.insert_group(&group).expect("insert group");
            let canonical = std::fs::canonicalize(repo.path()).expect("canonical repo");
            let project = crate::models::GitProject::new(
                "repo".to_string(),
                canonical.to_string_lossy().to_string(),
                group.id,
            );
            db.insert_project(&project).expect("insert project");
            Self {
                _repo: repo,
                _db_dir: db_dir,
                db,
                canonical,
            }
        }

        fn path(&self) -> String {
            self.canonical.to_string_lossy().to_string()
        }
    }

    #[test]
    fn registered_repo_path_accepts_the_project_root() {
        let fixture = RegisteredRepo::new();
        let canonical = validate_registered_repo_path(&fixture.db, &fixture.path())
            .expect("a registered project root must be accepted");
        assert_eq!(canonical, fixture.canonical);
    }

    /// These commands act on the repository root (`.git/hooks`, `.gitignore`);
    /// a subdirectory is not a repository root for `Repository::open`, so it is
    /// refused rather than silently resolved upward.
    #[test]
    fn registered_repo_path_rejects_a_subdirectory_of_a_registered_project() {
        let fixture = RegisteredRepo::new();
        let nested = fixture.canonical.join("src").join("nested");
        std::fs::create_dir_all(&nested).expect("create nested dir");
        let err = validate_registered_repo_path(&fixture.db, &nested.to_string_lossy())
            .expect_err("a subdirectory is not a repository root");
        assert!(
            err.to_string().contains("Not a git repository"),
            "unexpected error: {}",
            err
        );
    }

    #[test]
    fn registered_repo_path_rejects_an_unregistered_repository() {
        let fixture = RegisteredRepo::new();
        let outside = tempfile::tempdir().expect("outside repo");
        init_repo(outside.path());
        let outside_canonical = std::fs::canonicalize(outside.path()).expect("canonical");
        let err = validate_registered_repo_path(&fixture.db, &outside_canonical.to_string_lossy())
            .expect_err("an unregistered repository must be refused");
        assert!(
            err.to_string().contains("not a registered project"),
            "unexpected error: {}",
            err
        );
    }

    #[test]
    fn registered_repo_path_rejects_a_non_repository() {
        let fixture = RegisteredRepo::new();
        let not_a_repo = tempfile::tempdir().expect("not a repo");
        let err = validate_registered_repo_path(&fixture.db, &not_a_repo.path().to_string_lossy())
            .expect_err("a non-repository must be refused");
        assert!(
            err.to_string().contains("Not a git repository"),
            "unexpected error: {}",
            err
        );
    }

    #[test]
    fn gitignore_read_and_write_use_the_validated_path() {
        let fixture = RegisteredRepo::new();
        let gitignore = fixture.canonical.join(".gitignore");
        write_file_atomically_no_follow(&gitignore, "target/\n").expect("write gitignore");
        assert_eq!(
            read_regular_file_no_follow(&gitignore).expect("read gitignore"),
            "target/\n"
        );
        // Second write replaces atomically.
        write_file_atomically_no_follow(&gitignore, "dist/\n").expect("rewrite gitignore");
        assert_eq!(
            read_regular_file_no_follow(&gitignore).expect("read gitignore"),
            "dist/\n"
        );
        let leftovers: Vec<_> = std::fs::read_dir(&fixture.canonical)
            .expect("read repo dir")
            .filter_map(|entry| {
                let name = entry.ok()?.file_name().to_string_lossy().to_string();
                name.starts_with(".git-switcher-write-").then_some(name)
            })
            .collect();
        assert!(
            leftovers.is_empty(),
            "temporary write files must be cleaned"
        );
    }

    #[cfg(unix)]
    #[test]
    fn gitignore_read_refuses_a_symlink() {
        let fixture = RegisteredRepo::new();
        let secret = tempfile::tempdir().expect("secret dir");
        let secret_file = secret.path().join("authorized_keys");
        std::fs::write(&secret_file, "ssh-ed25519 AAAA...").expect("write secret");
        let gitignore = fixture.canonical.join(".gitignore");
        std::os::unix::fs::symlink(&secret_file, &gitignore).expect("create symlink");

        let err = read_regular_file_no_follow(&gitignore)
            .expect_err("a symlinked .gitignore must not be read");
        assert!(
            err.to_string().contains("symlink"),
            "unexpected error: {}",
            err
        );
    }

    #[cfg(unix)]
    #[test]
    fn gitignore_write_refuses_a_symlink_and_leaves_the_target_untouched() {
        let fixture = RegisteredRepo::new();
        let secret = tempfile::tempdir().expect("secret dir");
        let secret_file = secret.path().join("authorized_keys");
        std::fs::write(&secret_file, "ssh-ed25519 AAAA...").expect("write secret");
        let gitignore = fixture.canonical.join(".gitignore");
        std::os::unix::fs::symlink(&secret_file, &gitignore).expect("create symlink");

        let err = write_file_atomically_no_follow(&gitignore, "attacker-controlled\n")
            .expect_err("a symlinked .gitignore must not be written through");
        assert!(
            err.to_string().contains("symlink"),
            "unexpected error: {}",
            err
        );
        assert_eq!(
            std::fs::read_to_string(&secret_file).expect("read secret"),
            "ssh-ed25519 AAAA...",
            "the symlink target must be untouched"
        );
    }

    #[cfg(unix)]
    #[test]
    fn hook_reads_refuse_a_symlinked_hook() {
        let fixture = RegisteredRepo::new();
        let hooks_dir = fixture.canonical.join(".git").join("hooks");
        let secret = tempfile::tempdir().expect("secret dir");
        let secret_file = secret.path().join("authorized_keys");
        std::fs::write(&secret_file, "ssh-ed25519 AAAA...").expect("write secret");
        let hook = resolve_hook_path(&hooks_dir, "pre-commit").expect("resolve hook");
        std::os::unix::fs::symlink(&secret_file, &hook).expect("create symlink");

        let err =
            read_regular_file_no_follow(&hook).expect_err("a symlinked hook must not be read");
        assert!(
            err.to_string().contains("symlink"),
            "unexpected error: {}",
            err
        );
        reject_symlink_final_component(&hook, "hook")
            .expect_err("a symlinked hook must be refused before renaming it");
    }

    #[cfg(unix)]
    #[test]
    fn hook_resolution_refuses_a_symlinked_hooks_directory() {
        let fixture = RegisteredRepo::new();
        let hooks_dir = fixture.canonical.join(".git").join("hooks");
        let outside = tempfile::tempdir().expect("outside dir");
        std::fs::write(outside.path().join("pre-commit"), "#!/bin/sh\necho pwned\n")
            .expect("write outside hook");
        // Replace `.git/hooks` with a symlink to a directory we control.
        std::fs::remove_dir_all(&hooks_dir).expect("remove hooks dir");
        std::os::unix::fs::symlink(outside.path(), &hooks_dir).expect("symlink hooks dir");

        let err = resolve_hook_path(&hooks_dir, "pre-commit")
            .expect_err("a symlinked hooks directory must be refused");
        assert!(
            err.to_string().contains("symlink"),
            "unexpected error: {}",
            err
        );
    }

    /// F-6: a repository the user never registered must not be readable by the
    /// renderer through the read-only repository commands.
    #[test]
    fn an_unregistered_repository_is_refused() {
        let repo = tempfile::tempdir().expect("repo dir");
        init_repo(repo.path());
        let db_dir = tempfile::tempdir().expect("db dir");
        let db = Database::new(&db_dir.path().to_path_buf()).expect("create database");

        let err = validate_registered_repo_path(&db, &repo.path().to_string_lossy())
            .expect_err("an unregistered repository must be refused");
        assert!(
            err.to_string().contains("not a registered project"),
            "unexpected error: {}",
            err
        );
    }

    /// F-6: a symlink inside a registered repository must not widen the
    /// authorized root to a repository the user never registered.
    #[test]
    #[cfg(unix)]
    fn a_symlink_cannot_widen_the_registered_root() {
        let fixture = RegisteredRepo::new();
        let outside = tempfile::tempdir().expect("outside dir");
        init_repo(outside.path());
        let link = fixture.canonical.join("escape");
        std::os::unix::fs::symlink(outside.path(), &link).expect("symlink outside repo");

        let err = validate_registered_repo_path(&fixture.db, &link.to_string_lossy())
            .expect_err("a symlink escape must be refused");
        assert!(
            err.to_string().contains("not a registered project"),
            "unexpected error: {}",
            err
        );
    }

    /// F-6: file arguments must be repository-relative; absolute paths and
    /// parent traversal are refused before any file is read.
    #[test]
    fn file_arguments_must_stay_inside_the_repository() {
        let fixture = RegisteredRepo::new();
        for bad in ["/etc/passwd", "../outside.txt", "nested/../../outside.txt"] {
            let err = resolve_repo_relative(&fixture.canonical, bad)
                .expect_err("an escaping file argument must be refused");
            assert!(
                err.to_string().contains("escapes the repository")
                    || err.to_string().contains("relative to the repository"),
                "unexpected error for {bad}: {err}"
            );
        }
        assert_eq!(
            resolve_repo_relative(&fixture.canonical, "tracked.txt").expect("a repo file is fine"),
            "tracked.txt"
        );
    }

    /// Supporting evidence (source inspection): every renderer-facing read-only
    /// repository command runs the registered-root check before touching the
    /// repository. The behavioral guarantees live in the tests above.
    #[test]
    fn mutating_repository_commands_check_the_registered_root() {
        // F-6: a renderer-supplied repository path must be a registered
        // project even when the command is already routed through OpManager.
        const SRC: &str = include_str!("git.rs");
        let production = SRC
            .split("#[cfg(test)]\nmod path_boundary_tests")
            .next()
            .expect("production source");
        let names = [
            "switch_branch",
            "git_discard_file",
            "git_cherry_pick",
            "git_cherry_pick_range",
            "git_rebase",
            "git_reword_commit",
            "git_drop_commit",
            "git_revert_commit",
            "git_amend_commit",
            "git_delete_remote_branch",
            "git_reset",
            "git_push",
            "git_pull",
            "git_fetch",
            "git_stash_pop",
            "git_remove_remote",
            "git_set_remote_url",
            "sync_project",
            "git_resolve_conflict",
            "git_clean_execute",
            "git_apply_patch",
            "git_bisect_start",
            "git_bisect_good",
            "git_bisect_bad",
            "git_bisect_reset",
            "git_prune_worktrees",
            "delete_merged_branches",
            "git_squash_commits",
            "git_checkout_commit",
            "git_stage_file",
            "git_unstage_file",
            "git_stage_all",
            "git_unstage_all",
            "git_commit",
            "git_stash",
            "git_stash_apply",
            "create_branch",
            "delete_branch",
            "merge_branch",
            "git_rebase_continue",
            "git_rebase_skip",
            "git_rebase_abort",
            "git_revert_continue",
            "git_revert_abort",
            "git_stash_drop",
            "git_create_tag",
            "git_delete_tag",
            "git_push_tag",
            "git_add_remote",
            "git_add_worktree",
            "git_remove_worktree",
            "git_update_submodule",
            "git_init_submodules",
            "git_abort_merge",
            "git_abort_cherry_pick",
            "git_merge_continue",
            "git_cherry_pick_continue",
        ];
        for name in names {
            let marker = format!("pub async fn {}(", name);
            let start = production
                .find(&marker)
                .unwrap_or_else(|| panic!("missing command {name}"));
            let end = production[start..]
                .find("#[tauri::command]")
                .map(|offset| start + offset)
                .unwrap_or(production.len());
            let body = &production[start..end];
            assert!(
                body.contains("validate_registered_repo_path("),
                "{name} does not validate the registered repository root"
            );
            assert!(
                body.contains("db: State<'_, Database>"),
                "{name} does not take the database handle needed for the check"
            );
        }
    }

    #[test]
    fn read_only_repository_commands_check_the_registered_root() {
        const SRC: &str = include_str!("git.rs");
        let production = SRC
            .split("#[cfg(test)]\nmod path_boundary_tests")
            .next()
            .expect("production source");
        let commands = [
            "get_branches",
            "get_status",
            "refresh_project",
            "git_get_log",
            "git_get_files",
            "git_get_staged_diff",
            "git_operation_state",
            "git_stash_show",
            "git_stash_list",
            "git_list_tags",
            "git_list_remotes",
            "get_file_diff",
            "get_file_diff_stats",
            "git_list_conflicts",
            "git_clean_preview",
            "git_create_patch",
            "git_check_patch",
            "git_bisect_status",
            "git_log",
            "git_file_history",
            "blame_file",
            "git_list_worktrees",
            "git_list_submodules",
            "analyze_branch_health",
            "git_compare_branches",
            "get_project_stats",
            "git_get_reflog",
        ];
        for name in commands {
            let marker = format!("pub async fn {}(", name);
            let start = production
                .find(&marker)
                .unwrap_or_else(|| panic!("missing command {name}"));
            let end = production[start..]
                .find("#[tauri::command]")
                .map(|offset| start + offset)
                .unwrap_or(production.len());
            let body = &production[start..end];
            assert!(
                body.contains("validate_registered_repo_path("),
                "{name} does not validate the registered repository root"
            );
        }
    }

    #[test]
    fn missing_files_report_not_found() {
        let dir = tempfile::tempdir().expect("temp dir");
        let missing = dir.path().join("absent");
        assert!(matches!(
            read_regular_file_no_follow(&missing),
            Err(AppError::NotFound(_))
        ));
    }
}
