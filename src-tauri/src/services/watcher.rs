//! Filesystem watcher that turns external git activity into one debounced
//! `projects-changed` event.
//!
//! Why a dedicated service instead of the existing 30 s poll: when a user runs
//! `git stash` (or commit/checkout/merge/rebase/…) from a terminal, every one
//! of those commands rewrites metadata under `.git` (index, HEAD, refs, reflog,
//! MERGE_HEAD, …). Watching that lets the UI update within a few hundred
//! milliseconds instead of waiting for the next poll.
//!
//! Performance / memory budget — the hard requirements for this feature:
//!   * Exactly ONE OS watcher for the whole app (one FSEvents stream on macOS),
//!     never one watcher per repository.
//!   * Event scope is curated and filtered *in the notify callback* (before it
//!     reaches our queue), so object-file storms from `git gc`/big fetches can
//!     never grow an unbounded backlog:
//!       - dropped: `.git/objects`, `.git/lfs`, `.git/modules`,
//!         `.git/worktrees`, plus common dependency/build folders
//!         (node_modules, target, dist, …)
//!       - dropped: pure access events (reads)
//!   * On macOS the whole worktree is watched recursively — FSEvents is a
//!     single kernel stream, so a 100k-file tree costs no extra kernel watch
//!     descriptors. On other platforms (inotify / ReadDirectoryChangesW, where
//!     a watch is added per directory) only the git metadata plus the worktree
//!     top level are watched, keeping the descriptor count tiny and predictable.
//!   * A trailing debounce collapses a burst into at most one event per
//!     project, and the frontend refreshes only the affected rows.
//!   * Watches are reconciled against the DB project list (`reconcile`), so a
//!     removed project never leaves a dangling watch behind.
//!   * If the platform watcher cannot be created the service degrades to a
//!     no-op instead of taking the app down.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use serde::Serialize;
use tauri::{AppHandle, Emitter};

use crate::db::Database;

/// Quiet window after the first event of a burst before we emit. Short enough
/// to feel instant, long enough that a `git checkout` touching dozens of files
/// (or a rebase) still produces a single refresh.
const DEBOUNCE: Duration = Duration::from_millis(350);

/// Broadcast payload: the (canonical, DB-stored) paths of the projects whose
/// working tree or git metadata changed.
#[derive(Debug, Clone, Serialize)]
pub struct ProjectsChanged {
    pub paths: Vec<String>,
}

#[derive(Default)]
struct Registry {
    /// project.path (exactly as stored in the DB) -> the roots we asked the OS
    /// to watch for it (with their recursion mode). Used both to unwatch and to
    /// map an event path back to the owning project.
    projects: HashMap<String, Vec<(PathBuf, RecursiveMode)>>,
}

pub struct ProjectWatcher {
    watcher: Mutex<Option<RecommendedWatcher>>,
    registry: Arc<Mutex<Registry>>,
}

impl ProjectWatcher {
    /// Create the single shared watcher and the debounce worker thread. Must be
    /// called from `setup`, once an `AppHandle` exists.
    pub fn new(app: AppHandle) -> Self {
        let registry: Arc<Mutex<Registry>> = Arc::new(Mutex::new(Registry::default()));
        let (tx, rx): (Sender<PathBuf>, Receiver<PathBuf>) = mpsc::channel();

        let watcher = match notify::recommended_watcher(move |res: notify::Result<Event>| {
            let event = match res {
                Ok(event) => event,
                Err(e) => {
                    log::debug!("[watcher] notify error: {}", e);
                    return;
                }
            };
            // Reads and generic bookkeeping events are meaningless here and, on
            // FSEvents, extremely chatty. Only real content changes matter.
            match event.kind {
                EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_) => {}
                _ => return,
            }
            for path in event.paths {
                // Filter *here*, not in the consumer: an unbounded channel fed by
                // `git gc` object writes is exactly the memory blow-up we refuse.
                if !is_noisy(&path) {
                    let _ = tx.send(path);
                }
            }
        }) {
            Ok(w) => Some(w),
            Err(e) => {
                log::warn!("[watcher] filesystem watcher unavailable: {}", e);
                None
            }
        };

        if watcher.is_some() {
            let reg = registry.clone();
            let app_for_thread = app.clone();
            let spawned = std::thread::Builder::new()
                .name("git-project-watcher".to_string())
                .spawn(move || debounce_loop(rx, reg, app_for_thread));
            if let Err(e) = spawned {
                log::warn!("[watcher] failed to start debounce thread: {}", e);
            }
        }

        Self {
            watcher: Mutex::new(watcher),
            registry,
        }
    }

    /// Make the watched set match the current DB project list: start watching
    /// projects that appeared, stop watching projects that are gone.
    pub fn reconcile(&self, db: &Database) {
        let desired: Vec<String> = match db.get_all_projects() {
            Ok(projects) => projects.into_iter().map(|p| p.path).collect(),
            Err(_) => return,
        };
        let desired_set: HashSet<&str> = desired.iter().map(|s| s.as_str()).collect();

        // Drop projects that disappeared (removed from the DB).
        let stale: Vec<String> = {
            let reg = self.registry.lock().unwrap();
            reg.projects
                .keys()
                .filter(|k| !desired_set.contains(k.as_str()))
                .cloned()
                .collect()
        };
        for path in stale {
            self.unwatch_project(&path);
        }

        // Start watching projects that are new to us.
        let existing: HashSet<String> = {
            let reg = self.registry.lock().unwrap();
            reg.projects.keys().cloned().collect()
        };
        for path in desired {
            if !existing.contains(&path) {
                self.watch_project(&path);
            }
        }
    }

    /// Start watching one project. Idempotent.
    pub fn watch_project(&self, project_path: &str) {
        if self
            .registry
            .lock()
            .unwrap()
            .projects
            .contains_key(project_path)
        {
            return;
        }

        let roots = watch_roots(project_path);
        if roots.is_empty() {
            return;
        }

        {
            let mut guard = self.watcher.lock().unwrap();
            match guard.as_mut() {
                Some(w) => {
                    for (root, mode) in &roots {
                        if let Err(e) = w.watch(root, *mode) {
                            // A single un-watchable root (e.g. a permission
                            // error deep in a linked git dir) must not abort the
                            // others.
                            log::debug!("[watcher] cannot watch {}: {}", root.display(), e);
                        }
                    }
                }
                None => return,
            }
        }

        self.registry
            .lock()
            .unwrap()
            .projects
            .insert(project_path.to_string(), roots);
    }

    /// Stop watching one project. Idempotent.
    pub fn unwatch_project(&self, project_path: &str) {
        let roots = self.registry.lock().unwrap().projects.remove(project_path);
        if let Some(roots) = roots {
            if let Some(w) = self.watcher.lock().unwrap().as_mut() {
                for (root, _) in roots {
                    let _ = w.unwatch(&root);
                }
            }
        }
    }
}

/// Block on the event channel, coalescing each burst into one `projects-changed`
/// emission naming the affected projects.
fn debounce_loop(rx: Receiver<PathBuf>, registry: Arc<Mutex<Registry>>, app: AppHandle) {
    let mut batch: HashSet<String> = HashSet::new();
    loop {
        // Wait for the first event of a burst.
        match rx.recv() {
            Ok(path) => {
                if let Some(project) = match_project(&registry, &path) {
                    batch.insert(project);
                }
            }
            Err(_) => return, // watcher (and sender) dropped → app is shutting down
        }

        // Keep absorbing until the channel stays quiet for DEBOUNCE.
        let deadline = Instant::now() + DEBOUNCE;
        loop {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            match rx.recv_timeout(deadline - now) {
                Ok(path) => {
                    if let Some(project) = match_project(&registry, &path) {
                        batch.insert(project);
                    }
                }
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => {
                    flush(&app, &mut batch);
                    return;
                }
            }
        }

        flush(&app, &mut batch);
    }
}

fn flush(app: &AppHandle, batch: &mut HashSet<String>) {
    if batch.is_empty() {
        return;
    }
    let paths: Vec<String> = batch.drain().collect();
    let _ = app.emit("projects-changed", ProjectsChanged { paths });
}

/// Resolve an event path to the owning project (longest watched-root prefix
/// wins, so a repo nested inside another is attributed correctly).
fn match_project(registry: &Arc<Mutex<Registry>>, event_path: &Path) -> Option<String> {
    let reg = registry.lock().unwrap();
    let mut best: Option<(&String, usize)> = None;
    for (project, roots) in &reg.projects {
        for (root, _) in roots {
            if event_path.starts_with(root) {
                let len = root.as_os_str().len();
                if best.is_none_or(|(_, best_len)| len > best_len) {
                    best = Some((project, len));
                }
            }
        }
    }
    best.map(|(project, _)| project.clone())
}

/// The watch roots (path + recursion mode) for one project, tuned per platform.
fn watch_roots(project_path: &str) -> Vec<(PathBuf, RecursiveMode)> {
    let root = match std::fs::canonicalize(project_path) {
        Ok(p) => p,
        Err(_) => return Vec::new(), // path gone / unreadable → skip
    };

    // Resolve the real git directory (for a `.git`-file worktree this points at
    // the linked repository, which may live outside the working tree).
    let git_dir = git2::Repository::open(&root)
        .ok()
        .map(|repo| repo.path().to_path_buf())
        .map(|p| std::fs::canonicalize(&p).unwrap_or(p))
        .unwrap_or_else(|| root.join(".git"));

    let git_inside_worktree = git_dir.starts_with(&root);
    let mut roots: Vec<(PathBuf, RecursiveMode)> = Vec::new();

    if cfg!(target_os = "macos") {
        // Single FSEvents stream for the whole tree; no per-directory cost.
        roots.push((root.clone(), RecursiveMode::Recursive));
        // A linked git dir outside the worktree is not covered by that stream.
        if !git_inside_worktree && git_dir.is_dir() {
            roots.push((git_dir, RecursiveMode::Recursive));
        }
    } else {
        // inotify / RDCW add a watch per directory: keep the count tiny by
        // watching only git metadata (no per-subdirectory walk) plus the
        // worktree top level.
        if git_dir.is_dir() {
            roots.push((git_dir.clone(), RecursiveMode::NonRecursive));
            let refs = git_dir.join("refs");
            if refs.is_dir() {
                roots.push((refs, RecursiveMode::Recursive));
            }
            let logs = git_dir.join("logs");
            if logs.is_dir() {
                roots.push((logs, RecursiveMode::Recursive));
            }
            let info = git_dir.join("info");
            if info.is_dir() {
                roots.push((info, RecursiveMode::NonRecursive));
            }
        }
        roots.push((root, RecursiveMode::NonRecursive));
    }

    roots
}

/// True for paths whose changes we deliberately ignore: git object/LFS/module
/// internals (huge, object-level churn) and dependency/build directories.
fn is_noisy(path: &Path) -> bool {
    const SKIP_DIRS: &[&str] = &[
        "node_modules",
        "target",
        "dist",
        "build",
        ".next",
        ".nuxt",
        ".cache",
        ".turbo",
        "vendor",
        "Pods",
        ".venv",
        "venv",
        "__pycache__",
        ".tox",
        ".gradle",
    ];

    let components: Vec<&std::ffi::OsStr> = path.components().map(|c| c.as_os_str()).collect();

    for i in 0..components.len() {
        let name = components[i].to_string_lossy();
        if let Some(rest) = components.get(i + 1) {
            if name == ".git" {
                let next = rest.to_string_lossy();
                if matches!(next.as_ref(), "objects" | "lfs" | "modules" | "worktrees") {
                    return true;
                }
            }
        }
        if SKIP_DIRS.contains(&name.as_ref()) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};

    fn registry_with(projects: &[(&str, &[&str])]) -> Arc<Mutex<Registry>> {
        let mut reg = Registry::default();
        for &(project, roots) in projects {
            let watched = roots
                .iter()
                .map(|root| (PathBuf::from(*root), RecursiveMode::Recursive))
                .collect();
            reg.projects.insert(project.to_string(), watched);
        }
        Arc::new(Mutex::new(reg))
    }

    #[test]
    fn noise_filter_drops_git_internals_and_build_dirs() {
        assert!(is_noisy(Path::new("/r/.git/objects/ab/cdef")));
        assert!(is_noisy(Path::new("/r/.git/lfs/objects/x")));
        assert!(is_noisy(Path::new("/r/.git/modules/sub/x")));
        assert!(is_noisy(Path::new("/r/node_modules/pkg/index.js")));
        assert!(is_noisy(Path::new("/r/target/debug/app")));
        assert!(is_noisy(Path::new("/r/.git/worktrees/wt/HEAD")));
    }

    #[test]
    fn noise_filter_keeps_real_git_state_and_sources() {
        assert!(!is_noisy(Path::new("/r/.git/index")));
        assert!(!is_noisy(Path::new("/r/.git/HEAD")));
        assert!(!is_noisy(Path::new("/r/.git/refs/heads/main")));
        assert!(!is_noisy(Path::new("/r/.git/logs/HEAD")));
        assert!(!is_noisy(Path::new("/r/src/main.rs")));
    }

    #[test]
    fn events_map_to_their_project() {
        let reg = registry_with(&[("/repos/a", &["/repos/a"]), ("/repos/b", &["/repos/b"])]);
        assert_eq!(
            match_project(&reg, Path::new("/repos/a/.git/index")),
            Some("/repos/a".to_string())
        );
        assert_eq!(
            match_project(&reg, Path::new("/repos/b/src/lib.rs")),
            Some("/repos/b".to_string())
        );
        assert_eq!(match_project(&reg, Path::new("/elsewhere/x")), None);
    }

    #[test]
    fn nested_project_wins_by_longest_root() {
        let reg = registry_with(&[
            ("/repos/a", &["/repos/a"]),
            ("/repos/a/vendor-lib", &["/repos/a/vendor-lib"]),
        ]);
        assert_eq!(
            match_project(&reg, Path::new("/repos/a/vendor-lib/src/x.rs")),
            Some("/repos/a/vendor-lib".to_string())
        );
    }
}
