//! Real git in temporary repos, each with a local folder as its remote. The user's git config is
//! left out (`command::without_user_config`).

use std::fs;
use std::process::{Command, Stdio};
use std::time::Instant;

use uuid::Uuid;

use super::*;
use crate::tracker::Doc;

const ID: &str = "k3f9x2";
const BASE: &str = "wolf/k3f9x2/fix-it";

/// A temporary folder with `repos/<name>`, `remotes/<name>.git` and the worktrees root `w`.
pub(crate) struct Sandbox(pub(crate) PathBuf);

impl Drop for Sandbox {
    fn drop(&mut self) {
        // A program just killed may hold its folder for a moment.
        for _ in 0..100 {
            if fs::remove_dir_all(&self.0).is_ok() || !self.0.exists() {
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Sandbox {
    pub(crate) fn new() -> Sandbox {
        // A space, as in many user names.
        let dir = std::env::temp_dir().join(format!("wi-test git-{}", Uuid::new_v4()));
        fs::create_dir_all(dir.join("remotes")).unwrap();
        Sandbox(dir)
    }

    pub(crate) fn repo(&self, name: &str) -> PathBuf {
        self.0.join("repos").join(name)
    }

    fn remote(&self, name: &str) -> PathBuf {
        self.0.join("remotes").join(format!("{name}.git"))
    }

    fn worktree(&self, name: &str) -> PathBuf {
        self.0.join("w/proj/fix-it").join(name)
    }

    /// A repo with one commit on `branch` and no remote.
    fn local(&self, name: &str, branch: &str) -> PathBuf {
        let repo = self.repo(name);
        fs::create_dir_all(&repo).unwrap();
        run(&repo, &["init", "--quiet", "-b", branch]);
        commit(&repo, "a.txt", "one");
        repo
    }

    /// A repo cloned from a remote whose default branch is `main`, and which has since moved on
    /// by the commit "two".
    pub(crate) fn clone(&self, name: &str) -> PathBuf {
        let (repo, remote) = (self.repo(name), self.remote(name));
        fs::create_dir_all(&remote).unwrap();
        run(&remote, &["init", "--quiet", "--bare", "-b", "main"]);
        let history = "\
            commit refs/heads/main\ncommitter T <t@example.com> 1700000000 +0000\n\
            data 3\none\nM 100644 inline a.txt\ndata 3\none\n\
            commit refs/next\ncommitter T <t@example.com> 1700000001 +0000\n\
            data 3\ntwo\nfrom refs/heads/main\n\n";
        let script = self.0.join("history");
        fs::write(&script, history).unwrap();
        let mut import = command_in(&remote, &["fast-import", "--quiet"]);
        import.stdin(fs::File::open(&script).unwrap());
        assert!(import.status().unwrap().success());
        run(&self.0, &["clone", "--quiet", &text(&remote), &text(&repo)]);
        run(&remote, &["update-ref", "refs/heads/main", "refs/next"]);
        repo
    }

    fn request(&self, names: &[&str]) -> Request {
        Request {
            root: self.0.join("w"),
            branch_prefix: "wolf/".into(),
            project: "proj".into(),
            task_id: ID.into(),
            task: "fix-it".into(),
            repos: names
                .iter()
                .map(|name| RepoSource {
                    name: name.to_string(),
                    checkout: Some(self.repo(name)),
                })
                .collect(),
        }
    }

    fn ensure(&self, names: &[&str]) -> Vec<Outcome> {
        finish(self.request(names), limits())
    }

    fn one(&self, name: &str) -> Worktree {
        self.ensure(&[name]).remove(0).result.unwrap()
    }

    fn refused(&self, name: &str) -> String {
        self.ensure(&[name]).remove(0).result.unwrap_err()
    }
}

fn limits() -> Limits {
    Limits {
        wait: Duration::from_secs(20),
        ..Limits::default()
    }
}

/// Run a request to its end, polling as the event loop does.
fn finish(request: Request, limits: Limits) -> Vec<Outcome> {
    let mut job = Job::with_limits(request, limits);
    let start = Instant::now();
    while !job.is_done() {
        assert!(start.elapsed() < Duration::from_secs(90), "stuck");
        if !job.poll() {
            thread::sleep(Duration::from_millis(5));
        }
    }
    job.outcomes().cloned().collect()
}

pub(crate) fn text(path: &Path) -> String {
    path.to_str().unwrap().replace('\\', "/")
}

fn git_in(dir: &Path, args: &[&str]) -> std::process::Output {
    command_in(dir, args).output().unwrap()
}

fn command_in(dir: &Path, args: &[&str]) -> Command {
    let mut command = Command::new("git");
    command.arg("-C").arg(dir);
    // Left running, it would keep the folder from being removed.
    command.args(["-c", "gc.auto=0", "-c", "maintenance.auto=false"]);
    command.args(args);
    for who in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{who}_NAME"), "Test");
        command.env(format!("GIT_{who}_EMAIL"), "test@example.com");
    }
    command::without_user_config(&mut command);
    command
}

pub(crate) fn run(dir: &Path, args: &[&str]) -> String {
    let out = git_in(dir, args);
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "git {args:?}: {error}");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

fn commit(dir: &Path, file: &str, message: &str) {
    fs::write(dir.join(file), message).unwrap();
    run(dir, &["add", file]);
    run(dir, &["commit", "--quiet", "-m", message]);
}

fn subject(dir: &Path) -> String {
    run(dir, &["log", "-1", "--format=%s"])
}

#[test]
fn new_worktrees_start_from_the_remotes_default_branch_as_it_is_now() {
    let sandbox = Sandbox::new();
    sandbox.clone("one");
    sandbox.clone("two");
    // Not what the main checkout has.
    run(
        &sandbox.repo("one"),
        &["checkout", "--quiet", "-b", "other"],
    );
    commit(&sandbox.repo("one"), "b.txt", "mine");

    let outcomes = sandbox.ensure(&["one", "two"]);
    for (outcome, name) in outcomes.iter().zip(["one", "two"]) {
        assert_eq!(outcome.repo, name);
        assert_eq!(outcome.notices(), [""; 0]);
        let worktree = outcome.result.as_ref().unwrap();
        assert_eq!(worktree.path, sandbox.worktree(name));
        assert_eq!(worktree.branch.as_deref(), Some(BASE));
        assert_eq!(worktree.how, How::Created);
        assert_eq!(subject(&worktree.path), "two");
        assert_eq!(
            run(&worktree.path, &["symbolic-ref", "--short", "HEAD"]),
            BASE
        );
        // A plain `git push` must not go to main.
        let upstream = git_in(&worktree.path, &["rev-parse", "@{upstream}"]);
        assert!(!upstream.status.success());
    }
    assert_eq!(subject(&sandbox.repo("one")), "mine");
}

#[test]
fn a_worktree_is_reused_as_it_is() {
    let sandbox = Sandbox::new();
    let repo = sandbox.clone("one");
    let path = sandbox.one("one").path;
    fs::write(path.join("a.txt"), "unsaved work").unwrap();
    // Reusing needs neither the remote nor a time limit.
    fs::remove_dir_all(sandbox.remote("one")).unwrap();

    let again = sandbox.one("one");
    assert_eq!(
        (again.how, again.branch.as_deref()),
        (How::Reused, Some(BASE))
    );
    assert!(again.notes.is_empty());

    // The user may switch it to any branch, or none.
    run(&path, &["checkout", "--quiet", "-b", "experiment"]);
    let again = sandbox.one("one");
    assert_eq!(again.how, How::Reused);
    assert_eq!(again.branch.as_deref(), Some("experiment"));
    run(&path, &["checkout", "--quiet", "--detach"]);
    assert_eq!(sandbox.one("one").branch, None);
    assert_eq!(
        fs::read_to_string(path.join("a.txt")).unwrap(),
        "unsaved work"
    );
    assert_eq!(run(&repo, &["worktree", "list"]).lines().count(), 2);
}

#[test]
fn a_repo_that_fails_leaves_the_others_alone() {
    let sandbox = Sandbox::new();
    sandbox.clone("good");
    fs::create_dir_all(sandbox.repo("plain")).unwrap();
    fs::create_dir_all(sandbox.repo("good").join("sub")).unwrap();
    let mut request = sandbox.request(&["missing", "plain", "good/sub", "good", "x", "y"]);
    request.repos[2].name = "sub".into();
    request.repos[4].checkout = None;
    request.repos[5].checkout = Some("repos/good".into());
    request.repos.push(RepoSource {
        name: "..".into(),
        checkout: Some(sandbox.repo("good")),
    });

    let outcomes = finish(request, limits());
    for (outcome, want) in outcomes.iter().zip([
        "missing: its main checkout",
        "plain: its main checkout",
        "sub: its main checkout",
        "",
        "x: PROJECT.md gives no path",
        "y: the path of its main checkout",
        "..: \"..\" can't be the name",
    ]) {
        let notices = outcome.notices();
        if want.is_empty() {
            assert!(outcome.result.is_ok() && notices.is_empty(), "{notices:?}");
        } else {
            assert_eq!(notices.len(), 1);
            assert!(notices[0].starts_with(want), "{notices:?}");
            assert!(!notices[0].contains('\n'));
        }
    }
    let there = fs::read_dir(sandbox.0.join("w/proj/fix-it")).unwrap();
    assert_eq!(there.count(), 1);
}

#[test]
fn a_name_taken_in_one_repo_is_used_in_none() {
    let sandbox = Sandbox::new();
    for name in ["one", "two", "three"] {
        sandbox.clone(name);
    }
    // The task's branch is in a worktree elsewhere, and there is a branch below the next name.
    let elsewhere = text(&sandbox.0.join("elsewhere"));
    run(
        &sandbox.repo("two"),
        &["worktree", "add", "--quiet", "-b", BASE, &elsewhere],
    );
    run(&sandbox.repo("one"), &["branch", &format!("{BASE}-2/x")]);
    let third = format!("{BASE}-3");

    let outcomes = sandbox.ensure(&["one", "two"]);
    for outcome in &outcomes {
        let worktree = outcome.result.as_ref().unwrap();
        assert_eq!(worktree.branch.as_deref(), Some(&*third));
        assert_eq!(subject(&worktree.path), "two");
    }
    let notices = outcomes[1].notices();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].starts_with(&format!("two: the branch {BASE} is checked out in ")));
    assert!(notices[0].ends_with(&format!("so the task is on {third}")));

    // A repo added to the task later follows the others.
    let outcomes = sandbox.ensure(&["three", "one", "two"]);
    let branches: Vec<_> = outcomes
        .iter()
        .map(|o| o.result.as_ref().unwrap())
        .map(|w| (w.how, w.branch.as_deref().unwrap()))
        .collect();
    let third = &*third;
    assert_eq!(
        branches,
        [
            (How::Created, third),
            (How::Reused, third),
            (How::Reused, third)
        ]
    );
}

#[test]
fn a_task_open_in_the_main_checkout_is_left_to_the_user() {
    let sandbox = Sandbox::new();
    sandbox.clone("one");
    let two = sandbox.clone("two");
    run(&two, &["checkout", "--quiet", "-b", BASE]);
    commit(&two, "work.txt", "work");

    let outcomes = sandbox.ensure(&["one", "two"]);
    let one = outcomes[0].result.as_ref().unwrap();
    assert_eq!(one.branch.as_deref(), Some(BASE), "the others go on");
    let why = outcomes[1].result.as_ref().unwrap_err();
    assert!(why.contains(BASE) && why.contains("main checkout"), "{why}");
    assert!(!sandbox.worktree("two").exists());

    // Once the user has switched away, the work is picked up.
    run(&two, &["checkout", "--quiet", "main"]);
    let worktree = sandbox.one("two");
    assert_eq!(worktree.how, How::PickedUp);
    assert_eq!(worktree.branch.as_deref(), Some(BASE));
    assert_eq!(subject(&worktree.path), "work");
}

#[test]
fn the_tasks_own_branch_is_picked_up_after_its_worktree_was_deleted() {
    let sandbox = Sandbox::new();
    let repo = sandbox.clone("one");
    let path = sandbox.one("one").path;
    commit(&path, "work.txt", "work");
    // Git still has the worktree on record.
    fs::remove_dir_all(&path).unwrap();
    let again = sandbox.one("one");
    assert_eq!(
        (again.how, again.branch.as_deref()),
        (How::PickedUp, Some(BASE))
    );
    assert_eq!(again.notes.len(), 1);
    assert_eq!(subject(&path), "work");

    // And removed as git wants it, with an empty folder left behind.
    run(&repo, &["worktree", "remove", &text(&path)]);
    fs::create_dir_all(&path).unwrap();
    assert_eq!(sandbox.one("one").how, How::PickedUp);
    assert_eq!(subject(&path), "work");

    // The same with the empty folder still on record.
    fs::remove_dir_all(&path).unwrap();
    fs::create_dir_all(&path).unwrap();
    assert_eq!(sandbox.one("one").how, How::PickedUp);
    assert_eq!(subject(&path), "work");
}

#[test]
fn a_record_that_may_be_all_that_leads_to_commits_is_kept() {
    let sandbox = Sandbox::new();
    let repo = sandbox.clone("one");
    let path = sandbox.one("one").path;
    run(&path, &["checkout", "--quiet", "--detach"]);
    fs::remove_dir_all(&path).unwrap();
    // On a commit that a branch has as well, nothing can be lost.
    assert_eq!(sandbox.one("one").how, How::PickedUp);

    run(&path, &["checkout", "--quiet", "--detach"]);
    commit(&path, "work.txt", "work");
    let head = run(&path, &["rev-parse", "HEAD"]);
    fs::remove_dir_all(&path).unwrap();
    let why = sandbox.refused("one");
    assert!(why.contains(&head), "{why}");
    assert!(run(&repo, &["worktree", "list", "--porcelain"]).contains(&head));

    // Nor is a record dropped that the user locked.
    run(&repo, &["branch", "rescued", &head]);
    run(&repo, &["worktree", "lock", &text(&path)]);
    let why = sandbox.refused("one");
    assert!(why.contains("lock"), "{why}");
}

#[test]
fn whatever_is_in_the_way_stays() {
    let sandbox = Sandbox::new();
    sandbox.clone("one");
    sandbox.clone("two");
    let path = sandbox.worktree("one");
    fs::create_dir_all(&path).unwrap();
    fs::write(path.join("notes.txt"), "mine").unwrap();
    assert!(sandbox.refused("one").contains("isn't a git worktree"));
    assert_eq!(fs::read_to_string(path.join("notes.txt")).unwrap(), "mine");

    fs::write(path.join(".git"), "gitdir: /nowhere").unwrap();
    assert!(sandbox.refused("one").contains("git worktree repair"));

    fs::remove_dir_all(&path).unwrap();
    fs::write(&path, "a file").unwrap();
    assert!(sandbox.refused("one").contains("isn't a folder"));
    assert_eq!(fs::read_to_string(&path).unwrap(), "a file");

    fs::remove_file(&path).unwrap();
    let two = sandbox.repo("two");
    run(&two, &["worktree", "add", "--quiet", &text(&path)]);
    assert!(sandbox.refused("one").contains("belongs to another repo"));

    // No branch is left over from the attempts.
    let branches = run(
        &sandbox.repo("one"),
        &["branch", "--format=%(refname:short)"],
    );
    assert_eq!(branches, "main");
}

#[test]
fn the_default_branch_is_origins_head_or_else_main() {
    let sandbox = Sandbox::new();
    let repo = sandbox.clone("no-head");
    run(&repo, &["remote", "set-head", "origin", "--delete"]);
    let worktree = sandbox.one("no-head");
    assert_eq!(subject(&worktree.path), "two");
    assert!(worktree.notes.is_empty());

    let repo = sandbox.clone("develop");
    run(&sandbox.remote("develop"), &["branch", "develop", "main"]);
    run(&repo, &["fetch", "--quiet"]);
    run(&repo, &["remote", "set-head", "origin", "develop"]);
    let tree = run(&repo, &["rev-parse", "HEAD^{tree}"]);
    let remote = sandbox.remote("develop");
    let three = run(
        &remote,
        &["commit-tree", &tree, "-p", "main", "-m", "three"],
    );
    run(&remote, &["update-ref", "refs/heads/develop", &three]);
    assert_eq!(subject(&sandbox.one("develop").path), "three");

    sandbox.local("no-remote", "main");
    let worktree = sandbox.one("no-remote");
    assert_eq!(subject(&worktree.path), "one");
    assert_eq!(
        worktree.notes,
        [format!(
            "there is no remote called origin, so {BASE} starts from the local main"
        )]
    );

    sandbox.local("no-main", "trunk");
    let why = sandbox.refused("no-main");
    assert!(
        why.starts_with("there is no main branch to start from"),
        "{why}"
    );
}

#[test]
fn without_the_remote_it_starts_from_what_was_last_fetched() {
    let sandbox = Sandbox::new();
    sandbox.clone("one");
    fs::remove_dir_all(sandbox.remote("one")).unwrap();
    let worktree = sandbox.one("one");
    assert_eq!(worktree.how, How::Created);
    assert_eq!(subject(&worktree.path), "one");
    let [note] = &worktree.notes[..] else {
        panic!("{:?}", worktree.notes)
    };
    assert!(note.starts_with("main couldn't be fetched ("), "{note}");
    assert!(note.ends_with("starts from main as last fetched"), "{note}");
}

#[test]
fn a_fetch_that_hangs_is_ended_with_everything_it_started() {
    let sandbox = Sandbox::new();
    let repo = sandbox.clone("one");
    let beat = sandbox.0.join("beat");
    // Git runs this through a shell, in place of the remote's side. Ends by itself if missed.
    let hang = format!(
        "for i in $(seq 100); do echo x >> '{}'; sleep 0.1; done #",
        text(&beat)
    );
    run(&repo, &["config", "remote.origin.uploadpack", &hang]);
    let limits = Limits {
        fetch: Duration::from_secs(2),
        ..limits()
    };

    let start = Instant::now();
    let worktree = finish(sandbox.request(&["one"]), limits)
        .remove(0)
        .result
        .unwrap();
    assert!(start.elapsed() < Duration::from_secs(9));
    assert_eq!(subject(&worktree.path), "one");
    assert!(
        worktree.notes[0].contains("no answer within 2s"),
        "{:?}",
        worktree.notes
    );

    let beats = || fs::metadata(&beat).expect("the remote's side ran").len();
    let before = beats();
    thread::sleep(Duration::from_millis(500));
    assert_eq!(beats(), before, "the remote's side is still running");
}

#[test]
fn a_branch_pushed_from_another_machine_is_picked_up() {
    let sandbox = Sandbox::new();
    let repo = sandbox.clone("one");
    let remote = sandbox.remote("one");
    run(&remote, &["branch", BASE, "main~1"]);
    run(&repo, &["fetch", "--quiet"]);
    let worktree = sandbox.one("one");
    assert_eq!(worktree.how, How::PickedUp);
    assert_eq!(subject(&worktree.path), "one");
    let upstream = run(
        &worktree.path,
        &["rev-parse", "--abbrev-ref", "@{upstream}"],
    );
    assert_eq!(upstream, format!("origin/{BASE}"));
}

#[test]
fn a_renamed_task_is_told_of_its_earlier_branch() {
    let sandbox = Sandbox::new();
    let repo = sandbox.clone("one");
    run(&repo, &["branch", "wolf/k3f9x2/old-name"]);
    // Another task's.
    run(&repo, &["branch", "wolf/k3f9x22/other"]);
    let worktree = sandbox.one("one");
    assert_eq!(worktree.how, How::Created);
    assert_eq!(
        worktree.notes,
        [format!(
            "{BASE} is new; the task also has wolf/k3f9x2/old-name"
        )]
    );
}

#[test]
fn two_instances_at_once_share_the_worktree() {
    let sandbox = Sandbox::new();
    sandbox.clone("one");
    sandbox.clone("two");
    let request = sandbox.request(&["one", "two"]);
    let outcomes = in_parallel(&[(); 3], |()| finish(request.clone(), limits()));
    for repo in 0..2 {
        let worktrees: Vec<_> = outcomes
            .iter()
            .map(|o| o[repo].result.as_ref().unwrap())
            .collect();
        assert!(worktrees.iter().all(|w| w.branch.as_deref() == Some(BASE)));
        assert!(
            worktrees.iter().all(|w| w.notes.is_empty()),
            "{worktrees:?}"
        );
        let created = worktrees.iter().filter(|w| w.how == How::Created);
        assert_eq!(created.count(), 1);
    }
}

#[test]
fn a_worktree_is_used_even_if_a_hook_fails_after_it_was_made() {
    let sandbox = Sandbox::new();
    let repo = sandbox.clone("one");
    let hook = repo.join(".git/hooks/post-checkout");
    fs::create_dir_all(hook.parent().unwrap()).unwrap();
    // Copying keeps the mode, so that the hook is executable without asking which platform this is.
    fs::copy(executable_template(&repo), &hook).unwrap();
    fs::write(&hook, "#!/bin/sh\necho hook says no >&2\nexit 1\n").unwrap();
    let worktree = sandbox.one("one");
    assert_eq!(subject(&worktree.path), "two");
    assert_eq!(worktree.notes, ["git reported a problem: hook says no"]);
}

/// A sample hook git put there on `init`.
fn executable_template(repo: &Path) -> PathBuf {
    repo.join(".git/hooks/pre-commit.sample")
}

#[test]
fn an_unfinished_worktree_is_waited_for_but_not_for_ever() {
    let sandbox = Sandbox::new();
    let repo = sandbox.clone("one");
    sandbox.one("one");
    // As git leaves it while checking out.
    let git_dir = repo.join(".git/worktrees/one");
    fs::write(git_dir.join("locked"), "initializing").unwrap();
    fs::rename(git_dir.join("index"), git_dir.join("index.lock")).unwrap();
    let short = Limits {
        wait: Duration::from_millis(200),
        ..limits()
    };
    let outcome = finish(sandbox.request(&["one"]), short).remove(0);
    let why = outcome.result.unwrap_err();
    assert!(why.contains("is unfinished"), "{why}");

    thread::scope(|scope| {
        scope.spawn(|| {
            thread::sleep(Duration::from_millis(300));
            fs::rename(git_dir.join("index.lock"), git_dir.join("index")).unwrap();
        });
        assert_eq!(sandbox.one("one").how, How::Reused);
    });
}

/// Runs itself again as the `wi` that quits.
#[test]
fn a_checkout_under_way_finishes_after_wi_quits() {
    const QUITTER: &str = "WI_TEST_QUITTER";
    if let Some(dir) = std::env::var_os(QUITTER) {
        let sandbox = std::mem::ManuallyDrop::new(Sandbox(dir.into()));
        let _job = Job::with_limits(sandbox.request(&["one"]), limits());
        let start = Instant::now();
        while !sandbox.0.join("filtering").exists() {
            assert!(start.elapsed() < Duration::from_secs(60), "never got there");
            thread::sleep(Duration::from_millis(10));
        }
        std::process::exit(0);
    }

    let sandbox = Sandbox::new();
    let repo = sandbox.clone("one");
    let slow = format!(
        "echo x > '{}'; sleep 1; cat",
        text(&sandbox.0.join("filtering"))
    );
    run(&repo, &["config", "filter.slow.smudge", &slow]);
    fs::create_dir_all(repo.join(".git/info")).unwrap();
    fs::write(repo.join(".git/info/attributes"), "* filter=slow\n").unwrap();

    let status = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "git::tests::a_checkout_under_way_finishes_after_wi_quits",
        ])
        .env(QUITTER, &sandbox.0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    let index = repo.join(".git/worktrees/one/index");
    assert!(!index.exists(), "the checkout was over before wi quit");

    let worktree = sandbox.one("one");
    assert_eq!(worktree.how, How::Reused);
    assert_eq!(
        fs::read_to_string(worktree.path.join("a.txt")).unwrap(),
        "one"
    );
    assert_eq!(run(&worktree.path, &["status", "--porcelain"]), "");
}

#[test]
fn what_is_wrong_for_all_repos_is_said_for_each() {
    let sandbox = Sandbox::new();
    let mut request = sandbox.request(&["one", "two"]);
    request.branch_prefix = "bad prefix/".into();
    for outcome in finish(request, limits()) {
        let why = outcome.result.unwrap_err();
        assert!(why.contains("not a valid branch name"), "{why}");
    }
    let mut request = sandbox.request(&["one", "two"]);
    request.root = "w".into();
    for outcome in finish(request, limits()) {
        assert!(outcome.result.unwrap_err().contains("isn't a full path"));
    }
    assert!(!sandbox.0.join("w").exists());
}

#[test]
fn a_job_without_repos_is_done_and_one_that_breaks_says_so() {
    let sandbox = Sandbox::new();
    assert!(Job::start(sandbox.request(&[])).is_done());

    let (_, results) = mpsc::channel();
    let mut job = Job {
        names: vec!["one".into()],
        outcomes: vec![None],
        results,
    };
    assert!(!job.is_done());
    assert!(job.poll());
    assert!(job.is_done());
    assert!(!job.poll());
    assert!(job.outcomes().next().unwrap().result.is_err());
}

#[test]
fn a_request_takes_the_checkouts_from_the_project() {
    let task = Task {
        slug: "fix-it".into(),
        path: PathBuf::new(),
        doc: Doc::parse(b"---\nid: k3f9x2\nrepos:\n  - a\n  - b\n  - a\n---\n# T\n"),
    };
    let mut project = Project {
        slug: "proj".into(),
        path: PathBuf::new(),
        has_file: true,
        doc: Doc::parse(b"---\nrepos:\n  - c: /c\n  - a: ~/a\n---\n# P\n"),
        tasks: Vec::new(),
    };
    let request = Request::new(Path::new("/w"), "wolf/", &project, &task).unwrap();
    let source = |name: &str, checkout| RepoSource {
        name: name.into(),
        checkout,
    };
    assert_eq!(
        request.repos,
        [source("a", Some(expand_path("~/a"))), source("b", None)]
    );
    assert_eq!(request.folder(), Path::new("/w/proj/fix-it"));

    project.tasks.push(Task {
        doc: Doc::default(),
        ..task
    });
    assert_eq!(
        Request::new(Path::new("/w"), "wolf/", &project, &project.tasks[0]),
        None
    );
}

#[test]
fn slugs_become_valid_branch_names() {
    for (slug, want) in [
        ("fix-the-thing-2", "fix-the-thing-2"),
        ("My task: part?", "My-task--part"),
        ("v1.2..3", "v1.2.3"),
        (".hidden.", "hidden"),
        ("x.lock", "x-lock"),
        ("a@{b", "a@-b"),
        ("größe", "größe"),
        ("...", "task"),
    ] {
        assert_eq!(branch_part(slug), want, "{slug}");
        let name = format!("wolf/x/{want}");
        run(
            &std::env::temp_dir(),
            &["check-ref-format", "--branch", &name],
        );
    }
}

#[test]
fn numbered_names() {
    let sandbox = Sandbox::new();
    let names = Names::new(&sandbox.request(&[]));
    assert_eq!(names.numbered(1), BASE);
    assert_eq!(names.numbered(2), format!("{BASE}-2"));
    for (rest, want) in [
        ("", true),
        ("-2", true),
        ("-10", true),
        ("-1", false),
        ("-02", false),
        ("-x", false),
        ("er", false),
    ] {
        assert_eq!(names.is_numbered(&format!("{BASE}{rest}")), want, "{rest}");
    }
}

#[test]
fn folder_names() {
    for name in [
        "kroak-time-pro",
        "a.b",
        "x y",
        ".github",
        "größe",
        "console",
    ] {
        assert!(is_folder_name(name), "{name}");
    }
    for name in [
        "", ".", "..", "a/b", "a\\b", "C:", "nul", "CON.txt", "a.", "a ", ".git",
    ] {
        assert!(!is_folder_name(name), "{name}");
    }
}
