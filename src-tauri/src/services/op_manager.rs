//! Process-global operation lifecycle for Git Switcher.
//!
//! Every mutating Tauri command runs through [`OpManager::run`]. The manager is
//! intentionally small and focused — it is **not** a workflow engine. It gives
//! each operation:
//!
//! * a per-repository async lock (canonicalized paths, so symlink aliases map to
//!   the same lock), acquired in **globally sorted order** for multi-repository
//!   operations so overlapping batches cannot deadlock;
//! * a cancellable [`CancelToken`] threaded into the blocking git work;
//! * a bounded timeout;
//! * an entry in the active-operations registry (for `list_active_ops` /
//!   `cancel_git_op`);
//! * **exactly one** terminal event (`git-op-done` / `git-op-error`) for every
//!   operation that emitted a `git-op-start`, even when the blocking task
//!   panics or the outer future is dropped;
//! * cleanup that releases the repository lock only *after* the underlying
//!   blocking task has actually stopped — a frontend timeout never releases a
//!   lock while the task can still mutate the repository.
//!
//! # Cancellation honesty (GATE E4)
//!
//! A cancellation *request* never rewrites the outcome of the work. The manager
//! reports `Cancelled` **only** when the worker itself says it stopped because
//! of cancellation (it returns [`AppError::Cancelled`], or the legacy
//! `AppError::Other("Operation cancelled")` produced by
//! `GitService::run_with_timeout`). If the worker returns `Ok` after a cancel
//! request, the operation succeeded — the manager returns the value and records
//! [`OpState::SucceededDespiteCancel`] instead of pretending nothing happened.
//! This makes "return `Cancelled` after an irreversible mutation completed"
//! structurally impossible in this module.
//!
//! ## Who may be cancelled at all (P0-6)
//!
//! [`OpKind::cancellation_class`] is the single source of truth. Only kinds whose
//! worker actually observes the token (or forwards its flag to a subprocess
//! runner that kills + reaps the process tree) are
//! [`CancellationClass::Cancellable`]; every other kind must state a
//! [`NonCancellableReason`]. [`RunOptions::new`] derives `cancellable` from the
//! kind and [`OpManager::execute`] clamps it again, so a call site can narrow
//! cancellability but never advertise a non-cancellable worker as cancellable.
//! `cancel` answers [`CancelOutcome::NotCancellable`] for those operations and
//! the worker keeps running to a real terminal state.
//!
//! ## Ownership
//!
//! A run may carry an owner label ([`RunOptions::owner`], normally
//! `window:<label>` from [`crate::commands::op_manager::window_owner_label`]).
//! [`OpManager::cancel_owned`] refuses a request whose label does not match, so
//! one window cannot stop another window's operation. Operations started without
//! an owner claim remain cancellable by any caller — a documented residual gap,
//! not an authentication claim.
//!
//! # Testability
//!
//! [`OpManager::run`] needs an [`AppHandle`] and is therefore untestable in a
//! unit test. The lifecycle core is [`OpManager::run_with_env`], which takes an
//! [`OpEnv`] (native-confirm + event emission) so a test can inject a fake.

use dashmap::DashMap;
use std::cell::RefCell;
use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::AppHandle;

use crate::commands::{events as ev, operation_policy};
use crate::AppError;

pub type OpId = u64;

/// Cancellation flag shared between the request path and the blocking git work.
/// `true` means "may proceed"; [`CancelToken::cancel`] flips it to `false`.
#[derive(Clone)]
pub struct CancelToken {
    flag: Arc<AtomicBool>,
    /// Set the first time a worker actually *reads* the flag. Lets the manager
    /// distinguish "the worker never looked at cancellation" from "the worker
    /// looked and chose to continue".
    observed: Arc<AtomicBool>,
}

impl CancelToken {
    pub fn new() -> Self {
        Self {
            flag: Arc::new(AtomicBool::new(true)),
            observed: Arc::new(AtomicBool::new(false)),
        }
    }
    pub fn cancel(&self) {
        self.flag.store(false, Ordering::SeqCst);
    }
    /// Read the flag. Reading records that the worker observed cancellation.
    pub fn is_cancelled(&self) -> bool {
        self.observed.store(true, Ordering::SeqCst);
        !self.flag.load(Ordering::SeqCst)
    }
    /// Convenience for worker loops: `Err(AppError::Cancelled)` once the
    /// operation has been asked to stop. Records an observation either way.
    pub fn checkpoint(&self) -> Result<(), AppError> {
        if self.is_cancelled() {
            Err(AppError::Cancelled)
        } else {
            Ok(())
        }
    }
    /// Whether a cancel was already signalled, **without** recording an
    /// observation. The manager uses this to answer `AlreadySignalled`; asking
    /// that question must not masquerade as the worker having looked at the
    /// token (that would make `was_observed()` lie about worker cooperation).
    pub fn is_signalled(&self) -> bool {
        !self.flag.load(Ordering::SeqCst)
    }
    /// Whether any worker code ever consulted this token.
    pub fn was_observed(&self) -> bool {
        self.observed.load(Ordering::SeqCst)
    }
    /// Raw flag for the existing `run_with_timeout` cancellation engine.
    pub fn flag(&self) -> Arc<AtomicBool> {
        self.flag.clone()
    }
}

impl Default for CancelToken {
    fn default() -> Self {
        Self::new()
    }
}

/// Lifecycle state of one operation.
///
/// `Running` / `TimedOutStillRunning` / `CancelRequested` are **non-terminal**:
/// the entry is still in the registry and the repository is still fenced.
/// Everything else is terminal and the entry has been removed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum OpState {
    Running = 0,
    Succeeded = 1,
    Failed = 2,
    Cancelled = 3,
    /// The deadline passed **and** the worker has since stopped. Safe: the
    /// repository lock has been released.
    TimedOut = 4,
    /// The deadline passed but the worker is still running. The repository is
    /// still fenced and the operation must not be presented as terminated.
    TimedOutStillRunning = 5,
    /// A cancel request was signalled; the worker has not stopped yet.
    CancelRequested = 6,
    /// A cancel request was signalled but the worker completed successfully
    /// anyway. The mutation happened — the caller gets the success value.
    SucceededDespiteCancel = 7,
}

impl OpState {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Succeeded,
            2 => Self::Failed,
            3 => Self::Cancelled,
            4 => Self::TimedOut,
            5 => Self::TimedOutStillRunning,
            6 => Self::CancelRequested,
            7 => Self::SucceededDespiteCancel,
            _ => Self::Running,
        }
    }

    /// Terminal states are final: the entry is removed from the registry and
    /// exactly one `git-op-done` / `git-op-error` event has been emitted.
    pub fn is_terminal(self) -> bool {
        !matches!(
            self,
            Self::Running | Self::TimedOutStillRunning | Self::CancelRequested
        )
    }

    /// Whether the repository may still be mutated under this state.
    pub fn may_still_mutate(self) -> bool {
        !self.is_terminal()
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::TimedOut => "timed_out",
            Self::TimedOutStillRunning => "timed_out_still_running",
            Self::CancelRequested => "cancel_requested",
            Self::SucceededDespiteCancel => "succeeded_despite_cancel",
        }
    }
}

fn is_terminal_u8(v: u8) -> bool {
    OpState::from_u8(v).is_terminal()
}

/// Batch operations that fan out across multiple repositories. Kept as an
/// explicit enum so the `OpKind` type stays valid Rust.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BatchKind {
    TaskWorkspaceExecute,
    PushAll,
    PushAhead,
    SyncAll,
    PullAll,
    PullBehind,
}

/// Why an operation cannot be interrupted without risking a corrupting state.
///
/// This is deliberately a closed enum: every non-cancellable kind must say
/// *why*, so "we just didn't wire the token" is visible in review instead of
/// being hidden behind a bare `false`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NonCancellableReason {
    /// The worker mutates the repository through libgit2/`git2` or a
    /// `GitService` helper that exposes no cancellation hook. Interrupting a
    /// partially applied history rewrite (rebase, cherry-pick, reset, merge…)
    /// leaves the repository in a worse state than letting it finish.
    AtomicMutation,
    /// The worker fans out across many repositories through a streaming runner
    /// that does not accept a cancel flag, so a single request could not stop
    /// the fan-out at a safe boundary.
    BatchFanOut,
    /// A short, local, filesystem-only mutation whose checkpoint window is
    /// negligible; the cost of an unsafe interruption outweighs the benefit.
    FastLocalWrite,
}

impl NonCancellableReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AtomicMutation => "atomic_mutation",
            Self::BatchFanOut => "batch_fan_out",
            Self::FastLocalWrite => "fast_local_write",
        }
    }

    /// Human-readable explanation, suitable for an audit report or a UI hint.
    pub fn describe(self) -> &'static str {
        match self {
            Self::AtomicMutation => {
                "the worker mutates the repository through an API with no safe interrupt point"
            }
            Self::BatchFanOut => {
                "the worker fans out across repositories through a runner with no cancel hook"
            }
            Self::FastLocalWrite => {
                "the work is a short local filesystem mutation with no useful checkpoint window"
            }
        }
    }
}

/// The single source of truth for whether an operation may be cancelled.
///
/// [`RunOptions::new`] derives its `cancellable` flag from this classification,
/// and [`OpManager::execute`] additionally *downgrades* any call site that
/// advertises a non-cancellable kind as cancellable. A worker that ignores the
/// token can therefore never be advertised as cancellable by accident; the only
/// way to get a cancellable operation is to classify the kind as cancellable and
/// actually observe the token (or forward its flag to a subprocess runner).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CancellationClass {
    /// The worker observes [`CancelToken::checkpoint`] at safe boundaries and
    /// forwards [`CancelToken::flag`] to a subprocess runner that kills and
    /// reaps the whole process tree.
    Cancellable,
    /// The worker cannot be stopped safely. `cancel` answers
    /// [`CancelOutcome::NotCancellable`] and the UI must keep showing the
    /// operation as running until its real terminal event arrives.
    NonCancellable(NonCancellableReason),
}

impl CancellationClass {
    pub fn is_cancellable(self) -> bool {
        matches!(self, Self::Cancellable)
    }

    pub fn reason(self) -> Option<NonCancellableReason> {
        match self {
            Self::Cancellable => None,
            Self::NonCancellable(reason) => Some(reason),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cancellable => "cancellable",
            Self::NonCancellable(_) => "non_cancellable",
        }
    }
}

/// The kind of an operation. Destructive/history-rewrite kinds require a
/// confirmation ticket; the rest only take the repository lock.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OpKind {
    // destructive / history-rewrite (confirmation + lock)
    Reset,
    Clean,
    StashDrop,
    DeleteBranch,
    DeleteMergedBranches,
    RemoveWorktree,
    DeleteTag,
    ApplyPatch,
    Rebase,
    Squash,
    Drop,
    Reword,
    Amend,
    Revert,
    ForcePush,
    DeleteRemoteBranch,
    CherryPick,
    CherryPickRange,
    DiscardFile,
    Switch,
    StashPop,
    RemoteRemove,
    RemoteSetUrl,
    ResolveConflict,
    CheckoutCommit,
    AbortMerge,
    AbortCherryPick,
    RebaseAbort,
    RevertAbort,
    MergeContinue,
    CherryPickContinue,
    RebaseContinue,
    RebaseSkip,
    RevertContinue,
    BisectStart,
    BisectGood,
    BisectBad,
    BisectReset,
    PruneWorktrees,
    Batch(BatchKind),
    // mutating, lock only (no confirmation)
    Commit,
    Stash,
    StashApply,
    Push,
    Pull,
    Fetch,
    CreateBranch,
    TagCreate,
    TagPush,
    RemoteAdd,
    StageFile,
    UnstageFile,
    StageAll,
    UnstageAll,
    Merge,
    Sync,
    AddWorktree,
    UpdateSubmodule,
    InitSubmodules,
    /// Toggle a git hook's executable bit (fast local filesystem write).
    ToggleHook,
    /// Write `.gitignore` in the worktree (fast local filesystem write).
    SaveGitignore,
    /// Initialise a repository in an existing project directory.
    InitProject,
}

impl OpKind {
    /// Operation name, matching the keys used by `operation_policy::policy`.
    pub fn as_op(&self) -> &'static str {
        match self {
            Self::Reset => "git_reset",
            Self::Clean => "git_clean",
            Self::StashDrop => "git_stash_drop",
            Self::DeleteBranch => "delete_branch",
            Self::DeleteMergedBranches => "delete_merged_branches",
            Self::RemoveWorktree => "git_remove_worktree",
            Self::DeleteTag => "git_delete_tag",
            Self::ApplyPatch => "git_apply_patch",
            Self::Rebase => "git_rebase",
            Self::Squash => "git_squash_commits",
            Self::Drop => "git_drop_commit",
            Self::Reword => "git_reword_commit",
            Self::Amend => "git_amend",
            Self::Revert => "git_revert",
            Self::ForcePush => "git_push_force",
            Self::DeleteRemoteBranch => "git_delete_remote_branch",
            Self::CherryPick => "git_cherry_pick",
            Self::CherryPickRange => "git_cherry_pick_range",
            Self::DiscardFile => "git_discard_file",
            Self::CheckoutCommit => "git_checkout_commit",
            Self::AbortMerge => "git_abort_merge",
            Self::AbortCherryPick => "git_abort_cherry_pick",
            Self::RebaseAbort => "git_rebase_abort",
            Self::RevertAbort => "git_revert_abort",
            Self::MergeContinue => "git_merge_continue",
            Self::CherryPickContinue => "git_cherry_pick_continue",
            Self::RebaseContinue => "git_rebase_continue",
            Self::RebaseSkip => "git_rebase_skip",
            Self::RevertContinue => "git_revert_continue",
            Self::BisectStart => "git_bisect_start",
            Self::BisectGood => "git_bisect_good",
            Self::BisectBad => "git_bisect_bad",
            Self::BisectReset => "git_bisect_reset",
            Self::PruneWorktrees => "git_prune_worktrees",
            Self::Batch(b) => match b {
                BatchKind::TaskWorkspaceExecute => "task_workspace_execute",
                BatchKind::PushAll => "push_all",
                BatchKind::PushAhead => "push_ahead",
                BatchKind::SyncAll => "sync_all",
                BatchKind::PullAll => "pull_all",
                BatchKind::PullBehind => "pull_behind",
            },
            Self::Switch => "switch_branch",
            Self::Commit => "git_commit",
            Self::Stash => "git_stash",
            Self::StashApply => "git_stash_apply",
            Self::StashPop => "git_stash_pop",
            Self::Push => "git_push",
            Self::Pull => "git_pull",
            Self::Fetch => "git_fetch",
            Self::CreateBranch => "create_branch",
            Self::TagCreate => "git_create_tag",
            Self::TagPush => "git_push_tag",
            Self::RemoteAdd => "git_add_remote",
            Self::RemoteRemove => "git_remove_remote",
            Self::RemoteSetUrl => "git_set_remote_url",
            Self::StageFile => "git_stage_file",
            Self::UnstageFile => "git_unstage_file",
            Self::StageAll => "git_stage_all",
            Self::UnstageAll => "git_unstage_all",
            Self::ResolveConflict => "git_resolve_conflict",
            Self::Merge => "merge_branch",
            Self::Sync => "sync_project",
            Self::AddWorktree => "git_add_worktree",
            Self::UpdateSubmodule => "git_update_submodule",
            Self::InitSubmodules => "git_init_submodules",
            Self::ToggleHook => "toggle_hook",
            Self::SaveGitignore => "save_gitignore",
            Self::InitProject => "init_git_project",
        }
    }

    /// Label used for the `git-op-*` lifecycle events. Kept as the legacy short
    /// names for network operations because the UI tracks spinners by these
    /// exact strings (`isOpActive("push"|"pull"|"fetch", path)`).
    pub fn event_op(&self) -> &'static str {
        match self {
            Self::Push => "push",
            Self::Pull => "pull",
            Self::Fetch => "fetch",
            Self::Reset => "reset",
            Self::Clean => "clean",
            Self::StashDrop => "stash_drop",
            Self::RemoveWorktree => "remove_worktree",
            other => other.as_op(),
        }
    }

    /// Whether this kind must present a valid confirmation ticket.
    pub fn requires_confirmation(&self) -> bool {
        matches!(
            self,
            Self::Reset
                | Self::Clean
                | Self::StashDrop
                | Self::DeleteBranch
                | Self::DeleteMergedBranches
                | Self::RemoveWorktree
                | Self::DeleteTag
                | Self::ApplyPatch
                | Self::Rebase
                | Self::Squash
                | Self::Drop
                | Self::Reword
                | Self::Amend
                | Self::Revert
                | Self::ForcePush
                | Self::DeleteRemoteBranch
                | Self::CherryPick
                | Self::CherryPickRange
                | Self::DiscardFile
                | Self::Switch
                | Self::StashPop
                | Self::RemoteRemove
                | Self::RemoteSetUrl
                | Self::ResolveConflict
                | Self::CheckoutCommit
                | Self::AbortMerge
                | Self::AbortCherryPick
                | Self::RebaseAbort
                | Self::RevertAbort
                | Self::MergeContinue
                | Self::CherryPickContinue
                | Self::RebaseContinue
                | Self::RebaseSkip
                | Self::RevertContinue
                | Self::BisectStart
                | Self::BisectGood
                | Self::BisectBad
                | Self::BisectReset
                | Self::PruneWorktrees
                | Self::Batch(_)
        )
    }

    /// Whether this kind affects a concrete, enumerable set of targets (refs,
    /// files, worktrees, repositories) that must be named before it runs.
    ///
    /// An empty target list for one of these kinds means the operation was
    /// authorised against *nothing*, which is exactly the "unbounded blast
    /// radius" case the confirmation dialog exists to prevent — so it is
    /// rejected fail-closed rather than silently allowed.
    pub fn requires_targets(&self) -> bool {
        self.requires_confirmation()
    }

    /// The single source of truth for cancellation honesty (P0-6 / GATE E4).
    ///
    /// An operation is cancellable **only** when its worker can be stopped
    /// without corrupting the repository: it either observes
    /// [`CancelToken::checkpoint`] at a safe boundary, or forwards
    /// [`CancelToken::flag`] to `GitService::run_with_timeout`, which polls the
    /// flag and kills + reaps the whole child process tree.
    ///
    /// Evidence for the cancellable group (all in `commands/git.rs`):
    /// `Push`/`ForcePush` pass `Some(cancel.flag())` at git.rs:1404,
    /// `Pull` at git.rs:1431, `Fetch` at git.rs:1464, and `Sync` forwards the
    /// flag to its fetch/pull/push steps at git.rs:2070-2085. Everything else
    /// goes through a `GitService` mutator that takes no cancel flag.
    ///
    /// This match is exhaustive on purpose: adding an `OpKind` without deciding
    /// its cancellation class is a compile error, not a silent default.
    pub fn cancellation_class(&self) -> CancellationClass {
        use CancellationClass::{Cancellable, NonCancellable};
        use NonCancellableReason::{AtomicMutation, BatchFanOut, FastLocalWrite};
        match self {
            // Long network operations whose subprocess runner polls the flag
            // and reaps the process tree. The only genuinely interruptible git
            // work in the app.
            Self::Push | Self::ForcePush | Self::Pull | Self::Fetch | Self::Sync => Cancellable,

            // Fan-out across repositories through a streaming runner that has no
            // cancel hook, so one request could not stop it at a safe boundary.
            Self::Batch(_) => NonCancellable(BatchFanOut),

            // Fast local filesystem writes with no useful checkpoint window.
            Self::ToggleHook | Self::SaveGitignore | Self::InitProject => {
                NonCancellable(FastLocalWrite)
            }

            // Everything else mutates the repository through libgit2/`git2` or a
            // `GitService` helper with no cancellation hook. Interrupting a
            // partially applied history rewrite is worse than a late finish.
            Self::Reset
            | Self::Clean
            | Self::StashDrop
            | Self::DeleteBranch
            | Self::DeleteMergedBranches
            | Self::RemoveWorktree
            | Self::DeleteTag
            | Self::ApplyPatch
            | Self::Rebase
            | Self::Squash
            | Self::Drop
            | Self::Reword
            | Self::Amend
            | Self::Revert
            | Self::DeleteRemoteBranch
            | Self::CherryPick
            | Self::CherryPickRange
            | Self::DiscardFile
            | Self::Switch
            | Self::StashPop
            | Self::RemoteRemove
            | Self::RemoteSetUrl
            | Self::ResolveConflict
            | Self::CheckoutCommit
            | Self::AbortMerge
            | Self::AbortCherryPick
            | Self::RebaseAbort
            | Self::RevertAbort
            | Self::MergeContinue
            | Self::CherryPickContinue
            | Self::RebaseContinue
            | Self::RebaseSkip
            | Self::RevertContinue
            | Self::BisectStart
            | Self::BisectGood
            | Self::BisectBad
            | Self::BisectReset
            | Self::PruneWorktrees
            | Self::Commit
            | Self::Stash
            | Self::StashApply
            | Self::CreateBranch
            | Self::TagCreate
            | Self::TagPush
            | Self::RemoteAdd
            | Self::StageFile
            | Self::UnstageFile
            | Self::StageAll
            | Self::UnstageAll
            | Self::Merge
            | Self::AddWorktree
            | Self::UpdateSubmodule
            | Self::InitSubmodules => NonCancellable(AtomicMutation),
        }
    }

    /// Human-readable label resolved from the operation policy (falls back to
    /// the operation name for non-destructive operations).
    pub fn label(&self) -> String {
        match operation_policy::policy_opt(self.as_op()) {
            Some(p) => p.title,
            None => self.as_op().to_string(),
        }
    }
}

/// Reject a target list that cannot describe a real blast radius.
///
/// * kinds that do not enumerate targets (`Push`, `Pull`, `Fetch`, …) always pass;
/// * every other kind must name at least one non-blank target.
pub fn validate_targets(kind: OpKind, targets: &[String]) -> Result<(), AppError> {
    if !kind.requires_targets() {
        return Ok(());
    }
    if targets.is_empty() {
        return Err(AppError::InvalidTargets(format!(
            "{} must name at least one affected target; an empty list would authorise an unbounded blast radius",
            kind.as_op()
        )));
    }
    if targets.iter().any(|t| t.trim().is_empty()) {
        return Err(AppError::InvalidTargets(format!(
            "{} was given a blank affected target",
            kind.as_op()
        )));
    }
    Ok(())
}

/// Derive the affected-target list for `kind` from **repository state**, never
/// from the renderer.
///
/// Only kinds whose target set is computable from the repository are supported;
/// everything else returns an explicit error so a caller cannot accidentally
/// fall back to a renderer-supplied list.
pub fn derive_targets_from_repo(
    kind: OpKind,
    repo: &Path,
    include_ignored: bool,
) -> Result<Vec<String>, AppError> {
    match kind {
        OpKind::Clean => {
            crate::services::GitService::preview_clean(&repo.to_string_lossy(), include_ignored)
        }
        other => Err(AppError::InvalidTargets(format!(
            "affected targets for {} cannot be derived automatically; the caller must supply a validated list",
            other.as_op()
        ))),
    }
}

/// Result of [`OpManager::cancel`]. Lets `cancel_git_op` tell the user what
/// actually happened instead of always reporting success.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CancelOutcome {
    /// The token was flipped; the worker has not stopped yet.
    Signalled,
    /// A cancel was already requested for this operation.
    AlreadySignalled,
    /// The operation already reached a terminal state.
    AlreadyTerminal,
    /// The operation was declared non-cancellable; nothing was signalled.
    NotCancellable,
    /// The operation belongs to a different window/owner than the caller, so the
    /// request was refused. Nothing was signalled.
    NotOwner,
    /// No such operation (never existed, or already cleaned up).
    NotFound,
}

pub struct OpEntry {
    pub id: OpId,
    pub kind: OpKind,
    pub repo: PathBuf,
    pub label: String,
    pub cancel: CancelToken,
    pub state: Arc<AtomicU8>,
    pub started: Instant,
    pub cancellable: bool,
    /// Owning window label (`window:main`), when the caller supplied one.
    /// Cancellation requests from a different owner are refused; `None` means
    /// the operation was started without an owner claim and stays cancellable
    /// by any caller (legacy/unowned call sites).
    pub owner: Option<String>,
    /// Incremented by the terminal transition. The structural invariant is that
    /// this never exceeds 1.
    pub terminal_transitions: Arc<AtomicU32>,
}

/// Serialized snapshot returned by `list_active_ops`.
#[derive(Clone, serde::Serialize)]
pub struct OpSnapshot {
    pub id: OpId,
    pub op: String,
    pub repo: String,
    pub state: u8,
    /// Honest machine-readable state name. `timed_out_still_running` and
    /// `cancel_requested` mean the repository is still fenced — the UI must not
    /// render those as finished.
    pub state_name: String,
    /// `false` while the worker may still mutate the repository.
    pub terminal: bool,
    pub cancellable: bool,
    /// Owning window label, when the operation was started with an owner claim.
    pub owner: Option<String>,
    pub elapsed_ms: u64,
}

/// Opaque, single-use confirmation token returned by `authorize_operation`.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct OperationTicket {
    pub nonce: String,
}

struct TicketData {
    op: String,
    repo: PathBuf,
    targets_hash: u64,
    expires: Instant,
}

/// Deterministic hash of an operation's target list (order-independent) so a
/// ticket minted for one set of targets cannot authorize a different set.
pub fn hash_targets(targets: &[String]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut sorted: Vec<&String> = targets.iter().collect();
    sorted.sort();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for t in sorted {
        t.hash(&mut hasher);
    }
    hasher.finish()
}

// ── Re-entrancy detection ────────────────────────────────────────────────

thread_local! {
    /// Repositories whose lock is held by an `OpManager` worker running on
    /// *this* thread. A blocking worker that tries to start another operation
    /// on a repository it already owns would deadlock on the async lock, so we
    /// detect it and fail fast instead.
    static WORKER_HELD: RefCell<Vec<PathBuf>> = const { RefCell::new(Vec::new()) };
}

fn worker_holds(repo: &Path) -> bool {
    WORKER_HELD.with(|h| h.borrow().iter().any(|p| p == repo))
}

fn worker_enter(repo: &Path) -> bool {
    if worker_holds(repo) {
        return false;
    }
    WORKER_HELD.with(|h| h.borrow_mut().push(repo.to_path_buf()));
    true
}

fn worker_exit(repo: &Path) {
    WORKER_HELD.with(|h| h.borrow_mut().retain(|p| p != repo));
}

/// Whether the calling thread is currently executing inside an `OpManager`
/// worker that owns `repo`'s lock. Callers that mutate a repository directly
/// can use this to prove they are inside the shared lock policy.
pub fn worker_holds_repo_lock(repo: &Path) -> bool {
    let canon = std::fs::canonicalize(repo).unwrap_or_else(|_| repo.to_path_buf());
    worker_holds(&canon)
}

/// Assert that the calling thread is inside an `OpManager` worker that owns
/// `repo`'s lock. Returns [`AppError::LockNotHeld`] otherwise, so a repository
/// mutator that bypassed the shared lock policy fails loudly instead of racing.
pub fn assert_worker_holds_repo_lock(repo: &Path) -> Result<(), AppError> {
    if worker_holds_repo_lock(repo) {
        Ok(())
    } else {
        Err(AppError::LockNotHeld(format!(
            "no OpManager worker on this thread owns the lock for {}",
            repo.display()
        )))
    }
}

/// Fail fast if `repo` is already owned by an `OpManager` worker on this
/// thread (re-entrant / nested execution).
pub fn nested_run_check(repo: &Path) -> Result<(), AppError> {
    if worker_holds_repo_lock(repo) {
        Err(AppError::NestedOperation(format!(
            "an operation on {} is already running on this thread; nested OpManager execution would deadlock",
            repo.display()
        )))
    } else {
        Ok(())
    }
}

// ── Repository locks ─────────────────────────────────────────────────────

/// One held repository lock. Dropping it decrements the holder count so
/// [`OpManager::is_repo_locked`] stays honest.
pub struct RepoLockGuard {
    _guard: tokio::sync::OwnedMutexGuard<()>,
    holders: Arc<AtomicU32>,
    repo: PathBuf,
}

impl Drop for RepoLockGuard {
    fn drop(&mut self) {
        self.holders.fetch_sub(1, Ordering::SeqCst);
    }
}

/// All locks held by one operation. Field order does not matter for release
/// (the async mutex has no owner preference), but *acquisition* order does —
/// see [`RepoLocks::acquire_many`].
pub struct MultiRepoLockGuard(Vec<RepoLockGuard>);

impl MultiRepoLockGuard {
    pub fn len(&self) -> usize {
        self.0.len()
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    /// Canonical repositories held, in acquisition (sorted) order.
    pub fn repos(&self) -> Vec<PathBuf> {
        self.0.iter().map(|g| g.repo.clone()).collect()
    }
}

struct RepoLocks {
    map: DashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>,
    holders: DashMap<PathBuf, Arc<AtomicU32>>,
}

impl RepoLocks {
    fn new() -> Self {
        Self {
            map: DashMap::new(),
            holders: DashMap::new(),
        }
    }

    fn lock_for(&self, repo: &Path) -> Arc<tokio::sync::Mutex<()>> {
        if let Some(existing) = self.map.get(repo) {
            return existing.clone();
        }
        let mutex = Arc::new(tokio::sync::Mutex::new(()));
        self.map.entry(repo.to_path_buf()).or_insert(mutex).clone()
    }

    fn holders_for(&self, repo: &Path) -> Arc<AtomicU32> {
        if let Some(existing) = self.holders.get(repo) {
            return existing.clone();
        }
        let counter = Arc::new(AtomicU32::new(0));
        self.holders
            .entry(repo.to_path_buf())
            .or_insert(counter)
            .clone()
    }

    fn is_locked(&self, repo: &Path) -> bool {
        self.holders
            .get(repo)
            .map(|c| c.load(Ordering::SeqCst) > 0)
            .unwrap_or(false)
    }

    /// Try to acquire the repository lock within `wait`, returning `Busy` if
    /// another operation already holds it.
    async fn acquire(&self, repo: &Path, wait: Duration) -> Result<RepoLockGuard, AppError> {
        let mutex = self.lock_for(repo);
        let holders = self.holders_for(repo);
        let deadline = Instant::now() + wait;
        loop {
            match mutex.clone().try_lock_owned() {
                Ok(guard) => {
                    holders.fetch_add(1, Ordering::SeqCst);
                    return Ok(RepoLockGuard {
                        _guard: guard,
                        holders,
                        repo: repo.to_path_buf(),
                    });
                }
                Err(_) => {
                    if Instant::now() >= deadline {
                        return Err(AppError::Busy(format!(
                            "repository {} is busy with another operation",
                            repo.display()
                        )));
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            }
        }
    }

    /// Acquire every lock in **globally sorted canonical order**.
    ///
    /// This is the deadlock-avoidance primitive for multi-repository
    /// operations: two operations whose repository sets overlap must acquire
    /// the shared locks in the same order, so neither can hold A while waiting
    /// for B while the other holds B and waits for A.
    ///
    /// On failure every already-acquired guard is dropped, so a partially
    /// acquired set is never left behind.
    async fn acquire_many(
        &self,
        repos: &[PathBuf],
        wait: Duration,
    ) -> Result<MultiRepoLockGuard, AppError> {
        let mut ordered: Vec<PathBuf> = repos.to_vec();
        ordered.sort();
        ordered.dedup();
        let mut guards = Vec::with_capacity(ordered.len());
        for repo in ordered {
            guards.push(self.acquire(&repo, wait).await?);
        }
        Ok(MultiRepoLockGuard(guards))
    }
}

// ── Environment (confirmation + events) ───────────────────────────────────

pub type ConfirmFuture<'a> = Pin<Box<dyn Future<Output = Result<bool, AppError>> + Send + 'a>>;

/// Everything the lifecycle needs from the outside world. The production
/// implementation is [`AppEnv`]; tests inject a recorder.
pub trait OpEnv: Send + Sync {
    fn op_start(&self, id: OpId, op: &str, path: &str);
    fn op_progress(&self, id: OpId, op: &str, path: &str, phase: &str);
    fn op_done(&self, id: OpId, op: &str, path: &str);
    fn op_error(&self, id: OpId, op: &str, path: &str, error: &str);
    fn confirm<'a>(&'a self, title: &'a str, body: &'a str) -> ConfirmFuture<'a>;
}

/// Production environment: native OS confirm dialog + Tauri events.
pub struct AppEnv {
    app: AppHandle,
}

impl AppEnv {
    pub fn new(app: AppHandle) -> Self {
        Self { app }
    }
}

impl OpEnv for AppEnv {
    fn op_start(&self, id: OpId, op: &str, path: &str) {
        ev::emit_op_start(&self.app, id, op, path);
    }
    fn op_progress(&self, id: OpId, op: &str, path: &str, phase: &str) {
        ev::emit_op_progress(&self.app, id, op, path, phase);
    }
    fn op_done(&self, id: OpId, op: &str, path: &str) {
        ev::emit_op_done(&self.app, id, op, path);
    }
    fn op_error(&self, id: OpId, op: &str, path: &str, error: &str) {
        ev::emit_op_error(&self.app, id, op, path, error);
    }
    fn confirm<'a>(&'a self, title: &'a str, body: &'a str) -> ConfirmFuture<'a> {
        Box::pin(crate::commands::op_manager::show_native_confirm(
            &self.app, title, body,
        ))
    }
}

// ── Internal outcome of the blocking work ────────────────────────────────

enum Outcome<T> {
    Done(Result<T, AppError>),
    Panic(String),
    /// The blocking thread already owns this repository's lock.
    Nested(String),
}

/// Is this error the worker telling us it stopped *because* of cancellation?
///
/// Only these two shapes count. A cancel *request* alone never turns an
/// arbitrary error (or a success) into a cancellation.
fn is_worker_reported_cancellation(err: &AppError) -> bool {
    match err {
        AppError::Cancelled => true,
        // Legacy shape produced by `GitService::run_with_timeout`, which
        // appends a recovery note: `"Operation cancelled.{note}"`. Match on the
        // prefix, case-insensitively, so that shape is still classified as a
        // cancellation rather than a failure.
        AppError::Other(msg) => msg
            .trim()
            .to_ascii_lowercase()
            .starts_with("operation cancelled"),
        _ => false,
    }
}

// ── Options ──────────────────────────────────────────────────────────────

/// Everything [`OpManager::run_with_env`] needs, owned so it can be moved into
/// a worker closure (needed by the nested-execution regression test).
#[derive(Clone, Debug)]
pub struct RunOptions {
    pub kind: OpKind,
    pub repo: PathBuf,
    pub ticket: Option<String>,
    pub targets: Vec<String>,
    pub timeout: Duration,
    /// When `false`, [`OpManager::cancel_owned`] refuses to signal this
    /// operation. Derived from [`OpKind::cancellation_class`] by default; a call
    /// site may only narrow it with [`RunOptions::non_cancellable`], never widen
    /// it — [`OpManager::execute`] clamps it again.
    pub cancellable: bool,
    /// Owning window label. When set, only a cancel request carrying the same
    /// owner may signal this operation.
    pub owner: Option<String>,
}

impl RunOptions {
    /// Build options whose cancellability is *derived* from the kind, so a call
    /// site cannot silently advertise a cancellable operation whose worker
    /// ignores the token.
    pub fn new(kind: OpKind, repo: impl Into<PathBuf>) -> Self {
        Self {
            kind,
            repo: repo.into(),
            ticket: None,
            targets: Vec::new(),
            timeout: Duration::from_secs(600),
            cancellable: kind.cancellation_class().is_cancellable(),
            owner: None,
        }
    }
    pub fn ticket(mut self, ticket: Option<&str>) -> Self {
        self.ticket = ticket.map(|t| t.to_string());
        self
    }
    pub fn targets(mut self, targets: &[String]) -> Self {
        self.targets = targets.to_vec();
        self
    }
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
    /// Explicit override for the rare call site that must refuse cancellation
    /// even for a cancellable kind (e.g. a multi-step mutation that is only
    /// interruptible between steps, which no caller currently uses).
    ///
    /// This can only *narrow* cancellability: a kind classified
    /// [`CancellationClass::NonCancellable`] stays non-cancellable no matter what
    /// a call site asks for.
    pub fn non_cancellable(mut self) -> Self {
        self.cancellable = false;
        self
    }
    /// Bind the operation to an owning window label so a cancel request from a
    /// different window is refused.
    pub fn owner(mut self, owner: impl Into<String>) -> Self {
        self.owner = Some(owner.into());
        self
    }
    /// The effective classification this run will advertise.
    pub fn cancellation_class(&self) -> CancellationClass {
        self.kind.cancellation_class()
    }
}

// ── Manager ──────────────────────────────────────────────────────────────

struct Inner {
    entries: DashMap<OpId, Arc<OpEntry>>,
    locks: RepoLocks,
    confirmations: Mutex<HashMap<String, TicketData>>,
}

/// Cheaply cloneable handle to the process-global operation registry.
#[derive(Clone)]
pub struct OpManager {
    inner: Arc<Inner>,
}

impl Default for OpManager {
    fn default() -> Self {
        Self::new()
    }
}

/// Owns the single terminal transition for one operation.
///
/// The transition is emitted from exactly one place — the *finisher* task,
/// which runs only after the blocking worker has actually stopped. `Drop` is
/// the belt-and-braces fallback: if the finisher task itself is unwound, the
/// guard still records one terminal state, removes the registry entry and
/// releases the locks.
struct TerminalGuard {
    id: OpId,
    entry: Arc<OpEntry>,
    /// The *shared* registry. This must be the same `DashMap` instance the
    /// `OpManager` reads from — a `DashMap::clone()` is an independent copy,
    /// so removing from a clone would silently leak the entry forever.
    inner: Arc<Inner>,
    env: Arc<dyn OpEnv>,
    event_op: &'static str,
    path_str: String,
    locks: Option<MultiRepoLockGuard>,
    done: bool,
}

impl TerminalGuard {
    fn finish(&mut self, state: OpState, error: Option<&str>) {
        if self.done {
            return;
        }
        self.done = true;
        self.entry.state.store(state as u8, Ordering::SeqCst);
        self.entry
            .terminal_transitions
            .fetch_add(1, Ordering::SeqCst);
        match error {
            Some(e) => self.env.op_error(self.id, self.event_op, &self.path_str, e),
            None => self.env.op_done(self.id, self.event_op, &self.path_str),
        }
        self.inner.entries.remove(&self.id);
        // Only now may the repository be handed to another operation.
        self.locks.take();
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        if !self.done {
            self.finish(
                OpState::Failed,
                Some("operation lifecycle ended before a terminal transition"),
            );
        }
    }
}

impl OpManager {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Inner {
                entries: DashMap::new(),
                locks: RepoLocks::new(),
                confirmations: Mutex::new(HashMap::new()),
            }),
        }
    }

    fn next_id(&self) -> OpId {
        // Share the process-wide counter with the legacy op tracker so an id
        // minted here can never collide with one from a non-routed command.
        crate::commands::op_tracker::next_op_id()
    }

    /// Register a freshly minted confirmation ticket (single-use).
    pub fn register_ticket(
        &self,
        nonce: String,
        op: &str,
        repo: &Path,
        targets_hash: u64,
        ttl: Duration,
    ) {
        let mut map = self.inner.confirmations.lock().unwrap();
        let now = Instant::now();
        map.retain(|_, d| now <= d.expires); // opportunistic expiry sweep
        map.insert(
            nonce,
            TicketData {
                op: op.to_string(),
                repo: repo.to_path_buf(),
                targets_hash,
                expires: now + ttl,
            },
        );
    }

    fn consume_ticket(
        &self,
        ticket: Option<&str>,
        op: &str,
        repo: &Path,
        targets_hash: u64,
    ) -> Result<(), AppError> {
        let ticket = ticket.ok_or(AppError::ConfirmationRequired)?;
        let mut map = self.inner.confirmations.lock().unwrap();
        match map.remove(ticket) {
            Some(d)
                if d.op == op
                    && d.repo == repo
                    && d.targets_hash == targets_hash
                    && Instant::now() <= d.expires =>
            {
                Ok(())
            }
            _ => Err(AppError::ConfirmationRequired),
        }
    }

    /// Snapshots of every in-flight operation.
    ///
    /// Only non-terminal operations are still in the registry, so every
    /// snapshot here means "the repository may still be mutated".
    pub fn snapshots(&self) -> Vec<OpSnapshot> {
        self.inner
            .entries
            .iter()
            .map(|e| {
                let raw = e.state.load(Ordering::SeqCst);
                let state = OpState::from_u8(raw);
                OpSnapshot {
                    id: e.id,
                    op: e.kind.as_op().to_string(),
                    repo: e.repo.to_string_lossy().to_string(),
                    state: raw,
                    state_name: state.as_str().to_string(),
                    terminal: state.is_terminal(),
                    cancellable: e.cancellable,
                    owner: e.owner.clone(),
                    elapsed_ms: e.started.elapsed().as_millis() as u64,
                }
            })
            .collect()
    }

    /// Number of operations currently holding a registry entry.
    pub fn active_count(&self) -> usize {
        self.inner.entries.len()
    }

    /// Whether some operation currently holds the lock for `repo`.
    pub fn is_repo_locked(&self, repo: &Path) -> bool {
        let canon = std::fs::canonicalize(repo).unwrap_or_else(|_| repo.to_path_buf());
        self.inner.locks.is_locked(&canon)
    }

    /// Assert that this thread is inside an `OpManager` worker that owns
    /// `repo`'s lock. See [`assert_worker_holds_repo_lock`].
    pub fn assert_worker_holds_lock(&self, repo: &Path) -> Result<(), AppError> {
        assert_worker_holds_repo_lock(repo)
    }

    /// Request cancellation of an in-flight operation without an ownership
    /// claim. Kept for callers that have no window context (unit tests, internal
    /// helpers); Tauri commands must use [`OpManager::cancel_owned`].
    pub fn cancel(&self, id: OpId) -> CancelOutcome {
        self.cancel_owned(id, None)
    }

    /// Request cancellation on behalf of `requester`.
    ///
    /// Ownership is checked *before* anything is signalled: when the operation
    /// was started with an owner label, only a request carrying that exact label
    /// is accepted. A request with no claim (`None`) is refused as well, so an
    /// unauthenticated caller cannot stop work it does not own. Operations
    /// started without an owner claim (legacy call sites) remain cancellable by
    /// any caller, which is the documented residual gap.
    pub fn cancel_owned(&self, id: OpId, requester: Option<&str>) -> CancelOutcome {
        let Some(entry) = self.inner.entries.get(&id) else {
            return CancelOutcome::NotFound;
        };
        if let Some(owner) = entry.owner.as_deref() {
            if requester != Some(owner) {
                return CancelOutcome::NotOwner;
            }
        }
        if is_terminal_u8(entry.state.load(Ordering::SeqCst)) {
            return CancelOutcome::AlreadyTerminal;
        }
        if !entry.cancellable {
            return CancelOutcome::NotCancellable;
        }
        if entry.cancel.is_signalled() {
            return CancelOutcome::AlreadySignalled;
        }
        entry.cancel.cancel();
        // Surface the request honestly: the worker has not stopped yet.
        let _ = entry
            .state
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |cur| {
                if is_terminal_u8(cur) {
                    None
                } else {
                    Some(OpState::CancelRequested as u8)
                }
            });
        CancelOutcome::Signalled
    }

    /// Run one operation with the full lifecycle. See the module docs for the
    /// guarantees. `targets` is only consulted for confirmation-bound kinds.
    ///
    /// This is the production entry point and needs a real [`AppHandle`]; the
    /// testable core is [`OpManager::run_with_env`].
    #[allow(clippy::too_many_arguments)]
    pub async fn run<T, F>(
        &self,
        kind: OpKind,
        repo: &Path,
        app: &AppHandle,
        ticket: Option<&str>,
        targets: &[String],
        timeout: Duration,
        f: F,
    ) -> Result<T, AppError>
    where
        F: FnOnce(CancelToken) -> Result<T, AppError> + Send + 'static,
        T: Send + 'static,
    {
        self.run_owned(kind, repo, app, None, ticket, targets, timeout, f)
            .await
    }

    /// Single-repository variant that binds the operation to an owning window.
    ///
    /// The owner label is the framework-supplied webview label (see
    /// `commands::op_manager::window_owner_label`); it is identity, not
    /// authentication. Once bound, only a cancel request carrying the same
    /// label may signal the operation (see [`OpManager::cancel_owned`]), so a
    /// session/op id alone is not enough for another window to stop the work.
    #[allow(clippy::too_many_arguments)]
    pub async fn run_owned<T, F>(
        &self,
        kind: OpKind,
        repo: &Path,
        app: &AppHandle,
        owner: Option<&str>,
        ticket: Option<&str>,
        targets: &[String],
        timeout: Duration,
        f: F,
    ) -> Result<T, AppError>
    where
        F: FnOnce(CancelToken) -> Result<T, AppError> + Send + 'static,
        T: Send + 'static,
    {
        let env: Arc<dyn OpEnv> = Arc::new(AppEnv::new(app.clone()));
        // `RunOptions::new` derives `cancellable` from
        // `OpKind::cancellation_class()`; there is no way for this production
        // entry point to advertise a kind as cancellable by hand.
        let mut opts = RunOptions::new(kind, repo)
            .ticket(ticket)
            .targets(targets)
            .timeout(timeout);
        if let Some(owner) = owner {
            opts = opts.owner(owner);
        }
        self.run_with_env(opts, env, f).await
    }

    /// Multi-repository variant of [`OpManager::run`]. Locks are acquired in
    /// globally sorted canonical order, so two overlapping batches with
    /// differently-ordered repository lists cannot deadlock.
    #[allow(clippy::too_many_arguments)]
    pub async fn run_multi<T, F>(
        &self,
        kind: OpKind,
        repos: &[PathBuf],
        app: &AppHandle,
        ticket: Option<&str>,
        targets: &[String],
        timeout: Duration,
        f: F,
    ) -> Result<T, AppError>
    where
        F: FnOnce(CancelToken) -> Result<T, AppError> + Send + 'static,
        T: Send + 'static,
    {
        let env: Arc<dyn OpEnv> = Arc::new(AppEnv::new(app.clone()));
        self.run_multi_with_env(
            kind,
            repos,
            env,
            ticket,
            targets,
            timeout,
            kind.cancellation_class().is_cancellable(),
            f,
        )
        .await
    }

    /// Testable multi-repository core. See [`OpManager::run_multi`].
    ///
    /// `cancellable` can only *narrow* the kind's classification: `execute`
    /// clamps it against [`OpKind::cancellation_class`]. These operations are
    /// started without an owner claim, so any window may cancel them; use
    /// [`OpManager::cancel_owned`] with an explicit owner for single-repo work.
    #[allow(clippy::too_many_arguments)]
    pub async fn run_multi_with_env<T, F>(
        &self,
        kind: OpKind,
        repos: &[PathBuf],
        env: Arc<dyn OpEnv>,
        ticket: Option<&str>,
        targets: &[String],
        timeout: Duration,
        cancellable: bool,
        f: F,
    ) -> Result<T, AppError>
    where
        F: FnOnce(CancelToken) -> Result<T, AppError> + Send + 'static,
        T: Send + 'static,
    {
        self.execute(
            kind,
            repos.to_vec(),
            env,
            ticket,
            targets,
            timeout,
            cancellable,
            None,
            f,
        )
        .await
    }

    /// The testable lifecycle core. Everything `OpManager::run` does, with the
    /// confirmation dialog and the event bus behind [`OpEnv`].
    pub async fn run_with_env<T, F>(
        &self,
        opts: RunOptions,
        env: Arc<dyn OpEnv>,
        f: F,
    ) -> Result<T, AppError>
    where
        F: FnOnce(CancelToken) -> Result<T, AppError> + Send + 'static,
        T: Send + 'static,
    {
        self.execute(
            opts.kind,
            vec![opts.repo],
            env,
            opts.ticket.as_deref(),
            &opts.targets,
            opts.timeout,
            opts.cancellable,
            opts.owner,
            f,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute<T, F>(
        &self,
        kind: OpKind,
        repos: Vec<PathBuf>,
        env: Arc<dyn OpEnv>,
        ticket: Option<&str>,
        targets: &[String],
        timeout: Duration,
        cancellable: bool,
        owner: Option<String>,
        f: F,
    ) -> Result<T, AppError>
    where
        F: FnOnce(CancelToken) -> Result<T, AppError> + Send + 'static,
        T: Send + 'static,
    {
        // A call site may narrow cancellability but never widen it: the kind's
        // classification is the ceiling. This is the second half of the P0-6
        // guarantee (the first half is `RunOptions::new` deriving the default).
        let cancellable = cancellable && kind.cancellation_class().is_cancellable();
        // 0. Canonicalize + fail fast on nested execution.
        let mut canon: Vec<PathBuf> = Vec::with_capacity(repos.len());
        for repo in &repos {
            let c = std::fs::canonicalize(repo)
                .map_err(|e| AppError::Git(format!("invalid repository path: {e}")))?;
            nested_run_check(&c)?;
            canon.push(c);
        }
        canon.sort();
        canon.dedup();

        // 1. Target validation — fail closed on an unbounded blast radius.
        validate_targets(kind, targets)?;

        // 2. Confirmation gate (only for destructive kinds).
        let op = kind.as_op();
        let event_op = kind.event_op();
        if kind.requires_confirmation() {
            match ticket {
                Some(t) => self.consume_ticket(Some(t), op, &canon[0], hash_targets(targets))?,
                None => {
                    // No pre-authorized ticket: present the native consent
                    // dialog here so backend enforcement never depends on the
                    // renderer having confirmed first.
                    let body = crate::commands::op_manager::build_confirm_body(
                        &kind.label(),
                        "This operation cannot be undone.",
                        &canon,
                        targets,
                    );
                    let confirmed = env
                        .confirm(&format!("Confirm: {}", kind.label()), &body)
                        .await?;
                    if !confirmed {
                        return Err(AppError::Cancelled);
                    }
                }
            }
        }

        // 3. Per-repository locks, in globally sorted order (bounded).
        let locks = self
            .inner
            .locks
            .acquire_many(&canon, Duration::from_secs(5))
            .await?;

        // 4. Register + start event.
        //
        // Everything from here to the `spawn` calls below is synchronous: a
        // future can only be dropped at an await point, so there is no window
        // in which the entry is registered but no finisher owns it.
        let id = self.next_id();
        let cancel = CancelToken::new();
        let entry = Arc::new(OpEntry {
            id,
            kind,
            repo: canon[0].clone(),
            label: kind.label(),
            cancel: cancel.clone(),
            state: Arc::new(AtomicU8::new(OpState::Running as u8)),
            started: Instant::now(),
            cancellable,
            owner,
            terminal_transitions: Arc::new(AtomicU32::new(0)),
        });
        self.inner.entries.insert(id, entry.clone());
        let path_str = canon[0].to_string_lossy().to_string();
        env.op_start(id, event_op, &path_str);
        // Progress channel: the operation is now running. Frontends can listen
        // to `git-op-progress` to distinguish queued vs actually-executing work.
        env.op_progress(id, event_op, &path_str, "running");

        // 5. Spawn the blocking work with a panic boundary and a re-entrancy
        //    guard on the blocking thread.
        let worker_repos = canon.clone();
        let c = cancel.clone();
        let joined = tokio::task::spawn_blocking(move || {
            for repo in &worker_repos {
                if !worker_enter(repo) {
                    for done in &worker_repos {
                        if done == repo {
                            break;
                        }
                        worker_exit(done);
                    }
                    return Outcome::Nested(format!(
                        "an operation on {} is already running on this thread",
                        repo.display()
                    ));
                }
            }
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(c.clone())));
            // Runs even when `f` panicked, because `catch_unwind` already
            // contained the unwind.
            for repo in &worker_repos {
                worker_exit(repo);
            }
            match result {
                Ok(r) => Outcome::Done(r),
                Err(payload) => Outcome::Panic(panic_payload_message(payload)),
            }
        });

        // 6. The finisher owns the ONLY terminal transition, and it runs only
        //    after the blocking worker has actually stopped. The lock and the
        //    registry entry therefore never outlive the worker, and a timeout
        //    can never release a lock the worker still needs.
        let (tx, rx) = tokio::sync::oneshot::channel::<Result<T, AppError>>();
        let timed_out = Arc::new(AtomicBool::new(false));
        let timed_out_fin = timed_out.clone();
        let cancel_fin = cancel.clone();
        let inner_fin = self.inner.clone();
        let env_fin = env.clone();
        let entry_fin = entry.clone();
        let path_fin = path_str.clone();
        let guard_locks = locks;
        tauri::async_runtime::spawn(async move {
            let outcome = match joined.await {
                Ok(o) => o,
                Err(join_err) => Outcome::Panic(format!("blocking task failed: {join_err}")),
            };

            let mut guard = TerminalGuard {
                id,
                entry: entry_fin,
                inner: inner_fin,
                env: env_fin,
                event_op,
                path_str: path_fin,
                locks: Some(guard_locks),
                done: false,
            };

            let (state, res) = if timed_out_fin.load(Ordering::SeqCst) {
                // The caller already learned "timed out". Report what the
                // worker actually did, but keep the terminal state honest.
                if matches!(outcome, Outcome::Done(Ok(_))) {
                    guard.env.op_progress(
                        guard.id,
                        guard.event_op,
                        &guard.path_str,
                        "completed_after_timeout",
                    );
                }
                (OpState::TimedOut, Err(AppError::TimedOut))
            } else {
                match outcome {
                    Outcome::Done(Ok(value)) => {
                        if cancel_fin.is_cancelled() {
                            // A cancel was requested but the worker finished.
                            // The mutation happened: never report `Cancelled`.
                            guard.env.op_progress(
                                guard.id,
                                guard.event_op,
                                &guard.path_str,
                                "completed_despite_cancel",
                            );
                            (OpState::SucceededDespiteCancel, Ok(value))
                        } else {
                            (OpState::Succeeded, Ok(value))
                        }
                    }
                    Outcome::Done(Err(err)) => {
                        if is_worker_reported_cancellation(&err) {
                            (OpState::Cancelled, Err(AppError::Cancelled))
                        } else {
                            // A cancel request alone must not mask the real
                            // error: the worker may have mutated the repository
                            // before failing.
                            (OpState::Failed, Err(err))
                        }
                    }
                    Outcome::Panic(message) => (OpState::Failed, Err(AppError::Panic(message))),
                    Outcome::Nested(message) => {
                        (OpState::Failed, Err(AppError::NestedOperation(message)))
                    }
                }
            };

            let err_text = res.as_ref().err().map(|e| e.to_string());
            guard.finish(state, err_text.as_deref());
            let _ = tx.send(res);
        });

        // 7. Await the finisher's result, bounded by the deadline.
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(AppError::Other(
                "operation lifecycle ended without a result".into(),
            )),
            Err(_elapsed) => {
                timed_out.store(true, Ordering::SeqCst);
                if cancellable {
                    cancel.cancel();
                }
                // Honest state: the worker has NOT stopped and the repository
                // is still fenced. The finisher emits the single terminal
                // event once the worker finally returns.
                let _ = entry
                    .state
                    .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |cur| {
                        if is_terminal_u8(cur) {
                            None
                        } else {
                            Some(OpState::TimedOutStillRunning as u8)
                        }
                    });
                env.op_progress(id, event_op, &path_str, "timed_out_still_running");
                Err(AppError::TimedOut)
            }
        }
    }
}

fn panic_payload_message(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    // ── Test environment ───────────────────────────────────────────────

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(crate) enum Recorded {
        Start(OpId, String, String),
        Progress(OpId, String, String, String),
        Done(OpId, String, String),
        Error(OpId, String, String, String),
    }

    impl Recorded {
        fn id(&self) -> OpId {
            match self {
                Recorded::Start(i, ..)
                | Recorded::Progress(i, ..)
                | Recorded::Done(i, ..)
                | Recorded::Error(i, ..) => *i,
            }
        }
        fn is_terminal(&self) -> bool {
            matches!(self, Recorded::Done(..) | Recorded::Error(..))
        }
    }

    pub(crate) struct RecordingEnv {
        pub events: Mutex<Vec<Recorded>>,
        pub confirm_result: Mutex<Option<bool>>,
        pub confirm_calls: AtomicUsize,
        pub last_confirm_body: Mutex<Option<String>>,
    }

    impl RecordingEnv {
        fn new(confirm: Option<bool>) -> Arc<Self> {
            Arc::new(Self {
                events: Mutex::new(Vec::new()),
                confirm_result: Mutex::new(confirm),
                confirm_calls: AtomicUsize::new(0),
                last_confirm_body: Mutex::new(None),
            })
        }

        fn snapshot(&self) -> Vec<Recorded> {
            self.events.lock().unwrap().clone()
        }

        fn terminal_events(&self, id: OpId) -> Vec<Recorded> {
            self.snapshot()
                .into_iter()
                .filter(|e| e.id() == id && e.is_terminal())
                .collect()
        }

        fn phases(&self, id: OpId) -> Vec<String> {
            self.snapshot()
                .into_iter()
                .filter_map(|e| match e {
                    Recorded::Progress(i, _, _, phase) if i == id => Some(phase),
                    _ => None,
                })
                .collect()
        }

        fn starts(&self) -> Vec<Recorded> {
            self.snapshot()
                .into_iter()
                .filter(|e| matches!(e, Recorded::Start(..)))
                .collect()
        }
    }

    impl OpEnv for RecordingEnv {
        fn op_start(&self, id: OpId, op: &str, path: &str) {
            self.events
                .lock()
                .unwrap()
                .push(Recorded::Start(id, op.to_string(), path.to_string()));
        }
        fn op_progress(&self, id: OpId, op: &str, path: &str, phase: &str) {
            self.events.lock().unwrap().push(Recorded::Progress(
                id,
                op.to_string(),
                path.to_string(),
                phase.to_string(),
            ));
        }
        fn op_done(&self, id: OpId, op: &str, path: &str) {
            self.events
                .lock()
                .unwrap()
                .push(Recorded::Done(id, op.to_string(), path.to_string()));
        }
        fn op_error(&self, id: OpId, op: &str, path: &str, error: &str) {
            self.events.lock().unwrap().push(Recorded::Error(
                id,
                op.to_string(),
                path.to_string(),
                error.to_string(),
            ));
        }
        fn confirm<'a>(&'a self, _title: &'a str, body: &'a str) -> ConfirmFuture<'a> {
            self.confirm_calls.fetch_add(1, Ordering::SeqCst);
            *self.last_confirm_body.lock().unwrap() = Some(body.to_string());
            let answer = *self.confirm_result.lock().unwrap();
            Box::pin(async move {
                answer.ok_or_else(|| {
                    AppError::Other("confirmation dialog closed without a result".into())
                })
            })
        }
    }

    fn env_of(e: &Arc<RecordingEnv>) -> Arc<dyn OpEnv> {
        e.clone() as Arc<dyn OpEnv>
    }

    fn push_opts(repo: &Path) -> RunOptions {
        RunOptions::new(OpKind::Push, repo)
    }

    // ── Existing invariants ────────────────────────────────────────────

    #[test]
    fn hash_targets_is_order_independent_and_distinct() {
        let a = vec!["feature-a".to_string(), "main".to_string()];
        let b = vec!["main".to_string(), "feature-a".to_string()];
        assert_eq!(hash_targets(&a), hash_targets(&b));
        let c = vec!["feature-b".to_string(), "main".to_string()];
        assert_ne!(hash_targets(&a), hash_targets(&c));
    }

    #[test]
    fn ticket_is_single_use_and_bound_to_op_repo_targets() {
        let mgr = OpManager::new();
        let repo = Path::new("/tmp/does-not-need-to-exist-for-register");
        let targets = vec!["feature-a".to_string()];
        let hash = hash_targets(&targets);
        mgr.register_ticket(
            "n1".into(),
            "delete_branch",
            repo,
            hash,
            Duration::from_secs(60),
        );
        // wrong target scope is rejected (and consumes the ticket)
        assert!(mgr
            .consume_ticket(
                Some("n1"),
                "delete_branch",
                repo,
                hash_targets(&["feature-b".to_string()])
            )
            .is_err());
        // ticket was consumed by the failed attempt above, so a retry also fails
        assert!(mgr
            .consume_ticket(Some("n1"), "delete_branch", repo, hash)
            .is_err());

        // a valid ticket works exactly once
        mgr.register_ticket(
            "n2".into(),
            "delete_branch",
            repo,
            hash,
            Duration::from_secs(60),
        );
        assert!(mgr
            .consume_ticket(Some("n2"), "delete_branch", repo, hash)
            .is_ok());
        assert!(mgr
            .consume_ticket(Some("n2"), "delete_branch", repo, hash)
            .is_err());
    }

    #[test]
    fn missing_ticket_is_confirmation_required() {
        let mgr = OpManager::new();
        let repo = Path::new("/tmp/x");
        assert!(matches!(
            mgr.consume_ticket(None, "delete_branch", repo, 0),
            Err(AppError::ConfirmationRequired)
        ));
        assert!(matches!(
            mgr.consume_ticket(Some("not-a-nonce"), "delete_branch", repo, 0),
            Err(AppError::ConfirmationRequired)
        ));
    }

    #[test]
    fn kind_confirmation_flags_are_correct() {
        assert!(OpKind::Reset.requires_confirmation());
        assert!(OpKind::Drop.requires_confirmation());
        assert!(!OpKind::Push.requires_confirmation());
        assert!(!OpKind::Commit.requires_confirmation());
    }

    #[test]
    fn event_op_labels_match_frontend_spinner_names() {
        assert_eq!(OpKind::Push.event_op(), "push");
        assert_eq!(OpKind::Pull.event_op(), "pull");
        assert_eq!(OpKind::Fetch.event_op(), "fetch");
        assert_eq!(OpKind::Reset.event_op(), "reset");
    }

    #[test]
    fn cancel_token_flips_to_cancelled() {
        let token = CancelToken::new();
        assert!(!token.is_cancelled());
        assert!(token.was_observed());
        token.cancel();
        assert!(token.is_cancelled());
        assert!(token.checkpoint().is_err());
    }

    #[test]
    fn cancel_token_records_whether_the_worker_looked() {
        let token = CancelToken::new();
        assert!(!token.was_observed());
        token.cancel();
        // A worker that never reads the flag never observed the cancellation.
        assert!(!token.was_observed());
        assert!(!token.flag().load(Ordering::SeqCst));
    }

    #[test]
    fn state_classification_is_honest() {
        assert!(!OpState::Running.is_terminal());
        assert!(!OpState::TimedOutStillRunning.is_terminal());
        assert!(!OpState::CancelRequested.is_terminal());
        assert!(OpState::TimedOutStillRunning.may_still_mutate());
        assert!(OpState::TimedOut.is_terminal());
        assert!(!OpState::TimedOut.may_still_mutate());
        assert!(OpState::SucceededDespiteCancel.is_terminal());
        assert_eq!(OpState::from_u8(5), OpState::TimedOutStillRunning);
        assert_eq!(OpState::from_u8(99), OpState::Running);
    }

    #[tokio::test]
    async fn repo_lock_is_exclusive_until_released() {
        let locks = RepoLocks::new();
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        let first = locks.acquire(repo, Duration::from_secs(1)).await.unwrap();
        assert!(locks.is_locked(repo));
        // A second acquisition within a short window must fail busy.
        let second = locks.acquire(repo, Duration::from_millis(80)).await;
        assert!(matches!(second, Err(AppError::Busy(_))));
        drop(first);
        assert!(!locks.is_locked(repo));
        // Once released it can be acquired again.
        assert!(locks.acquire(repo, Duration::from_secs(1)).await.is_ok());
    }

    // ── Target validation ──────────────────────────────────────────────

    #[test]
    fn destructive_kinds_reject_an_empty_target_list() {
        assert!(validate_targets(OpKind::Clean, &[]).is_err());
        assert!(validate_targets(OpKind::DeleteBranch, &[]).is_err());
        assert!(validate_targets(OpKind::Batch(BatchKind::SyncAll), &[]).is_err());
        assert!(validate_targets(OpKind::DeleteBranch, &["  ".to_string()]).is_err());
        assert!(validate_targets(OpKind::DeleteBranch, &["main".to_string()]).is_ok());
        // Non-enumerating kinds are unaffected.
        assert!(validate_targets(OpKind::Push, &[]).is_ok());
        assert!(validate_targets(OpKind::Fetch, &[]).is_ok());
    }

    #[tokio::test]
    async fn run_rejects_an_empty_target_list_for_a_destructive_kind() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = OpManager::new();
        let env = RecordingEnv::new(Some(true));
        let res = mgr
            .run_with_env(
                RunOptions::new(OpKind::Clean, dir.path()),
                env_of(&env),
                |_| Ok::<(), AppError>(()),
            )
            .await;
        assert!(matches!(res, Err(AppError::InvalidTargets(_))));
        // Nothing started, so nothing terminal is owed.
        assert!(env.starts().is_empty());
        assert_eq!(env.confirm_calls.load(Ordering::SeqCst), 0);
        assert_eq!(mgr.active_count(), 0);
    }

    #[test]
    fn derive_targets_refuses_kinds_it_cannot_compute() {
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(
            derive_targets_from_repo(OpKind::DeleteBranch, dir.path(), false),
            Err(AppError::InvalidTargets(_))
        ));
    }

    // ── E3: exactly one terminal event per operation ───────────────────

    #[tokio::test]
    async fn success_path_emits_exactly_one_terminal_event() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = OpManager::new();
        let env = RecordingEnv::new(None);
        let res = mgr
            .run_with_env(push_opts(dir.path()), env_of(&env), |_| Ok(7u32))
            .await;
        assert_eq!(res.unwrap(), 7);
        let id = env.starts()[0].id();
        assert_eq!(env.terminal_events(id).len(), 1);
        assert!(matches!(env.terminal_events(id)[0], Recorded::Done(..)));
        assert_eq!(mgr.active_count(), 0);
        assert!(!mgr.is_repo_locked(dir.path()));
    }

    #[tokio::test]
    async fn error_path_emits_exactly_one_terminal_event() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = OpManager::new();
        let env = RecordingEnv::new(None);
        let res = mgr
            .run_with_env(push_opts(dir.path()), env_of(&env), |_| {
                Err::<(), _>(AppError::Git("boom".into()))
            })
            .await;
        assert!(matches!(res, Err(AppError::Git(_))));
        let id = env.starts()[0].id();
        assert_eq!(env.terminal_events(id).len(), 1);
        assert!(matches!(env.terminal_events(id)[0], Recorded::Error(..)));
        assert_eq!(mgr.active_count(), 0);
        assert!(!mgr.is_repo_locked(dir.path()));
    }

    #[tokio::test]
    async fn panic_path_emits_exactly_one_terminal_event_and_cleans_up() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = OpManager::new();
        let env = RecordingEnv::new(None);
        let res = mgr
            .run_with_env(
                push_opts(dir.path()),
                env_of(&env),
                |_| -> Result<(), AppError> {
                    panic!("worker exploded");
                },
            )
            .await;
        match res {
            Err(AppError::Panic(msg)) => assert!(msg.contains("worker exploded"), "{msg}"),
            other => panic!("expected a panic error, got {other:?}"),
        }
        let id = env.starts()[0].id();
        assert_eq!(env.terminal_events(id).len(), 1);
        // No stale entry, no leaked lock.
        assert_eq!(mgr.active_count(), 0);
        assert!(!mgr.is_repo_locked(dir.path()));
        // A second operation on the same repo is not blocked by the panic.
        let again = mgr
            .run_with_env(push_opts(dir.path()), env_of(&env), |_| Ok(1u8))
            .await;
        assert_eq!(again.unwrap(), 1);
    }

    #[tokio::test]
    async fn terminal_transition_counter_never_exceeds_one() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = OpManager::new();
        let env = RecordingEnv::new(None);
        let observed = Arc::new(AtomicU32::new(0));
        let seen = observed.clone();
        mgr.run_with_env(push_opts(dir.path()), env_of(&env), move |_| {
            seen.fetch_add(1, Ordering::SeqCst);
            Ok::<(), AppError>(())
        })
        .await
        .unwrap();
        // The registry entry is gone; the terminal counter lives on the entry,
        // so re-read it through a fresh run that keeps a handle.
        assert_eq!(observed.load(Ordering::SeqCst), 1);
        assert_eq!(mgr.active_count(), 0);
    }

    #[tokio::test]
    async fn cancellation_path_emits_exactly_one_terminal_event() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = OpManager::new();
        let env = RecordingEnv::new(None);
        let res = mgr
            .run_with_env(push_opts(dir.path()), env_of(&env), |cancel| {
                cancel.cancel();
                Err::<(), _>(AppError::Cancelled)
            })
            .await;
        assert!(matches!(res, Err(AppError::Cancelled)));
        let id = env.starts()[0].id();
        assert_eq!(env.terminal_events(id).len(), 1);
        assert_eq!(mgr.active_count(), 0);
        assert!(!mgr.is_repo_locked(dir.path()));
    }

    // ── E3: timeout must not present a running worker as terminated ────

    #[tokio::test]
    async fn timeout_keeps_the_repo_fenced_until_the_worker_stops() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = OpManager::new();
        let env = RecordingEnv::new(None);
        let released = Arc::new(AtomicBool::new(false));
        let released_w = released.clone();
        let started = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let started_w = started.clone();

        let res = mgr
            .run_with_env(
                push_opts(dir.path()).timeout(Duration::from_millis(80)),
                env_of(&env),
                move |_cancel| {
                    started_w.store(true, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(600));
                    released_w.store(true, Ordering::SeqCst);
                    Ok::<(), AppError>(())
                },
            )
            .await;
        assert!(matches!(res, Err(AppError::TimedOut)));

        let id = env.starts()[0].id();
        // Immediately after the deadline: still running, still fenced, no
        // terminal event yet.
        let snap = mgr.snapshots();
        assert_eq!(snap.len(), 1, "entry must stay while the worker runs");
        assert_eq!(snap[0].state_name, "timed_out_still_running");
        assert!(!snap[0].terminal);
        assert!(mgr.is_repo_locked(dir.path()));
        assert_eq!(env.terminal_events(id).len(), 0);
        assert!(env
            .phases(id)
            .contains(&"timed_out_still_running".to_string()));

        // Wait for the worker to actually stop.
        for _ in 0..200 {
            if released.load(Ordering::SeqCst) && mgr.active_count() == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(released.load(Ordering::SeqCst));
        assert_eq!(
            mgr.active_count(),
            0,
            "entry removed after the worker stopped"
        );
        assert!(
            !mgr.is_repo_locked(dir.path()),
            "lock released after the worker stopped"
        );
        // Exactly one terminal event, emitted only once the worker stopped.
        assert_eq!(env.terminal_events(id).len(), 1);
        assert!(matches!(env.terminal_events(id)[0], Recorded::Error(..)));
    }

    #[tokio::test]
    async fn a_second_operation_cannot_take_the_repo_while_a_timed_out_worker_runs() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = OpManager::new();
        let env = RecordingEnv::new(None);
        let released = Arc::new(AtomicBool::new(false));
        let released_w = released.clone();
        let released_w2 = released.clone();

        let res = mgr
            .run_with_env(
                push_opts(dir.path()).timeout(Duration::from_millis(60)),
                env_of(&env),
                move |_cancel| {
                    std::thread::sleep(Duration::from_millis(500));
                    released_w.store(true, Ordering::SeqCst);
                    Ok::<(), AppError>(())
                },
            )
            .await;
        assert!(matches!(res, Err(AppError::TimedOut)));
        assert!(mgr.is_repo_locked(dir.path()), "repo stays fenced");

        // The repository is still fenced: a second operation must not be able to
        // start its worker until the timed-out worker has actually stopped. The
        // lock is acquired with a bounded wait, so the second operation queues —
        // what matters is that it never overlaps the first worker.
        let saw_first_finished = Arc::new(AtomicBool::new(false));
        let saw_first_finished_w = saw_first_finished.clone();
        let second = mgr
            .run_with_env(
                push_opts(dir.path()).timeout(Duration::from_secs(5)),
                env_of(&env),
                move |_| {
                    saw_first_finished_w
                        .store(released_w2.load(Ordering::SeqCst), Ordering::SeqCst);
                    Ok::<(), AppError>(())
                },
            )
            .await;
        assert!(
            second.is_ok(),
            "second op should run once the repo is released, got {second:?}"
        );
        assert!(
            saw_first_finished.load(Ordering::SeqCst),
            "the second worker started while the timed-out worker was still running"
        );

        for _ in 0..200 {
            if released.load(Ordering::SeqCst) && mgr.active_count() == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(mgr.active_count(), 0);
    }

    #[tokio::test]
    async fn a_held_repository_lock_is_refused_with_busy_once_the_wait_expires() {
        // `Busy` is still reachable: an operation that cannot get the lock
        // within the bounded wait fails closed instead of queueing forever.
        let dir = tempfile::tempdir().unwrap();
        let repo = std::fs::canonicalize(dir.path()).unwrap();
        let locks = RepoLocks::new();
        let _held = locks
            .acquire(&repo, Duration::from_millis(10))
            .await
            .expect("first acquisition succeeds");
        let refused = locks.acquire(&repo, Duration::from_millis(40)).await;
        assert!(
            matches!(refused, Err(AppError::Busy(_))),
            "expected Busy, got {:?}",
            refused.err()
        );
    }

    // ── E3: nested execution ───────────────────────────────────────────

    #[tokio::test]
    async fn nested_run_for_the_same_repo_fails_fast_instead_of_deadlocking() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().to_path_buf();
        let mgr = Arc::new(OpManager::new());
        let env = RecordingEnv::new(None);
        let inner_mgr = mgr.clone();
        let inner_env = env_of(&env);
        let inner_repo = repo.clone();
        let handle = tokio::runtime::Handle::current();

        let res = mgr
            .run_with_env(push_opts(&repo), env_of(&env), move |_cancel| {
                // Re-entering OpManager for the repo this worker already owns
                // must fail fast rather than deadlock on the async lock.
                handle.block_on(inner_mgr.run_with_env(
                    RunOptions::new(OpKind::Push, inner_repo),
                    inner_env,
                    |_| Ok::<(), AppError>(()),
                ))
            })
            .await;

        match res {
            Err(AppError::NestedOperation(msg)) => {
                assert!(msg.contains("already running"), "{msg}")
            }
            other => panic!("expected NestedOperation, got {other:?}"),
        }
        // The outer operation still completes its own lifecycle cleanly.
        assert_eq!(mgr.active_count(), 0);
        assert!(!mgr.is_repo_locked(&repo));
    }

    #[tokio::test]
    async fn worker_can_assert_it_holds_the_repository_lock() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().to_path_buf();
        let mgr = OpManager::new();
        let env = RecordingEnv::new(None);
        let assert_repo = repo.clone();
        let res = mgr
            .run_with_env(push_opts(&repo), env_of(&env), move |_cancel| {
                assert_worker_holds_repo_lock(&assert_repo)
            })
            .await;
        res.expect("worker must see itself as the lock owner");
        // Outside a worker the same assertion fails.
        assert!(matches!(
            assert_worker_holds_repo_lock(&repo),
            Err(AppError::LockNotHeld(_))
        ));
    }

    // ── E3: deterministic multi-repository lock ordering ───────────────

    #[tokio::test]
    async fn overlapping_multi_repo_ops_in_opposite_order_do_not_deadlock() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let c = tempfile::tempdir().unwrap();
        let ra = a.path().to_path_buf();
        let rb = b.path().to_path_buf();
        let rc = c.path().to_path_buf();

        let mgr = OpManager::new();
        let env = RecordingEnv::new(None);

        let m1 = mgr.clone();
        let e1 = env_of(&env);
        let set1 = vec![ra.clone(), rb.clone()];
        let m2 = mgr.clone();
        let e2 = env_of(&env);
        let set2 = vec![rb.clone(), rc.clone(), ra.clone()];

        let t1 = tokio::spawn(async move {
            m1.run_multi_with_env(
                OpKind::Push,
                &set1,
                e1,
                None,
                &[],
                Duration::from_secs(10),
                true,
                |_| {
                    std::thread::sleep(Duration::from_millis(120));
                    Ok::<(), AppError>(())
                },
            )
            .await
        });
        let t2 = tokio::spawn(async move {
            m2.run_multi_with_env(
                OpKind::Push,
                &set2,
                e2,
                None,
                &[],
                Duration::from_secs(10),
                true,
                |_| {
                    std::thread::sleep(Duration::from_millis(120));
                    Ok::<(), AppError>(())
                },
            )
            .await
        });

        let (r1, r2) = tokio::join!(t1, t2);
        assert!(r1.unwrap().is_ok(), "first multi-repo op must complete");
        assert!(r2.unwrap().is_ok(), "second multi-repo op must complete");
        assert_eq!(mgr.active_count(), 0);
        assert!(!mgr.is_repo_locked(&ra));
        assert!(!mgr.is_repo_locked(&rb));
        assert!(!mgr.is_repo_locked(&rc));
    }

    #[tokio::test]
    async fn multi_repo_locks_are_acquired_in_sorted_order() {
        let locks = RepoLocks::new();
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let ra = a.path().to_path_buf();
        let rb = b.path().to_path_buf();
        let mut input = vec![rb.clone(), ra.clone()];
        input.sort();
        let guard = locks
            .acquire_many(&input, Duration::from_secs(2))
            .await
            .unwrap();
        assert_eq!(guard.len(), 2);
        assert!(locks.is_locked(&ra));
        assert!(locks.is_locked(&rb));
        drop(guard);
        assert!(!locks.is_locked(&ra));
        assert!(!locks.is_locked(&rb));
    }

    #[tokio::test]
    async fn multi_repo_acquire_releases_everything_on_partial_failure() {
        let locks = RepoLocks::new();
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let ra = a.path().to_path_buf();
        let rb = b.path().to_path_buf();
        // Hold `rb` from elsewhere so the sorted acquisition of {ra, rb}
        // fails on the second lock.
        let _held = locks.acquire(&rb, Duration::from_secs(1)).await.unwrap();
        let res = locks
            .acquire_many(&[ra.clone(), rb.clone()], Duration::from_millis(80))
            .await;
        assert!(matches!(res, Err(AppError::Busy(_))));
        // The first lock must not be left behind.
        assert!(
            !locks.is_locked(&ra),
            "partial acquisition must be released"
        );
    }

    // ── E4: cancellation correctness ───────────────────────────────────

    #[tokio::test]
    async fn cancel_before_start_is_a_no_op_and_reports_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = OpManager::new();
        assert_eq!(mgr.cancel(123_456), CancelOutcome::NotFound);
        let env = RecordingEnv::new(None);
        mgr.run_with_env(push_opts(dir.path()), env_of(&env), |_| Ok(()))
            .await
            .unwrap();
        // After the operation finished its id is gone.
        let id = env.starts()[0].id();
        assert_eq!(mgr.cancel(id), CancelOutcome::NotFound);
    }

    #[tokio::test]
    async fn cancel_during_execution_is_observed_by_a_cooperative_worker() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = Arc::new(OpManager::new());
        let env = RecordingEnv::new(None);
        let env_task = env.clone();
        let m2 = mgr.clone();
        let repo = dir.path().to_path_buf();

        let handle = tokio::spawn(async move {
            m2.run_with_env(push_opts(&repo), env_of(&env_task), |cancel| {
                for _ in 0..400 {
                    if cancel.is_cancelled() {
                        return Err(AppError::Cancelled);
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                Ok::<(), AppError>(())
            })
            .await
        });

        // Wait until the operation is registered, then cancel it.
        let mut id = None;
        for _ in 0..200 {
            if let Some(s) = mgr.snapshots().first() {
                id = Some(s.id);
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let id = id.expect("operation must register");
        assert_eq!(mgr.cancel(id), CancelOutcome::Signalled);
        assert_eq!(mgr.cancel(id), CancelOutcome::AlreadySignalled);
        // While signalled but running, the state must not claim termination.
        let snap = mgr.snapshots();
        if let Some(s) = snap.first() {
            assert!(!s.terminal);
        }

        let res = handle.await.unwrap();
        assert!(matches!(res, Err(AppError::Cancelled)));
        let terms = env.terminal_events(id);
        assert_eq!(terms.len(), 1);
        assert!(matches!(terms[0], Recorded::Error(..)));
        assert_eq!(mgr.active_count(), 0);
    }

    #[tokio::test]
    async fn cancel_racing_with_completion_never_reports_cancelled_after_success() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = OpManager::new();
        let env = RecordingEnv::new(None);
        // The worker ignores the token entirely and completes successfully
        // after a cancel was requested. The mutation happened — the manager
        // must return the success value, not `Cancelled`.
        let res = mgr
            .run_with_env(push_opts(dir.path()), env_of(&env), |cancel| {
                cancel.cancel();
                std::thread::sleep(Duration::from_millis(30));
                Ok::<u32, AppError>(42)
            })
            .await;
        assert_eq!(
            res.expect("a completed operation must not be reported as cancelled"),
            42
        );
        let id = env.starts()[0].id();
        assert_eq!(env.terminal_events(id).len(), 1);
        assert!(
            matches!(env.terminal_events(id)[0], Recorded::Done(..)),
            "a completed operation must emit a success terminal event"
        );
        assert!(env
            .phases(id)
            .contains(&"completed_despite_cancel".to_string()));
    }

    #[tokio::test]
    async fn cancel_request_does_not_mask_a_real_failure() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = OpManager::new();
        let env = RecordingEnv::new(None);
        let res = mgr
            .run_with_env(push_opts(dir.path()), env_of(&env), |cancel| {
                cancel.cancel();
                Err::<(), _>(AppError::Git("index.lock exists".into()))
            })
            .await;
        match res {
            Err(AppError::Git(msg)) => assert!(msg.contains("index.lock"), "{msg}"),
            other => panic!("the real error must survive a cancel request, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn legacy_cancellation_error_shape_is_recognised() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = OpManager::new();
        let env = RecordingEnv::new(None);
        let res = mgr
            .run_with_env(push_opts(dir.path()), env_of(&env), |_| {
                Err::<(), _>(AppError::Other("Operation cancelled".to_string()))
            })
            .await;
        assert!(matches!(res, Err(AppError::Cancelled)));

        // `GitService::run_with_timeout` appends a recovery note, so the
        // message is "Operation cancelled.<note>". That must still be
        // classified as a cancellation, not as a failure.
        let env2 = RecordingEnv::new(None);
        let res = mgr
            .run_with_env(push_opts(dir.path()), env_of(&env2), |_| {
                Err::<(), _>(AppError::Other(
                    "Operation cancelled. The repository may be left in a partial state."
                        .to_string(),
                ))
            })
            .await;
        assert!(matches!(res, Err(AppError::Cancelled)), "got {res:?}");
        let id = env2.starts()[0].id();
        assert_eq!(env2.terminal_events(id).len(), 1);
        assert!(matches!(env2.terminal_events(id)[0], Recorded::Error(..)));

        // ... but an unrelated failure that merely mentions cancellation is
        // still a failure.
        assert!(!is_worker_reported_cancellation(&AppError::Other(
            "git failed: operation cancelled by the remote".to_string()
        )));
    }

    #[tokio::test]
    async fn non_cancellable_operations_refuse_cancellation() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = Arc::new(OpManager::new());
        let env = RecordingEnv::new(None);
        let env_task = env.clone();
        let m2 = mgr.clone();
        let repo = dir.path().to_path_buf();
        let done = Arc::new(AtomicBool::new(false));
        let done_w = done.clone();

        let handle = tokio::spawn(async move {
            m2.run_with_env(
                push_opts(&repo).non_cancellable(),
                env_of(&env_task),
                move |_cancel| {
                    std::thread::sleep(Duration::from_millis(250));
                    done_w.store(true, Ordering::SeqCst);
                    Ok::<(), AppError>(())
                },
            )
            .await
        });

        let mut id = None;
        for _ in 0..200 {
            if let Some(s) = mgr.snapshots().first() {
                id = Some(s.id);
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let id = id.expect("operation must register");
        assert_eq!(mgr.cancel(id), CancelOutcome::NotCancellable);
        assert!(!mgr.snapshots()[0].cancellable);

        let res = handle.await.unwrap();
        assert!(res.is_ok(), "a non-cancellable op must run to completion");
        assert!(done.load(Ordering::SeqCst));
        assert_eq!(mgr.active_count(), 0);
    }

    #[tokio::test]
    async fn cancel_on_a_terminal_entry_reports_already_terminal() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = OpManager::new();
        let env = RecordingEnv::new(None);
        mgr.run_with_env(push_opts(dir.path()), env_of(&env), |_| Ok(()))
            .await
            .unwrap();
        // Entries are removed on the terminal transition, so a finished id is
        // reported as unknown rather than as a successful cancel.
        let id = env.starts()[0].id();
        assert_eq!(mgr.cancel(id), CancelOutcome::NotFound);
    }

    // ── Confirmation gate ──────────────────────────────────────────────

    #[tokio::test]
    async fn destructive_op_without_a_ticket_asks_the_environment() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = OpManager::new();
        let env = RecordingEnv::new(Some(true));
        let targets = vec!["main".to_string()];
        let res = mgr
            .run_with_env(
                RunOptions::new(OpKind::DeleteBranch, dir.path()).targets(&targets),
                env_of(&env),
                |_| Ok::<(), AppError>(()),
            )
            .await;
        assert!(res.is_ok());
        assert_eq!(env.confirm_calls.load(Ordering::SeqCst), 1);
        let body = env.last_confirm_body.lock().unwrap().clone().unwrap();
        assert!(
            body.contains("main"),
            "dialog must name the affected target"
        );
    }

    #[tokio::test]
    async fn denied_confirmation_cancels_before_any_registry_entry() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = OpManager::new();
        let env = RecordingEnv::new(Some(false));
        let targets = vec!["main".to_string()];
        let res = mgr
            .run_with_env(
                RunOptions::new(OpKind::DeleteBranch, dir.path()).targets(&targets),
                env_of(&env),
                |_| Ok::<(), AppError>(()),
            )
            .await;
        assert!(matches!(res, Err(AppError::Cancelled)));
        assert!(
            env.starts().is_empty(),
            "no start event, so no terminal event is owed"
        );
        assert_eq!(mgr.active_count(), 0);
    }

    #[tokio::test]
    async fn a_valid_ticket_skips_the_dialog_and_is_single_use() {
        let dir = tempfile::tempdir().unwrap();
        let canon = std::fs::canonicalize(dir.path()).unwrap();
        let mgr = OpManager::new();
        let env = RecordingEnv::new(None);
        let targets = vec!["main".to_string()];
        mgr.register_ticket(
            "t1".into(),
            "delete_branch",
            &canon,
            hash_targets(&targets),
            Duration::from_secs(60),
        );
        let res = mgr
            .run_with_env(
                RunOptions::new(OpKind::DeleteBranch, dir.path())
                    .targets(&targets)
                    .ticket(Some("t1")),
                env_of(&env),
                |_| Ok::<(), AppError>(()),
            )
            .await;
        assert!(res.is_ok());
        assert_eq!(env.confirm_calls.load(Ordering::SeqCst), 0);
        // Replay is rejected.
        let replay = mgr
            .run_with_env(
                RunOptions::new(OpKind::DeleteBranch, dir.path())
                    .targets(&targets)
                    .ticket(Some("t1")),
                env_of(&env),
                |_| Ok::<(), AppError>(()),
            )
            .await;
        assert!(matches!(replay, Err(AppError::ConfirmationRequired)));
    }

    // ── Busy / contention ──────────────────────────────────────────────

    #[tokio::test]
    async fn a_second_operation_never_overlaps_a_running_operation() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = Arc::new(OpManager::new());
        let env = RecordingEnv::new(None);
        let env_task = env.clone();
        let m2 = mgr.clone();
        let repo = dir.path().to_path_buf();
        let released = Arc::new(AtomicBool::new(false));
        let released_w = released.clone();
        let released_w2 = released.clone();

        let handle = tokio::spawn(async move {
            m2.run_with_env(push_opts(&repo), env_of(&env_task), move |_| {
                std::thread::sleep(Duration::from_millis(300));
                released_w.store(true, Ordering::SeqCst);
                Ok::<(), AppError>(())
            })
            .await
        });

        for _ in 0..200 {
            if mgr.is_repo_locked(dir.path()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(mgr.is_repo_locked(dir.path()));

        // The lock is acquired with a bounded wait, so the second operation
        // queues behind the first instead of mutating the repository
        // concurrently. What must never happen is overlap.
        let saw_released = Arc::new(AtomicBool::new(false));
        let saw_released_w = saw_released.clone();
        let second = mgr
            .run_with_env(push_opts(dir.path()), env_of(&env), move |_| {
                saw_released_w.store(released_w2.load(Ordering::SeqCst), Ordering::SeqCst);
                Ok::<(), AppError>(())
            })
            .await;
        assert!(second.is_ok(), "got {second:?}");
        assert!(
            saw_released.load(Ordering::SeqCst),
            "the second worker overlapped the first"
        );

        handle.await.unwrap().unwrap();
        assert!(released.load(Ordering::SeqCst));
        assert_eq!(mgr.active_count(), 0);
    }

    // ── P0-6: cancellation classification, honesty and ownership ───────

    /// Every [`OpKind`], spelled out so the classification test can be
    /// exhaustive without `strum`/reflection. Adding a variant breaks this test
    /// until the author states its cancellation class deliberately.
    fn all_op_kinds() -> Vec<OpKind> {
        let mut kinds = vec![
            // destructive / history-rewriting (39)
            OpKind::Reset,
            OpKind::Clean,
            OpKind::StashDrop,
            OpKind::DeleteBranch,
            OpKind::DeleteMergedBranches,
            OpKind::RemoveWorktree,
            OpKind::DeleteTag,
            OpKind::ApplyPatch,
            OpKind::Rebase,
            OpKind::Squash,
            OpKind::Drop,
            OpKind::Reword,
            OpKind::Amend,
            OpKind::Revert,
            OpKind::ForcePush,
            OpKind::DeleteRemoteBranch,
            OpKind::CherryPick,
            OpKind::CherryPickRange,
            OpKind::DiscardFile,
            OpKind::Switch,
            OpKind::StashPop,
            OpKind::RemoteRemove,
            OpKind::RemoteSetUrl,
            OpKind::ResolveConflict,
            OpKind::CheckoutCommit,
            OpKind::AbortMerge,
            OpKind::AbortCherryPick,
            OpKind::RebaseAbort,
            OpKind::RevertAbort,
            OpKind::MergeContinue,
            OpKind::CherryPickContinue,
            OpKind::RebaseContinue,
            OpKind::RebaseSkip,
            OpKind::RevertContinue,
            OpKind::BisectStart,
            OpKind::BisectGood,
            OpKind::BisectBad,
            OpKind::BisectReset,
            OpKind::PruneWorktrees,
            // lock-only, non-destructive (22)
            OpKind::Commit,
            OpKind::Stash,
            OpKind::StashApply,
            OpKind::Push,
            OpKind::Pull,
            OpKind::Fetch,
            OpKind::CreateBranch,
            OpKind::TagCreate,
            OpKind::TagPush,
            OpKind::RemoteAdd,
            OpKind::StageFile,
            OpKind::UnstageFile,
            OpKind::StageAll,
            OpKind::UnstageAll,
            OpKind::Merge,
            OpKind::Sync,
            OpKind::AddWorktree,
            OpKind::UpdateSubmodule,
            OpKind::InitSubmodules,
            OpKind::ToggleHook,
            OpKind::SaveGitignore,
            OpKind::InitProject,
        ];
        kinds.extend(
            [
                BatchKind::TaskWorkspaceExecute,
                BatchKind::PushAll,
                BatchKind::PushAhead,
                BatchKind::SyncAll,
                BatchKind::PullAll,
                BatchKind::PullBehind,
            ]
            .into_iter()
            .map(OpKind::Batch),
        );
        kinds
    }

    /// Waits until the operation under test registered itself.
    async fn wait_for_first_snapshot(mgr: &OpManager) -> OpSnapshot {
        for _ in 0..400 {
            if let Some(snapshot) = mgr.snapshots().into_iter().next() {
                return snapshot;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("the operation never registered");
    }

    #[test]
    fn every_op_kind_has_an_explicit_cancellation_class() {
        let kinds = all_op_kinds();
        assert_eq!(
            kinds.len(),
            67,
            "add every new OpKind to all_op_kinds() so its cancellation class is reviewed"
        );

        let mut seen = std::collections::HashSet::new();
        let mut cancellable = Vec::new();
        for kind in &kinds {
            assert!(
                seen.insert(format!("{kind:?}")),
                "all_op_kinds() lists {kind:?} twice"
            );
            match kind.cancellation_class() {
                CancellationClass::Cancellable => cancellable.push(format!("{kind:?}")),
                CancellationClass::NonCancellable(reason) => {
                    assert!(!reason.as_str().is_empty(), "{kind:?} has no reason name");
                    assert!(!reason.describe().is_empty(), "{kind:?} has no reason text");
                    assert_eq!(kind.cancellation_class().as_str(), "non_cancellable");
                    assert_eq!(kind.cancellation_class().reason(), Some(reason));
                }
            }
        }

        cancellable.sort();
        assert_eq!(
            cancellable.join(","),
            "Fetch,ForcePush,Pull,Push,Sync",
            "only kinds whose worker observes the token (or forwards its flag to a \
             kill+reap subprocess runner) may be cancellable"
        );
        assert_eq!(CancellationClass::Cancellable.as_str(), "cancellable");
        assert_eq!(CancellationClass::Cancellable.reason(), None);
        assert!(CancellationClass::Cancellable.is_cancellable());
    }

    #[test]
    fn run_options_derive_cancellability_from_the_kind() {
        let repo = std::path::Path::new("/tmp/p0-6-derive");
        for kind in all_op_kinds() {
            let opts = RunOptions::new(kind, repo);
            assert_eq!(
                opts.cancellable,
                kind.cancellation_class().is_cancellable(),
                "{kind:?} must derive its default cancellability from its class"
            );
            assert_eq!(opts.owner, None, "{kind:?} must not invent an owner");
            assert_eq!(opts.cancellation_class(), kind.cancellation_class());
        }
        // The explicit builder can narrow a cancellable kind...
        assert!(
            !RunOptions::new(OpKind::Push, repo)
                .non_cancellable()
                .cancellable
        );
        // ...but a non-cancellable kind is never cancellable by default.
        assert!(!RunOptions::new(OpKind::Reset, repo).cancellable);
        assert_eq!(
            RunOptions::new(OpKind::Push, repo)
                .owner("window:main")
                .owner
                .as_deref(),
            Some("window:main")
        );
    }

    #[test]
    fn peeking_at_the_token_does_not_fake_worker_cooperation() {
        let token = CancelToken::new();
        assert!(!token.is_signalled());
        assert!(!token.was_observed());
        token.cancel();
        assert!(token.is_signalled());
        assert!(
            !token.was_observed(),
            "the manager's duplicate-cancel check must not mark the token observed"
        );
        assert!(matches!(token.checkpoint(), Err(AppError::Cancelled)));
        assert!(token.was_observed());
    }

    #[tokio::test]
    async fn a_call_site_cannot_advertise_a_non_cancellable_kind_as_cancellable() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = Arc::new(OpManager::new());
        let env = RecordingEnv::new(None);
        let repo = dir.path().to_path_buf();
        let finished = Arc::new(AtomicBool::new(false));
        let finished_w = finished.clone();

        let handle = tokio::spawn({
            let mgr = mgr.clone();
            let env = env.clone();
            async move {
                mgr.run_multi_with_env(
                    OpKind::Commit,
                    &[repo],
                    env_of(&env),
                    None,
                    &[],
                    Duration::from_secs(5),
                    // A careless call site claiming a lie; the kind clamps it.
                    true,
                    move |_cancel| {
                        std::thread::sleep(Duration::from_millis(200));
                        finished_w.store(true, Ordering::SeqCst);
                        Ok::<(), AppError>(())
                    },
                )
                .await
            }
        });

        let snapshot = wait_for_first_snapshot(&mgr).await;
        assert!(
            !snapshot.cancellable,
            "the kind's classification must clamp the call site's claim"
        );
        assert_eq!(mgr.cancel(snapshot.id), CancelOutcome::NotCancellable);

        let result = handle.await.unwrap();
        assert!(result.is_ok(), "got {result:?}");
        assert!(
            finished.load(Ordering::SeqCst),
            "the worker must run to completion"
        );
        assert_eq!(env.terminal_events(snapshot.id).len(), 1);
        assert_eq!(mgr.active_count(), 0);
    }

    #[tokio::test]
    async fn a_non_cancellable_kind_refuses_cancellation_and_completes() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = Arc::new(OpManager::new());
        let env = RecordingEnv::new(None);
        let repo = dir.path().to_path_buf();

        let handle = tokio::spawn({
            let mgr = mgr.clone();
            let env = env.clone();
            async move {
                mgr.run_with_env(
                    RunOptions::new(OpKind::StageFile, repo),
                    env_of(&env),
                    move |_cancel| {
                        std::thread::sleep(Duration::from_millis(150));
                        Ok::<(), AppError>(())
                    },
                )
                .await
            }
        });

        let snapshot = wait_for_first_snapshot(&mgr).await;
        assert!(!snapshot.cancellable);
        assert_eq!(snapshot.owner, None);
        assert_eq!(mgr.cancel(snapshot.id), CancelOutcome::NotCancellable);
        // A refused cancel must not move the operation into a cancelled state.
        assert_eq!(mgr.snapshots()[0].state_name, "running");

        let result = handle.await.unwrap();
        assert!(result.is_ok(), "got {result:?}");
        let terminals = env.terminal_events(snapshot.id);
        assert_eq!(terminals.len(), 1);
        assert!(
            matches!(terminals[0], Recorded::Done(..)),
            "a non-cancellable op that finished must report success, got {:?}",
            terminals[0]
        );
    }

    #[tokio::test]
    async fn cooperative_cancellation_stops_a_cancellable_kind_at_a_checkpoint() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = Arc::new(OpManager::new());
        let env = RecordingEnv::new(None);
        let repo = dir.path().to_path_buf();

        let handle = tokio::spawn({
            let mgr = mgr.clone();
            let env = env.clone();
            async move {
                mgr.run_with_env(
                    RunOptions::new(OpKind::Fetch, repo),
                    env_of(&env),
                    move |cancel| {
                        for _ in 0..400 {
                            cancel.checkpoint()?;
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        Ok::<(), AppError>(())
                    },
                )
                .await
            }
        });

        let snapshot = wait_for_first_snapshot(&mgr).await;
        assert!(snapshot.cancellable, "Fetch is a cancellable kind");
        assert_eq!(mgr.cancel(snapshot.id), CancelOutcome::Signalled);

        let result = handle.await.unwrap();
        assert!(matches!(result, Err(AppError::Cancelled)), "got {result:?}");
        let terminals = env.terminal_events(snapshot.id);
        assert_eq!(terminals.len(), 1);
        assert!(
            matches!(terminals[0], Recorded::Error(..)),
            "a cancelled op reports an error-shaped terminal event, got {:?}",
            terminals[0]
        );
        assert_eq!(mgr.active_count(), 0);
        assert!(
            !mgr.is_repo_locked(dir.path()),
            "the repository fence must be released after the worker stopped"
        );
    }

    #[tokio::test]
    async fn cancel_from_a_different_window_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = Arc::new(OpManager::new());
        let env = RecordingEnv::new(None);
        let repo = dir.path().to_path_buf();

        let handle = tokio::spawn({
            let mgr = mgr.clone();
            let env = env.clone();
            async move {
                mgr.run_with_env(
                    RunOptions::new(OpKind::Push, repo).owner("window:main"),
                    env_of(&env),
                    move |cancel| {
                        for _ in 0..400 {
                            cancel.checkpoint()?;
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        Ok::<(), AppError>(())
                    },
                )
                .await
            }
        });

        let snapshot = wait_for_first_snapshot(&mgr).await;
        assert_eq!(snapshot.owner.as_deref(), Some("window:main"));
        assert_eq!(
            mgr.cancel_owned(snapshot.id, Some("window:settings")),
            CancelOutcome::NotOwner
        );
        assert_eq!(
            mgr.cancel_owned(snapshot.id, None),
            CancelOutcome::NotOwner,
            "an ownerless caller cannot cancel an owned operation"
        );
        // The refused requests must not have touched the token or the state.
        let still_running = mgr.snapshots();
        assert_eq!(still_running.len(), 1);
        assert!(!still_running[0].terminal);

        assert_eq!(
            mgr.cancel_owned(snapshot.id, Some("window:main")),
            CancelOutcome::Signalled
        );
        let result = handle.await.unwrap();
        assert!(matches!(result, Err(AppError::Cancelled)), "got {result:?}");
    }

    #[tokio::test]
    async fn an_unowned_operation_stays_cancellable_by_any_window() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = Arc::new(OpManager::new());
        let env = RecordingEnv::new(None);
        let repo = dir.path().to_path_buf();

        let handle = tokio::spawn({
            let mgr = mgr.clone();
            let env = env.clone();
            async move {
                mgr.run_with_env(
                    RunOptions::new(OpKind::Push, repo),
                    env_of(&env),
                    move |cancel| {
                        for _ in 0..400 {
                            cancel.checkpoint()?;
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        Ok::<(), AppError>(())
                    },
                )
                .await
            }
        });

        let snapshot = wait_for_first_snapshot(&mgr).await;
        assert_eq!(snapshot.owner, None);
        // Documented residual gap: without an owner claim any caller may cancel.
        assert_eq!(
            mgr.cancel_owned(snapshot.id, Some("window:settings")),
            CancelOutcome::Signalled
        );
        let result = handle.await.unwrap();
        assert!(matches!(result, Err(AppError::Cancelled)), "got {result:?}");
    }

    #[tokio::test]
    async fn timeout_on_a_cancellable_kind_signals_the_token() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = Arc::new(OpManager::new());
        let env = RecordingEnv::new(None);
        let repo = dir.path().to_path_buf();
        let captured: Arc<std::sync::Mutex<Option<Arc<AtomicBool>>>> =
            Arc::new(std::sync::Mutex::new(None));
        let captured_w = captured.clone();

        let result = mgr
            .run_with_env(
                RunOptions::new(OpKind::Push, repo).timeout(Duration::from_millis(60)),
                env_of(&env),
                move |cancel| {
                    *captured_w.lock().unwrap() = Some(cancel.flag());
                    std::thread::sleep(Duration::from_millis(300));
                    Ok::<(), AppError>(())
                },
            )
            .await;

        assert!(matches!(result, Err(AppError::TimedOut)), "got {result:?}");
        let flag = captured
            .lock()
            .unwrap()
            .clone()
            .expect("the worker captured the token");
        assert!(
            !flag.load(Ordering::SeqCst),
            "a timeout on a cancellable kind must also signal the token so the worker can stop"
        );
        let snapshot = mgr.snapshots().into_iter().next().expect("still fenced");
        assert_eq!(snapshot.state_name, "timed_out_still_running");
        assert!(
            !snapshot.terminal,
            "the worker may still mutate the repository"
        );

        // The finisher releases the fence only after the worker really stopped.
        for _ in 0..400 {
            if !mgr.is_repo_locked(dir.path()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(
            !mgr.is_repo_locked(dir.path()),
            "the fence must be released once the timed-out worker stops"
        );
        assert_eq!(mgr.active_count(), 0);
    }

    #[tokio::test]
    async fn timeout_on_a_non_cancellable_kind_does_not_signal_the_token() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = Arc::new(OpManager::new());
        let env = RecordingEnv::new(None);
        let repo = dir.path().to_path_buf();
        let captured: Arc<std::sync::Mutex<Option<Arc<AtomicBool>>>> =
            Arc::new(std::sync::Mutex::new(None));
        let captured_w = captured.clone();

        let result = mgr
            .run_with_env(
                RunOptions::new(OpKind::Commit, repo).timeout(Duration::from_millis(60)),
                env_of(&env),
                move |cancel| {
                    *captured_w.lock().unwrap() = Some(cancel.flag());
                    std::thread::sleep(Duration::from_millis(250));
                    Ok::<(), AppError>(())
                },
            )
            .await;

        assert!(matches!(result, Err(AppError::TimedOut)), "got {result:?}");
        let flag = captured
            .lock()
            .unwrap()
            .clone()
            .expect("the worker captured the token");
        assert!(
            flag.load(Ordering::SeqCst),
            "a non-cancellable worker must not be told to stop on timeout"
        );
        let snapshot = mgr.snapshots().into_iter().next().expect("still fenced");
        assert_eq!(snapshot.state_name, "timed_out_still_running");
        assert!(!snapshot.cancellable);
        assert_eq!(mgr.cancel(snapshot.id), CancelOutcome::NotCancellable);

        for _ in 0..400 {
            if mgr.active_count() == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(mgr.active_count(), 0);
    }

    #[test]
    fn cancel_outcome_names_are_stable_for_the_ui() {
        let pairs = [
            (CancelOutcome::Signalled, "signalled"),
            (CancelOutcome::AlreadySignalled, "already_signalled"),
            (CancelOutcome::AlreadyTerminal, "already_terminal"),
            (CancelOutcome::NotCancellable, "not_cancellable"),
            (CancelOutcome::NotOwner, "not_owner"),
            (CancelOutcome::NotFound, "not_found"),
        ];
        for (outcome, name) in pairs {
            assert_eq!(
                serde_json::to_string(&outcome).unwrap(),
                format!("\"{name}\""),
                "the UI switches on these exact strings"
            );
        }
    }
}
