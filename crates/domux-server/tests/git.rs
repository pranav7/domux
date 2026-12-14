mod support;

use domux_server::git;
use support::{git as run_git, repo_with_origin};

#[test]
fn default_branch_reads_origin_head_and_falls_back_to_main() {
    let (_tmp, repo) = repo_with_origin("develop");
    assert_eq!(git::default_branch(&repo), "develop");
    let bare = tempfile::tempdir().unwrap();
    run_git(bare.path(), &["init", "-q"]);
    assert_eq!(
        git::default_branch(bare.path()),
        "main",
        "no origin/HEAD means main"
    );
}

#[test]
fn is_repo_tells_a_checkout_from_a_plain_folder() {
    let (_tmp, repo) = repo_with_origin("main");
    assert!(git::is_repo(&repo));
    let plain = tempfile::tempdir().unwrap();
    assert!(!git::is_repo(plain.path()));
}

#[test]
fn default_branch_answers_main_for_a_directory_that_is_not_a_repository() {
    // The one answer in this file that is a guess rather than a fact. It is V1's behaviour and
    // the brief's, so it is pinned here rather than removed: callers ask `is_repo` first, and a
    // change to this line has to change this test with it.
    let plain = tempfile::tempdir().unwrap();
    assert!(!git::is_repo(plain.path()));
    assert_eq!(git::default_branch(plain.path()), "main");
    // A directory that is not there at all is not a repository either.
    assert!(!git::is_repo(&plain.path().join("nowhere")));
}

#[test]
fn a_failed_git_command_names_the_command_and_git_s_own_message() {
    let plain = tempfile::tempdir().unwrap();
    let err = git::branch_of(plain.path()).unwrap_err();
    assert!(
        err.to_string()
            .starts_with("git rev-parse --abbrev-ref HEAD failed: "),
        "{err}"
    );
    assert!(err.to_string().contains("not a git repository"), "{err}");
}

// The tests above are the brief's. The ones below cover behaviour the brief describes but
// does not assert, each one motivated by a one-line change to `git.rs` that would otherwise
// leave the suite green.

#[test]
fn slot_path_names_a_carried_over_slot_under_the_current_worktree_dir() {
    // `project.add` finds a carried over slot through this, so the literal answer is
    // asserted once here: a wrong join order would read as correct anywhere else.
    let root = std::path::Path::new("/tmp/audrey-app");
    assert_eq!(
        git::slot_path(root, 3),
        root.join(".domux").join("worktrees").join("workspace-3")
    );
    assert_eq!(git::WORKTREE_DIR, ".domux/worktrees");
    assert_eq!(git::LEGACY_WORKTREE_DIR, ".baag/worktrees");
}

#[test]
fn existing_slots_reads_both_worktree_dirs_and_sorts_by_number() {
    // Dropping `LEGACY_WORKTREE_DIR` from the scan, or sorting the names as strings, leaves
    // every other test green: nothing else here creates a legacy slot or a two-digit one.
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let current = root.join(git::WORKTREE_DIR);
    let legacy = root.join(git::LEGACY_WORKTREE_DIR);
    for name in ["workspace-3", "workspace-10", "workspace-1"] {
        std::fs::create_dir_all(current.join(name)).unwrap();
    }
    // `workspace-1` in both directories is one slot, not two, and a legacy-only slot counts.
    std::fs::create_dir_all(legacy.join("workspace-1")).unwrap();
    std::fs::create_dir_all(legacy.join("workspace-2")).unwrap();
    // Neither a file nor a name that is not a slot number is a slot.
    std::fs::create_dir_all(current.join("workspace-abc")).unwrap();
    std::fs::create_dir_all(current.join("workspace-0")).unwrap();
    std::fs::create_dir_all(current.join("scratch")).unwrap();
    std::fs::write(current.join("workspace-7"), "a file, not a slot").unwrap();
    assert_eq!(git::existing_slots(root).unwrap(), vec![1, 2, 3, 10]);
}

#[test]
fn existing_slots_is_empty_when_no_worktree_dir_exists() {
    let tmp = tempfile::tempdir().unwrap();
    assert!(git::existing_slots(tmp.path()).unwrap().is_empty());
}

#[test]
fn existing_slots_reports_a_worktree_dir_it_cannot_read() {
    // A directory that is missing is "no slots"; a directory that is there and unreadable is
    // not. Reporting the second as empty would hand Task 16 a slot number that is already
    // taken, and taking a slot that is taken is what removes someone's work.
    let tmp = tempfile::tempdir().unwrap();
    let current = tmp.path().join(git::WORKTREE_DIR);
    std::fs::create_dir_all(current.parent().unwrap()).unwrap();
    std::fs::write(&current, "not a directory").unwrap();
    let err = git::existing_slots(tmp.path()).unwrap_err();
    assert!(err.to_string().starts_with("read "), "{err}");
    assert!(err.to_string().contains(".domux/worktrees"), "{err}");
}

#[test]
fn branch_of_reports_head_for_a_detached_slot_and_fails_before_the_first_commit() {
    let (_tmp, repo) = repo_with_origin("main");
    let path = git::slot_path(&repo, 1);
    domux_server::testing::worktree_add(&repo, &path, "workspace-1", "origin/main").unwrap();
    run_git(&path, &["checkout", "-q", "--detach"]);
    assert_eq!(
        git::branch_of(&path).unwrap(),
        "HEAD",
        "git spells 'no branch' as HEAD"
    );
    // Before the first commit git prints `HEAD` on stdout and fails at the same time.
    // Reading stdout and ignoring the exit code would report a branch named HEAD that the
    // repository does not have.
    let empty = tempfile::tempdir().unwrap();
    run_git(empty.path(), &["init", "-q"]);
    let err = git::branch_of(empty.path()).unwrap_err();
    assert!(err.to_string().contains("unknown revision"), "{err}");
}

#[test]
fn is_repo_is_false_for_a_bare_repository() {
    // A project root has to be a working tree: a bare repository has no files to open a
    // pane in. git answers "false" here with exit code zero, so an implementation that only
    // read the exit code would call it a checkout.
    let tmp = tempfile::tempdir().unwrap();
    let bare = tmp.path().join("origin.git");
    std::fs::create_dir_all(&bare).unwrap();
    run_git(&bare, &["init", "-q", "--bare"]);
    assert!(!git::is_repo(&bare));
}

#[test]
fn a_git_command_refuses_a_directory_that_is_not_absolute() {
    // `git -C ""` is a documented no-op: git runs in the process directory. An empty or
    // relative root would point every command in this file at whatever the server was started
    // in.
    let err = git::worktree_list(std::path::Path::new("")).unwrap_err();
    assert!(err.to_string().contains("is not an absolute path"), "{err}");
    assert!(err.to_string().contains("pass the project root"), "{err}");
    assert!(git::run(std::path::Path::new("some/relative/dir"), &["status"]).is_err());
    assert!(git::existing_slots(std::path::Path::new("")).is_err());
}

/// `git worktree list` names the project's own checkout first, then every worktree with its
/// branch, and a detached one with none (decision 0077).
#[test]
fn worktree_list_names_the_checkout_first_and_each_worktree_with_its_branch() {
    let (_tmp, repo) = repo_with_origin("main");
    let auth = repo.join(".claude/worktrees/auth");
    domux_server::testing::worktree_add(&repo, &auth, "feat/auth", "origin/main").unwrap();
    let design = repo.parent().unwrap().join("design");
    run_git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            design.to_str().unwrap(),
        ],
    );
    let listed = git::worktree_list(&repo).unwrap();
    let canonical = |p: &std::path::Path| p.canonicalize().unwrap();
    let got: Vec<_> = listed
        .iter()
        .map(|w| (canonical(&w.path), w.branch.clone()))
        .collect();
    assert_eq!(
        got,
        [
            (canonical(&repo), Some("main".to_string())),
            (canonical(&auth), Some("feat/auth".to_string())),
            (canonical(&design), None),
        ]
    );
}

#[test]
fn the_test_repositories_ignore_the_machines_own_git_configuration() {
    // A global `core.hooksPath` would run this machine's hooks inside these repositories and a
    // global `commit.gpgsign` would have them try to sign. Repository configuration wins, so
    // the isolation is checked here rather than assumed.
    let (_tmp, repo) = repo_with_origin("main");
    assert_eq!(run_git(&repo, &["config", "commit.gpgsign"]), "false");
    assert!(run_git(&repo, &["config", "core.hooksPath"]).ends_with("no-hooks"));
    assert!(
        !std::path::Path::new(&run_git(&repo, &["config", "core.hooksPath"])).exists(),
        "the hooks directory is deliberately not there"
    );
}
