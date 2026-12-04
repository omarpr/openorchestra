//! End-to-end lifecycle tests against **real git** in temp repos (architecture
//! §6.1). Unlike Spike 2's gh (not installed in CI), git is available, so these
//! drive actual `git worktree add/remove`, status, and merge-base diff.

use std::fs;
use std::path::Path;
use std::process::Command;

use worktrees::{
    archive_task, create_task, restore_block, restore_task, worktree_restore_block, RestoreBlock, read_task_brief, write_task_brief, Change, CreateRequest, CreateTaskMember,
    CreateTaskRequest, GitError, GitWorktrees, Manager, RebaseOutcome, Registry, SystemRunner,
    TaskStore,
};

/// Run git for test setup, asserting success.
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

fn git_out(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("spawn git");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn init_repo(root: &Path) {
    fs::create_dir_all(root).unwrap();
    git(root, &["init", "-b", "main"]);
    git(root, &["config", "user.email", "t@e"]);
    git(root, &["config", "user.name", "t"]);
    fs::write(root.join("README.md"), "base\n").unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-m", "base"]);
}

#[test]
fn reads_the_checked_out_branch_before_the_first_commit() {
    let repo = tempfile::tempdir().unwrap();
    git(repo.path(), &["init", "-b", "main"]);
    let worktrees = GitWorktrees::new(SystemRunner);
    assert_eq!(worktrees.current_branch(repo.path()).unwrap(), "main");

    git(
        repo.path(),
        &["commit", "--allow-empty", "-m", "first commit"],
    );
    git(repo.path(), &["checkout", "--detach"]);
    assert_eq!(worktrees.current_branch(repo.path()).unwrap(), "HEAD");
}

#[test]
fn projects_can_create_worktrees_with_the_same_name_and_branch() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let registry = Registry::new_at(root.join("registry.json"));
    let mut manager = Manager::new(
        registry,
        GitWorktrees::new(SystemRunner),
        root.join("worktrees"),
    );
    let mut tasks = TaskStore::new_at(root.join("tasks.json"));
    let tasks_root = root.join("tasks");

    for (project, expected) in [
        ("Web App", "settings-web-app-feat-settings"),
        ("API", "settings-api-feat-settings"),
        ("Web-App", "settings-web-app-feat-settings-2"),
    ] {
        let repo = root.join(project);
        init_repo(&repo);
        let id = create_task(
            &mut manager,
            &mut tasks,
            CreateTaskRequest {
                name: "Settings".into(),
                slug: "settings".into(),
                home_repo: project.into(),
                members: vec![CreateTaskMember {
                    repo: project.into(),
                    repo_root: repo,
                    branch: "feat/settings".into(),
                    base_ref: Some("main".into()),
                }],
                created_at: "2026-11-18T00:00:00Z".into(),
                agent_kind: Default::default(),
            },
        )
        .unwrap();
        assert_eq!(id, expected);
        let task = tasks.get(&id).unwrap();
        assert_eq!(task.name, "Settings");
        assert_eq!(task.slug, id);
        let worktree = &task.members[0];
        assert_eq!(
            worktree.path,
            root.join("worktrees").join(project).join(&id)
        );
        assert_eq!(
            git_out(&worktree.path, &["branch", "--show-current"]).trim(),
            "feat/settings"
        );
        write_task_brief(&tasks_root, &task.slug, project, &[]).unwrap();
    }

    let tasks = TaskStore::load(root.join("tasks.json")).unwrap();
    for task in tasks.tasks() {
        assert_eq!(
            read_task_brief(&tasks_root, &task.slug).as_deref(),
            Some(task.home_repo.as_str())
        );
    }
}

#[test]
fn task_with_multiple_projects_uses_the_home_projects_branch_in_its_slug() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let mut manager = Manager::new(
        Registry::new_at(root.join("registry.json")),
        GitWorktrees::new(SystemRunner),
        root.join("worktrees"),
    );
    let mut tasks = TaskStore::new_at(root.join("tasks.json"));
    let members = [
        ("frontend", "feature/settings-ui"),
        ("backend", "bugfix/settings"),
    ]
    .into_iter()
    .map(|(project, branch)| {
        let repo_root = root.join(project);
        init_repo(&repo_root);
        CreateTaskMember {
            repo: project.into(),
            repo_root,
            branch: branch.into(),
            base_ref: Some("main".into()),
        }
    })
    .collect();
    let id = create_task(
        &mut manager,
        &mut tasks,
        CreateTaskRequest {
            name: "Settings".into(),
            slug: "settings".into(),
            home_repo: "backend".into(),
            members,
            created_at: "2026-11-18T00:00:00Z".into(),
            agent_kind: Default::default(),
        },
    )
    .unwrap();

    assert_eq!(id, "settings-backend-bugfix-settings");
    let task = tasks.get(&id).unwrap();
    assert_eq!(task.members.len(), 2);
    for member in &task.members {
        let entry = manager.registry.get(&member.worktree_id).unwrap();
        assert_eq!(entry.task_id.as_deref(), Some(id.as_str()));
        assert_eq!(entry.task_slug, id);
        assert_eq!(
            git_out(&member.path, &["branch", "--show-current"]).trim(),
            member.branch
        );
    }
}

#[test]
fn task_creation_rolls_back_after_a_later_member_fails() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let a = root.join("a");
    let b = root.join("b");
    init_repo(&a);
    init_repo(&b);
    let registry_path = root.join("registry.json");
    let mut manager = Manager::new(
        Registry::new_at(&registry_path),
        GitWorktrees::new(SystemRunner),
        root.join("worktrees"),
    );
    let mut tasks = TaskStore::new_at(root.join("tasks.json"));
    let mut request = CreateTaskRequest {
        name: "Settings".into(),
        slug: "settings".into(),
        home_repo: "a".into(),
        members: [("a", &a, "main"), ("b", &b, "missing-base")]
            .into_iter()
            .map(|(repo, path, base)| CreateTaskMember {
                repo: repo.into(),
                repo_root: path.clone(),
                branch: "feat/settings".into(),
                base_ref: Some(base.into()),
            })
            .collect(),
        created_at: String::new(),
        agent_kind: Default::default(),
    };

    git(&b, &["branch", "feat/settings"]);
    assert!(create_task(&mut manager, &mut tasks, request.clone())
        .unwrap_err()
        .to_string()
        .contains("already exists"));
    assert!(!root.join("worktrees/a").exists());
    git(&b, &["branch", "-D", "feat/settings"]);

    assert!(create_task(&mut manager, &mut tasks, request.clone()).is_err());
    assert!(manager.registry.entries().is_empty());
    assert!(Registry::load(registry_path).unwrap().entries().is_empty());
    assert!(tasks.tasks().is_empty());
    assert!(!manager.git().ref_exists(&a, "refs/heads/feat/settings"));
    assert_eq!(manager.git().list_worktrees(&a).unwrap().len(), 1);

    request.members[1].base_ref = Some("main".into());
    assert!(create_task(&mut manager, &mut tasks, request).is_ok());
}

#[test]
fn full_lifecycle_create_status_diff_archive_delete() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_root = tmp.path().join("app");
    init_repo(&repo_root);

    let wt_root = tmp.path().join("worktrees");
    let registry = Registry::load(tmp.path().join("registry.json")).unwrap();
    let mut mgr = Manager::new(registry, GitWorktrees::new(SystemRunner), &wt_root);

    // ---- create two worktrees ----
    let nav = mgr
        .create(CreateRequest {
            repo: "app".into(),
            repo_root: repo_root.clone(),
            task_slug: "nav".into(),
            branch: "feat/nav".into(),
            base_ref: None,
            created_at: "2026-07-19T00:00:00Z".into(),
            agent_kind: Default::default(),
        })
        .unwrap();
    let diff_id = mgr
        .create(CreateRequest {
            repo: "app".into(),
            repo_root: repo_root.clone(),
            task_slug: "diff".into(),
            branch: "feat/diff".into(),
            base_ref: None,
            created_at: "2026-07-19T00:00:00Z".into(),
            agent_kind: Default::default(),
        })
        .unwrap();

    let nav_path = wt_root.join("app").join("nav");
    let diff_path = wt_root.join("app").join("diff");
    assert!(nav_path.join("README.md").exists(), "worktree checked out");
    assert_eq!(mgr.registry.active().count(), 2);
    assert_eq!(mgr.git().default_branch(&repo_root).unwrap(), "main");

    // main + 2 worktrees.
    assert_eq!(mgr.git().list_worktrees(&repo_root).unwrap().len(), 3);

    // ---- make changes in the nav worktree ----
    // one committed add + one uncommitted modification.
    fs::write(nav_path.join("new.rs"), "fn main() {}\n").unwrap();
    git(&nav_path, &["add", "new.rs"]);
    git(&nav_path, &["commit", "-m", "add new.rs"]);
    fs::write(nav_path.join("README.md"), "base\nnav change\n").unwrap();

    // ---- status ----
    let st = mgr.git().status(&nav_path, Some("main")).unwrap();
    assert_eq!(st.ahead, 1, "one commit beyond main");
    assert_eq!(st.behind, 0);
    assert_eq!(st.dirty_files, 1, "README modified, uncommitted");

    // ---- diff against merge-base(main, HEAD) ----
    let diff = mgr.git().diff(&nav_path, "main").unwrap();
    let by_path = |p: &str| diff.files.iter().find(|f| f.path == p).cloned();
    let readme = by_path("README.md").expect("README in diff");
    let newf = by_path("new.rs").expect("new.rs in diff");
    assert_eq!(readme.change, Change::Modified);
    assert_eq!(newf.change, Change::Added);
    assert!(newf.adds >= 1);
    let (adds, _dels) = diff.totals();
    assert!(adds >= 2, "committed add + uncommitted line");
    // The summary carries no bodies; a file's diff is fetched when asked for,
    // against the base the summary already pinned.
    let body = mgr
        .git()
        .file_diff(&nav_path, &diff.base, "new.rs", false, None);
    assert!(
        body.contains("new.rs"),
        "the file's body is fetched on demand"
    );
    assert!(
        !body.contains("README.md"),
        "a per-file fetch must not drag in the rest of the changeset"
    );

    // ---- archive nav: dir gone, branch + entry kept ----
    mgr.archive(&nav).unwrap();
    assert!(!nav_path.exists(), "archived worktree dir removed");
    assert!(mgr.registry.get(&nav).unwrap().archived);
    assert!(
        git_out(&repo_root, &["branch", "--list", "feat/nav"]).contains("feat/nav"),
        "archive keeps the branch"
    );

    // ---- delete diff: dir, branch, and entry all gone ----
    mgr.delete(&diff_id).unwrap();
    assert!(!diff_path.exists(), "deleted worktree dir removed");
    assert!(mgr.registry.get(&diff_id).is_none());
    assert!(
        git_out(&repo_root, &["branch", "--list", "feat/diff"])
            .trim()
            .is_empty(),
        "delete removes the branch"
    );

    // ---- persisted across reload ----
    let reloaded = Registry::load(tmp.path().join("registry.json")).unwrap();
    assert!(reloaded.get(&nav).unwrap().archived);
    assert!(reloaded.get(&diff_id).is_none());
}

#[test]
fn diff_is_empty_when_base_is_unresolvable() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_root = tmp.path().join("app");
    init_repo(&repo_root);

    let git = GitWorktrees::new(SystemRunner);
    // No `origin` remote in a fresh temp repo, so merge-base(origin/main, HEAD)
    // cannot resolve -> empty diff, not an error (graceful degradation).
    let diff = git.diff(&repo_root, "origin/main").unwrap();
    assert!(diff.files.is_empty());
    assert!(diff.base.is_empty());
}

// ---- local excludes (harness must not dirty the user's repo) ---------------

#[test]
fn exclude_locally_hides_harness_files_in_a_real_worktree() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_root = tmp.path().join("app");
    init_repo(&repo_root);
    let g = GitWorktrees::new(SystemRunner);
    let wt = tmp.path().join("wt");
    g.add_worktree(&repo_root, &wt, "feat/excl", None).unwrap();

    // Exactly what the adapters drop into a worktree.
    fs::create_dir_all(wt.join(".harness")).unwrap();
    fs::write(wt.join(".harness/status.json"), "{}").unwrap();
    fs::create_dir_all(wt.join(".codex")).unwrap();
    fs::write(wt.join(".codex/config.toml"), "notify = []").unwrap();
    fs::create_dir_all(wt.join(".claude")).unwrap();
    fs::write(wt.join(".claude/settings.local.json"), "{}").unwrap();

    assert!(
        !git_out(&wt, &["status", "--porcelain"]).trim().is_empty(),
        "precondition: harness files show as changes before excluding"
    );

    g.exclude_locally(
        &wt,
        &[".harness/", ".codex/", ".claude/settings.local.json"],
    )
    .unwrap();

    assert_eq!(
        git_out(&wt, &["status", "--porcelain"]).trim(),
        "",
        "harness-written files must not appear as changes in the user's repo"
    );
}

#[test]
fn exclude_locally_is_idempotent_and_preserves_the_users_entries() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_root = tmp.path().join("app");
    init_repo(&repo_root);
    let g = GitWorktrees::new(SystemRunner);

    let exclude = repo_root.join(".git/info/exclude");
    fs::create_dir_all(exclude.parent().unwrap()).unwrap();
    fs::write(&exclude, "# the user's own entry\nmy-scratch/\n").unwrap();

    g.exclude_locally(&repo_root, &[".harness/"]).unwrap();
    g.exclude_locally(&repo_root, &[".harness/", ".codex/"])
        .unwrap();
    g.exclude_locally(&repo_root, &[".harness/", ".codex/"])
        .unwrap();

    let text = fs::read_to_string(&exclude).unwrap();
    assert!(
        text.contains("my-scratch/"),
        "the user's entries must survive: {text}"
    );
    assert_eq!(
        text.matches(".harness/").count(),
        1,
        "repeated calls must replace our block, not append forever: {text}"
    );
    assert!(text.contains(".codex/"));
}

#[test]
fn exclude_locally_targets_the_common_dir_not_the_worktree_git_dir() {
    // Git reads only $GIT_COMMON_DIR/info/exclude. A linked worktree's own
    // $GIT_DIR/info/exclude is silently ignored — verified against real git,
    // and getting it wrong yields code that looks correct and does nothing.
    let tmp = tempfile::tempdir().unwrap();
    let repo_root = tmp.path().join("app");
    init_repo(&repo_root);
    let g = GitWorktrees::new(SystemRunner);
    let wt = tmp.path().join("wt2");
    g.add_worktree(&repo_root, &wt, "feat/excl2", None).unwrap();

    g.exclude_locally(&wt, &[".harness/"]).unwrap();

    let common = repo_root.join(".git/info/exclude");
    assert!(common.exists(), "must write the common dir's exclude file");
    assert!(fs::read_to_string(&common).unwrap().contains(".harness/"));
}

#[test]
fn concurrent_adapter_excludes_merge_in_the_common_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("app");
    init_repo(&repo);
    let git = GitWorktrees::new(SystemRunner);
    let worktree = tmp.path().join("linked");
    git.add_worktree(&repo, &worktree, "feat/linked", None)
        .unwrap();
    let start = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            start.wait();
            git.exclude_locally(&repo, &[".harness/", ".codex/"])
                .unwrap();
        });
        scope.spawn(|| {
            start.wait();
            git.exclude_locally(&worktree, &[".harness/", ".claude/settings.local.json"])
                .unwrap();
        });
    });
    let exclude = fs::read_to_string(repo.join(".git/info/exclude")).unwrap();
    assert_eq!(exclude.matches(".harness/").count(), 1);
    assert!(exclude.contains(".codex/"));
    assert!(exclude.contains(".claude/settings.local.json"));
}

/// A clone with a bare origin — enough to exercise push against real git
/// without a network. Returns (origin, clone).
fn init_repo_with_origin(tmp: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let origin = tmp.join("origin.git");
    fs::create_dir_all(&origin).unwrap();
    git(&origin, &["init", "--bare", "-b", "main"]);

    let work = tmp.join("app");
    init_repo(&work);
    git(
        &work,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    git(&work, &["push", "-u", "origin", "main"]);
    (origin, work)
}

#[test]
fn push_state_counts_against_the_branchs_own_upstream() {
    let tmp = tempfile::tempdir().unwrap();
    let (_origin, work) = init_repo_with_origin(tmp.path());
    let g = GitWorktrees::new(SystemRunner);

    // Fully pushed: nothing to offer, and the upstream is known.
    let st = g.push_state(&work, "origin/main");
    assert_eq!(st.upstream.as_deref(), Some("origin/main"));
    assert_eq!(st.unpushed, 0);

    fs::write(work.join("a.txt"), "a\n").unwrap();
    git(&work, &["add", "."]);
    git(&work, &["commit", "-m", "one"]);
    assert_eq!(g.push_state(&work, "origin/main").unpushed, 1);

    // Push, and the offer goes away.
    g.push(&work, None).unwrap();
    assert_eq!(g.push_state(&work, "origin/main").unpushed, 0);
}

#[test]
fn a_never_published_branch_reports_no_upstream_and_publishes_with_u() {
    let tmp = tempfile::tempdir().unwrap();
    let (_origin, work) = init_repo_with_origin(tmp.path());
    let g = GitWorktrees::new(SystemRunner);

    let wt = tmp.path().join("wt");
    g.add_worktree(&work, &wt, "feat/push", None).unwrap();
    fs::write(wt.join("b.txt"), "b\n").unwrap();
    git(&wt, &["add", "."]);
    git(&wt, &["commit", "-m", "two"]);

    // No upstream yet, so the count falls back to "what publishing would send".
    let st = g.push_state(&wt, "origin/main");
    assert_eq!(
        st.upstream, None,
        "an unpublished branch has no tracking ref"
    );
    assert_eq!(st.unpushed, 1);
    assert_eq!(g.default_remote(&wt).as_deref(), Some("origin"));

    g.push(&wt, Some(("origin", "feat/push"))).unwrap();

    // Publishing must also *record* the upstream — otherwise the next push
    // would still look like a first publication.
    let after = g.push_state(&wt, "origin/main");
    assert_eq!(after.upstream.as_deref(), Some("origin/feat/push"));
    assert_eq!(after.unpushed, 0);
}

#[test]
fn push_state_is_zero_in_a_repo_with_no_remote() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_root = tmp.path().join("solo");
    init_repo(&repo_root);
    let g = GitWorktrees::new(SystemRunner);

    // `fallback` cannot resolve either, so nothing is offered rather than an
    // error surfacing in the header.
    let st = g.push_state(&repo_root, "origin/main");
    assert_eq!(st, worktrees::PushState::default());
    assert_eq!(g.default_remote(&repo_root), None);
}

#[test]
fn a_worktree_branched_off_a_remote_ref_does_not_inherit_its_upstream() {
    // The production path: `add_worktree` is called with the repo's compare ref
    // (`origin/<default>`) as the base. Git's default `branch.autoSetupMerge`
    // would make the new branch track *that*, so `feat/x` would be born
    // claiming `origin/main` as its upstream — and pushing it would either fail
    // or land the task's commits on main.
    let tmp = tempfile::tempdir().unwrap();
    let (_origin, work) = init_repo_with_origin(tmp.path());
    let g = GitWorktrees::new(SystemRunner);

    let wt = tmp.path().join("wt");
    g.add_worktree(&work, &wt, "feat/from-remote", Some("origin/main"))
        .unwrap();

    assert_eq!(
        git_out(&wt, &["config", "--get", "branch.feat/from-remote.merge"]).trim(),
        "",
        "the branch must not have inherited a tracking ref"
    );
    let st = g.push_state(&wt, "origin/main");
    assert_eq!(st.upstream, None, "nothing published yet");

    // And publishing still records the branch's own upstream.
    fs::write(wt.join("c.txt"), "c\n").unwrap();
    git(&wt, &["add", "."]);
    git(&wt, &["commit", "-m", "three"]);
    g.push(&wt, Some(("origin", "feat/from-remote"))).unwrap();
    let after = g.push_state(&wt, "origin/main");
    assert_eq!(after.upstream.as_deref(), Some("origin/feat/from-remote"));
    assert_eq!(after.unpushed, 0);
}

#[test]
fn an_upstream_pointing_at_another_branch_is_not_treated_as_published() {
    // Worktrees created before `--no-track` carry this state on disk, so the
    // fix cannot live at creation time alone. `@{upstream}` resolves happily to
    // `origin/main`; reporting it as published sends a bare `git push`, which
    // fails under `push.default = simple` and would otherwise push this
    // branch's commits onto main.
    let tmp = tempfile::tempdir().unwrap();
    let (_origin, work) = init_repo_with_origin(tmp.path());
    let g = GitWorktrees::new(SystemRunner);

    let wt = tmp.path().join("legacy");
    g.add_worktree(&work, &wt, "feat/legacy", Some("origin/main"))
        .unwrap();
    git(&wt, &["config", "branch.feat/legacy.remote", "origin"]);
    git(
        &wt,
        &["config", "branch.feat/legacy.merge", "refs/heads/main"],
    );

    // Precondition: git really does resolve an upstream here.
    assert_eq!(
        git_out(&wt, &["rev-parse", "--abbrev-ref", "@{upstream}"]).trim(),
        "origin/main",
        "test setup should reproduce the inherited-upstream state"
    );

    fs::write(wt.join("d.txt"), "d\n").unwrap();
    git(&wt, &["add", "."]);
    git(&wt, &["commit", "-m", "four"]);

    let st = g.push_state(&wt, "origin/main");
    assert_eq!(
        st.upstream, None,
        "an upstream naming a different branch must route to publish, not push"
    );
    assert_eq!(st.unpushed, 1, "counted against the fallback instead");
}

#[test]
fn untracked_files_appear_in_the_diff_without_being_staged() {
    // The default view compares HEAD to the working tree, and a file you just
    // created is part of the working tree. `git diff` alone never lists it, so
    // the panel would omit brand new files exactly when you want them.
    let tmp = tempfile::tempdir().unwrap();
    let repo_root = tmp.path().join("app");
    init_repo(&repo_root);
    let g = GitWorktrees::new(SystemRunner);

    fs::write(repo_root.join("README.md"), "base\nedited\n").unwrap();
    fs::write(
        repo_root.join("brand-new.rs"),
        "fn main() {}\nfn other() {}\n",
    )
    .unwrap();
    fs::write(repo_root.join(".gitignore"), "ignored.log\n").unwrap();
    fs::write(repo_root.join("ignored.log"), "noise\n").unwrap();
    git(&repo_root, &["add", ".gitignore"]);
    git(&repo_root, &["commit", "-m", "ignore"]);

    let diff = g.diff_including_untracked(&repo_root, "HEAD").unwrap();
    let paths: Vec<&str> = diff.files.iter().map(|f| f.path.as_str()).collect();
    assert!(
        paths.contains(&"README.md"),
        "tracked edit still listed: {paths:?}"
    );
    assert!(
        paths.contains(&"brand-new.rs"),
        "untracked file listed: {paths:?}"
    );
    assert!(
        !paths.contains(&"ignored.log"),
        ".gitignore respected: {paths:?}"
    );

    let new_file = diff
        .files
        .iter()
        .find(|f| f.path == "brand-new.rs")
        .unwrap();
    assert_eq!(new_file.change, Change::Added);
    assert_eq!(new_file.adds, 2, "both lines counted");
    assert_eq!(new_file.dels, 0);
    assert!(
        new_file.untracked,
        "flagged untracked, so its body is fetched with --no-index"
    );
    let body = g.file_diff(&repo_root, &diff.base, "brand-new.rs", true, None);
    assert!(
        body.contains("brand-new.rs"),
        "content reaches the scrollable view"
    );

    // Looking at a diff must not stage anything: `git add -N` would have made
    // this work for free and left the user's index modified.
    assert_eq!(
        git_out(&repo_root, &["status", "--porcelain", "brand-new.rs"]).trim(),
        "?? brand-new.rs",
        "the file must still be untracked afterwards"
    );
}

#[test]
fn a_flood_of_untracked_files_is_capped_and_reported() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_root = tmp.path().join("app");
    init_repo(&repo_root);
    let g = GitWorktrees::new(SystemRunner);

    let extra = 5;
    for i in 0..worktrees::MAX_UNTRACKED_FILES + extra {
        fs::write(repo_root.join(format!("f{i:04}.txt")), "x\n").unwrap();
    }

    let diff = g.diff_including_untracked(&repo_root, "HEAD").unwrap();
    assert_eq!(diff.files.len(), worktrees::MAX_UNTRACKED_FILES, "capped");
    assert_eq!(
        diff.untracked_elided, extra,
        "and says how many it left out"
    );
}

#[test]
fn a_clean_worktree_has_nothing_elided() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_root = tmp.path().join("app");
    init_repo(&repo_root);
    let g = GitWorktrees::new(SystemRunner);

    let diff = g.diff_including_untracked(&repo_root, "HEAD").unwrap();
    assert!(diff.files.is_empty());
    assert_eq!(diff.untracked_elided, 0);
}

#[test]
fn a_renamed_files_body_is_fetched_as_a_rename_not_as_a_fresh_file() {
    // Bodies are fetched one path at a time now. `git diff <base> -- <new>`
    // alone cannot see a rename — nothing existed under that name at the base —
    // so the whole file would come back as an addition. The summary carries the
    // old path precisely so the fetch can name both ends.
    let tmp = tempfile::tempdir().unwrap();
    let repo_root = tmp.path().join("app");
    init_repo(&repo_root);
    // Enough content that git scores the pair as a rename rather than an
    // unrelated add/delete.
    let body: String = (0..40).map(|i| format!("line {i}\n")).collect();
    fs::write(repo_root.join("old.rs"), &body).unwrap();
    git(&repo_root, &["add", "."]);
    git(&repo_root, &["commit", "-m", "add old.rs"]);

    let g = GitWorktrees::new(SystemRunner);
    let base = git_out(&repo_root, &["rev-parse", "HEAD"])
        .trim()
        .to_string();

    git(&repo_root, &["mv", "old.rs", "new.rs"]);
    fs::write(repo_root.join("new.rs"), format!("{body}line 40\n")).unwrap();

    let diff = g.diff(&repo_root, "HEAD").unwrap();
    let renamed = diff
        .files
        .iter()
        .find(|f| f.path == "new.rs")
        .expect("the renamed file is listed under its new path");
    assert_eq!(renamed.change, Change::Renamed);
    assert_eq!(
        renamed.renamed_from.as_deref(),
        Some("old.rs"),
        "the summary records where it came from"
    );

    let with_old = g.file_diff(
        &repo_root,
        &base,
        "new.rs",
        false,
        renamed.renamed_from.as_deref(),
    );
    assert!(
        with_old.contains("rename from old.rs") && with_old.contains("rename to new.rs"),
        "naming both ends yields a rename, got:\n{with_old}"
    );

    // The regression this guards: drop the old path and the same change reads
    // as forty new lines out of nowhere.
    let without_old = g.file_diff(&repo_root, &base, "new.rs", false, None);
    assert!(
        !without_old.contains("rename from"),
        "precondition: a single-path fetch cannot detect the rename"
    );
}

/// A repo's `.git/config` can name commands git runs on its own. The app's
/// background queries must not run them.
#[test]
fn background_queries_do_not_run_config_commands() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_repo(&root);
    let marker = tmp.path().join("ran");
    let hook = tmp.path().join("fsmonitor.sh");
    fs::write(&hook, format!("#!/bin/sh\ntouch '{}'\n", marker.display())).unwrap();
    git(
        &root,
        &["config", "core.fsmonitor", &hook.to_string_lossy()],
    );
    git(&root, &["config", "diff.external", &hook.to_string_lossy()]);
    fs::write(root.join("README.md"), "changed\n").unwrap();

    let g = GitWorktrees::new(SystemRunner);
    let status = g.status(&root, None).unwrap();
    assert_eq!(status.dirty_files, 1);
    let _ = g.diff(&root, "main");
    let _ = g.file_diff(&root, "main", "README.md", false, None);
    assert!(
        !marker.exists(),
        "a config-named command ran during a background query"
    );
}

/// A remote named like an option must never reach `git push` as a flag.
#[test]
fn a_remote_named_like_an_option_is_never_offered_or_pushed_to() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    init_repo(&root);
    let marker = tmp.path().join("pwned");
    let bare = tmp.path().join("bare.git");
    git(tmp.path(), &["init", "--bare", &bare.to_string_lossy()]);
    // `git remote add` refuses dash names; a hand-edited config does not.
    let cfg = root.join(".git/config");
    let mut text = fs::read_to_string(&cfg).unwrap();
    text.push_str(&format!(
        "[remote \"--receive-pack=touch {}\"]\n\turl = {}\n",
        marker.display(),
        bare.display()
    ));
    fs::write(&cfg, text).unwrap();

    let g = GitWorktrees::new(SystemRunner);
    assert_eq!(
        g.default_remote(&root),
        None,
        "a dash-named remote must not be offered"
    );
    let name = format!("--receive-pack=touch {}", marker.display());
    assert!(g.push(&root, Some((&name, "main"))).is_err());
    assert!(!marker.exists());
}

#[test]
fn refs_that_look_like_options_are_rejected() {
    assert!(worktrees::is_safe_ref("origin/main"));
    assert!(!worktrees::is_safe_ref("--output=/tmp/x"));
    assert!(!worktrees::is_safe_ref(""));
}

#[test]
fn git_errors_name_the_exit_code_in_words() {
    let failed = |code| worktrees::GitError::Failed {
        command: "push".into(),
        code,
        stderr: "rejected\n".into(),
    };
    assert_eq!(
        failed(Some(128)).to_string(),
        "git push failed (exit code 128): rejected"
    );
    assert_eq!(
        failed(None).to_string(),
        "git push failed (stopped by a signal): rejected"
    );
}

// ---- stacked branches and rebase ---------------------------------------------

/// A repo whose commits work whatever the user's global git config says.
fn init_stack_repo(root: &Path) {
    init_repo(root);
    git(root, &["config", "commit.gpgsign", "false"]);
}

fn commit_file(dir: &Path, name: &str, body: &str, msg: &str) {
    fs::write(dir.join(name), body).unwrap();
    git(dir, &["add", name]);
    git(dir, &["commit", "-m", msg]);
}

#[test]
fn branch_from_creates_and_switches() {
    let repo = tempfile::tempdir().unwrap();
    init_stack_repo(repo.path());
    let wt = GitWorktrees::new(SystemRunner);

    wt.branch_from(repo.path(), "feat/x-1", "main").unwrap();
    assert_eq!(wt.current_branch(repo.path()).unwrap(), "feat/x-1");

    // Already contains `main`'s head, so it is accepted and kept as it is.
    commit_file(repo.path(), "a.txt", "a\n", "a");
    let tip = git_out(repo.path(), &["rev-parse", "HEAD"]);
    git(repo.path(), &["switch", "main"]);
    wt.branch_from(repo.path(), "feat/x-1", "main").unwrap();
    assert_eq!(wt.current_branch(repo.path()).unwrap(), "feat/x-1");
    assert_eq!(git_out(repo.path(), &["rev-parse", "HEAD"]), tip);
}

#[test]
fn branch_from_refuses_an_unrelated_existing_branch() {
    let repo = tempfile::tempdir().unwrap();
    init_stack_repo(repo.path());
    let wt = GitWorktrees::new(SystemRunner);

    // `other` forks from the base; `main` then moves on, so `other` lacks it.
    git(repo.path(), &["switch", "-c", "other"]);
    commit_file(repo.path(), "o.txt", "o\n", "o");
    git(repo.path(), &["switch", "main"]);
    commit_file(repo.path(), "m.txt", "m\n", "m");

    let err = wt.branch_from(repo.path(), "other", "main").unwrap_err();
    match err {
        GitError::Failed { stderr, .. } => assert_eq!(
            stderr,
            "branch \u{2018}other\u{2019} already exists and is not based on \u{2018}main\u{2019}"
        ),
        other => panic!("expected Failed, got {other:?}"),
    }
    // The worktree stays where it was.
    assert_eq!(wt.current_branch(repo.path()).unwrap(), "main");
}

#[test]
fn is_clean_counts_untracked_files() {
    let repo = tempfile::tempdir().unwrap();
    init_stack_repo(repo.path());
    let wt = GitWorktrees::new(SystemRunner);
    assert!(wt.is_clean(repo.path()).unwrap());
    fs::write(repo.path().join("new.txt"), "x").unwrap();
    assert!(!wt.is_clean(repo.path()).unwrap());
}

#[test]
fn rebase_onto_up_to_date() {
    let repo = tempfile::tempdir().unwrap();
    init_stack_repo(repo.path());
    let wt = GitWorktrees::new(SystemRunner);
    wt.branch_from(repo.path(), "feat/x-1", "main").unwrap();
    commit_file(repo.path(), "a.txt", "a\n", "a");
    let tip = git_out(repo.path(), &["rev-parse", "HEAD"]);

    assert_eq!(
        wt.rebase_onto(repo.path(), "main").unwrap(),
        RebaseOutcome::UpToDate
    );
    assert_eq!(git_out(repo.path(), &["rev-parse", "HEAD"]), tip);
}

#[test]
fn rebase_onto_moves_the_branch_when_base_advanced() {
    let repo = tempfile::tempdir().unwrap();
    init_stack_repo(repo.path());
    let wt = GitWorktrees::new(SystemRunner);
    wt.branch_from(repo.path(), "feat/x-1", "main").unwrap();
    commit_file(repo.path(), "a.txt", "a\n", "a");
    git(repo.path(), &["switch", "main"]);
    commit_file(repo.path(), "m.txt", "m\n", "m");
    git(repo.path(), &["switch", "feat/x-1"]);

    assert_eq!(
        wt.rebase_onto(repo.path(), "main").unwrap(),
        RebaseOutcome::Rebased
    );
    assert!(repo.path().join("m.txt").exists() && repo.path().join("a.txt").exists());
}

#[test]
fn rebase_onto_reports_conflicts_and_aborts() {
    let repo = tempfile::tempdir().unwrap();
    init_stack_repo(repo.path());
    let wt = GitWorktrees::new(SystemRunner);
    wt.branch_from(repo.path(), "feat/x-1", "main").unwrap();
    commit_file(repo.path(), "README.md", "mine\n", "mine");
    let tip = git_out(repo.path(), &["rev-parse", "HEAD"]);
    git(repo.path(), &["switch", "main"]);
    commit_file(repo.path(), "README.md", "theirs\n", "theirs");
    git(repo.path(), &["switch", "feat/x-1"]);

    assert_eq!(
        wt.rebase_onto(repo.path(), "main").unwrap(),
        RebaseOutcome::Conflict {
            files: vec!["README.md".to_string()]
        }
    );
    let git_dir = repo.path().join(".git");
    assert!(!git_dir.join("rebase-merge").exists());
    assert!(!git_dir.join("rebase-apply").exists());
    assert!(wt.is_clean(repo.path()).unwrap());
    assert_eq!(wt.current_branch(repo.path()).unwrap(), "feat/x-1");
    assert_eq!(git_out(repo.path(), &["rev-parse", "HEAD"]), tip);
}

#[test]
fn rebase_onto_keep_conflict_leaves_the_rebase_stopped() {
    let repo = tempfile::tempdir().unwrap();
    init_stack_repo(repo.path());
    let wt = GitWorktrees::new(SystemRunner);
    wt.branch_from(repo.path(), "feat/x-1", "main").unwrap();
    commit_file(repo.path(), "README.md", "mine\n", "mine");
    // Up to date: nothing runs, as for `rebase_onto`.
    assert_eq!(
        wt.rebase_onto_keep_conflict(repo.path(), "main", None)
            .unwrap(),
        RebaseOutcome::UpToDate
    );
    assert!(!wt.rebase_in_progress(repo.path()).unwrap());
    git(repo.path(), &["switch", "main"]);
    commit_file(repo.path(), "README.md", "theirs\n", "theirs");
    git(repo.path(), &["switch", "feat/x-1"]);

    assert_eq!(
        wt.rebase_onto_keep_conflict(repo.path(), "main", None)
            .unwrap(),
        RebaseOutcome::Conflict {
            files: vec!["README.md".to_string()]
        }
    );
    // Stopped on the conflict, the file holding both sides.
    assert!(wt.rebase_in_progress(repo.path()).unwrap());
    let text = fs::read_to_string(repo.path().join("README.md")).unwrap();
    assert!(text.contains("<<<<<<<") && text.contains("mine") && text.contains("theirs"));
    // Resolved and continued, it finishes on the base.
    fs::write(repo.path().join("README.md"), "both\n").unwrap();
    git(repo.path(), &["add", "README.md"]);
    git(
        repo.path(),
        &["-c", "core.editor=true", "rebase", "--continue"],
    );
    assert!(!wt.rebase_in_progress(repo.path()).unwrap());
    assert!(!wt.abort_rebase(repo.path()).unwrap());
    assert_eq!(wt.current_branch(repo.path()).unwrap(), "feat/x-1");
    assert!(wt.is_ancestor(repo.path(), "main", "HEAD").unwrap());
}

#[test]
fn a_kept_conflict_from_an_upstream_aborts_in_a_linked_worktree() {
    let repo = tempfile::tempdir().unwrap();
    init_stack_repo(repo.path());
    let wt = GitWorktrees::new(SystemRunner);
    // Item 1, and item 2 on it in its own linked worktree.
    wt.branch_from(repo.path(), "feat/x-1", "main").unwrap();
    commit_file(repo.path(), "x", "1\n", "1");
    let one = git_out(repo.path(), &["rev-parse", "HEAD"])
        .trim()
        .to_string();
    let linked = repo.path().join("linked");
    git(
        repo.path(),
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feat/x-2",
            linked.to_str().unwrap(),
            "feat/x-1",
        ],
    );
    commit_file(&linked, "x", "2\n", "2");
    let tip = git_out(&linked, &["rev-parse", "HEAD"]);
    // main changes `x` too.
    git(repo.path(), &["switch", "main"]);
    commit_file(repo.path(), "x", "m\n", "m");

    assert_eq!(
        wt.rebase_onto_keep_conflict(&linked, "main", Some(&one))
            .unwrap(),
        RebaseOutcome::Conflict {
            files: vec!["x".to_string()]
        }
    );
    // The rebase is the linked worktree's, not the main one's, and of its
    // branch.
    assert!(wt.rebase_in_progress(&linked).unwrap());
    assert!(!wt.rebase_in_progress(repo.path()).unwrap());
    assert_eq!(
        wt.rebase_head_name(&linked).unwrap().as_deref(),
        Some("refs/heads/feat/x-2")
    );
    assert_eq!(wt.rebase_head_name(repo.path()).unwrap(), None);
    // Aborted, it is back where it started, clean.
    assert!(wt.abort_rebase(&linked).unwrap());
    assert!(!wt.rebase_in_progress(&linked).unwrap());
    assert_eq!(wt.rebase_head_name(&linked).unwrap(), None);
    assert!(wt.is_clean(&linked).unwrap());
    assert_eq!(wt.current_branch(&linked).unwrap(), "feat/x-2");
    assert_eq!(git_out(&linked, &["rev-parse", "HEAD"]), tip);
}

#[test]
fn fetch_switch_and_force_push_with_lease_work_against_a_remote() {
    let remote = tempfile::tempdir().unwrap();
    git(remote.path(), &["init", "--bare", "-b", "main"]);
    let repo = tempfile::tempdir().unwrap();
    init_stack_repo(repo.path());
    let url = remote.path().to_string_lossy().into_owned();
    git(repo.path(), &["remote", "add", "origin", &url]);
    let wt = GitWorktrees::new(SystemRunner);

    wt.branch_from(repo.path(), "feat/x-1", "main").unwrap();
    commit_file(repo.path(), "a.txt", "a\n", "a");
    git(repo.path(), &["push", "origin", "feat/x-1"]);
    let pushed = git_out(repo.path(), &["rev-parse", "HEAD"])
        .trim()
        .to_string();
    // Rewritten here, it replaces the commit the lease names.
    git(repo.path(), &["commit", "--amend", "-m", "a rewritten"]);
    let rewritten = git_out(repo.path(), &["rev-parse", "HEAD"])
        .trim()
        .to_string();
    wt.push_force_with_lease(repo.path(), "origin", "feat/x-1", &pushed)
        .unwrap();
    assert_eq!(
        git_out(remote.path(), &["rev-parse", "refs/heads/feat/x-1"]).trim(),
        rewritten
    );
    // A lease that is not a commit id is refused before git runs.
    assert!(wt
        .push_force_with_lease(repo.path(), "origin", "feat/x-1", "HEAD")
        .is_err());
    assert!(wt
        .push_force_with_lease(repo.path(), "origin", "feat/x-1", "")
        .is_err());
    wt.fetch(repo.path(), "origin").unwrap();
    wt.switch(repo.path(), "main").unwrap();
    assert_eq!(wt.current_branch(repo.path()).unwrap(), "main");
    assert!(git_out(remote.path(), &["branch", "--list", "feat/x-1"]).contains("feat/x-1"));
}

#[test]
fn force_push_with_lease_refuses_to_overwrite_unseen_commits() {
    let remote = tempfile::tempdir().unwrap();
    git(remote.path(), &["init", "--bare", "-b", "main"]);
    let url = remote.path().to_string_lossy().into_owned();
    let first = tempfile::tempdir().unwrap();
    init_stack_repo(first.path());
    git(first.path(), &["remote", "add", "origin", &url]);
    let wt = GitWorktrees::new(SystemRunner);

    wt.branch_from(first.path(), "b", "main").unwrap();
    commit_file(first.path(), "a.txt", "a\n", "a");
    git(first.path(), &["push", "origin", "b"]);
    let examined = git_out(first.path(), &["rev-parse", "HEAD"])
        .trim()
        .to_string();

    // Someone else advances `b` on the remote.
    let second_dir = tempfile::tempdir().unwrap();
    let second = second_dir.path().join("clone");
    git(second_dir.path(), &["clone", &url, "clone"]);
    git(&second, &["config", "commit.gpgsign", "false"]);
    git(&second, &["switch", "b"]);
    commit_file(&second, "c.txt", "c\n", "c");
    git(&second, &["push", "origin", "b"]);
    let theirs = git_out(&second, &["rev-parse", "HEAD"]);

    // The first clone has not fetched; it rewrites `b` and tries to push.
    git(first.path(), &["commit", "--amend", "-m", "a rewritten"]);
    let err = wt.push_force_with_lease(first.path(), "origin", "b", &examined);
    assert!(err.is_err(), "the lease must refuse: {err:?}");
    assert_eq!(
        git_out(remote.path(), &["rev-parse", "refs/heads/b"]),
        theirs
    );
    // A fetch after the check (another worktree's, an IDE's autofetch)
    // moves the remote-tracking ref to their commit: a bare lease would now
    // push over it, the one on the commit examined still refuses.
    git(first.path(), &["fetch", "origin"]);
    assert_eq!(
        git_out(first.path(), &["rev-parse", "refs/remotes/origin/b"]),
        theirs
    );
    match wt.push_force_with_lease(first.path(), "origin", "b", &examined) {
        Err(GitError::Failed { stderr, .. }) => {
            assert!(stderr.contains("stale info"), "{stderr}")
        }
        other => panic!("the lease must refuse: {other:?}"),
    }
    assert_eq!(
        git_out(remote.path(), &["rev-parse", "refs/heads/b"]),
        theirs
    );
}

#[test]
fn commit_of_and_is_ancestor_read_the_history() {
    let repo = tempfile::tempdir().unwrap();
    init_stack_repo(repo.path());
    let wt = GitWorktrees::new(SystemRunner);
    let base = git_out(repo.path(), &["rev-parse", "HEAD"])
        .trim()
        .to_string();
    wt.branch_from(repo.path(), "feat/x-1", "main").unwrap();
    commit_file(repo.path(), "a.txt", "a\n", "a");
    assert_eq!(wt.commit_of(repo.path(), "main"), Some(base.clone()));
    assert_eq!(wt.commit_of(repo.path(), "refs/heads/nope"), None);
    assert_eq!(wt.commit_of(repo.path(), "-x"), None);
    assert!(wt.is_ancestor(repo.path(), "main", "feat/x-1").unwrap());
    assert!(wt.is_ancestor(repo.path(), "main", "main").unwrap());
    assert!(!wt.is_ancestor(repo.path(), "feat/x-1", "main").unwrap());
}

#[test]
fn cherry_lists_the_commits_with_no_equivalent_upstream() {
    let repo = tempfile::tempdir().unwrap();
    init_stack_repo(repo.path());
    let wt = GitWorktrees::new(SystemRunner);
    wt.branch_from(repo.path(), "mine", "main").unwrap();
    commit_file(repo.path(), "a.txt", "a\n", "a");
    let a = git_out(repo.path(), &["rev-parse", "HEAD"])
        .trim()
        .to_string();
    wt.branch_from(repo.path(), "theirs", "main").unwrap();
    // The same change as `a` (rewritten, so another commit), and one more.
    git(repo.path(), &["cherry-pick", &a]);
    commit_file(repo.path(), "b.txt", "b\n", "b");
    let b = git_out(repo.path(), &["rev-parse", "HEAD"])
        .trim()
        .to_string();
    assert_eq!(
        wt.cherry(repo.path(), "mine", "theirs", None).unwrap(),
        std::slice::from_ref(&b)
    );
    assert!(wt
        .cherry(repo.path(), "theirs", "mine", None)
        .unwrap()
        .is_empty());
    assert!(wt
        .cherry(repo.path(), "mine", "mine", None)
        .unwrap()
        .is_empty());
    // With a limit, only the commits after it: past the cherry-pick, `b`
    // alone has no equivalent on `main`.
    let picked = git_out(repo.path(), &["rev-parse", "theirs~1"])
        .trim()
        .to_string();
    assert_eq!(
        wt.cherry(repo.path(), "main", "theirs", None)
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        wt.cherry(repo.path(), "main", "theirs", Some(&picked))
            .unwrap(),
        [b]
    );
}

#[test]
fn rebase_onto_from_replays_only_the_branchs_own_commits_after_a_squash() {
    let repo = tempfile::tempdir().unwrap();
    init_stack_repo(repo.path());
    let wt = GitWorktrees::new(SystemRunner);
    // Item 1 rewrites `x` twice; item 2, on it, once more.
    wt.branch_from(repo.path(), "feat/x-1", "main").unwrap();
    commit_file(repo.path(), "x", "1a\n", "1a");
    commit_file(repo.path(), "x", "1\n", "1");
    let one = git_out(repo.path(), &["rev-parse", "HEAD"])
        .trim()
        .to_string();
    wt.branch_from(repo.path(), "feat/x-2", "feat/x-1").unwrap();
    commit_file(repo.path(), "x", "2\n", "2");
    // Item 1 is squashed into one commit on main.
    git(repo.path(), &["switch", "main"]);
    commit_file(repo.path(), "x", "1\n", "item 1 (#1)");
    git(repo.path(), &["switch", "feat/x-2"]);
    let tip = git_out(repo.path(), &["rev-parse", "HEAD"]);
    // Replaying item 1's own commits again conflicts ...
    assert_eq!(
        wt.rebase_onto(repo.path(), "main").unwrap(),
        RebaseOutcome::Conflict {
            files: vec!["x".to_string()]
        }
    );
    assert_eq!(git_out(repo.path(), &["rev-parse", "HEAD"]), tip);
    // ... replaying only item 2's does not.
    assert_eq!(
        wt.rebase_onto_from(repo.path(), "main", &one).unwrap(),
        RebaseOutcome::Rebased
    );
    assert_eq!(
        fs::read_to_string(repo.path().join("x"))
            .unwrap()
            .replace("\r\n", "\n"),
        "2\n"
    );
    assert!(wt.is_ancestor(repo.path(), "main", "HEAD").unwrap());
    assert_eq!(
        git_out(repo.path(), &["rev-list", "--count", "main..HEAD"]).trim(),
        "1"
    );
    // On it already: nothing to do.
    assert_eq!(
        wt.rebase_onto_from(repo.path(), "main", &one).unwrap(),
        RebaseOutcome::UpToDate
    );
    // A conflict is aborted, as `rebase_onto`'s is.
    let tip = git_out(repo.path(), &["rev-parse", "HEAD"]);
    git(repo.path(), &["switch", "main"]);
    commit_file(repo.path(), "x", "m\n", "m");
    git(repo.path(), &["switch", "feat/x-2"]);
    assert_eq!(
        wt.rebase_onto_from(repo.path(), "main", &one).unwrap(),
        RebaseOutcome::Conflict {
            files: vec!["x".to_string()]
        }
    );
    let git_dir = repo.path().join(".git");
    assert!(!git_dir.join("rebase-merge").exists() && !git_dir.join("rebase-apply").exists());
    assert!(wt.is_clean(repo.path()).unwrap());
    assert_eq!(git_out(repo.path(), &["rev-parse", "HEAD"]), tip);
}

#[test]
fn reflog_holds_tells_whether_a_branch_once_held_a_commit() {
    let repo = tempfile::tempdir().unwrap();
    init_stack_repo(repo.path());
    let wt = GitWorktrees::new(SystemRunner);
    wt.branch_from(repo.path(), "feat/x-1", "main").unwrap();
    commit_file(repo.path(), "a.txt", "a\n", "a");
    commit_file(repo.path(), "b.txt", "b\n", "b");
    let held = git_out(repo.path(), &["rev-parse", "HEAD"])
        .trim()
        .to_string();
    let earlier = git_out(repo.path(), &["rev-parse", "HEAD~1"])
        .trim()
        .to_string();
    // Rewritten since: the branch no longer contains either commit.
    git(repo.path(), &["switch", "main"]);
    commit_file(repo.path(), "m.txt", "m\n", "m");
    git(repo.path(), &["switch", "feat/x-1"]);
    git(repo.path(), &["rebase", "main"]);
    assert!(!wt.is_ancestor(repo.path(), &held, "feat/x-1").unwrap());
    // Its reflog still shows it held them: the tip itself, or one before.
    assert!(wt.reflog_holds(repo.path(), "feat/x-1", &held).unwrap());
    assert!(wt.reflog_holds(repo.path(), "feat/x-1", &earlier).unwrap());
    // Never held by it: another branch's commit.
    git(repo.path(), &["switch", "-c", "other", "main"]);
    commit_file(repo.path(), "o.txt", "o\n", "o");
    let other = git_out(repo.path(), &["rev-parse", "HEAD"])
        .trim()
        .to_string();
    assert!(!wt.reflog_holds(repo.path(), "feat/x-1", &other).unwrap());
    assert!(wt.reflog_holds(repo.path(), "-x", &other).is_err());
}

#[test]
fn fast_forward_moves_a_branch_only_when_it_is_strictly_behind() {
    let repo = tempfile::tempdir().unwrap();
    init_stack_repo(repo.path());
    let wt = GitWorktrees::new(SystemRunner);
    let rev = |r: &str| git_out(repo.path(), &["rev-parse", r]).trim().to_string();
    // `ahead` is `behind` plus a commit; the worktree is on main.
    git(repo.path(), &["branch", "behind"]);
    git(repo.path(), &["switch", "-c", "ahead"]);
    commit_file(repo.path(), "a.txt", "a\n", "a");
    git(repo.path(), &["switch", "main"]);
    let ahead = rev("ahead");
    // Not checked out: the branch moves; the worktree stays where it is.
    assert!(wt.fast_forward(repo.path(), "behind", &ahead).unwrap());
    assert_eq!(rev("behind"), ahead);
    assert_eq!(wt.current_branch(repo.path()).unwrap(), "main");
    assert!(wt.is_clean(repo.path()).unwrap());
    // At `to` already, or ahead of it: nothing moves.
    assert!(!wt.fast_forward(repo.path(), "behind", &ahead).unwrap());
    assert!(!wt.fast_forward(repo.path(), "ahead", "main").unwrap());
    assert_eq!(rev("ahead"), ahead);
    // Checked out here: the worktree comes along, clean.
    git(repo.path(), &["branch", "-f", "behind", "main"]);
    git(repo.path(), &["switch", "behind"]);
    assert!(wt.fast_forward(repo.path(), "behind", "ahead").unwrap());
    assert_eq!(rev("HEAD"), ahead);
    // A Windows checkout may turn the line ending into CRLF.
    assert_eq!(
        fs::read_to_string(repo.path().join("a.txt"))
            .unwrap()
            .replace("\r\n", "\n"),
        "a\n"
    );
    assert!(wt.is_clean(repo.path()).unwrap());
    // Diverged: a commit of its own that `to` lacks; nothing moves.
    git(repo.path(), &["switch", "-c", "mine", "main"]);
    commit_file(repo.path(), "m.txt", "m\n", "m");
    let mine = rev("mine");
    assert!(!wt.fast_forward(repo.path(), "mine", &ahead).unwrap());
    assert_eq!(rev("mine"), mine);
    // A branch or a commit that is not here: nothing to do.
    assert!(!wt.fast_forward(repo.path(), "nope", &ahead).unwrap());
    assert!(!wt
        .fast_forward(repo.path(), "mine", "refs/heads/nope")
        .unwrap());
    // Checked out in another worktree: git refuses, and it stays.
    git(repo.path(), &["switch", "main"]);
    git(repo.path(), &["branch", "-f", "behind", "main"]);
    let other = tempfile::tempdir().unwrap();
    let other_path = other.path().join("o");
    git(
        repo.path(),
        &["worktree", "add", other_path.to_str().unwrap(), "behind"],
    );
    assert!(wt.fast_forward(repo.path(), "behind", &ahead).is_err());
    assert_eq!(rev("behind"), rev("main"));
    assert!(wt.fast_forward(repo.path(), "-x", &ahead).is_err());
}

/// A runner that, just before the first command that moves a branch
/// (`update-ref`, `branch -f`), puts a commit on `branch` from elsewhere:
/// another process moving it between a check and the update.
struct LateCommit {
    repo: std::path::PathBuf,
    branch: String,
    fired: std::sync::atomic::AtomicBool,
}

impl worktrees::CommandRunner for LateCommit {
    fn run(
        &self,
        cwd: Option<&Path>,
        program: &str,
        args: &[&str],
    ) -> std::io::Result<worktrees::CommandOutput> {
        let moves = args.first() == Some(&"update-ref")
            || (args.first() == Some(&"branch") && args.get(1) == Some(&"-f"));
        if moves && !self.fired.swap(true, std::sync::atomic::Ordering::SeqCst) {
            let full = format!("refs/heads/{}", self.branch);
            let tip = git_out(&self.repo, &["rev-parse", &full])
                .trim()
                .to_string();
            let tree = format!("{tip}^{{tree}}");
            let late = Command::new("git")
                .args(["commit-tree", &tree, "-p", &tip, "-m", "late"])
                .current_dir(&self.repo)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@e")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@e")
                .output()
                .expect("spawn git");
            let late = String::from_utf8_lossy(&late.stdout).trim().to_string();
            git(&self.repo, &["update-ref", &full, &late]);
        }
        SystemRunner.run(cwd, program, args)
    }
}

#[test]
fn fast_forward_never_overwrites_a_commit_made_after_its_check() {
    let repo = tempfile::tempdir().unwrap();
    init_stack_repo(repo.path());
    let rev = |r: &str| git_out(repo.path(), &["rev-parse", r]).trim().to_string();
    git(repo.path(), &["branch", "behind"]);
    git(repo.path(), &["switch", "-c", "ahead"]);
    commit_file(repo.path(), "a.txt", "a\n", "a");
    git(repo.path(), &["switch", "main"]);
    let wt = GitWorktrees::new(LateCommit {
        repo: repo.path().to_path_buf(),
        branch: "behind".into(),
        fired: Default::default(),
    });
    // `behind` gains a commit between the check and the update: the
    // update refuses, and the commit stays.
    let ahead = rev("ahead");
    assert!(wt.fast_forward(repo.path(), "behind", &ahead).is_err());
    let behind = rev("behind");
    assert_ne!(behind, ahead);
    assert_eq!(
        git_out(repo.path(), &["log", "-1", "--format=%s", "behind"]).trim(),
        "late"
    );
}

#[test]
fn fast_forward_leaves_a_branch_another_worktree_is_rebasing() {
    for backend in ["--merge", "--apply"] {
        let repo = tempfile::tempdir().unwrap();
        init_stack_repo(repo.path());
        let wt = GitWorktrees::new(SystemRunner);
        let rev = |r: &str| git_out(repo.path(), &["rev-parse", r]).trim().to_string();
        // `b` writes f one way, main another; `ahead` is `b` plus a commit.
        git(repo.path(), &["switch", "-c", "b"]);
        commit_file(repo.path(), "f.txt", "b\n", "b");
        git(repo.path(), &["switch", "-c", "ahead"]);
        commit_file(repo.path(), "a.txt", "a\n", "a");
        git(repo.path(), &["switch", "main"]);
        commit_file(repo.path(), "f.txt", "main\n", "main");
        // Another worktree rebases `b` onto main and stops at the conflict:
        // it is detached there, the branch named only by the rebase.
        let other = tempfile::tempdir().unwrap();
        let w = other.path().join("w");
        git(repo.path(), &["worktree", "add", w.to_str().unwrap(), "b"]);
        let stopped = Command::new("git")
            .args(["rebase", backend, "main"])
            .current_dir(&w)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@e")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@e")
            .output()
            .unwrap();
        assert!(!stopped.status.success(), "{backend}: the rebase stops");
        assert_eq!(wt.current_branch(&w).unwrap(), "HEAD", "{backend}");
        let b = rev("b");
        assert!(
            wt.fast_forward(repo.path(), "b", "ahead").is_err(),
            "{backend}"
        );
        assert_eq!(rev("b"), b, "{backend}");
    }
}

#[test]
fn fork_point_finds_where_a_branch_left_a_rewritten_one() {
    let repo = tempfile::tempdir().unwrap();
    init_stack_repo(repo.path());
    let wt = GitWorktrees::new(SystemRunner);
    let rev = |r: &str| git_out(repo.path(), &["rev-parse", r]).trim().to_string();
    // `above` is cut from `below`'s second commit, then `below`'s second
    // commit is amended: `above` no longer sits on `below`.
    git(repo.path(), &["switch", "-c", "below"]);
    commit_file(repo.path(), "a.txt", "a\n", "a");
    commit_file(repo.path(), "b.txt", "b\n", "b");
    let old = rev("below");
    git(repo.path(), &["switch", "-c", "above"]);
    commit_file(repo.path(), "c.txt", "c\n", "c");
    git(repo.path(), &["switch", "below"]);
    commit_file(repo.path(), "b.txt", "b2\n", "b2");
    git(repo.path(), &["commit", "-q", "--amend", "-m", "b amended"]);
    git(repo.path(), &["switch", "above"]);
    assert!(!wt.is_ancestor(repo.path(), "below", "above").unwrap());
    // Its reflog still says where `above` left it.
    assert_eq!(
        wt.fork_point(repo.path(), "below", "above").unwrap(),
        Some(old)
    );
    // A branch `above` never left: an unrelated history.
    git(repo.path(), &["switch", "--orphan", "lone"]);
    commit_file(repo.path(), "l.txt", "l\n", "l");
    git(repo.path(), &["switch", "above"]);
    assert_eq!(wt.fork_point(repo.path(), "lone", "above").unwrap(), None);
    // A branch that is not here; a name like an option.
    assert_eq!(wt.fork_point(repo.path(), "gone", "above").unwrap(), None);
    assert!(wt.fork_point(repo.path(), "-x", "above").is_err());
}

#[test]
fn has_merge_between_finds_a_merge_in_a_range_only() {
    let repo = tempfile::tempdir().unwrap();
    init_stack_repo(repo.path());
    let wt = GitWorktrees::new(SystemRunner);
    let rev = |r: &str| git_out(repo.path(), &["rev-parse", r]).trim().to_string();
    let base = rev("main");
    git(repo.path(), &["switch", "-c", "side"]);
    commit_file(repo.path(), "s.txt", "s\n", "s");
    git(repo.path(), &["switch", "-c", "b", "main"]);
    commit_file(repo.path(), "b.txt", "b\n", "b");
    // A straight line: no merge.
    assert!(!wt.has_merge_between(repo.path(), &base, "b").unwrap());
    git(
        repo.path(),
        &["merge", "-q", "--no-edit", "--no-ff", "side"],
    );
    let merged = rev("b");
    // The merge is in the range from `base` ...
    assert!(wt.has_merge_between(repo.path(), &base, "b").unwrap());
    // ... and not in one that starts at it.
    commit_file(repo.path(), "c.txt", "c\n", "c");
    assert!(!wt.has_merge_between(repo.path(), &merged, "b").unwrap());
    assert!(wt.has_merge_between(repo.path(), "-x", "b").is_err());
}

#[test]
fn reflog_has_entry_tells_a_tip_the_branch_held_from_an_older_commit() {
    let repo = tempfile::tempdir().unwrap();
    init_stack_repo(repo.path());
    let wt = GitWorktrees::new(SystemRunner);
    let rev = |r: &str| git_out(repo.path(), &["rev-parse", r]).trim().to_string();
    let base = rev("main");
    git(repo.path(), &["switch", "-c", "other"]);
    commit_file(repo.path(), "a.txt", "a\n", "a");
    commit_file(repo.path(), "b.txt", "b\n", "b");
    let (a, b) = (rev("other~1"), rev("other"));
    // `main` is fast-forwarded to `other`'s tip and reset back.
    git(repo.path(), &["switch", "main"]);
    git(repo.path(), &["merge", "-q", "--ff-only", "other"]);
    git(repo.path(), &["reset", "-q", "--hard", &base]);
    // The tip it held is an entry; the commit under it only an ancestor
    // of one (which `reflog_holds` counts).
    assert!(wt.reflog_has_entry(repo.path(), "main", &b).unwrap());
    assert!(!wt.reflog_has_entry(repo.path(), "main", &a).unwrap());
    assert!(wt.reflog_holds(repo.path(), "main", &a).unwrap());
    assert!(wt.reflog_has_entry(repo.path(), "-x", &b).is_err());
}

// ---- restoring an archived task ------------------------------------------

/// A task "settings" with one member per repo name, on branch `feat/settings`,
/// created then archived. Returns the manager, store and repo roots.
fn archived_task(
    root: &Path,
    repos: &[&str],
) -> (Manager<SystemRunner>, TaskStore, Vec<std::path::PathBuf>, String) {
    let roots: Vec<_> = repos.iter().map(|r| root.join(r)).collect();
    for r in &roots {
        init_repo(r);
    }
    let mut manager = Manager::new(
        Registry::new_at(root.join("registry.json")),
        GitWorktrees::new(SystemRunner),
        root.join("worktrees"),
    );
    let mut store = TaskStore::new_at(root.join("tasks.json"));
    let id = create_task(
        &mut manager,
        &mut store,
        CreateTaskRequest {
            name: "Settings".into(),
            slug: "settings".into(),
            home_repo: repos[0].into(),
            members: repos
                .iter()
                .zip(&roots)
                .map(|(repo, path)| CreateTaskMember {
                    repo: (*repo).into(),
                    repo_root: path.clone(),
                    branch: "feat/settings".into(),
                    base_ref: Some("main".into()),
                })
                .collect(),
            created_at: String::new(),
            agent_kind: Default::default(),
        },
    )
    .unwrap();
    archive_task(&mut manager, &mut store, &id, "1796292000").unwrap();
    (manager, store, roots, id)
}

#[test]
fn restore_recreates_the_worktree_at_its_path_on_its_branch() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut manager, mut store, roots, id) = archived_task(tmp.path(), &["a"]);
    let path = tmp.path().join(format!("worktrees/a/{id}"));
    assert!(!path.exists());
    let tip = git_out(&roots[0], &["rev-parse", "feat/settings"]);

    restore_task(&mut manager, &mut store, &id).unwrap();

    assert!(path.join("README.md").exists());
    assert_eq!(git_out(&path, &["rev-parse", "HEAD"]), tip);
    assert_eq!(
        git_out(&path, &["rev-parse", "--abbrev-ref", "HEAD"]).trim(),
        "feat/settings"
    );
    assert!(!manager.registry.get(&format!("a/{id}")).unwrap().archived);
    assert!(!store.get(&id).unwrap().archived);
    let reloaded = Registry::load(tmp.path().join("registry.json")).unwrap();
    assert!(!reloaded.get(&format!("a/{id}")).unwrap().archived);
    assert!(!TaskStore::load(tmp.path().join("tasks.json"))
        .unwrap()
        .get(&id)
        .unwrap()
        .archived);
}

#[test]
fn restore_uses_origin_when_the_local_branch_is_gone() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut manager, mut store, roots, id) = archived_task(tmp.path(), &["a"]);
    let origin = tmp.path().join("origin.git");
    fs::create_dir_all(&origin).unwrap();
    git(&origin, &["init", "--bare", "-b", "main"]);
    git(&roots[0], &["remote", "add", "origin", origin.to_str().unwrap()]);
    git(&roots[0], &["push", "origin", "feat/settings"]);
    let tip = git_out(&roots[0], &["rev-parse", "feat/settings"]);
    git(&roots[0], &["branch", "-D", "feat/settings"]);
    git(&roots[0], &["update-ref", "-d", "refs/remotes/origin/feat/settings"]);

    assert_eq!(
        restore_block(&manager, store.get(&id).unwrap()),
        Some(RestoreBlock::BranchGone("feat/settings".into())),
        "unknown locally until a fetch, so the preflight (no fetch) refuses"
    );
    restore_task(&mut manager, &mut store, &id).unwrap();

    let path = tmp.path().join(format!("worktrees/a/{id}"));
    assert_eq!(git_out(&path, &["rev-parse", "HEAD"]), tip);
    assert!(!store.get(&id).unwrap().archived);
}

#[test]
fn restore_takes_origins_tip_under_a_narrowed_fetch_refspec() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut manager, mut store, roots, id) = archived_task(tmp.path(), &["a"]);
    let repo = &roots[0];
    let origin = tmp.path().join("origin.git");
    fs::create_dir_all(&origin).unwrap();
    git(&origin, &["init", "--bare", "-b", "main"]);
    git(repo, &["remote", "add", "origin", origin.to_str().unwrap()]);
    git(repo, &["push", "origin", "feat/settings"]);
    let stale = git_out(repo, &["rev-parse", "refs/remotes/origin/feat/settings"]);
    // A single-branch clone's refspec: a fetch of feat/settings no longer
    // moves origin/feat/settings.
    git(
        repo,
        &["config", "remote.origin.fetch", "+refs/heads/main:refs/remotes/origin/main"],
    );
    // Origin's branch moves on (pushed from elsewhere).
    git(repo, &["checkout", "-b", "elsewhere", "feat/settings"]);
    commit_file(repo, "later.txt", "later\n", "later");
    git(repo, &["push", "origin", "elsewhere:refs/heads/feat/settings"]);
    let tip = git_out(repo, &["rev-parse", "HEAD"]);
    git(repo, &["checkout", "main"]);
    git(repo, &["branch", "-D", "elsewhere", "feat/settings"]);
    assert_eq!(
        git_out(repo, &["rev-parse", "refs/remotes/origin/feat/settings"]),
        stale
    );

    restore_task(&mut manager, &mut store, &id).unwrap();

    let path = tmp.path().join(format!("worktrees/a/{id}"));
    assert_eq!(git_out(&path, &["rev-parse", "HEAD"]), tip);
}

#[test]
fn restore_block_accepts_a_branch_known_only_as_a_remote_ref() {
    let tmp = tempfile::tempdir().unwrap();
    let (manager, store, roots, id) = archived_task(tmp.path(), &["a"]);
    let origin = tmp.path().join("origin.git");
    fs::create_dir_all(&origin).unwrap();
    git(&origin, &["init", "--bare", "-b", "main"]);
    git(&roots[0], &["remote", "add", "origin", origin.to_str().unwrap()]);
    git(&roots[0], &["push", "origin", "feat/settings"]);
    git(&roots[0], &["branch", "-D", "feat/settings"]);
    assert_eq!(restore_block(&manager, store.get(&id).unwrap()), None);
}

#[test]
fn restore_refuses_when_the_branch_is_gone_everywhere() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut manager, mut store, roots, id) = archived_task(tmp.path(), &["a"]);
    git(&roots[0], &["branch", "-D", "feat/settings"]);
    let path = tmp.path().join(format!("worktrees/a/{id}"));

    let block = restore_block(&manager, store.get(&id).unwrap());
    assert_eq!(block, Some(RestoreBlock::BranchGone("feat/settings".into())));
    assert_eq!(block.unwrap().to_string(), "Its branch feat/settings is gone");

    let err = restore_task(&mut manager, &mut store, &id).unwrap_err();
    assert_eq!(err.to_string(), "Its branch feat/settings is gone");
    assert!(!path.exists());
    assert!(manager.registry.get(&format!("a/{id}")).unwrap().archived);
    assert!(store.get(&id).unwrap().archived);
    assert!(!manager.git().local_branch_exists(&roots[0], "feat/settings"));
}

#[test]
fn restore_refuses_an_existing_path() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut manager, mut store, _roots, id) = archived_task(tmp.path(), &["a"]);
    // Joined part by part: the message shows the path with the platform's
    // own separators.
    let path = tmp.path().join("worktrees").join("a").join(&id);
    fs::create_dir_all(&path).unwrap();
    fs::write(path.join("mine.txt"), "keep\n").unwrap();

    let block = restore_block(&manager, store.get(&id).unwrap()).unwrap();
    assert_eq!(block, RestoreBlock::PathExists(path.clone()));
    assert_eq!(
        block.to_string(),
        format!("Its folder {} already exists", path.display())
    );
    assert!(restore_task(&mut manager, &mut store, &id).is_err());
    assert_eq!(fs::read_to_string(path.join("mine.txt")).unwrap(), "keep\n");
    assert_eq!(fs::read_dir(&path).unwrap().count(), 1);
    assert!(store.get(&id).unwrap().archived);
}

#[test]
fn a_failed_member_rolls_back_the_restored_ones() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut manager, mut store, roots, id) = archived_task(tmp.path(), &["a", "b"]);
    git(&roots[1], &["branch", "-D", "feat/settings"]);
    let first = tmp.path().join(format!("worktrees/a/{id}"));
    let second = tmp.path().join(format!("worktrees/b/{id}"));

    assert!(restore_task(&mut manager, &mut store, &id).is_err());

    assert!(!first.exists(), "the restored member is removed again");
    assert!(!second.exists());
    assert!(manager.registry.get(&format!("a/{id}")).unwrap().archived);
    assert!(manager.registry.get(&format!("b/{id}")).unwrap().archived);
    assert!(store.get(&id).unwrap().archived);
    assert!(manager.git().local_branch_exists(&roots[0], "feat/settings"));
    let reloaded = Registry::load(tmp.path().join("registry.json")).unwrap();
    assert!(reloaded.get(&format!("a/{id}")).unwrap().archived);
}

#[test]
fn a_failed_registry_save_removes_the_restored_worktree() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut manager, mut store, roots, id) = archived_task(tmp.path(), &["a"]);
    // The registry can't be written: its file is now a folder.
    let registry = tmp.path().join("registry.json");
    fs::remove_file(&registry).unwrap();
    fs::create_dir_all(registry.join("in-the-way")).unwrap();
    let path = tmp.path().join(format!("worktrees/a/{id}"));
    let wt = format!("a/{id}");
    manager
        .registry
        .set_archived_at(&wt, Some("1796292000".into()))
        .unwrap();

    assert!(restore_task(&mut manager, &mut store, &id).is_err());

    assert!(!path.exists(), "its own worktree is removed again");
    let entry = manager.registry.get(&wt).unwrap();
    assert!(entry.archived);
    assert_eq!(entry.archived_at.as_deref(), Some("1796292000"));
    assert!(store.get(&id).unwrap().archived);
    assert!(!git_out(&roots[0], &["worktree", "list"]).contains(&id));
    assert_eq!(restore_block(&manager, store.get(&id).unwrap()), None);
}

#[test]
fn archive_stamps_archived_at_and_restore_clears_it() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut manager, mut store, _roots, id) = archived_task(tmp.path(), &["a"]);
    assert_eq!(
        store.get(&id).unwrap().archived_at.as_deref(),
        Some("1796292000")
    );
    restore_task(&mut manager, &mut store, &id).unwrap();
    assert_eq!(store.get(&id).unwrap().archived_at, None);
    let reloaded = TaskStore::load(tmp.path().join("tasks.json")).unwrap();
    assert_eq!(reloaded.get(&id).unwrap().archived_at, None);
}

#[test]
fn old_task_files_load_without_archived_at() {
    let tmp = tempfile::tempdir().unwrap();
    let (_manager, store, _roots, id) = archived_task(tmp.path(), &["a"]);
    let path = tmp.path().join("tasks.json");
    let mut json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    let removed = json["tasks"][0].as_object_mut().unwrap().remove("archived_at");
    assert!(removed.is_some(), "the field is written");
    fs::write(&path, json.to_string()).unwrap();
    let loaded = TaskStore::load(&path).unwrap();
    let task = loaded.get(&id).unwrap();
    assert!(task.archived);
    assert_eq!(task.archived_at, None);
    drop(store);
}

/// Runs git for real but fails every `worktree remove`, to break a rollback.
struct FailRemove;

impl worktrees::CommandRunner for FailRemove {
    fn run(
        &self,
        cwd: Option<&Path>,
        program: &str,
        args: &[&str],
    ) -> std::io::Result<worktrees::CommandOutput> {
        if args.starts_with(&["worktree", "remove"]) {
            return Ok(worktrees::CommandOutput {
                status: Some(1),
                stdout: String::new(),
                stderr: "simulated remove failure".into(),
            });
        }
        SystemRunner.run(cwd, program, args)
    }
}

#[test]
fn a_failed_rollback_is_reported_with_the_first_error() {
    let tmp = tempfile::tempdir().unwrap();
    let (_m, mut store, roots, id) = archived_task(tmp.path(), &["a", "b"]);
    git(&roots[1], &["branch", "-D", "feat/settings"]);
    let mut manager = Manager::new(
        Registry::load(tmp.path().join("registry.json")).unwrap(),
        GitWorktrees::new(FailRemove),
        tmp.path().join("worktrees"),
    );

    let err = restore_task(&mut manager, &mut store, &id)
        .unwrap_err()
        .to_string();

    assert!(err.starts_with("Its branch feat/settings is gone"), "{err}");
    assert!(
        err.contains(&format!("rollback of a/{id} failed")) && err.contains("simulated remove"),
        "{err}"
    );
    assert!(store.get(&id).unwrap().archived);
}

#[test]
fn an_unreachable_origin_is_not_reported_as_a_gone_branch() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut manager, mut store, roots, id) = archived_task(tmp.path(), &["a"]);
    git(&roots[0], &["branch", "-D", "feat/settings"]);
    let missing = tmp.path().join("nowhere.git");
    git(&roots[0], &["remote", "add", "origin", missing.to_str().unwrap()]);

    let err = restore_task(&mut manager, &mut store, &id)
        .unwrap_err()
        .to_string();

    assert!(!err.contains("is gone"), "{err}");
    assert!(store.get(&id).unwrap().archived);
    assert!(!tmp.path().join(format!("worktrees/a/{id}")).exists());
}

#[test]
fn a_reachable_origin_without_the_branch_is_a_gone_branch() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut manager, mut store, roots, id) = archived_task(tmp.path(), &["a"]);
    git(&roots[0], &["branch", "-D", "feat/settings"]);
    let origin = tmp.path().join("origin.git");
    fs::create_dir_all(&origin).unwrap();
    git(&origin, &["init", "--bare", "-b", "main"]);
    git(&roots[0], &["remote", "add", "origin", origin.to_str().unwrap()]);

    let err = restore_task(&mut manager, &mut store, &id).unwrap_err();
    assert_eq!(err.to_string(), "Its branch feat/settings is gone");
}

/// A plain worktree (no task), archived: the same restore checks as a task's
/// member, then `Manager::restore` brings it back.
#[test]
fn an_archived_plain_worktree_has_the_same_restore_checks() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("app");
    init_repo(&repo);
    let mut manager = Manager::new(
        Registry::new_at(tmp.path().join("registry.json")),
        GitWorktrees::new(SystemRunner),
        tmp.path().join("worktrees"),
    );
    let id = manager
        .create(CreateRequest {
            repo: "app".into(),
            repo_root: repo.clone(),
            task_slug: "x".into(),
            branch: "feat/x".into(),
            base_ref: Some("main".into()),
            created_at: "100".into(),
            agent_kind: Default::default(),
        })
        .unwrap();
    let entry = |m: &Manager<SystemRunner>| m.registry.get(&id).unwrap().clone();
    assert_eq!(worktree_restore_block(&manager, &entry(&manager)), None, "active: nothing to restore");
    manager.archive(&id).unwrap();
    assert_eq!(worktree_restore_block(&manager, &entry(&manager)), None);

    let path = entry(&manager).path;
    fs::create_dir_all(&path).unwrap();
    assert_eq!(
        worktree_restore_block(&manager, &entry(&manager)),
        Some(RestoreBlock::PathExists(path.clone()))
    );
    fs::remove_dir(&path).unwrap();

    git(&repo, &["branch", "-m", "feat/x", "feat/y"]);
    assert_eq!(
        worktree_restore_block(&manager, &entry(&manager)),
        Some(RestoreBlock::BranchGone("feat/x".into()))
    );
    git(&repo, &["branch", "-m", "feat/y", "feat/x"]);

    manager.restore(&id).unwrap();
    assert!(path.join("README.md").exists());
    assert!(!entry(&manager).archived);
}
