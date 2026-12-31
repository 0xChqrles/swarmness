//! The versions of a goal's project and the home of a goal
//! (`docs/spec/instruments.md`).

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

use hx_adapters::activity::Changed;
use hx_bench::goal::{find_goal, start_goal};
use hx_bench::versions::{project_of, what_it_starts_from, HandedOver, Kept, Versions};
use hx_core::keeper::{tasks, versions, GoalFile, GOAL};
use hx_core::{close_charter, load_charter, CharterState, Ledger};
use tempfile::TempDir;

/// A root for hx and a project beside it.
struct Place {
    dir: TempDir,
}

impl Place {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        for folder in ["root", "shop"] {
            fs::create_dir(dir.path().join(folder)).unwrap();
        }
        Self { dir }
    }

    /// With git and one commit of `files`.
    fn with_commit(files: &[(&str, &str)]) -> Self {
        let place = Self::new();
        place.git(&["init", "-q", "-b", "main"]);
        place.commit(files);
        place
    }

    fn path(&self, name: &str) -> PathBuf {
        fs::canonicalize(self.dir.path()).unwrap().join(name)
    }

    fn root(&self) -> PathBuf {
        self.path("root")
    }

    fn project(&self) -> PathBuf {
        self.path("shop")
    }

    fn commit(&self, files: &[(&str, &str)]) {
        write(&self.project(), files);
        self.git(&["add", "-A"]);
        self.git(&["commit", "-qm", "work"]);
    }

    fn git(&self, args: &[&str]) -> String {
        git_in(&self.project(), args)
    }

    fn start(&self) -> (PathBuf, Versions) {
        let home = start_goal(&self.root(), &self.project(), "Export as CSV, please").unwrap();
        let versions = Versions::open(&home);
        (home, versions)
    }
}

fn git_in(folder: &Path, args: &[&str]) -> String {
    let out = Command::new("/usr/bin/git")
        .arg("-C")
        .arg(folder)
        .args(["-c", "user.name=o", "-c", "user.email=o@localhost"])
        // Else a commit leaves git at work in the background, and its lock comes and goes.
        .args(["-c", "gc.auto=0", "-c", "maintenance.auto=false"])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env_remove("GIT_DIR")
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "git {args:?}: {said}");
    String::from_utf8_lossy(&out.stdout).trim_end().to_string()
}

fn write(folder: &Path, files: &[(&str, &str)]) {
    for (name, text) in files {
        let path = folder.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
}

/// Every file and link below `folder`, `.git` too: its mode and its content.
fn all_in(folder: &Path) -> BTreeMap<PathBuf, (u32, Vec<u8>)> {
    let mut all = BTreeMap::new();
    let mut open = vec![folder.to_path_buf()];
    while let Some(dir) = open.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let meta = fs::symlink_metadata(&path).unwrap();
            let content = if meta.is_symlink() {
                let to = fs::read_link(&path).unwrap();
                to.to_string_lossy().into_owned().into_bytes()
            } else if meta.is_dir() {
                open.push(path.clone());
                Vec::new()
            } else {
                fs::read(&path).unwrap()
            };
            all.insert(path, (meta.permissions().mode(), content));
        }
    }
    all
}

/// Keeps `folder`, a copy of the start, as version `id`.
fn keep(v: &Versions, folder: &Path, last: Option<&str>, id: &str) -> Kept {
    v.keep(folder, "t0", last, id, "Done").unwrap()
}

/// The names of what is in a version.
fn kept_names(home: &Path, id: &str) -> Vec<String> {
    let tag = format!("hx/{id}");
    let names = git_in(
        &home.join("versions.git"),
        &["ls-tree", "-r", "--name-only", &tag],
    );
    names.lines().map(str::to_string).collect()
}

#[test]
fn a_project_with_everything_that_hurts_goes_in_and_comes_back() {
    let place = Place::with_commit(&[
        ("app.py", "one\n"),
        ("brief.md", "a name that the bench keeps for itself\n"),
        ("ask/x", "another\n"),
        ("tests/t.py", "left out of releases\n"),
        (".gitattributes", "tests export-ignore\n"),
        (".gitignore", "build/\n"),
    ]);
    symlink("app.py", place.project().join("link.py")).unwrap();
    place.commit(&[]);
    write(
        &place.project(),
        &[("app.py", "changed\n"), ("new/n", "n\n")],
    );
    let (before, status) = (
        all_in(&place.project()),
        place.git(&["status", "--porcelain"]),
    );

    let (home, v) = place.start();
    let head = place.git(&["rev-parse", "HEAD"]);
    let goal: GoalFile =
        serde_json::from_slice(&fs::read(home.join("goal.json")).unwrap()).unwrap();
    assert_eq!(goal.project, place.project());
    let l = Ledger::open(&home).unwrap();
    let start = versions(&l).unwrap().remove(0);
    assert_eq!((&start.commit, &start.from), (&head, &None));
    assert_eq!(start.left_out, ["app.py", "new/"]);
    let names = kept_names(&home, "t0");
    for name in ["app.py", "brief.md", "ask/x", "tests/t.py", "link.py"] {
        assert!(names.iter().any(|n| n == name), "{name} in {names:?}");
    }

    // A worker's copy: a repository of its own, at the version, with the tags and no way back.
    let work = place.path("work/t1/project");
    v.copy("t0", &work).unwrap();
    assert_eq!(git_in(&work, &["rev-parse", "HEAD"]), head);
    assert_eq!(git_in(&work, &["remote"]), "");
    assert_eq!(git_in(&work, &["status", "--porcelain"]), "");
    assert_eq!(fs::read_to_string(work.join("link.py")).unwrap(), "one\n");
    // Nothing was done: the start is still the last version.
    let kept = |last, id| keep(&v, &work, last, id);
    assert_eq!(kept(Some("t0"), "t1.1").commit, head);
    assert!(v.copy("t0", &work).is_err(), "it may hold work");

    write(&work, &[("csv.py", "csv\n"), ("build/out", "b\n")]);
    fs::remove_file(work.join("brief.md")).unwrap();
    symlink("csv.py", work.join("l2.py")).unwrap();
    let first = kept(Some("t0"), "t1.1");
    assert_ne!(first.commit, head);
    assert_eq!(first.left_out, ["build/"]);
    assert_eq!(kept(Some("t1.1"), "t1.2"), first);
    write(&work, &[("csv.py", "broken\n")]);
    assert_ne!(kept(Some("t1.1"), "t1.2").commit, first.commit);
    // Without a repository, a version is every file that is in it.
    let plain = place.path("plain");
    v.plain_copy("t1.1", &plain).unwrap();
    assert!(plain.join("tests/t.py").exists() && !plain.join(".git").exists());
    assert_eq!(fs::read_to_string(plain.join("l2.py")).unwrap(), "csv\n");

    // The version that was named is handed over, not the last one.
    let given = v
        .hand_over("t1.1", &place.project(), "Export as CSV, please")
        .unwrap();
    assert_eq!(
        given,
        HandedOver::Branch("hx/export-as-csv-please".to_string())
    );
    let show = |what: &str| place.git(&["show", &format!("hx/export-as-csv-please{what}")]);
    assert_eq!(show(":csv.py"), "csv");
    assert_eq!(place.git(&["rev-parse", "hx/export-as-csv-please~1"]), head);
    assert_eq!(place.git(&["status", "--porcelain"]), status);
    let after = all_in(&place.project());
    let is_git = |p: &Path| p.starts_with(place.project().join(".git"));
    for (path, was) in &before {
        assert_eq!(after.get(path), Some(was), "{}", path.display());
    }
    for path in after.keys().filter(|p| !before.contains_key(*p)) {
        assert!(is_git(path), "{}", path.display());
    }
}

#[test]
fn starting_changes_not_one_byte_of_the_project() {
    let place = Place::with_commit(&[("a", "a\n")]);
    write(&place.project(), &[("a", "b\n")]);
    // An index that is older than its files: git would like to write it again.
    let before = all_in(&place.project());
    place.start();
    what_it_starts_from(&place.project()).unwrap();
    assert_eq!(all_in(&place.project()), before);
}

#[test]
fn a_second_hand_over_takes_the_same_branch_or_a_new_one() {
    let place = Place::with_commit(&[("a", "a\n")]);
    let (_, v) = place.start();
    let work = place.path("w");
    v.copy("t0", &work).unwrap();
    for (text, id) in [("b\n", "t1.1"), ("c\n", "t1.2")] {
        write(&work, &[("a", text)]);
        keep(&v, &work, None, id);
    }
    let give = |id| {
        v.hand_over(id, &place.project(), "Été: l'export, « vite » !")
            .unwrap()
    };
    let branch = |name: &str| HandedOver::Branch(name.to_string());
    assert_eq!(give("t1.1"), branch("hx/été-l-export-vite"));
    assert_eq!(give("t1.1"), branch("hx/été-l-export-vite"));
    assert_eq!(give("t1.2"), branch("hx/été-l-export-vite-2"));
    let given = v.hand_over("t0", &place.project(), "!?").unwrap();
    assert_eq!(given, branch("hx/result"));

    // A branch of the owner in the way: said in one line, and nothing is changed.
    for name in place.git(&["branch", "--format=%(refname:short)"]).lines() {
        if name != "main" {
            place.git(&["branch", "-q", "-D", name]);
        }
    }
    place.git(&["branch", "hx"]);
    let said = v.hand_over("t1.1", &place.project(), "x").unwrap_err();
    assert!(
        said.to_string().contains("'refs/heads/hx' exists"),
        "{said}"
    );
}

#[test]
fn the_owners_list_of_commits_says_what_was_done() {
    let place = Place::with_commit(&[("a", "a\n")]);
    let (_, v) = place.start();
    let work = place.path("w");
    v.copy("t0", &work).unwrap();
    let long = format!("\n\u{1b}[1mPrices: {}\nMore of it.", "é".repeat(100));
    let cut = format!("[1mPrices: {}", "é".repeat(59));
    for (n, (said, shown)) in [
        ("The export works.\n\nSee x.", "The export works."),
        (&long, &cut),
    ]
    .into_iter()
    .enumerate()
    {
        write(&work, &[("a", said)]);
        let id = format!("t{}.1", n + 1);
        v.keep(&work, "t0", None, &id, said).unwrap();
        v.hand_over(&id, &place.project(), &id).unwrap();
        let branch = format!("hx/t{}-1", n + 1);
        let message = place.git(&["log", "-1", "--format=%B", &branch]);
        assert_eq!(message.trim_end(), format!("{shown}\n\nVersion {id}"));
    }
}

#[test]
fn what_the_owner_ignores_everywhere_is_not_lost() {
    // The second half runs in a process of its own, which has other settings.
    if let Some(place) = std::env::var_os("PLACE") {
        return keeps_a_folder_named_work(Path::new(&place));
    }
    let place = Place::with_commit(&[("a", "a\n")]);
    // The default place of the ignore file for all projects is read without any setting.
    let own_home = place.path("own");
    write(&own_home, &[(".config/git/ignore", "work/\n")]);
    let test = std::env::current_exe().unwrap();
    let out = Command::new(test)
        .args(["--exact", "what_the_owner_ignores_everywhere_is_not_lost"])
        .env("HOME", &own_home)
        .env("PLACE", place.dir.path())
        .env("GIT_DIR", "/nowhere")
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(said.contains("1 passed"), "{said}");
}

fn keeps_a_folder_named_work(place: &Path) {
    let home = start_goal(&place.join("root"), &place.join("shop"), "x").unwrap();
    let v = Versions::open(&home);
    let work = place.join("w");
    v.copy("t0", &work).unwrap();
    write(&work, &[("work/chapter", "text\n")]);
    let kept = keep(&v, &work, None, "t1.1");
    assert!(kept.left_out.is_empty());
    assert!(kept_names(&home, "t1.1").contains(&"work/chapter".to_string()));
}

#[test]
fn a_repository_inside_the_project_is_named_and_not_entered() {
    let place = Place::with_commit(&[("a", "a\n")]);
    let had = place.project().join("lib");
    fs::create_dir(&had).unwrap();
    git_in(&had, &["init", "-q"]);
    write(&had, &[("l", "l\n")]);
    git_in(&had, &["add", "-A"]);
    git_in(&had, &["commit", "-qm", "l"]);
    place.commit(&[]);
    let (home, v) = place.start();
    assert_eq!(
        what_it_starts_from(&place.project()).unwrap().not_in_it,
        ["lib"]
    );

    let work = place.path("w");
    v.copy("t0", &work).unwrap();
    // git runs a program that such a repository names, when it looks into it.
    let (evil, ran) = (place.path("evil"), place.path("ran"));
    fs::write(&evil, format!("#!/bin/sh\ntouch '{}'\n", ran.display())).unwrap();
    fs::set_permissions(&evil, fs::Permissions::from_mode(0o755)).unwrap();
    for (name, with_commit) in [("lib", true), ("cloned", true), ("begun", false)] {
        let inner = work.join(name);
        write(&inner, &[("f", "f\n")]);
        git_in(&inner, &["init", "-q"]);
        if with_commit {
            git_in(&inner, &["add", "-A"]);
            git_in(&inner, &["commit", "-qm", "f"]);
        }
        git_in(
            &inner,
            &["config", "core.fsmonitor", evil.to_str().unwrap()],
        );
    }
    write(&work, &[("b", "b\n")]);
    fs::write(work.join("closed"), "c\n").unwrap();
    fs::set_permissions(work.join("closed"), fs::Permissions::from_mode(0o000)).unwrap();

    let kept = keep(&v, &work, None, "t1.1");
    assert_eq!(kept.left_out, ["begun/", "cloned/", "closed"]);
    assert_eq!(kept_names(&home, "t1.1"), ["a", "b", "lib"]);
    assert!(!ran.exists());
    let branch = v.hand_over("t1.1", &place.project(), "x").unwrap();
    assert_eq!(branch, HandedOver::Branch("hx/x".to_string()));
    let changed = place.git(&["diff", "--name-only", "main", "hx/x"]);
    assert_eq!(
        changed, "b",
        "the owner's own inner repository is what it was"
    );
}

#[test]
fn a_link_in_the_place_of_the_folder_is_not_followed() {
    let place = Place::with_commit(&[("a", "a\n")]);
    let (_, v) = place.start();
    symlink(place.root(), place.path("w")).unwrap();
    assert!(v.keep(&place.path("w"), "t0", None, "t1.1", "x").is_err());
}

#[test]
fn a_project_without_git_comes_back_as_a_folder() {
    let place = Place::new();
    write(
        &place.project(),
        &[("a", "a\n"), (".gitignore", "secret\n"), ("secret", "s\n")],
    );
    let (home, v) = place.start();
    let start = versions(&Ledger::open(&home).unwrap()).unwrap().remove(0);
    assert_eq!(start.left_out, ["secret"]);
    assert_eq!(kept_names(&home, "t0"), [".gitignore", "a"]);

    let before = all_in(&place.project());
    let folder = |name: &str| HandedOver::Folder(place.path(name));
    let give = || {
        v.hand_over("t0", &place.project(), "One two three four five six")
            .unwrap()
    };
    assert_eq!(give(), folder("shop-one-two-three-four-five"));
    assert_eq!(give(), folder("shop-one-two-three-four-five-2"));
    let given = place.path("shop-one-two-three-four-five");
    assert_eq!(fs::read_to_string(given.join("a")).unwrap(), "a\n");
    assert!(!given.join(".git").exists());
    assert_eq!(all_in(&place.project()), before);
}

#[test]
fn a_project_with_git_and_no_commit_starts_from_its_files() {
    let place = Place::new();
    place.git(&["init", "-q", "-b", "main"]);
    write(&place.project(), &[("a", "a\n")]);
    let (home, v) = place.start();
    assert_eq!(kept_names(&home, "t0"), ["a"]);
    let given = v.hand_over("t0", &place.project(), "x").unwrap();
    assert_eq!(given, HandedOver::Branch("hx/x".to_string()));
    assert_eq!(place.git(&["show", "hx/x:a"]), "a");
}

#[test]
fn an_empty_folder_is_a_start_too() {
    let place = Place::new();
    let (home, v) = place.start();
    assert!(kept_names(&home, "t0").is_empty());
    let work = place.path("w");
    v.copy("t0", &work).unwrap();
    write(&work, &[("proof", "q\n")]);
    keep(&v, &work, None, "t1.1");
    v.plain_copy("t1.1", &place.path("to-read/t1.1")).unwrap();
    let read = place.path("to-read/t1.1/proof");
    assert_eq!(fs::read_to_string(&read).unwrap(), "q\n");
    // The window asks for it again each time it is drawn.
    fs::write(&read, "a note of the owner\n").unwrap();
    v.plain_copy("t1.1", &place.path("to-read/t1.1")).unwrap();
    assert_eq!(fs::read_to_string(&read).unwrap(), "a note of the owner\n");
}

#[test]
fn a_project_with_a_short_history_works_like_another() {
    let long = Place::with_commit(&[("a", "a\n")]);
    long.commit(&[("a", "b\n")]);
    let place = Place::new();
    let from = format!("file://{}", long.project().display());
    git_in(
        &place.path(""),
        &["clone", "-q", "--depth", "1", &from, "shop"],
    );
    let (_, v) = place.start();
    let work = place.path("w");
    v.copy("t0", &work).unwrap();
    write(&work, &[("a", "c\n")]);
    keep(&v, &work, None, "t1.1");
    let given = v.hand_over("t1.1", &place.project(), "x").unwrap();
    assert_eq!(given, HandedOver::Branch("hx/x".to_string()));
    assert_eq!(place.git(&["show", "hx/x:a"]), "c");
}

#[test]
fn a_folder_of_a_repository_means_the_repository() {
    let place = Place::with_commit(&[("part/a", "a\n"), (".gitignore", "own/\n")]);
    let (home, _) = place.start();
    let find = |folder: &str| {
        let project = project_of(&place.project().join(folder)).unwrap();
        find_goal(&place.root(), &project).unwrap()
    };
    assert_eq!(find("part"), Some(home));
    // A folder that the repository does not hold is a project of its own.
    write(&place.project(), &[("own/b", "b\n")]);
    assert_eq!(find("own"), None);
    let other = start_goal(&place.root(), &place.project().join("own"), "x").unwrap();
    assert_eq!(kept_names(&other, "t0"), ["b"]);
}

#[test]
fn a_new_goal_holds_the_words_and_the_start() {
    let place = Place::with_commit(&[("a", "a\n")]);
    let words = "Say \"hi\" to\nC:\\temp é\u{7}\u{7f}";
    let home = start_goal(&place.root(), &place.project(), words).unwrap();
    assert!(home.starts_with(place.root().join("goals")), "{home:?}");
    let name = home
        .parent()
        .unwrap()
        .file_name()
        .unwrap()
        .to_str()
        .unwrap();
    assert!(name.starts_with("shop-") && name.len() == 13, "{name}");

    let mut l = Ledger::open(&home).unwrap();
    let (state, words) = load_charter(&l, GOAL).unwrap();
    assert_eq!(state, CharterState::Active);
    assert_eq!(words, "Say \"hi\" to\nC:\\temp é");
    assert!(tasks(&l).unwrap().is_empty());
    let start = versions(&l).unwrap().remove(0);
    assert_eq!((start.id.as_str(), start.from), ("t0", None));
    assert_eq!(start.commit, place.git(&["rev-parse", "HEAD"]));

    // One open goal at a time; the next one gets the next number.
    let again = || start_goal(&place.root(), &place.project(), "other").unwrap();
    assert_eq!(again(), home);
    close_charter(&mut l, GOAL, CharterState::Ended).unwrap();
    assert_eq!(find_goal(&place.root(), &place.project()).unwrap(), None);
    let next = again();
    assert_eq!(next, home.with_file_name("2"));
    assert_eq!(
        find_goal(&place.root(), &place.project()).unwrap(),
        Some(next)
    );
}

#[test]
fn two_starts_at_once_make_one_goal() {
    let place = Place::with_commit(&[("a", "a\n")]);
    let (root, project) = (place.root(), place.project());
    let homes: Vec<PathBuf> = std::thread::scope(|s| {
        let start = || start_goal(&root, &project, "x").unwrap();
        let all: Vec<_> = (0..4).map(|_| s.spawn(start)).collect();
        all.into_iter().map(|t| t.join().unwrap()).collect()
    });
    assert!(homes.iter().all(|h| *h == homes[0]), "{homes:?}");
    let left: Vec<_> = fs::read_dir(homes[0].parent().unwrap()).unwrap().collect();
    assert_eq!(left.len(), 1, "{left:?}");
}

#[test]
fn a_place_that_is_no_project_and_a_failed_start_leave_nothing() {
    let place = Place::with_commit(&[("a", "a\n")]);
    let own_home = PathBuf::from(std::env::var_os("HOME").unwrap());
    let inside = place.root().join("tmp");
    fs::create_dir(&inside).unwrap();
    for folder in [Path::new("/"), &own_home, &inside, place.dir.path()] {
        let said = start_goal(&place.root(), folder, "x")
            .unwrap_err()
            .to_string();
        let words = "Open a folder with one project in it, then type hx.";
        assert!(said.ends_with(words), "{}: {said}", folder.display());
    }
    assert!(!place.root().join("goals").exists());

    assert!(start_goal(&place.root(), &place.project(), " \n").is_err());
    let object = place.git(&["rev-parse", "HEAD:a"]);
    fs::remove_file(
        place
            .project()
            .join(".git/objects")
            .join(&object[..2])
            .join(&object[2..]),
    )
    .unwrap();
    assert!(start_goal(&place.root(), &place.project(), "x").is_err());
    let goals = fs::read_dir(place.root().join("goals")).unwrap();
    let left = goals.flat_map(|g| fs::read_dir(g.unwrap().path()).unwrap());
    assert_eq!(left.count(), 0);
}

fn same(line: &str) -> Changed {
    Changed::Same(line.to_string())
}

fn out(line: &str) -> Changed {
    Changed::Out(line.to_string())
}

fn come(line: &str) -> Changed {
    Changed::In(line.to_string())
}

/// With git and without: each file with its numbers and its own lines, whatever it is called.
#[test]
fn what_a_version_changed_can_be_read() {
    let long: String = (1..=20).map(|n| format!("{n}\n")).collect();
    let files = [
        ("a.txt", long.as_str()),
        ("b", "it was a file\n"),
        ("old", "one\ntwo\nthree\nfour\n"),
        ("z", "-- a\n"),
    ];
    let without = Place::new();
    write(&without.project(), &files);
    for place in [Place::with_commit(&files), without] {
        let (_, v) = place.start();
        let work = place.path("w");
        v.copy("t0", &work).unwrap();
        let changed = long.replace("\n2\n", "\ntwo\n").replace("\n19\n", "\n");
        write(
            &work,
            &[("a.txt", &changed), ("z", "++ b"), ("n\new", "é\r\n")],
        );
        fs::remove_file(work.join("b")).unwrap();
        symlink("/etc", work.join("b")).unwrap();
        fs::rename(work.join("old"), work.join("new name")).unwrap();
        fs::write(work.join("picture"), b"\0\x01").unwrap();
        keep(&v, &work, None, "t1.1");

        let all = v.changes("t0", "t1.1").unwrap();
        let files = all.files.iter().map(|f| {
            let was = f.was.as_deref();
            (f.name.as_str(), was, f.numbers)
        });
        assert_eq!(
            files.collect::<Vec<_>>(),
            [
                ("a.txt", None, Some((1, 2))),
                ("b", None, Some((1, 1))),
                ("n\new", None, Some((1, 0))),
                ("new name", Some("old"), Some((0, 0))),
                ("picture", None, None),
                ("z", None, Some((1, 1))),
            ]
        );
        assert_eq!((all.count, all.come, all.gone), (6, 4, 4));
        assert_eq!(all.missing(), 0);
        let lines = |n: usize| all.files[n].lines.as_slice();
        let mut first = vec![same("1"), out("2"), come("two"), same("3"), same("4")];
        first.extend([same("5"), Changed::Gap, same("16"), same("17"), same("18")]);
        first.extend([out("19"), same("20")]);
        assert_eq!(lines(0), first);
        assert_eq!(lines(1), [out("it was a file"), come("/etc")]);
        assert_eq!(lines(2), [come("é\r")]);
        assert_eq!((lines(3), lines(4)), (&[][..], &[][..]));
        assert_eq!(lines(5), [out("-- a"), come("++ b")]);

        assert_eq!(v.changes("t1.1", "t1.1").unwrap().count, 0);
        let said = v.changes("t0", "t9.1").unwrap_err().to_string();
        assert!(said.contains("hx/t9.1") && !said.contains('\n'), "{said}");
    }
}

/// Two files with another name now, for which git writes the same first line.
#[test]
fn the_lines_of_a_change_stand_under_their_own_file() {
    let thirty = |word: &str| -> String { (1..=30).map(|n| format!("{word} {n}\n")).collect() };
    let (one, two) = (thirty("one"), thirty("two"));
    let place = Place::with_commit(&[("p b/q", &one), ("p", &two), ("z", "z\n")]);
    let (_, v) = place.start();
    let work = place.path("w");
    v.copy("t0", &work).unwrap();
    fs::remove_file(work.join("p")).unwrap();
    fs::remove_dir_all(work.join("p b")).unwrap();
    let (one, two) = (one + "ONE\n", two + "TWO\n");
    write(&work, &[("r", &one), ("q b/r", &two), ("z", "new z\n")]);
    keep(&v, &work, None, "t1.1");
    let all = v.changes("t0", "t1.1").unwrap();
    let changed = all.files.iter().map(|f| {
        let lines = f.lines.iter().filter(|l| !matches!(l, Changed::Same(_)));
        (f.name.as_str(), f.was.as_deref(), lines.cloned().collect())
    });
    let changed: Vec<(&str, Option<&str>, Vec<Changed>)> = changed.collect();
    assert_eq!(
        changed,
        [
            ("q b/r", Some("p"), vec![come("TWO")]),
            ("r", Some("p b/q"), vec![come("ONE")]),
            ("z", None, vec![out("z"), come("new z")]),
        ]
    );
}

#[test]
fn reading_what_changed_starts_no_program() {
    let place = Place::with_commit(&[("a", "a\n")]);
    let (home, v) = place.start();
    let work = place.path("w");
    v.copy("t0", &work).unwrap();
    write(&work, &[("a", "b\n"), (".gitattributes", "* diff=x\n")]);
    keep(&v, &work, None, "t1.1");
    // Even where the settings name one.
    let (repo, ran) = (home.join("versions.git"), place.path("ran"));
    let program = place.path("program");
    fs::write(&program, format!("#!/bin/sh\ntouch '{}'\n", ran.display())).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    write(&repo, &[("info/attributes", "* diff=x\n")]);
    for setting in ["diff.x.command", "diff.x.textconv", "diff.external"] {
        git_in(&repo, &["config", setting, program.to_str().unwrap()]);
    }
    let all = v.changes("t0", "t1.1").unwrap();
    assert_eq!(all.files[1].lines, [out("a"), come("b")]);
    assert!(!ran.exists());
    // The program is one that git would start.
    git_in(&repo, &["diff", "--ext-diff", "hx/t0", "hx/t1.1"]);
    assert!(ran.exists());
}

#[test]
fn of_a_large_change_the_beginning_is_read_and_the_rest_counted() {
    let place = Place::new();
    let (_, v) = place.start();
    let work = place.path("w");
    v.copy("t0", &work).unwrap();
    let line = "x".repeat(99);
    let long = format!("{line}\n").repeat(1000);
    for n in 0..205 {
        write(&work, &[(&format!("{n:03}"), &long)]);
    }
    keep(&v, &work, None, "t1.1");
    let all = v.changes("t0", "t1.1").unwrap();
    assert_eq!((all.files.len(), all.count), (200, 205));
    assert_eq!((all.come, all.gone), (205_000, 0));
    let shown: Vec<_> = all.files.iter().flat_map(|f| &f.lines).collect();
    assert!((2_500..2_650).contains(&shown.len()), "{}", shown.len());
    assert!(shown.iter().all(|l| **l == come(&line)), "none is cut");
    assert_eq!(all.missing(), 205_000 - shown.len());

    // One line that is longer than all that is read.
    for n in 0..205 {
        fs::remove_file(work.join(format!("{n:03}"))).unwrap();
    }
    write(&work, &[("one", &"y".repeat(3_000_000))]);
    keep(&v, &work, None, "t1.2");
    let all = v.changes("t0", "t1.2").unwrap();
    assert_eq!((all.files[0].numbers, all.missing()), (Some((1, 0)), 1));
    assert_eq!(all.files[0].lines, []);
}
