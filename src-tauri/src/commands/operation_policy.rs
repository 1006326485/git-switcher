use serde::{Deserialize, Serialize};

use crate::AppError;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OperationRisk {
    Destructive,
    HistoryRewrite,
    BatchDestructive,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OperationPolicy {
    pub operation: String,
    pub risk: OperationRisk,
    pub title: String,
    pub description: String,
    pub confirm_label: String,
    pub requires_confirmation: bool,
    pub allow_skip_confirmation: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OperationTarget {
    pub path: String,
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OperationPreview {
    pub policy: OperationPolicy,
    pub targets: Vec<OperationTarget>,
}

/// Resolves the confirmation copy for one operation from the catalogue.
///
/// Each arm only names its risk and the catalogue stem; the three strings
/// come from `backend.policy.<stem>{Title,Desc,Confirm}` so the dialog copy
/// follows the UI language.
pub fn policy(operation: &str) -> Result<OperationPolicy, AppError> {
    let (risk, stem) = match operation {
        "git_reset" => (OperationRisk::HistoryRewrite, "resetRepository"),
        "git_clean" => (OperationRisk::Destructive, "deleteUntrackedFiles"),
        "git_stash_drop" => (OperationRisk::Destructive, "dropStash"),
        "delete_branch" | "delete_merged_branches" => (OperationRisk::Destructive, "deleteBranch"),
        "git_remove_worktree" => (OperationRisk::Destructive, "removeWorktree"),
        "git_delete_tag" => (OperationRisk::Destructive, "deleteTag"),
        "git_apply_patch" => (OperationRisk::HistoryRewrite, "applyPatch"),
        "git_rebase" | "git_squash_commits" | "git_drop_commit" | "git_reword_commit"
        | "git_amend" => (OperationRisk::HistoryRewrite, "rewriteHistory"),
        "git_revert" => (OperationRisk::HistoryRewrite, "revertCommit"),
        "git_push_force" => (OperationRisk::HistoryRewrite, "forcePush"),
        "git_delete_remote_branch" => (OperationRisk::Destructive, "deleteRemoteBranch"),
        "git_cherry_pick" | "git_cherry_pick_range" => {
            (OperationRisk::HistoryRewrite, "cherryPickCommits")
        }
        "task_workspace_execute"
        | "push_all"
        | "push_ahead"
        | "sync_all"
        | "pull_all"
        | "pull_behind" => (OperationRisk::BatchDestructive, "runBatchGitOperation"),
        "git_discard_file" => (OperationRisk::Destructive, "discardFile"),
        "switch_branch" => (OperationRisk::Destructive, "switchBranch"),
        "git_stash_pop" => (OperationRisk::Destructive, "stashPop"),
        "git_remove_remote" => (OperationRisk::Destructive, "removeRemote"),
        "git_set_remote_url" => (OperationRisk::Destructive, "setRemoteUrl"),
        "git_resolve_conflict" => (OperationRisk::Destructive, "resolveConflict"),
        "git_checkout_commit" => (OperationRisk::Destructive, "checkoutCommit"),
        "git_abort_merge" | "git_abort_cherry_pick" | "git_rebase_abort" | "git_revert_abort" => {
            (OperationRisk::Destructive, "abortOperation")
        }
        "git_merge_continue"
        | "git_cherry_pick_continue"
        | "git_rebase_continue"
        | "git_rebase_skip"
        | "git_revert_continue" => (OperationRisk::Destructive, "continueOperation"),
        "git_bisect_start" | "git_bisect_good" | "git_bisect_bad" => {
            (OperationRisk::Destructive, "bisectStart")
        }
        "git_bisect_reset" => (OperationRisk::HistoryRewrite, "bisectReset"),
        "git_prune_worktrees" => (OperationRisk::Destructive, "pruneWorktrees"),
        _ => {
            return Err(AppError::NotFound(crate::i18n::tl(
                "backend.policy.unknownPolicy",
                &[("operation", operation)],
            )));
        }
    };

    let title_key = format!("backend.policy.{}Title", stem);
    let description_key = format!("backend.policy.{}Desc", stem);
    let confirm_label_key = format!("backend.policy.{}Confirm", stem);

    Ok(OperationPolicy {
        operation: operation.to_string(),
        risk,
        title: crate::i18n::tl(&title_key, &[]),
        description: crate::i18n::tl(&description_key, &[]),
        confirm_label: crate::i18n::tl(&confirm_label_key, &[]),
        requires_confirmation: true,
        allow_skip_confirmation: false,
    })
}

/// Like [`policy`] but returns `None` for operations that are not destructive
/// (they carry no confirmation policy). Lets the operation manager ask
/// "does this operation require confirmation?" without treating a
/// non-destructive op name as an error.
pub fn policy_opt(operation: &str) -> Option<OperationPolicy> {
    policy(operation).ok()
}

#[tauri::command]
pub fn get_operation_preview(
    operation: String,
    targets: Vec<OperationTarget>,
) -> Result<OperationPreview, AppError> {
    if targets.is_empty() {
        return Err(AppError::Other(crate::i18n::tl(
            "backend.policy.emptyImpact",
            &[],
        )));
    }

    Ok(OperationPreview {
        policy: policy(&operation)?,
        targets,
    })
}

#[cfg(test)]
mod tests {
    use super::{get_operation_preview, OperationRisk, OperationTarget};

    #[test]
    fn destructive_operations_always_require_confirmation_without_skip() {
        let preview = get_operation_preview(
            "git_clean".to_string(),
            vec![OperationTarget {
                path: "/tmp/example".to_string(),
                label: "notes.txt".to_string(),
            }],
        )
        .unwrap();

        assert_eq!(preview.policy.risk, OperationRisk::Destructive);
        assert!(preview.policy.requires_confirmation);
        assert!(!preview.policy.allow_skip_confirmation);
    }

    /// GATE E2: `git_discard_file` deleted worktree content with no policy
    /// arm at all, so the confirmation dialog could not even be rendered.
    #[test]
    fn discard_file_policy_resolves_in_both_languages() {
        use crate::i18n;
        let p = super::policy("git_discard_file").expect("git_discard_file must have a policy");
        assert!(p.requires_confirmation);
        assert!(!p.allow_skip_confirmation);
        assert_eq!(p.risk, OperationRisk::Destructive);
        assert_ne!(p.title, "backend.policy.discardFileTitle");
        assert_ne!(p.description, "backend.policy.discardFileDesc");
        assert_ne!(p.confirm_label, "backend.policy.discardFileConfirm");
        // zh-CN must resolve too (the same key lookup, different table).
        assert_ne!(
            i18n::t("zh-CN", "backend.policy.discardFileTitle", &[]),
            "backend.policy.discardFileTitle"
        );
    }

    #[test]
    fn rejects_unknown_operations_and_empty_impact_lists() {
        assert!(get_operation_preview("unknown".to_string(), vec![]).is_err());
        assert!(get_operation_preview(
            "unknown".to_string(),
            vec![OperationTarget {
                path: "/tmp/example".to_string(),
                label: "example".to_string(),
            }]
        )
        .is_err());
    }

    #[test]
    fn every_policy_stem_resolves_in_both_languages() {
        use crate::i18n;
        let stems = [
            "resetRepository",
            "deleteUntrackedFiles",
            "dropStash",
            "deleteBranch",
            "removeWorktree",
            "deleteTag",
            "applyPatch",
            "rewriteHistory",
            "revertCommit",
            "forcePush",
            "deleteRemoteBranch",
            "cherryPickCommits",
            "runBatchGitOperation",
            "discardFile",
            "switchBranch",
            "stashPop",
            "removeRemote",
            "setRemoteUrl",
            "resolveConflict",
            "checkoutCommit",
            "abortOperation",
            "continueOperation",
            "bisectStart",
            "bisectReset",
            "pruneWorktrees",
        ];
        for stem in stems {
            for suffix in ["Title", "Desc", "Confirm"] {
                let key = format!("backend.policy.{}{}", stem, suffix);
                let en = i18n::t("en", &key, &[]);
                assert_ne!(en, key, "missing English copy for {key}");
                assert_ne!(
                    i18n::t("zh-CN", &key, &[]),
                    key,
                    "missing zh-CN copy for {key}"
                );
            }
        }
        // The catalogue is the source of the English copy, so pin it byte for
        // byte — a locale edit must not silently change what users see.
        assert_eq!(
            i18n::t("en", "backend.policy.resetRepositoryTitle", &[]),
            "Reset repository"
        );
        assert_eq!(
            i18n::t("en", "backend.policy.forcePushDesc", &[]),
            "This rewrites the remote branch with --force-with-lease. Commits that exist only on the remote are discarded unless they match the remote-tracking ref."
        );
        assert_eq!(
            i18n::t("en", "backend.policy.cherryPickCommitsConfirm", &[]),
            "Cherry-pick"
        );
        assert_eq!(
            i18n::t(
                "en",
                "backend.policy.unknownPolicy",
                &[("operation", "git_whatever")]
            ),
            "No destructive-operation policy is registered for 'git_whatever'"
        );
        assert_eq!(
            i18n::t("en", "backend.policy.emptyImpact", &[]),
            "A destructive operation must name at least one affected target"
        );
    }
}
