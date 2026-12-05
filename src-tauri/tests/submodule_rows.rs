// Submodule rows in the changed-files list. A submodule's WT_MODIFIED flag
// covers two different changes: its HEAD moved (the parent can stage that —
// it records the new gitlink) and its worktree is dirty inside (the parent's
// index never sees it, so stage/stash from the parent are no-ops). The two
// must be told apart or a "stage" click silently does nothing and the row
// never leaves the unstaged bucket.

use git2::{Repository, Signature};
use git_switcher_lib::services::git_service::GitService;

fn sig() -> Signature<'static> {
    Signature::now("Test", "test@local").unwrap()
}

fn commit_file(repo: &Repository, file: &str, contents: &str, msg: &str) {
    std::fs::write(repo.workdir().unwrap().join(file), contents).unwrap();
    let mut index = repo.index().unwrap();
    index.add_path(std::path::Path::new(file)).unwrap();
    index.write().unwrap();
    let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
    let parents: Vec<git2::Commit> = repo
        .head()
        .ok()
        .and_then(|h| h.peel_to_commit().ok())
        .into_iter()
        .collect();
    let parent_refs: Vec<&git2::Commit> = parents.iter().collect();
    repo.commit(Some("HEAD"), &sig(), &sig(), msg, &tree, &parent_refs)
        .unwrap();
}

/// Superproject at `root/super` with one submodule at `sub`, gitlink
/// committed into HEAD.
fn superproject_with_submodule(root: &std::path::Path) -> String {
    let inner = Repository::init(root.join("inner")).unwrap();
    commit_file(&inner, "f.txt", "one", "inner initial");

    let sup = Repository::init(root.join("super")).unwrap();
    commit_file(&sup, "top.txt", "top", "super initial");
    let url = root.join("inner").to_str().unwrap().replace('\\', "/");
    let mut sub = sup
        .submodule(&format!("file://{url}"), std::path::Path::new("sub"), true)
        .unwrap();
    sub.clone(None).unwrap();
    sub.add_finalize().unwrap();

    let mut index = sup.index().unwrap();
    index.add_path(std::path::Path::new("sub")).unwrap();
    index.add_path(std::path::Path::new(".gitmodules")).unwrap();
    index.write().unwrap();
    let tree = sup.find_tree(index.write_tree().unwrap()).unwrap();
    let parent = sup.head().unwrap().peel_to_commit().unwrap();
    sup.commit(
        Some("HEAD"),
        &sig(),
        &sig(),
        "add submodule",
        &tree,
        &[&parent],
    )
    .unwrap();

    root.join("super").to_str().unwrap().to_string()
}

#[test]
fn moved_head_is_stageable() {
    let dir = tempfile::tempdir().unwrap();
    let path = superproject_with_submodule(dir.path());

    // New commit inside the submodule: HEAD moved, content clean.
    let subrepo = Repository::open(std::path::Path::new(&path).join("sub")).unwrap();
    commit_file(&subrepo, "f.txt", "two", "inner second");

    let files = GitService::get_file_list(&path).unwrap();
    let row = files
        .iter()
        .find(|f| f.path == "sub" && !f.staged)
        .expect("unstaged submodule row");
    let sub = row.submodule.expect("submodule detail");
    assert!(sub.stageable, "moved HEAD is stageable from the parent");
    assert!(!sub.dirty_content);
    assert!(files.iter().all(|f| f.path != "sub" || !f.staged));

    // Staging records the gitlink: the unstaged row goes away.
    GitService::stage_file(&path, "sub").unwrap();
    let files = GitService::get_file_list(&path).unwrap();
    assert!(files.iter().any(|f| f.path == "sub" && f.staged));
    assert!(files.iter().all(|f| f.path != "sub" || f.staged));
}

#[test]
fn dirty_content_is_not_stageable() {
    let dir = tempfile::tempdir().unwrap();
    let path = superproject_with_submodule(dir.path());

    // Modify a file inside the submodule without touching its HEAD.
    std::fs::write(std::path::Path::new(&path).join("sub/f.txt"), "dirty").unwrap();

    let files = GitService::get_file_list(&path).unwrap();
    let row = files
        .iter()
        .find(|f| f.path == "sub" && !f.staged)
        .expect("unstaged submodule row");
    let sub = row.submodule.expect("submodule detail");
    assert!(
        !sub.stageable,
        "internal dirt is not stageable from the parent"
    );
    assert!(sub.dirty_content);

    // Staging is a no-op for this row: it must not pretend otherwise.
    GitService::stage_file(&path, "sub").unwrap();
    let files = GitService::get_file_list(&path).unwrap();
    let row = files
        .iter()
        .find(|f| f.path == "sub" && !f.staged)
        .expect("row survives a no-op stage");
    assert!(!row.submodule.unwrap().stageable);
}

#[test]
fn staged_gitlink_plus_dirty_content_shows_both_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = superproject_with_submodule(dir.path());

    // Move the submodule HEAD, stage the gitlink, then dirty the inside.
    let subrepo = Repository::open(std::path::Path::new(&path).join("sub")).unwrap();
    commit_file(&subrepo, "f.txt", "two", "inner second");
    GitService::stage_file(&path, "sub").unwrap();
    std::fs::write(std::path::Path::new(&path).join("sub/f.txt"), "dirty").unwrap();

    let files = GitService::get_file_list(&path).unwrap();
    let staged = files
        .iter()
        .find(|f| f.path == "sub" && f.staged)
        .expect("staged gitlink row");
    assert!(staged.submodule.is_some());
    let unstaged = files
        .iter()
        .find(|f| f.path == "sub" && !f.staged)
        .expect("dirty-content row");
    let sub = unstaged.submodule.unwrap();
    assert!(!sub.stageable, "gitlink already matches the index");
    assert!(sub.dirty_content);
}

#[test]
fn regular_files_carry_no_submodule_detail() {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::init(dir.path().join("plain")).unwrap();
    let path = repo.workdir().unwrap().to_str().unwrap().to_string();
    std::fs::write(dir.path().join("plain/f.txt"), "x").unwrap();

    let files = GitService::get_file_list(&path).unwrap();
    assert_eq!(files.len(), 1);
    assert!(files[0].submodule.is_none());
}
