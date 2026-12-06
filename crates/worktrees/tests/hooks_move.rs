//! Moving a project's setup/teardown scripts out of its folder, against
//! **real git** in temp repos: which copies are tracked decides what stays.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use worktrees::{
    committed_hooks_path, legacy_repo_hooks, local_hooks_base, local_hooks_path,
    move_repo_hooks_home, repo_hooks_need_move, scan_repo_hooks, CommandOutput, CommandRunner,
    HooksConfig, MoveOutcome, RepoHookFile, SystemRunner,
};

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@e")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@e")
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A repo with a committed README, and `(data dir, repo root)` beside it.
fn setup() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("proj");
    let data = tmp.path().join("data");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-b", "main"]);
    fs::write(repo.join("README.md"), "base\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "base"]);
    (tmp, repo, data)
}

fn write(path: &Path, body: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
}

#[cfg(unix)]
fn make_executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(not(unix))]
fn make_executable(_: &Path) {}

/// The usual layout an older version wrote: hooks.toml + scripts/setup.sh
/// (committed) + scripts/teardown.sh (never committed).
fn legacy_layout(repo: &Path) {
    write(
        &committed_hooks_path(repo),
        "[setup]\nscripts = [\"scripts/setup.sh\"]\n\n[teardown]\nscripts = [\"scripts/teardown.sh\"]\n",
    );
    let oo = repo.join(".openorchestra/scripts");
    write(&oo.join("setup.sh"), "#!/bin/sh\necho up\n");
    write(&oo.join("teardown.sh"), "#!/bin/sh\necho down\n");
    make_executable(&oo.join("setup.sh"));
    make_executable(&oo.join("teardown.sh"));
    git(repo, &["add", ".openorchestra/hooks.toml", ".openorchestra/scripts/setup.sh"]);
    git(repo, &["commit", "-m", "hooks"]);
}

#[test]
fn moving_copies_home_removes_untracked_and_leaves_tracked() {
    let (_tmp, repo, data) = setup();
    legacy_layout(&repo);
    assert!(legacy_repo_hooks(&repo, &data, "proj"));
    let files = scan_repo_hooks(&repo, &SystemRunner).unwrap();
    assert_eq!(
        files,
        vec![
            RepoHookFile { path: ".openorchestra/hooks.toml".into(), tracked: true },
            RepoHookFile { path: ".openorchestra/scripts/setup.sh".into(), tracked: true },
            RepoHookFile { path: ".openorchestra/scripts/teardown.sh".into(), tracked: false },
        ]
    );

    let report = move_repo_hooks_home(&repo, &data, "proj", &SystemRunner);
    assert_eq!(report.outcome, MoveOutcome::Moved);
    assert_eq!(
        report.left_in_repo,
        vec![
            PathBuf::from(".openorchestra/hooks.toml"),
            PathBuf::from(".openorchestra/scripts/setup.sh"),
        ]
    );
    assert_eq!(report.removed, vec![PathBuf::from(".openorchestra/scripts/teardown.sh")]);

    let home = local_hooks_base(&data, "proj");
    assert_eq!(fs::read_to_string(home.join("scripts/setup.sh")).unwrap(), "#!/bin/sh\necho up\n");
    assert_eq!(fs::read_to_string(home.join("scripts/teardown.sh")).unwrap(), "#!/bin/sh\necho down\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&home.join("scripts/teardown.sh")), 0o700, "executable for the owner only");
        assert_eq!(mode(&home.join("scripts")), 0o700);
        assert_eq!(mode(&home), 0o700);
    }
    // Tracked copies stay; the untracked one went; the folder stays (it
    // still holds the tracked ones).
    assert!(committed_hooks_path(&repo).is_file());
    assert!(repo.join(".openorchestra/scripts/setup.sh").is_file());
    assert!(!repo.join(".openorchestra/scripts/teardown.sh").exists());

    // The home copy is what runs now.
    assert!(!legacy_repo_hooks(&repo, &data, "proj"));
    let cfg = HooksConfig::load(&repo, &data, "proj").unwrap();
    assert_eq!(cfg.setup, vec![home.join("scripts/setup.sh")]);
    assert_eq!(cfg.teardown, vec![home.join("scripts/teardown.sh")]);
}

#[test]
fn moving_untracked_scripts_empties_the_folder() {
    let (_tmp, repo, data) = setup();
    write(&committed_hooks_path(&repo), "[setup]\nscripts = [\"scripts/setup.sh\"]\n");
    write(&repo.join(".openorchestra/scripts/setup.sh"), "echo up\n");
    write(&repo.join(".openorchestra/scripts/lib/common.sh"), "x=1\n");

    let report = move_repo_hooks_home(&repo, &data, "proj", &SystemRunner);
    assert_eq!(report.outcome, MoveOutcome::Moved);
    assert!(report.left_in_repo.is_empty());
    assert_eq!(report.removed.len(), 3);
    assert!(!repo.join(".openorchestra").exists(), "emptied folders go");
    // A helper the script sources moves with it.
    let home = local_hooks_base(&data, "proj");
    assert!(home.join("scripts/lib/common.sh").is_file());
}

/// Something else of the user's in `.openorchestra/` is never touched.
#[test]
fn other_files_in_the_folder_are_left_alone() {
    let (_tmp, repo, data) = setup();
    write(&committed_hooks_path(&repo), "[setup]\nscripts = [\"scripts/setup.sh\"]\n");
    write(&repo.join(".openorchestra/scripts/setup.sh"), "echo up\n");
    write(&repo.join(".openorchestra/notes.md"), "mine\n");

    move_repo_hooks_home(&repo, &data, "proj", &SystemRunner);
    assert_eq!(fs::read_to_string(repo.join(".openorchestra/notes.md")).unwrap(), "mine\n");
    assert!(!repo.join(".openorchestra/scripts").exists());
    assert!(!committed_hooks_path(&repo).exists());
}

#[test]
fn a_second_move_changes_nothing() {
    let (_tmp, repo, data) = setup();
    legacy_layout(&repo);
    assert_eq!(move_repo_hooks_home(&repo, &data, "proj", &SystemRunner).outcome, MoveOutcome::Moved);
    let toml = fs::read_to_string(local_hooks_path(&data, "proj")).unwrap();

    let again = move_repo_hooks_home(&repo, &data, "proj", &SystemRunner);
    assert_eq!(again.outcome, MoveOutcome::NothingToMove);
    assert!(again.left_in_repo.is_empty() && again.removed.is_empty());
    assert!(!local_hooks_base(&data, "proj").join("from-repo").exists());
    assert_eq!(fs::read_to_string(local_hooks_path(&data, "proj")).unwrap(), toml);

    // All untracked: nothing is left to move at all.
    let (_tmp2, repo2, data2) = setup();
    write(&committed_hooks_path(&repo2), "[setup]\nscripts = []\n");
    move_repo_hooks_home(&repo2, &data2, "proj", &SystemRunner);
    assert_eq!(
        move_repo_hooks_home(&repo2, &data2, "proj", &SystemRunner).outcome,
        MoveOutcome::NothingToMove
    );
}

/// The project already has scripts of its own: they win, and the repo's go
/// aside for reference.
#[test]
fn an_existing_home_file_wins_and_the_repo_copy_is_kept_for_reference() {
    let (_tmp, repo, data) = setup();
    legacy_layout(&repo);
    let home_toml = local_hooks_path(&data, "proj");
    write(&home_toml, "[setup]\nscripts = [\"mine.sh\"]\n");

    let report = move_repo_hooks_home(&repo, &data, "proj", &SystemRunner);
    let reference = local_hooks_base(&data, "proj").join("from-repo");
    assert_eq!(report.outcome, MoveOutcome::KeptForReference(reference.clone()));
    assert_eq!(fs::read_to_string(&home_toml).unwrap(), "[setup]\nscripts = [\"mine.sh\"]\n");
    // Copied as it was, not rewritten.
    assert_eq!(
        fs::read_to_string(reference.join("hooks.toml")).unwrap(),
        fs::read_to_string(committed_hooks_path(&repo)).unwrap()
    );
    assert!(reference.join("scripts/setup.sh").is_file());
    assert!(reference.join("scripts/teardown.sh").is_file());
    assert!(!repo.join(".openorchestra/scripts/teardown.sh").exists(), "untracked copy removed");
    assert_eq!(
        move_repo_hooks_home(&repo, &data, "proj", &SystemRunner).outcome,
        MoveOutcome::NothingToMove
    );
}

/// Entries the old loader refused (so they never ran) refuse the move:
/// anything but a plain relative path inside `.openorchestra/`.
#[test]
fn entries_that_never_ran_refuse_the_move() {
    for entry in ["../bin/boot.sh", "scripts/../setup.sh", "/etc/x.sh", "../../x.sh"] {
        let (_tmp, repo, data) = setup();
        write(
            &committed_hooks_path(&repo),
            &format!("[setup]\nscripts = [\"scripts/setup.sh\", {entry:?}]\n"),
        );
        write(&repo.join(".openorchestra/scripts/setup.sh"), "echo up\n");
        write(&repo.join("bin/boot.sh"), "echo boot\n");
        let report = move_repo_hooks_home(&repo, &data, "proj", &SystemRunner);
        assert!(
            matches!(report.outcome, MoveOutcome::Refused(ref why) if why.contains("never ran")),
            "{entry}: {report:?}"
        );
        assert!(scan_repo_hooks(&repo, &SystemRunner).is_err(), "{entry}");
        assert!(!local_hooks_path(&data, "proj").exists(), "{entry}");
        assert!(repo.join(".openorchestra/scripts/setup.sh").is_file(), "{entry}");
        assert!(repo.join("bin/boot.sh").is_file(), "{entry}");
    }
    // `./` is still a plain path inside.
    let (_tmp, repo, data) = setup();
    write(&committed_hooks_path(&repo), "[setup]\nscripts = [\"./scripts/setup.sh\"]\n");
    write(&repo.join(".openorchestra/scripts/setup.sh"), "echo up\n");
    assert_eq!(move_repo_hooks_home(&repo, &data, "proj", &SystemRunner).outcome, MoveOutcome::Moved);
    assert_eq!(
        HooksConfig::load(&repo, &data, "proj").unwrap().setup,
        vec![local_hooks_base(&data, "proj").join("./scripts/setup.sh")]
    );
}

/// git that can't run (missing) or can't answer (not a repo): every copy
/// counts as tracked, so nothing is removed from the folder.
#[test]
fn without_a_git_answer_nothing_is_removed() {
    struct NoGit;
    impl CommandRunner for NoGit {
        fn run(&self, _: Option<&Path>, _: &str, _: &[&str]) -> std::io::Result<CommandOutput> {
            Err(std::io::Error::new(std::io::ErrorKind::NotFound, "no git"))
        }
    }
    let tmp = tempfile::tempdir().unwrap();
    let plain = tmp.path().join("plain");
    write(&committed_hooks_path(&plain), "[setup]\nscripts = [\"scripts/setup.sh\"]\n");
    write(&plain.join(".openorchestra/scripts/setup.sh"), "echo up\n");
    let report = move_repo_hooks_home(&plain, &tmp.path().join("d1"), "plain", &SystemRunner);
    assert_eq!(report.outcome, MoveOutcome::Moved);
    assert!(report.removed.is_empty() && report.left_in_repo.len() == 2, "{report:?}");
    assert!(committed_hooks_path(&plain).is_file());

    let (_tmp, repo, data) = setup();
    write(&committed_hooks_path(&repo), "[setup]\nscripts = [\"scripts/setup.sh\"]\n");
    write(&repo.join(".openorchestra/scripts/setup.sh"), "echo up\n");
    let report = move_repo_hooks_home(&repo, &data, "proj", &NoGit);
    assert_eq!(report.outcome, MoveOutcome::Moved);
    assert!(report.removed.is_empty(), "{report:?}");
    assert!(repo.join(".openorchestra/scripts/setup.sh").is_file());
    assert!(scan_repo_hooks(&repo, &NoGit).unwrap().iter().all(|f| f.tracked));
}

/// A later keep-for-reference copy never overwrites an earlier one.
#[test]
fn a_second_reference_copy_goes_to_a_new_folder() {
    let (_tmp, repo, data) = setup();
    write(&local_hooks_path(&data, "proj"), "[setup]\nscripts = []\n");
    write(&committed_hooks_path(&repo), "[setup]\nscripts = [\"scripts/setup.sh\"]\n");
    write(&repo.join(".openorchestra/scripts/setup.sh"), "echo one\n");
    git(&repo, &["add", ".openorchestra/hooks.toml"]);
    git(&repo, &["commit", "-m", "toml"]);
    let base = local_hooks_base(&data, "proj");
    assert_eq!(
        move_repo_hooks_home(&repo, &data, "proj", &SystemRunner).outcome,
        MoveOutcome::KeptForReference(base.join("from-repo"))
    );
    // A new untracked script shows up later.
    write(&repo.join(".openorchestra/scripts/setup.sh"), "echo two\n");
    assert_eq!(
        move_repo_hooks_home(&repo, &data, "proj", &SystemRunner).outcome,
        MoveOutcome::KeptForReference(base.join("from-repo-2"))
    );
    assert_eq!(fs::read_to_string(base.join("from-repo/scripts/setup.sh")).unwrap(), "echo one\n");
    assert_eq!(fs::read_to_string(base.join("from-repo-2/scripts/setup.sh")).unwrap(), "echo two\n");
}

/// A project with scripts of its own is listed only while its folder still
/// holds untracked copies (which a move clears); committed leftovers alone
/// aren't listed.
#[test]
fn a_moved_project_is_listed_only_for_untracked_leftovers() {
    let (_tmp, repo, data) = setup();
    legacy_layout(&repo);
    assert!(repo_hooks_need_move(&repo, &data, "proj", &SystemRunner), "legacy");
    move_repo_hooks_home(&repo, &data, "proj", &SystemRunner);
    assert!(!repo_hooks_need_move(&repo, &data, "proj", &SystemRunner), "tracked leftovers only");

    write(&repo.join(".openorchestra/scripts/new.sh"), "echo new\n");
    assert!(!legacy_repo_hooks(&repo, &data, "proj"));
    assert!(repo_hooks_need_move(&repo, &data, "proj", &SystemRunner), "untracked copy");
    let report = move_repo_hooks_home(&repo, &data, "proj", &SystemRunner);
    assert!(matches!(report.outcome, MoveOutcome::KeptForReference(_)), "{report:?}");
    assert!(!repo.join(".openorchestra/scripts/new.sh").exists());
    assert!(!repo_hooks_need_move(&repo, &data, "proj", &SystemRunner));
}

/// A home hooks file that is a dangling symlink still counts as the
/// project's own: the repo's scripts stay unused, and loading says why.
#[cfg(unix)]
#[test]
fn a_dangling_home_file_still_counts_as_the_projects_own() {
    let (tmp, repo, data) = setup();
    legacy_layout(&repo);
    fs::create_dir_all(data.join("hooks")).unwrap();
    std::os::unix::fs::symlink(tmp.path().join("gone.toml"), local_hooks_path(&data, "proj")).unwrap();
    assert!(!legacy_repo_hooks(&repo, &data, "proj"));
    let err = HooksConfig::load(&repo, &data, "proj").unwrap_err();
    assert!(err.to_string().contains("broken symlink"), "{err}");
    assert!(HooksConfig::load_trusted(&repo, &data, "proj").is_err());
}

#[cfg(unix)]
#[test]
fn a_symlinked_folder_or_script_refuses_the_move() {
    use std::os::unix::fs::symlink;
    // `.openorchestra` itself.
    let (tmp, repo, data) = setup();
    let elsewhere = tmp.path().join("elsewhere");
    write(&elsewhere.join("hooks.toml"), "[setup]\nscripts = [\"scripts/setup.sh\"]\n");
    write(&elsewhere.join("scripts/setup.sh"), "echo up\n");
    symlink(&elsewhere, repo.join(".openorchestra")).unwrap();
    assert!(legacy_repo_hooks(&repo, &data, "proj"));
    let report = move_repo_hooks_home(&repo, &data, "proj", &SystemRunner);
    assert!(matches!(report.outcome, MoveOutcome::Refused(ref why) if why.contains("symlink")), "{report:?}");
    assert!(scan_repo_hooks(&repo, &SystemRunner).is_err());
    assert!(elsewhere.join("scripts/setup.sh").is_file(), "nothing followed or removed");
    assert!(!local_hooks_path(&data, "proj").exists());

    // The scripts folder.
    let (tmp, repo, data) = setup();
    let elsewhere = tmp.path().join("elsewhere");
    write(&elsewhere.join("setup.sh"), "echo up\n");
    write(&committed_hooks_path(&repo), "[setup]\nscripts = [\"scripts/setup.sh\"]\n");
    symlink(&elsewhere, repo.join(".openorchestra/scripts")).unwrap();
    assert!(matches!(
        move_repo_hooks_home(&repo, &data, "proj", &SystemRunner).outcome,
        MoveOutcome::Refused(_)
    ));
    assert!(elsewhere.join("setup.sh").is_file());

    // One script.
    let (tmp, repo, data) = setup();
    let secret = tmp.path().join("secret");
    write(&secret, "key\n");
    write(&committed_hooks_path(&repo), "[setup]\nscripts = [\"scripts/setup.sh\"]\n");
    fs::create_dir_all(repo.join(".openorchestra/scripts")).unwrap();
    symlink(&secret, repo.join(".openorchestra/scripts/setup.sh")).unwrap();
    assert!(matches!(
        move_repo_hooks_home(&repo, &data, "proj", &SystemRunner).outcome,
        MoveOutcome::Refused(_)
    ));
    assert!(!local_hooks_base(&data, "proj").exists(), "nothing copied");
}

#[test]
fn a_scripts_folder_without_a_hooks_file_moves_with_an_empty_one() {
    let (_tmp, repo, data) = setup();
    write(&repo.join(".openorchestra/scripts/setup.sh"), "echo up\n");
    assert!(legacy_repo_hooks(&repo, &data, "proj"));
    let report = move_repo_hooks_home(&repo, &data, "proj", &SystemRunner);
    assert_eq!(report.outcome, MoveOutcome::Moved);
    assert!(!legacy_repo_hooks(&repo, &data, "proj"));
    assert_eq!(HooksConfig::load(&repo, &data, "proj").unwrap(), HooksConfig::default());
    assert!(local_hooks_base(&data, "proj").join("scripts/setup.sh").is_file());
}

#[test]
fn a_project_without_scripts_has_nothing_to_move() {
    let (_tmp, repo, data) = setup();
    assert!(!legacy_repo_hooks(&repo, &data, "proj"));
    assert_eq!(scan_repo_hooks(&repo, &SystemRunner).unwrap(), vec![]);
    assert_eq!(
        move_repo_hooks_home(&repo, &data, "proj", &SystemRunner).outcome,
        MoveOutcome::NothingToMove
    );
    assert!(!data.exists(), "nothing written");
}

/// An empty scripts folder is not left to keep the project listed.
#[test]
fn an_empty_scripts_folder_is_cleared() {
    let (_tmp, repo, data) = setup();
    fs::create_dir_all(repo.join(".openorchestra/scripts/sub/deeper")).unwrap();
    write(&repo.join(".openorchestra/notes.md"), "mine\n");
    assert!(legacy_repo_hooks(&repo, &data, "proj"));
    assert_eq!(
        move_repo_hooks_home(&repo, &data, "proj", &SystemRunner).outcome,
        MoveOutcome::NothingToMove
    );
    assert!(!legacy_repo_hooks(&repo, &data, "proj"));
    assert!(repo.join(".openorchestra/notes.md").is_file());
}
