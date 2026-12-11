//! Tauri commands for the operation lifecycle: native-dialog confirmation and
//! active-operation introspection.
//!
//! The **native OS dialog shown by [`authorize_operation`] is the actual user
//! consent boundary**. The returned ticket only proves "a human approved this
//! exact operation + target scope recently"; it does not trust the renderer for
//! consent. A compromised renderer that calls `authorize_operation` still
//! triggers a native dialog the user can deny.

use std::time::Duration;

use tauri::State;

use crate::commands::operation_policy;
use crate::services::op_manager::{hash_targets, OpManager, OpSnapshot, OperationTicket};
use crate::AppError;

/// How long a minted ticket stays valid. Short so an approval cannot be
/// replayed much later.
const TICKET_TTL: Duration = Duration::from_secs(120);

/// Build the opaque (never-HTML) body shown in the native confirmation dialog.
///
/// F-3: the canonical repository path(s) the operation will touch are always
/// included, so the user can tell *which* repository they are approving (a
/// description plus a target list is not enough when several repositories are
/// open). Paths come from the backend's canonicalized values, never from the
/// renderer.
pub(crate) fn build_confirm_body(
    title: &str,
    description: &str,
    repos: &[std::path::PathBuf],
    targets: &[String],
) -> String {
    let mut body = format!("{title}\n\n{description}");
    if !repos.is_empty() {
        body.push_str("\n\nRepository:\n");
        for repo in repos.iter().take(20) {
            body.push_str(&format!("• {}\n", repo.display()));
        }
    }
    if !targets.is_empty() {
        body.push_str("\n\nAffected:\n");
        for target in targets.iter().take(20) {
            body.push_str(&format!("• {target}\n"));
        }
        if targets.len() > 20 {
            // Never hide affected targets behind a display cut-off without
            // saying so.
            body.push_str(&format!("…and {} more\n", targets.len() - 20));
        }
    }
    body
}

/// Present a native OS confirmation dialog and await the user's choice.
pub(crate) async fn show_native_confirm(
    app: &tauri::AppHandle,
    title: &str,
    body: &str,
) -> Result<bool, AppError> {
    use tauri_plugin_dialog::DialogExt;

    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .message(body.to_string())
        .title(title.to_string())
        .kind(tauri_plugin_dialog::MessageDialogKind::Warning)
        .buttons(tauri_plugin_dialog::MessageDialogButtons::OkCancel)
        .show(move |ok| {
            let _ = tx.send(ok);
        });
    rx.await
        .map_err(|_| AppError::Other("confirmation dialog closed without a result".into()))
}

/// The only mint path for confirmation tickets. Shows a native dialog; mints a
/// single-use ticket bound to the exact operation, canonical repository, and
/// target set only after the user clicks OK.
#[tauri::command]
pub async fn authorize_operation(
    app: tauri::AppHandle,
    ops: State<'_, OpManager>,
    operation: String,
    targets: Vec<String>,
    repo: String,
) -> Result<OperationTicket, AppError> {
    let policy = operation_policy::policy(&operation)?;
    let repo_canon = std::fs::canonicalize(&repo)
        .map_err(|e| AppError::Git(format!("invalid repository path: {e}")))?;

    // Opaque text only — never HTML — so an untrusted remote name cannot inject.
    let body = build_confirm_body(
        &policy.title,
        &policy.description,
        std::slice::from_ref(&repo_canon),
        &targets,
    );

    let confirmed = show_native_confirm(&app, &format!("Confirm: {}", policy.title), &body).await?;
    if !confirmed {
        return Err(AppError::Cancelled);
    }

    let nonce = uuid::Uuid::new_v4().to_string();
    ops.register_ticket(
        nonce.clone(),
        &operation,
        &repo_canon,
        hash_targets(&targets),
        TICKET_TTL,
    );
    Ok(OperationTicket { nonce })
}

/// Snapshot of every in-flight operation (for a progress / task-manager view).
#[tauri::command]
pub fn list_active_ops(ops: State<'_, OpManager>) -> Vec<OpSnapshot> {
    ops.snapshots()
}

/// Ownership label for cancellation binding.
///
/// A Tauri command that starts an operation records this label on its
/// [`crate::services::op_manager::RunOptions`]; the cancel command then passes
/// the *calling* window's label to
/// [`crate::services::op_manager::OpManager::cancel_owned`], which refuses a
/// request from any other window.
///
/// This is a framework-supplied identity, not authentication: it binds a cancel
/// request to the window that started the work, but a compromised renderer can
/// still claim its own label, and operations started without an owner claim stay
/// cancellable by any caller. See the P0-6 report for that residual gap.
pub fn window_owner_label(window: &tauri::WebviewWindow) -> String {
    format!("window:{}", window.label())
}

#[cfg(test)]
mod tests {
    use super::build_confirm_body;
    use std::path::PathBuf;

    /// F-3: the destructive-operation dialog must name the canonical repository
    /// the operation will mutate — a description plus target list alone does not
    /// tell the user which checkout they are approving.
    #[test]
    fn destructive_confirmation_body_names_the_canonical_repository() {
        let repo = PathBuf::from("/Users/example/projects/alpha");
        let body = build_confirm_body(
            "Discard changes",
            "This operation cannot be undone.",
            std::slice::from_ref(&repo),
            &["src/main.rs".to_string()],
        );

        assert!(body.contains("Discard changes"), "title: {body}");
        assert!(
            body.contains("This operation cannot be undone."),
            "description: {body}"
        );
        assert!(
            body.contains("/Users/example/projects/alpha"),
            "the repository path is disclosed: {body}"
        );
        assert!(body.contains("src/main.rs"), "targets: {body}");
    }

    #[test]
    fn multi_repository_confirmation_lists_every_repository() {
        let repos = vec![PathBuf::from("/repos/a"), PathBuf::from("/repos/b")];
        let body = build_confirm_body("Pull all", "desc", &repos, &[]);
        assert!(body.contains("/repos/a"));
        assert!(body.contains("/repos/b"));
        assert!(!body.contains("Affected:"), "no empty target section");
    }

    #[test]
    fn confirmation_body_never_drops_targets_without_saying_so() {
        let targets: Vec<String> = (0..25).map(|i| format!("target-{i}")).collect();
        let body = build_confirm_body("Clean", "desc", &[PathBuf::from("/repo")], &targets);
        assert!(body.contains("…and 5 more"), "cut-off is disclosed: {body}");
    }
}
