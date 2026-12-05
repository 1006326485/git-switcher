// Guards the backend half of the changed-files lifecycle: staging must move a
// path from the unstaged bucket to the staged bucket, and stashing staged
// changes must leave `get_file_list` empty. A stale panel list with a correct
// backend points at the frontend refresh wiring instead.

use git2::{Repository, Signature};
use git_switcher_lib::services::git_service::GitService;

fn make_repo() -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("repository");
    let repo = Repository::init(&path).expect("init");
    let sig = Signature::now("Test", "test@local").expect("sig");
    let mut config = repo.config().expect("config");
    config.set_str("core.autocrlf", "false").unwrap();
    config.set_str("user.name", "Test").unwrap();
    config.set_str("user.email", "test@local").unwrap();
    let tree_id = repo.index().unwrap().write_tree().unwrap();
    let tree = repo.find_tree(tree_id).unwrap();
    repo.commit(Some("HEAD"), &sig, &sig, "Initial commit", &tree, &[])
        .expect("initial commit");
    (dir, path.to_str().unwrap().to_string())
}

fn commit_file(path: &str, file: &str, contents: &str, message: &str) {
    std::fs::write(std::path::Path::new(path).join(file), contents).unwrap();
    let repo = Repository::open(path).unwrap();
    let mut index = repo.index().unwrap();
    index.add_path(std::path::Path::new(file)).unwrap();
    index.write().unwrap();
    let tree_id = index.write_tree().unwrap();
    let tree = repo.find_tree(tree_id).unwrap();
    let sig = Signature::now("Test", "test@local").unwrap();
    let parent = repo.head().unwrap().peel_to_commit().unwrap();
    repo.commit(Some("HEAD"), &sig, &sig, message, &tree, &[&parent])
        .unwrap();
}

fn stage(path: &str, file: &str, contents: &str) {
    std::fs::write(std::path::Path::new(path).join(file), contents).unwrap();
    let repo = Repository::open(path).unwrap();
    let mut index = repo.index().unwrap();
    index.add_path(std::path::Path::new(file)).unwrap();
    index.write().unwrap();
}

#[test]
fn unstaged_list_updates_after_stage() {
    let (_dir, path) = make_repo();
    commit_file(&path, "a.txt", "1\n", "first");
    std::fs::write(std::path::Path::new(&path).join("a.txt"), "2\n").unwrap();

    let before = GitService::get_file_list(&path).expect("list before stage");
    println!(
        "before stage: {:?}",
        before
            .iter()
            .map(|f| (&f.path, f.staged))
            .collect::<Vec<_>>()
    );
    assert_eq!(before.len(), 1);
    assert!(!before[0].staged);

    GitService::stage_file(&path, "a.txt").expect("stage");

    let after = GitService::get_file_list(&path).expect("list after stage");
    println!(
        "after stage: {:?}",
        after
            .iter()
            .map(|f| (&f.path, f.staged))
            .collect::<Vec<_>>()
    );
    assert_eq!(after.len(), 1, "exactly one row expected, got {after:?}");
    assert!(after[0].staged, "row must be staged after staging");
}

#[test]
fn file_list_empties_after_stash_of_staged_changes() {
    let (_dir, path) = make_repo();
    commit_file(&path, "a.txt", "1\n", "first");
    stage(&path, "a.txt", "2\n");

    GitService::stash(&path, Some("wip"), false).expect("stash");

    let after = GitService::get_file_list(&path).expect("list after stash");
    println!(
        "after stash: {:?}",
        after
            .iter()
            .map(|f| (&f.path, f.staged))
            .collect::<Vec<_>>()
    );
    assert!(
        after.is_empty(),
        "no rows expected after stash, got {after:?}"
    );
}
