//! Worktrees for delegated children: a checkout of its own starting at the
//! parent's commit, so parallel writers do not share files or the index.

use std::{
    ffi::OsStr,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
};

use anyhow::{Context, bail};

use super::runner::{
    GIT_MUTATION_DEADLINE, ensure_success, git_output_with_deadline, git_stdout_cancellable,
};

/// A worktree made for one delegated child.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DelegateWorktree {
    /// The repository the worktree belongs to.
    pub(crate) root: String,
    /// The checkout directory.
    pub(crate) path: String,
    /// The branch the child works on.
    pub(crate) branch: String,
}

/// Makes a worktree for `task_id` at `cwd`'s repository HEAD, under the
/// host's state directory.
pub(crate) fn create_delegate_worktree(
    cwd: &str,
    task_id: &str,
) -> anyhow::Result<DelegateWorktree> {
    let directory = crate::paths::state_dir().join("worktrees");
    create_delegate_worktree_in(cwd, task_id, &directory)
}

fn create_delegate_worktree_in(
    cwd: &str,
    task_id: &str,
    directory: &Path,
) -> anyhow::Result<DelegateWorktree> {
    if cwd.is_empty() {
        bail!("the parent chat has no folder");
    }
    let root = git_stdout_cancellable(
        cwd,
        &[OsStr::new("rev-parse"), OsStr::new("--show-toplevel")],
        None,
    )
    .context("the parent folder is not a Git repository")?;
    let root = String::from_utf8_lossy(&root)
        .trim_end_matches(['\n', '\r'])
        .to_owned();
    if root.is_empty() {
        bail!("the parent folder is not a Git repository");
    }
    git_stdout_cancellable(
        &root,
        &[
            OsStr::new("rev-parse"),
            OsStr::new("--verify"),
            OsStr::new("HEAD^{commit}"),
        ],
        None,
    )
    .context("the repository has no commit to start a worktree from")?;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(directory)
        .context("create the worktree directory")?;
    let path: PathBuf = directory.join(task_id);
    if path.exists() {
        bail!("the worktree already exists");
    }
    let branch = format!("muxflow/delegate/{task_id}");
    let path_text = path.to_string_lossy().into_owned();
    let output = git_output_with_deadline(
        &root,
        &[
            OsStr::new("worktree"),
            OsStr::new("add"),
            OsStr::new("-b"),
            OsStr::new(&branch),
            OsStr::new(&path_text),
            OsStr::new("HEAD"),
        ],
        None,
        None,
        GIT_MUTATION_DEADLINE,
    )?;
    ensure_success(&output, "Git worktree add")?;
    Ok(DelegateWorktree {
        root,
        path: path_text,
        branch,
    })
}

/// Removes a worktree and its branch, after a failed start.
pub(crate) fn remove_delegate_worktree(worktree: &DelegateWorktree) -> anyhow::Result<()> {
    let output = git_output_with_deadline(
        &worktree.root,
        &[
            OsStr::new("worktree"),
            OsStr::new("remove"),
            OsStr::new("--force"),
            OsStr::new(&worktree.path),
        ],
        None,
        None,
        GIT_MUTATION_DEADLINE,
    )?;
    let _ = ensure_success(&output, "Git worktree remove");
    let output = git_output_with_deadline(
        &worktree.root,
        &[
            OsStr::new("branch"),
            OsStr::new("-D"),
            OsStr::new(&worktree.branch),
        ],
        None,
        None,
        GIT_MUTATION_DEADLINE,
    )?;
    let _ = ensure_success(&output, "Git branch delete");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(repo: &Path, args: &[&str]) {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(repo)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn creates_a_worktree_at_head_and_removes_it() {
        let directory = tempfile::tempdir().unwrap();
        let repo = directory.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        git(&repo, &["config", "user.email", "test@example.com"]);
        git(&repo, &["config", "user.name", "Test"]);
        std::fs::write(repo.join("a.txt"), "one\n").unwrap();
        git(&repo, &["add", "a.txt"]);
        git(&repo, &["commit", "-q", "-m", "one"]);

        let worktrees = directory.path().join("worktrees");
        let made =
            create_delegate_worktree_in(repo.to_str().unwrap(), "task-1", &worktrees).unwrap();
        assert_eq!(made.root, repo.to_string_lossy());
        assert_eq!(made.branch, "muxflow/delegate/task-1");
        assert!(Path::new(&made.path).join("a.txt").is_file());
        assert_eq!(
            std::fs::read_to_string(Path::new(&made.path).join("a.txt")).unwrap(),
            "one\n"
        );

        remove_delegate_worktree(&made).unwrap();
        assert!(!Path::new(&made.path).exists());
    }
}
