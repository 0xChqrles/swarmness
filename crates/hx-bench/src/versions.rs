//! The versions of a goal's project (`docs/spec/instruments.md`), kept by hx in a
//! repository of its own, `versions.git`. Every version has the tag `hx/<id>`.
//!
//! hx reads the folder of an agent, but never the repository in it: an agent can write the settings
//! of that one, and git runs programs that its settings name.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use hx_core::keeper::START;

use crate::common::{usual, BenchError, Result, ScratchDir};

/// A folder of loose data can have thousands of ignored files; nobody reads that many names.
const NAMES_MAX: usize = 100;
/// The most of a worker's words that the owner's list of commits shows.
const SUBJECT_MAX_CHARS: usize = 70;

pub struct Versions {
    home: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kept {
    pub commit: String,
    /// What is in the folder and not in the version.
    pub left_out: Vec<String>,
}

/// What a goal starts from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Start {
    /// The last commit; `None` when there is none, and the files are the start.
    pub started_from: Option<String>,
    /// What is in the owner's folder and not in that commit.
    pub not_in_it: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandedOver {
    Branch(String),
    Folder(PathBuf),
}

impl Versions {
    pub fn open(home: &Path) -> Self {
        Self {
            home: home.to_path_buf(),
        }
    }

    /// Makes the repository and the first version, `hx/t0`. The project is only read.
    pub fn start(&self, project: &Path) -> Result<Kept> {
        let mut init = git();
        run(init
            .args(["init", "-q", "--bare", "-b", "main", "--template="])
            .arg(self.files()))?;

        let start = what_it_starts_from(project)?;
        let mut left_out = start.not_in_it;
        if start.started_from.is_some() {
            let fetch = ["fetch", "-q", "--no-tags", "--update-shallow"];
            run(self
                .git()
                .args(fetch)
                .args(["--no-write-fetch-head", "--no-recurse-submodules"])
                .arg(project)
                .arg(format!("HEAD:{}", tag(START))))?;
        } else {
            let (tree, names) = self.tree_of(project, None)?;
            left_out = names;
            self.commit(&tree, None, START, "The project as it was")?;
        }
        let commit = self.commit_of(START)?;
        Ok(Kept { commit, left_out })
    }

    /// A repository of its own in `folder`, at `version`, with every version as a tag. `folder` must
    /// not exist: it may hold the work of an agent that was cut off. A copy shares the disk of what
    /// it is made from until it changes, where the file system can do that.
    pub fn copy(&self, version: &str, folder: &Path) -> Result<()> {
        make_whole(folder, |new| {
            let here = || {
                let mut git = git();
                git.arg("-C").arg(new);
                git
            };
            let shared = match cfg!(target_os = "macos") {
                true => "-c",
                false => "--reflink=auto",
            };
            run(Command::new(usual("/bin/cp"))
                .args([shared, "-Rp"])
                .arg(self.files())
                .arg(new.join(".git")))?;
            run(here().args(["config", "core.bare", "false"]))?;
            run(here().args(["checkout", "-q", "--detach", &tag(version)]))?;
            Ok(())
        })
    }

    /// Keeps what is in `folder` as the version `id`, tag `hx/<id>`, with the first line of `words`
    /// for the owner's list of commits. When version `last` is the same, that one is returned.
    pub fn keep(
        &self,
        folder: &Path,
        from: &str,
        last: Option<&str>,
        id: &str,
        words: &str,
    ) -> Result<Kept> {
        let (tree, left_out) = self.tree_of(folder, Some(from))?;
        if let Some(last) = last {
            let kept = self.ask(&["rev-parse", "--verify", &format!("{}^{{tree}}", tag(last))])?;
            if tree == kept {
                let commit = self.commit_of(last)?;
                return Ok(Kept { commit, left_out });
            }
        }
        let commit = self.commit(&tree, Some(from), id, words)?;
        Ok(Kept { commit, left_out })
    }

    /// The files of a version without a repository. One that was made before is left as it is.
    pub fn plain_copy(&self, id: &str, into: &Path) -> Result<()> {
        if into.exists() {
            return Ok(());
        }
        make_whole(into, |new| {
            let index = Index::new(self, new)?;
            run(index.git().args(["read-tree", &tag(id)]))?;
            run(index.git().args(["checkout-index", "-a"]))?;
            Ok(())
        })
    }

    /// Puts a version into the owner's project as a new branch, or beside it as a new folder when
    /// it has no git. Nothing that is there is changed.
    pub fn hand_over(&self, id: &str, project: &Path, words: &str) -> Result<HandedOver> {
        let project = fs::canonicalize(project)?;
        let name = short_name(words, "result");
        let names = (1..).map(|n| match n {
            1 => name.clone(),
            n => format!("{name}-{n}"),
        });
        if !is_repository(&project) {
            let own = project.file_name().unwrap_or_default().to_string_lossy();
            let mut folders = names.map(|name| project.with_file_name(format!("{own}-{name}")));
            let folder = folders.find(|f| fs::symlink_metadata(f).is_err());
            let folder = folder.unwrap_or_default();
            self.plain_copy(id, &folder)?;
            return Ok(HandedOver::Folder(folder));
        }
        let commit = self.commit_of(id)?;
        for branch in names.map(|name| format!("hx/{name}")) {
            let place = format!("refs/heads/{branch}");
            let mut there = in_project(&project);
            match run(there.args(["rev-parse", "--verify", "-q", &place])) {
                Ok(other) if other == commit.as_bytes() => return Ok(HandedOver::Branch(branch)),
                Ok(_) => continue,
                Err(_) => {}
            }
            run(in_project(&project)
                .args(["fetch", "-q", "--no-tags", "--no-write-fetch-head"])
                .arg("--no-recurse-submodules")
                .arg(self.files())
                .arg(tag(id)))?;
            // Not by `fetch`: a newer git no longer says there which branch stands in the way. The empty
            // word at the end means that there must be none of this name.
            run(in_project(&project).args(["update-ref", &place, &commit, ""]))?;
            return Ok(HandedOver::Branch(branch));
        }
        unreachable!("there is always a next number")
    }

    fn files(&self) -> PathBuf {
        self.home.join("versions.git")
    }

    fn git(&self) -> Command {
        let mut git = git();
        git.arg("--git-dir").arg(self.files());
        git
    }

    fn ask(&self, args: &[&str]) -> Result<String> {
        Ok(text(run(self.git().args(args))?))
    }

    fn commit_of(&self, id: &str) -> Result<String> {
        self.ask(&["rev-parse", "--verify", &format!("{}^{{commit}}", tag(id))])
    }

    /// The tree of what is in `folder` now, and the names of what is not in it: what the project's
    /// own `.gitignore` names, what cannot be read, and repositories inside the project.
    fn tree_of(&self, folder: &Path, from: Option<&str>) -> Result<(String, Vec<String>)> {
        // A link in its place would have another folder kept as the work.
        if !fs::symlink_metadata(folder)?.is_dir() {
            let folder = folder.display();
            return Err(BenchError::Refused(format!("{folder} is not a folder")));
        }
        let index = Index::new(self, folder)?;
        if let Some(from) = from {
            run(index.git().args(["read-tree", &tag(from)]))?;
        }
        // A repository inside the project is a name in the tree and not its files. Those that the
        // project had stay what they were; git is kept from looking into any.
        let before = index.links()?;
        index.drop_links(&before)?;
        // One file that cannot be read must not cost the others: it is named below.
        let added = index
            .git()
            .args(["add", "-A", "--ignore-errors"])
            .output()?;
        if !matches!(added.status.code(), Some(0 | 1)) {
            return Err(said_by(&added));
        }
        index.drop_links(&index.links()?)?;

        let status = ["status", "--porcelain", "-z", "--ignored=traditional"];
        let options = ["--no-renames", "--ignore-submodules=all"];
        let status = run_raw(index.git().args(status).args(options))?;
        let mut left_out: BTreeSet<String> = entries(&status)
            .filter(|e| e.len() > 3 && e[1] != b' ')
            .map(|e| String::from_utf8_lossy(&e[3..]).into_owned())
            .collect();

        for link in &before {
            let path = link.path();
            left_out.remove(&format!("{path}/"));
            let below = ["ls-files", "-z", "--", &format!(":(literal){path}/")];
            if run_raw(index.git().args(below))?.is_empty() {
                let entry = format!("160000,{},{path}", link.commit());
                run(index
                    .git()
                    .args(["update-index", "--add", "--cacheinfo", &entry]))?;
            }
        }
        let tree = text(run(index.git().arg("write-tree"))?);
        Ok((tree, first_names(left_out)))
    }

    fn commit(&self, tree: &str, from: Option<&str>, id: &str, words: &str) -> Result<String> {
        let mut args = vec!["commit-tree".to_string()];
        for paragraph in [subject(words), format!("Version {id}")] {
            args.extend(["-m".to_string(), paragraph]);
        }
        if let Some(from) = from {
            args.extend(["-p".to_string(), tag(from)]);
        }
        args.push(tree.to_string());
        let commit = text(run(self.git().args(args))?);
        self.ask(&["update-ref", &tag(id), &commit])?;
        Ok(commit)
    }
}

/// An index of its own over the files of a folder, thrown away after use.
struct Index<'a> {
    versions: &'a Versions,
    folder: &'a Path,
    scratch: ScratchDir,
}

/// A repository inside the project, as the index names it.
struct Link(String);

impl Link {
    fn commit(&self) -> &str {
        self.0.split(' ').nth(1).unwrap_or_default()
    }

    fn path(&self) -> &str {
        self.0.split_once('\t').map_or("", |(_, path)| path)
    }
}

impl<'a> Index<'a> {
    fn new(versions: &'a Versions, folder: &'a Path) -> Result<Self> {
        Ok(Self {
            versions,
            folder,
            scratch: ScratchDir::new("index")?,
        })
    }

    fn git(&self) -> Command {
        let mut git = self.versions.git();
        git.arg("--work-tree")
            .arg(self.folder)
            .current_dir(self.folder)
            .env("GIT_INDEX_FILE", self.scratch.path().join("index"));
        git
    }

    fn links(&self) -> Result<Vec<Link>> {
        let all = run_raw(self.git().args(["ls-files", "-s", "-z"]))?;
        let links = entries(&all).filter(|e| e.starts_with(b"160000 "));
        Ok(links
            .map(|e| Link(String::from_utf8_lossy(e).into_owned()))
            .collect())
    }

    fn drop_links(&self, links: &[Link]) -> Result<()> {
        for link in links {
            let args = ["update-index", "--force-remove", "--", link.path()];
            run(self.git().args(args))?;
        }
        Ok(())
    }
}

/// What a goal that starts now in `project` would start from: its last commit, and the names of
/// what is not in that commit. Without git or without a commit it starts from the files.
pub fn what_it_starts_from(project: &Path) -> Result<Start> {
    let project = &fs::canonicalize(project)?;
    let head = run(in_project(project).args(["rev-parse", "--verify", "-q", "HEAD^{commit}"]));
    let (true, Ok(head)) = (is_repository(project), head) else {
        return Ok(Start::default());
    };
    let status = ["status", "--porcelain", "-z", "--no-renames"];
    let changed = run_raw(in_project(project).args(status))?;
    let mut names: BTreeSet<String> = entries(&changed)
        .filter(|e| e.len() > 3)
        .map(|e| String::from_utf8_lossy(&e[3..]).into_owned())
        .collect();
    // Their content is not in the commit either: another repository, or a pointer to a large file.
    let tree = run_raw(in_project(project).args(["ls-tree", "-r", "-z", "HEAD"]))?;
    let inner = entries(&tree).filter(|e| e.starts_with(b"160000 "));
    names.extend(inner.filter_map(|e| {
        let e = String::from_utf8_lossy(e);
        Some(e.split_once('\t')?.1.to_string())
    }));
    let large = run_raw(in_project(project).args(["ls-files", "-z", ":(attr:filter=lfs)"]))?;
    names.extend(entries(&large).map(|e| String::from_utf8_lossy(e).into_owned()));

    Ok(Start {
        started_from: Some(text(head)),
        not_in_it: first_names(names),
    })
}

/// The folder that a goal is about: the whole repository when `folder` is a part of its last
/// commit, else the folder itself.
pub fn project_of(folder: &Path) -> Result<PathBuf> {
    let folder = fs::canonicalize(folder)?;
    let is_part = run(in_project(&folder).args(["rev-parse", "--verify", "-q", "HEAD:./"]));
    match (is_part, top_of(&folder)) {
        (Ok(_), Some(top)) => Ok(top),
        _ => Ok(folder),
    }
}

fn is_repository(project: &Path) -> bool {
    top_of(project).as_deref() == Some(project)
}

fn top_of(folder: &Path) -> Option<PathBuf> {
    let top = run(in_project(folder).args(["rev-parse", "--show-toplevel"])).ok()?;
    fs::canonicalize(OsStr::from_bytes(&top)).ok()
}

/// Letters, digits and `-`: the first five words, at most 40 characters.
pub(crate) fn short_name(words: &str, otherwise: &str) -> String {
    let words = words.to_lowercase();
    let parts = words.split(|c: char| !c.is_alphanumeric());
    let parts: Vec<&str> = parts.filter(|p| !p.is_empty()).take(5).collect();
    let name: String = parts.join("-").chars().take(40).collect();
    match name.trim_end_matches('-') {
        "" => otherwise.to_string(),
        name => name.to_string(),
    }
}

/// Makes a folder that is there whole or not at all: `fill` gets another one beside it, which takes
/// the name at the end. Fails when the name is taken by then.
pub(crate) fn make_whole(folder: &Path, fill: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let taken = || BenchError::Io(std::io::ErrorKind::AlreadyExists.into());
    let parent = folder.parent().ok_or_else(taken)?;
    fs::create_dir_all(parent)?;
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let new = parent.join(format!(".new-{}-{n}", std::process::id()));
    fs::create_dir(&new)?;
    let made = fill(&new).and_then(|()| {
        // An empty folder would be replaced by the rename.
        if fs::symlink_metadata(folder).is_ok() {
            return Err(taken());
        }
        Ok(fs::rename(&new, folder)?)
    });
    if made.is_err() {
        let _ = fs::remove_dir_all(&new);
    }
    made
}

/// The first line of a text, as the first line of a commit.
fn subject(words: &str) -> String {
    let first = words.trim().lines().next().unwrap_or_default();
    let shown = first.chars().filter(|c| !c.is_control());
    let line: String = shown.take(SUBJECT_MAX_CHARS).collect();
    line.trim_end().to_string()
}

fn tag(id: &str) -> String {
    format!("refs/tags/hx/{id}")
}

/// The one way in which hx starts git: without the owner's settings, which could leave files out
/// (`work/` in an ignore file for all projects) or start programs, and without hooks.
fn git() -> Command {
    let mut git = Command::new(usual("/usr/bin/git"));
    for (name, _) in std::env::vars_os() {
        if name.as_bytes().starts_with(b"GIT_") {
            git.env_remove(name);
        }
    }
    git.env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("LC_ALL", "C")
        .stdin(Stdio::null());
    for setting in [
        // Both have a default place that is read without any setting.
        "core.excludesFile=/dev/null",
        "core.attributesFile=/dev/null",
        "core.hooksPath=/dev/null",
        "core.fsmonitor=false",
        "gc.auto=0",
        "maintenance.auto=false",
        "user.name=hx",
        "user.email=hx@localhost",
    ] {
        git.args(["-c", setting]);
    }
    git
}

/// git in the owner's project. A question there does not even refresh the index.
fn in_project(project: &Path) -> Command {
    let mut git = git();
    git.arg("--no-optional-locks").arg("-C").arg(project);
    git
}

/// What a command prints, without the last line break.
fn run(command: &mut Command) -> Result<Vec<u8>> {
    let mut out = run_raw(command)?;
    if out.last() == Some(&b'\n') {
        out.pop();
    }
    Ok(out)
}

fn run_raw(command: &mut Command) -> Result<Vec<u8>> {
    let out = command.output()?;
    if !out.status.success() {
        return Err(said_by(&out));
    }
    Ok(out.stdout)
}

/// The one line that says what went wrong; git writes advice after it.
fn said_by(out: &std::process::Output) -> BenchError {
    let said = String::from_utf8_lossy(&out.stderr);
    let is_fault = |l: &&str| l.starts_with("fatal: ") || l.starts_with("error: ");
    let line = said.lines().find(is_fault).or(said.lines().last());
    BenchError::Git(line.unwrap_or("git ended without a word").to_string())
}

fn text(out: Vec<u8>) -> String {
    String::from_utf8_lossy(&out).into_owned()
}

/// The entries of a list that git ends with a zero byte each.
fn entries(list: &[u8]) -> impl Iterator<Item = &[u8]> {
    list.split(|b| *b == 0).filter(|e| !e.is_empty())
}

fn first_names(all: BTreeSet<String>) -> Vec<String> {
    let more = all.len().saturating_sub(NAMES_MAX);
    let mut names: Vec<String> = all.into_iter().take(NAMES_MAX).collect();
    if more > 0 {
        names.push(format!("and {more} more"));
    }
    names
}
