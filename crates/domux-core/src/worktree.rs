//! The worktrees of a project as git lists them, and which one a path is in (decision 0077).
//!
//! Pure: the server runs `git worktree list` off the core task and hands the answer here, so
//! the rule that decides which worktree a workspace takes on has no IO and a unit test.

use std::path::{Path, PathBuf};

/// One worktree from `git worktree list --porcelain`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Worktree {
    pub path: PathBuf,
    /// The branch it has checked out, without `refs/heads/`. `None` when it is detached.
    pub branch: Option<String>,
}

impl Worktree {
    /// The name a workspace takes from it: the branch, or the folder's name when it is
    /// detached.
    pub fn name(&self) -> String {
        match &self.branch {
            Some(branch) => branch.clone(),
            None => self
                .path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| self.path.display().to_string()),
        }
    }
}

/// Why a path names no worktree a workspace can take on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotAWorktree {
    /// The path is in the project's own checkout, which is `main`'s.
    MainCheckout,
    /// The path is in no worktree of the project.
    Outside,
}

/// The worktree of the project that holds `path`, as `git worktree list` gave them: the
/// project's own checkout first, then the rest. The deepest one wins, because Claude Code makes
/// its worktrees under `.claude/worktrees/`, inside the checkout.
///
/// Both sides are compared as they are given, so the caller makes them canonical first.
pub fn containing<'a>(
    worktrees: &'a [Worktree],
    path: &Path,
) -> Result<&'a Worktree, NotAWorktree> {
    let (index, found) = worktrees
        .iter()
        .enumerate()
        .filter(|(_, w)| path.starts_with(&w.path))
        .max_by_key(|(_, w)| w.path.components().count())
        .ok_or(NotAWorktree::Outside)?;
    match index {
        0 => Err(NotAWorktree::MainCheckout),
        _ => Ok(found),
    }
}

/// Reads `git worktree list --porcelain`: a block per worktree, each opening with
/// `worktree <path>` and naming `branch refs/heads/<name>` or `detached`. A bare
/// repository's block is left out, since nothing works in it.
pub fn parse_list(porcelain: &str) -> Vec<Worktree> {
    let mut out = Vec::new();
    for block in porcelain.split("\n\n") {
        let mut path = None;
        let mut branch = None;
        let mut bare = false;
        for line in block.lines() {
            if let Some(p) = line.strip_prefix("worktree ") {
                path = Some(PathBuf::from(p));
            } else if let Some(b) = line.strip_prefix("branch ") {
                branch = Some(b.strip_prefix("refs/heads/").unwrap_or(b).to_string());
            } else if line == "bare" {
                bare = true;
            }
        }
        if let (Some(path), false) = (path, bare) {
            out.push(Worktree { path, branch });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(path: &str, branch: Option<&str>) -> Worktree {
        Worktree {
            path: PathBuf::from(path),
            branch: branch.map(str::to_string),
        }
    }

    fn list() -> Vec<Worktree> {
        vec![
            tree("/repo/app", Some("main")),
            tree("/repo/app/.claude/worktrees/auth", Some("feat/auth")),
            tree("/tmp/design", None),
        ]
    }

    #[test]
    fn containing_answers_the_worktree_a_path_is_in_and_the_deepest_one_wins() {
        let list = list();
        assert_eq!(
            containing(&list, Path::new("/repo/app/.claude/worktrees/auth/src")),
            Ok(&list[1])
        );
        assert_eq!(containing(&list, Path::new("/tmp/design")), Ok(&list[2]));
    }

    #[test]
    fn containing_refuses_the_projects_own_checkout() {
        assert_eq!(
            containing(&list(), Path::new("/repo/app/src")),
            Err(NotAWorktree::MainCheckout)
        );
        assert_eq!(
            containing(&list(), Path::new("/repo/app")),
            Err(NotAWorktree::MainCheckout)
        );
    }

    #[test]
    fn containing_refuses_a_path_in_no_worktree() {
        assert_eq!(
            containing(&list(), Path::new("/repo/other")),
            Err(NotAWorktree::Outside)
        );
        assert_eq!(
            containing(&list(), Path::new("/repo/application")),
            Err(NotAWorktree::Outside),
            "a path that only starts with the same letters is not inside"
        );
    }

    #[test]
    fn name_is_the_branch_or_the_folder_when_detached() {
        assert_eq!(list()[1].name(), "feat/auth");
        assert_eq!(list()[2].name(), "design");
    }

    #[test]
    fn parse_list_reads_branches_and_detached_worktrees_and_skips_a_bare_one() {
        let text = "worktree /repo/app\nHEAD 1111\nbranch refs/heads/main\n\n\
                    worktree /repo/app/.claude/worktrees/auth\nHEAD 2222\nbranch refs/heads/feat/auth\n\n\
                    worktree /tmp/design\nHEAD 3333\ndetached\n\n\
                    worktree /srv/bare.git\nbare\n";
        assert_eq!(
            parse_list(text),
            vec![
                tree("/repo/app", Some("main")),
                tree("/repo/app/.claude/worktrees/auth", Some("feat/auth")),
                tree("/tmp/design", None),
            ]
        );
    }
}
