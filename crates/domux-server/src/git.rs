//! Every git subprocess V2 runs, one function per operation, behaving as V1's
//! `workspaces.go` does. Each function blocks: call it from `tokio::task::spawn_blocking`,
//! never from the core task.

use crate::subprocess;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// Where the slots domux used to make live. V1 wrote `.baag/worktrees` before the rename, so
/// both are read; nothing makes a new one (decision 0077).
pub const WORKTREE_DIR: &str = ".domux/worktrees";
pub const LEGACY_WORKTREE_DIR: &str = ".baag/worktrees";

#[derive(Debug, thiserror::Error)]
pub enum GitError {
    /// git ran and refused, or this file refused before running it. `message` is git's own
    /// words when git spoke (principle 9).
    #[error("{command} failed: {message}")]
    Failed { command: String, message: String },
    /// The command was still running when its time ran out, so domux stopped it. The reader
    /// gets the one thing they can act on: the command, and where to run it themselves.
    // `{:?}` rather than `as_secs()`: a limit under a second reads as "0 seconds", which is
    // a wrong number in front of a reader who is about to run the command themselves.
    #[error(
        "{command} did not finish within {:?}, so domux stopped it; run it in {dir} to see \
         what it is waiting for",
        .limit
    )]
    TimedOut {
        command: String,
        dir: String,
        limit: Duration,
    },
}

impl GitError {
    fn failed(command: impl Into<String>, message: impl Into<String>) -> GitError {
        GitError::Failed {
            command: command.into(),
            message: message.into(),
        }
    }
}

/// `git -C ""` is a documented no-op: git runs wherever the server was started, which is
/// somebody's checkout, and a relative path resolves against the same place. Every directory
/// this file acts on is refused unless it is absolute, so `clean -fd` and `reset --hard`
/// cannot land somewhere nobody named.
fn not_absolute(command: String, dir: &Path) -> GitError {
    GitError::failed(
        command,
        format!(
            "the directory \"{}\" is not an absolute path; pass the project root",
            dir.display()
        ),
    )
}

/// How long any one git command may run before domux stops it.
///
/// **This is the default bound, and it is sized for the job lane.** `run` is the single place
/// a git process is built, so putting a bound here is what makes a command added later
/// impossible to leave unbounded: whoever adds `git push` gets this number rather than none.
/// That is an argument for a bound at the chokepoint, not an argument that one number suits
/// every caller. `subprocess::output_within` takes its limit as a parameter for exactly that
/// reason, and `facts::pr::PR_TIMEOUT` is 20 seconds because it is a third of `PR_INTERVAL`,
/// so a stuck look-up is released before the next one is due. A caller with a polling cadence
/// of its own wants the same treatment, and passing a different limit through `run_within`
/// costs the chokepoint nothing.
///
/// **`facts/branch.rs` is the caller that wants one and does not have one.** Its
/// `BRANCH_INTERVAL` is 5 seconds and its `BRANCH_TTL` is 30, and `BranchProvider::fetch`
/// runs `is_repo` and then `branch_of`, so a wedged repository can hold that workspace's
/// branch fact for 600 seconds against a 30 second time to live. It is left on the default
/// deliberately rather than by oversight: both calls were unbounded before this existed, so
/// the default is strictly better than what it replaces, and both are local reads with no
/// remote in them, which is what made `gh` need 20 seconds. Sizing a bound to a provider's
/// cadence belongs with the registry that owns the cadence, not here.
///
/// The bound is here to guarantee that a command ends, not to make one quick, so a number
/// that is too generous costs a wait and a number that is too tight costs a create that fails
/// on a repository whose only fault was being large.
///
/// Sized from the slow end: `git worktree list` and `git rev-parse` are local reads that take
/// milliseconds, and a `post-checkout` hook or a network mount is what can make one slow.
///
/// What this replaces is not a looser bound, it is no bound at all: git applies no stall
/// timeout of its own.
pub const TIME_LIMIT: Duration = Duration::from_secs(300);

/// Runs git in `dir` and returns its trimmed stdout. stderr and stdout are joined in the
/// error so git's own words reach the engineer (principle 9). Refuses a `dir` that is not
/// absolute, which includes the empty path: the check lives here, at the one place every
/// command goes through, so an operation added later cannot miss it. The same reasoning puts
/// `TIME_LIMIT` here.
pub fn run(dir: &Path, args: &[&str]) -> Result<String, GitError> {
    run_within(dir, args, TIME_LIMIT)
}

/// `run` with the bound spelled out. It stays private so that no caller outside this file can
/// pick a bound of its own; inside the module every operation could, which makes this a
/// smaller claim than the absolute-directory refusal below. That one is a guard nothing can
/// get past, because it is inside the function every command goes through. This is only a
/// narrower public surface. The tests need it because the alternative is a test that waits
/// out `TIME_LIMIT`.
fn run_within(dir: &Path, args: &[&str], limit: Duration) -> Result<String, GitError> {
    let stdout = stdout_within(dir, args, limit)?;
    Ok(String::from_utf8_lossy(&stdout).trim().to_string())
}

/// Runs git in `dir` and returns the one path it printed, byte for byte.
///
/// `run` reads stdout as text, and a directory's name does not have to be UTF-8: read that
/// way, `caf\xe9` comes back as `caf\u{fffd}`, a different directory that is not there. git
/// prints a path as the directory's own bytes, so this keeps them, and takes off only the
/// newline git ends its answer with, because a name can end in a space.
pub fn run_for_path(dir: &Path, args: &[&str]) -> Result<PathBuf, GitError> {
    use std::os::unix::ffi::OsStringExt;
    let mut stdout = stdout_within(dir, args, TIME_LIMIT)?;
    if stdout.last() == Some(&b'\n') {
        stdout.pop();
    }
    Ok(PathBuf::from(std::ffi::OsString::from_vec(stdout)))
}

/// What git printed on stdout when it succeeded, as it printed it.
fn stdout_within(dir: &Path, args: &[&str], limit: Duration) -> Result<Vec<u8>, GitError> {
    let command = format!("git {}", args.join(" "));
    if !dir.is_absolute() {
        return Err(not_absolute(command, dir));
    }
    tracing::debug!(dir = %dir.display(), %command, "git");
    let mut process = Command::new("git");
    process.arg("-C").arg(dir).args(args);
    // `subprocess::output_within` sets the three streams and drains both pipes as the child
    // writes, so a git command printing a long error cannot fill a pipe and stall forever.
    // It closes stdin too, which `Command::output` already did: git asking a question nobody
    // is there to answer now ends at the bound rather than never.
    let out = subprocess::output_within(process, limit).map_err(|e| {
        if e.kind() == std::io::ErrorKind::TimedOut {
            GitError::TimedOut {
                command: command.clone(),
                dir: dir.display().to_string(),
                limit,
            }
        } else {
            // Everything else is git failing to start at all, which is what it was before.
            GitError::failed(command.clone(), e.to_string())
        }
    })?;
    if !out.status.success() {
        let mut message = String::from_utf8_lossy(&out.stderr).trim().to_string();
        if message.is_empty() {
            message = String::from_utf8_lossy(&out.stdout).trim().to_string();
        }
        return Err(GitError::Failed { command, message });
    }
    Ok(out.stdout)
}

pub fn is_repo(dir: &Path) -> bool {
    run(dir, &["rev-parse", "--is-inside-work-tree"])
        .map(|s| s == "true")
        .unwrap_or(false)
}

/// The short name `origin/HEAD` points at, falling back to `main` when it is not set
/// (V1's `defaultBaseBranch`). A directory that is not a repository at all answers `main`
/// too, so callers that need to tell the two apart ask `is_repo` first.
pub fn default_branch(root: &Path) -> String {
    match run(
        root,
        &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"],
    ) {
        Ok(reference) => {
            let short = reference
                .strip_prefix("origin/")
                .unwrap_or(&reference)
                .trim()
                .to_string();
            if short.is_empty() {
                "main".to_string()
            } else {
                short
            }
        }
        Err(_) => "main".to_string(),
    }
}

/// Where a carried over slot's worktree is, under the current directory name.
pub fn slot_path(root: &Path, slot: u32) -> PathBuf {
    root.join(WORKTREE_DIR).join(format!("workspace-{slot}"))
}

/// The slot numbers whose directories exist under either worktree directory, sorted. This
/// is V1's `lowestFreeWorkspaceSlot` inverted: the model holds the records, and this tells
/// it what is already on disk (Task 16 adopts them). A worktree directory that is not there
/// is no slots; one that is there and cannot be read is an error, so a slot that is there is
/// never reported missing.
pub fn existing_slots(root: &Path) -> Result<Vec<u32>, GitError> {
    if !root.is_absolute() {
        return Err(not_absolute(
            format!("read {}", root.join(WORKTREE_DIR).display()),
            root,
        ));
    }
    let mut slots = Vec::new();
    for dir in [WORKTREE_DIR, LEGACY_WORKTREE_DIR] {
        let dir = root.join(dir);
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                return Err(GitError::failed(
                    format!("read {}", dir.display()),
                    e.to_string(),
                ))
            }
        };
        for entry in entries.flatten() {
            if !entry.path().is_dir() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some(n) = name
                .strip_prefix("workspace-")
                .and_then(|s| s.parse::<u32>().ok())
            {
                if n >= 1 && !slots.contains(&n) {
                    slots.push(n);
                }
            }
        }
    }
    slots.sort_unstable();
    Ok(slots)
}

/// The branch checked out at `path`. A detached HEAD reads as `HEAD`, which is git's way of
/// saying there is no branch; a repository before its first commit is an error, not `HEAD`.
pub fn branch_of(path: &Path) -> Result<String, GitError> {
    run(path, &["rev-parse", "--abbrev-ref", "HEAD"])
}

/// The worktrees of the repository at `root`, its own checkout first, as
/// `git worktree list --porcelain` gives them (decision 0077).
pub fn worktree_list(root: &Path) -> Result<Vec<domux_core::worktree::Worktree>, GitError> {
    let text = run(root, &["worktree", "list", "--porcelain"])?;
    Ok(domux_core::worktree::parse_list(&text))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::finishes_within;
    use std::time::Instant;

    /// A repository where `git <name>` sleeps. An alias rather than a hanging remote: git
    /// itself is the process that takes the time, with no network and no remote helper in the
    /// way, so a test here cannot pass or fail for a reason other than the bound.
    fn repo_where_git_sleeps(name: &str, seconds: u32) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().to_path_buf();
        run(&repo, &["init", "-q"]).unwrap();
        run(
            &repo,
            &[
                "config",
                &format!("alias.{name}"),
                &format!("!sleep {seconds}"),
            ],
        )
        .unwrap();
        (dir, repo)
    }

    /// The bound, and the whole point of this change: a git command that will not finish ends
    /// at the limit with a reason, rather than parking its blocking task for the life of the
    /// server.
    ///
    /// Bounded from the outside as well. The failure this guards against is a hang, and a
    /// test binary cannot report "this did not finish": without `finishes_within` a lost bound
    /// would stall the whole suite silently instead of failing here.
    ///
    /// This is the first of the two links that carry "a timed-out git command releases its
    /// slot claim". It gives the first: a timeout is an `Err` of the same type every other git
    /// failure is. The second is
    /// `workspace_create::a_create_that_failed_gives_its_slot_number_back`, which drives a real
    /// `workspace.create` whose `git fetch` fails all the way through `start_job`, `run_job`,
    /// `create_workspace` and `job_finished`, and shows the number comes back. Nothing between
    /// the two reads the variant: `create_workspace` takes `e.to_string()` from any `Err`, so
    /// the two links compose with no logic in between. Exercising it end to end would mean a
    /// test that waits out `TIME_LIMIT`, which is five minutes.
    #[test]
    fn a_git_command_that_does_not_finish_is_stopped_at_the_limit() {
        let (_dir, repo) = repo_where_git_sleeps("wait", 30);
        let where_it_ran = repo.clone();
        let started = Instant::now();
        let err = finishes_within(
            Duration::from_secs(20),
            "a git command that never answers",
            move || run_within(&where_it_ran, &["wait"], Duration::from_millis(300)).unwrap_err(),
        );
        let GitError::TimedOut {
            command,
            dir,
            limit,
        } = &err
        else {
            panic!("a command that ran out of time is not a plain failure: {err}");
        };
        assert_eq!(command, "git wait", "the command reaches the reader");
        assert_eq!(dir, &repo.display().to_string(), "and so does where it ran");
        assert_eq!(limit, &Duration::from_millis(300));
        // The reader is told what to do, not what happened inside domux.
        let text = err.to_string();
        assert!(
            text.contains("run it in") && text.contains("waiting for"),
            "the message says what to do about it: {text}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "the limit is what ended it, not the command: {:?}",
            started.elapsed()
        );
    }

    /// The bound classifies on the io error's kind, not on "something went wrong". A command
    /// that answers inside the limit is untouched, and one that fails for its own reason is
    /// still a plain failure carrying git's words: without this, a mutant that reported every
    /// git failure as a timeout would tell the author to go and run a command that had already
    /// told them what was wrong.
    #[test]
    fn a_git_command_that_answers_inside_the_bound_is_not_touched_by_it() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().to_path_buf();
        let ample = Duration::from_secs(30);
        run_within(&repo, &["init", "-q"], ample).unwrap();
        assert_eq!(
            run_within(&repo, &["rev-parse", "--is-inside-work-tree"], ample).unwrap(),
            "true"
        );
        let err = run_within(&repo, &["rev-parse", "--verify", "no-such-ref"], ample).unwrap_err();
        assert!(
            matches!(err, GitError::Failed { .. }),
            "a refusal is not a timeout: {err}"
        );
        assert!(
            err.to_string()
                .starts_with("git rev-parse --verify no-such-ref failed: "),
            "{err}"
        );
    }

    /// A path is the directory's own bytes. Read as text, a name that is not UTF-8 names a
    /// directory that is not there; read as a path, it is the directory, a space at the end of
    /// its name included.
    #[test]
    fn a_path_git_prints_is_read_byte_for_byte() {
        use std::os::unix::ffi::OsStringExt;
        let tmp = tempfile::tempdir().unwrap();
        for name in [b"caf\xe9".to_vec(), b"ends in a space ".to_vec()] {
            let repo = tmp.path().join(std::ffi::OsString::from_vec(name));
            // A file system that refuses a name that is not UTF-8, as APFS does, has no such
            // directory to read.
            if std::fs::create_dir(&repo).is_err() {
                continue;
            }
            run(&repo, &["init", "-q"]).unwrap();
            assert_eq!(
                run_for_path(&repo, &["rev-parse", "--show-toplevel"]).unwrap(),
                repo.canonicalize().unwrap()
            );
        }
    }

    /// A git that could not be started at all is a plain failure carrying the reason, never a
    /// timeout. The two arrive by the same door: `output_within` answers both with an
    /// `io::Error`, and only its kind tells them apart.
    ///
    /// Telling the author that git "did not finish, run it yourself" when the truth is that
    /// git is not installed, or is not on the path, sends them to watch a command that will
    /// never start. A mutation sweep found this: with the classification always true, every
    /// test in the workspace still passed, because nothing here had ever failed to start one.
    ///
    /// An argument past `ARG_MAX` rather than a git that is missing. It reaches the same
    /// branch, deterministically, in a test that can run beside every other one: making git
    /// missing means editing `PATH`, which is one setting shared by every test in the binary.
    #[test]
    fn a_git_that_could_not_be_started_is_a_plain_failure_and_never_a_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().to_path_buf();
        // kern.argmax is 1MB on this machine and 2MB on Linux; 4MB is past both.
        let too_long = "x".repeat(4 * 1024 * 1024);
        let err =
            run_within(&repo, &["rev-parse", &too_long], Duration::from_millis(300)).unwrap_err();
        // Nothing prints `err` here: its `command` holds the 4MB argument.
        assert!(
            matches!(err, GitError::Failed { .. }),
            "a git that never started is not a git that ran out of time"
        );
        let GitError::Failed { message, .. } = &err else {
            unreachable!()
        };
        assert!(
            message.to_lowercase().contains("argument list too long"),
            "the reason reaches the reader: {message}"
        );
    }

    /// `run` gives a git command the whole of `TIME_LIMIT`, so a command that takes seconds
    /// is not cut off.
    ///
    /// The mutant this catches lives in `run`, which is why the test goes through `run`.
    /// Asserting something about `TIME_LIMIT` alone leaves `run` free to pass any other
    /// number, and `run` is the only caller there is, so an assertion about the constant on
    /// its own says nothing about what git actually gets.
    ///
    /// Two seconds because that is enough to catch a bound of one and cheap enough to run
    /// every time. The band between two seconds and `TIME_LIMIT` is not covered by either
    /// test and cannot be without a test that waits: nothing distinguishes 300 seconds from
    /// 3,000 except sitting through the difference. That half is argued where `TIME_LIMIT`
    /// is declared.
    #[test]
    fn run_gives_a_git_command_the_whole_time_limit() {
        let (_dir, repo) = repo_where_git_sleeps("slow", 2);
        let started = Instant::now();
        run(&repo, &["slow"]).expect("two seconds is nothing against the bound run gives");
        assert!(
            started.elapsed() >= Duration::from_secs(2),
            "the command really did take that long, so the bound really did allow it: {:?}",
            started.elapsed()
        );
    }
}
