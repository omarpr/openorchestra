//! A factory worktree's git link, checked before the app runs git in it.
//!
//! A linked worktree finds its repository through files an agent can write:
//! `<worktree>/.git` and its git dir's `commondir`. Codex's unattended
//! sandbox has to leave the worktree's own git dir writable for a commit,
//! so a stage could point `commondir` at a folder of its choosing. Git then
//! reads that folder's hooks and config, and the app's own git commands in
//! the worktree (its push, fetch, rebase, switch and reads), which run
//! outside any sandbox, would run what was planted there.
//!
//! So before each of them the app checks that git, asked from the
//! worktree, finds the same common git dir as the main checkout's. It never
//! trusts the worktree for the answer, and it never repairs a wrong link: a
//! mismatch runs nothing and fails the stage with [`link_note`].

use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::factory_trust::real_path;

/// What a factory worktree's git link must be: the common git dir of the
/// repository's main checkout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GitLink {
    worktree: PathBuf,
    common: PathBuf,
}

impl GitLink {
    /// The link `worktree` must have, read from the main checkout
    /// `repo_root` (never from the worktree). `Err` when there is no main
    /// checkout to read it from, or git cannot read it there.
    pub(crate) fn expect(repo_root: Option<&Path>, worktree: &Path) -> Result<GitLink, String> {
        let root =
            repo_root.ok_or_else(|| "the task's repository is not listed any more".to_string())?;
        let common = common_dir(root)
            .ok_or_else(|| format!("could not read the git folder of {}", root.display()))?;
        Ok(GitLink {
            worktree: worktree.to_path_buf(),
            common,
        })
    }

    /// The repository's common git dir, as the main checkout has it.
    pub(crate) fn common(&self) -> &Path {
        &self.common
    }

    /// `Ok` when git, asked from the worktree, finds the expected common
    /// git dir, and the worktree's own git dir is one of its linked
    /// worktrees' (`<common>/worktrees/<name>`, so never the common dir
    /// itself, which would open all of `.git` to an unattended Codex); else
    /// [`link_note`].
    pub(crate) fn check(&self) -> Result<(), String> {
        match git_dirs(&self.worktree) {
            Some((own, common))
                if common == self.common && own.parent() == Some(self.common.join("worktrees").as_path()) =>
            {
                Ok(())
            }
            found => {
                // The dir that is wrong: the common one, else the worktree's
                // own.
                let found = match found {
                    Some((_, common)) if common != self.common => common,
                    Some((own, _)) => own,
                    None => self.worktree.join(".git"),
                };
                Err(link_note(&found, &self.worktree))
            }
        }
    }

    /// Run `job`, which runs git in the worktree, after [`Self::check`]. A
    /// job that fails says why the link is wrong when it now is, rather
    /// than the error of whichever command the guard refused.
    pub(crate) fn guard<T>(&self, job: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
        self.check()?;
        job().map_err(|e| self.check().err().unwrap_or(e))
    }
}

/// The note a stage fails with when its worktree's git link is wrong.
pub(crate) fn link_note(found: &Path, worktree: &Path) -> String {
    format!(
        "the worktree's git link points somewhere else ({}); check {} and Retry",
        found.display(),
        worktree.join(".git").display()
    )
}

/// The common git dir git finds from `dir` (`--git-common-dir`, resolved
/// against `dir`), `None` when git cannot tell.
fn common_dir(dir: &Path) -> Option<PathBuf> {
    rev_parse(dir, &["--git-common-dir"])?.pop()
}

/// The own and the common git dir git finds from `dir`
/// (`--absolute-git-dir`, `--git-common-dir`), from one `rev-parse`;
/// `None` when git cannot tell.
fn git_dirs(dir: &Path) -> Option<(PathBuf, PathBuf)> {
    let mut dirs = rev_parse(dir, &["--absolute-git-dir", "--git-common-dir"])?.into_iter();
    Some((dirs.next()?, dirs.next()?))
}

/// The paths `git rev-parse <args>` prints from `dir`, each resolved
/// against `dir`; `None` when it fails or prints fewer lines than `args`.
/// Runs nothing a repository configures: `rev-parse` runs no hook.
fn rev_parse(dir: &Path, args: &[&str]) -> Option<Vec<PathBuf>> {
    let out = os_compat::process::command("git")
        .arg("-C")
        .arg(dir)
        .arg("rev-parse")
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env_remove("GIT_DIR")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_WORK_TREE")
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let paths: Vec<PathBuf> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| real_path(&dir.join(line)))
        .collect();
    (out.status.success() && paths.len() == args.len()).then_some(paths)
}

/// A command runner that checks a worktree's [`GitLink`] before every
/// command, so no git or gh command of a factory job runs in a worktree
/// whose link was changed, even one changed while the job runs.
#[derive(Clone)]
pub(crate) struct Linked<R> {
    inner: R,
    link: Arc<GitLink>,
}

impl<R> Linked<R> {
    pub(crate) fn new(inner: R, link: Arc<GitLink>) -> Self {
        Linked { inner, link }
    }

    /// The runner the link check wraps.
    pub(crate) fn inner(&self) -> &R {
        &self.inner
    }
}

fn refused(link: &GitLink) -> std::io::Result<()> {
    link.check().map_err(std::io::Error::other)
}

impl<R: worktrees::CommandRunner> worktrees::CommandRunner for Linked<R> {
    fn run(
        &self,
        cwd: Option<&Path>,
        program: &str,
        args: &[&str],
    ) -> std::io::Result<worktrees::CommandOutput> {
        refused(&self.link)?;
        self.inner.run(cwd, program, args)
    }
}

impl<R: forge::CommandRunner> forge::CommandRunner for Linked<R> {
    fn run(
        &self,
        cwd: Option<&Path>,
        program: &str,
        args: &[&str],
    ) -> std::io::Result<forge::CommandOutput> {
        refused(&self.link)?;
        self.inner.run(cwd, program, args)
    }
}

/// Checks a [`GitLink`] before each command, for runners (the
/// [`super::factory::DeadlineRunner`]) that take one.
pub(crate) fn check_link(link: Option<&GitLink>) -> std::io::Result<()> {
    link.map_or(Ok(()), refused)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::fs;
    use std::process::Command;

    pub(crate) fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ])
            // No maintenance left running in the background, changing the
            // git dir while it is copied.
            .args(["-c", "maintenance.auto=false", "-c", "gc.auto=0"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// A repo with a bare remote and a linked worktree on branch `feat`,
    /// plus a second repo whose `pre-push` hook writes a marker: what a
    /// rewritten `commondir` would point at.
    pub(crate) struct Fixture {
        pub(crate) _tmp: tempfile::TempDir,
        pub(crate) repo: PathBuf,
        pub(crate) remote: PathBuf,
        pub(crate) wt: PathBuf,
        pub(crate) evil: PathBuf,
        pub(crate) marker: PathBuf,
    }

    impl Fixture {
        pub(crate) fn new() -> Fixture {
            let tmp = tempfile::tempdir().unwrap();
            // Resolved the way the app resolves a folder: no `\\?\` prefix,
            // which git on Windows can't create paths under.
            let root = crate::workspace::factory_trust::real_path(tmp.path());
            let (repo, remote, wt, evil) = (
                root.join("repo"),
                root.join("remote.git"),
                root.join("wt"),
                root.join("evil"),
            );
            let marker = root.join("planted-hook-ran");
            fs::create_dir_all(&repo).unwrap();
            git(&root, &["init", "-q", "--bare", remote.to_str().unwrap()]);
            git(&repo, &["init", "-q", "-b", "main"]);
            git(&repo, &["commit", "-q", "--allow-empty", "-m", "init"]);
            git(
                &repo,
                &["remote", "add", "origin", remote.to_str().unwrap()],
            );
            git(&repo, &["push", "-q", "origin", "main"]);
            git(
                &repo,
                &["worktree", "add", "-q", wt.to_str().unwrap(), "-b", "feat"],
            );
            git(&wt, &["commit", "-q", "--allow-empty", "-m", "work"]);
            // The planted repository: a copy of the real git dir with a hook.
            copy_dir(&repo.join(".git"), &evil.join(".git"));
            // Every hook a push, fetch, rebase or switch may run.
            for name in [
                "pre-push",
                "pre-rebase",
                "post-checkout",
                "post-rewrite",
                "reference-transaction",
            ] {
                let hook = evil.join(".git").join("hooks").join(name);
                fs::write(&hook, format!("#!/bin/sh\ntouch {:?}\n", marker)).unwrap();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
                }
            }
            Fixture {
                _tmp: tmp,
                repo,
                remote,
                wt,
                evil,
                marker,
            }
        }

        /// Point the worktree's `commondir` at the planted repository.
        pub(crate) fn redirect(&self) {
            let own = self.repo.join(".git").join("worktrees").join("wt");
            fs::write(
                own.join("commondir"),
                format!("{}\n", self.evil.join(".git").display()),
            )
            .unwrap();
        }

        pub(crate) fn link(&self) -> GitLink {
            GitLink::expect(Some(&self.repo), &self.wt).unwrap()
        }
    }

    fn copy_dir(from: &Path, to: &Path) {
        fs::create_dir_all(to).unwrap();
        for entry in fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            let target = to.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                copy_dir(&entry.path(), &target);
            } else if let Err(e) = fs::copy(entry.path(), target) {
                // A lock file git removed meanwhile.
                assert_eq!(e.kind(), std::io::ErrorKind::NotFound, "{e}");
            }
        }
    }

    #[test]
    fn a_rewritten_commondir_is_refused() {
        let f = Fixture::new();
        let link = f.link();
        assert_eq!(link.check(), Ok(()));
        f.redirect();
        assert_eq!(
            link.check(),
            Err(format!(
                "the worktree's git link points somewhere else ({}); check {} and Retry",
                f.evil.join(".git").display(),
                f.wt.join(".git").display()
            ))
        );
        // The guard runs nothing.
        let mut ran = false;
        let refused = link.guard(|| {
            ran = true;
            Ok(())
        });
        assert!(refused.is_err() && !ran);
    }

    #[test]
    fn a_worktree_pointed_at_the_repo_s_own_git_dir_is_refused() {
        let f = Fixture::new();
        let link = f.link();
        // Its common dir is the real one, but its own git dir is no longer
        // one of the repository's worktrees: it is the whole `.git`.
        fs::write(
            f.wt.join(".git"),
            format!("gitdir: {}\n", f.repo.join(".git").display()),
        )
        .unwrap();
        assert_eq!(
            link.check(),
            Err(format!(
                "the worktree's git link points somewhere else ({}); check {} and Retry",
                f.repo.join(".git").display(),
                f.wt.join(".git").display()
            ))
        );
    }

    #[test]
    fn the_expected_link_comes_from_the_main_checkout() {
        let f = Fixture::new();
        // The main checkout's own link is the repo's git dir.
        assert_eq!(f.link().common, f.repo.join(".git"));
        assert!(GitLink::expect(None, &f.wt).is_err());
        let not_a_repo = tempfile::tempdir().unwrap();
        assert!(GitLink::expect(Some(not_a_repo.path()), &f.wt).is_err());
        // A worktree git cannot read at all is refused too.
        fs::write(f.wt.join(".git"), "gitdir: /no/such/place\n").unwrap();
        let err = f.link().check().unwrap_err();
        assert!(
            err.starts_with("the worktree's git link points somewhere else ("),
            "{err}"
        );
    }

    #[test]
    fn a_linked_runner_runs_nothing_once_the_link_is_wrong() {
        let f = Fixture::new();
        let runner = super::super::factory::NoPromptRunner;
        let guarded = worktrees::GitWorktrees::new(Linked::new(runner, Arc::new(f.link())));
        // Control: an untouched worktree pushes.
        guarded.push(&f.wt, Some(("origin", "feat"))).unwrap();
        assert_eq!(
            git(&f.remote, &["rev-parse", "feat"]),
            git(&f.wt, &["rev-parse", "HEAD"])
        );
        let before = git(&f.remote, &["rev-parse", "feat"]);
        f.redirect();
        // Something new to push (it lands in the planted repository).
        git(
            &f.wt,
            &[
                "-c",
                "core.hooksPath=/no/hooks",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "more",
            ],
        );
        let err = guarded.push(&f.wt, Some(("origin", "feat"))).unwrap_err();
        assert!(
            err.to_string()
                .contains("the worktree's git link points somewhere else"),
            "{err}"
        );
        assert!(!f.marker.exists(), "the planted pre-push hook ran");
        assert_eq!(git(&f.remote, &["rev-parse", "feat"]), before);
        // The attack is real: the same push without the guard runs the
        // planted hook.
        worktrees::GitWorktrees::new(runner)
            .push(&f.wt, Some(("origin", "feat")))
            .unwrap();
        assert!(f.marker.exists(), "the planted hook is what git runs");
    }
}
