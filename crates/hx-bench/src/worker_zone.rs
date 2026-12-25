//! Zone W worker clones, safe harness-side snapshot/commit, process-group isolation,
//! and tamper guards (M1-02, 01-architecture.md §2, §4.4, §6, §7.2).
//!
//! Safety invariants:
//! - Every leg gets its own full local clone without remotes; linked worktrees are NEVER used (D5).
//! - Reserved harness root files (`ask`, `brief.md`, `result.json`, `outbox`, `inbox`) are listed in
//!   `.git/info/exclude`, and snapshots exclude them by the harness's own fixed list.
//! - Harness snapshot/commit NEVER invokes `git` inside a leg's clone and NEVER follows symlinks
//!   out of it (01-architecture.md §2 rule 4 & §6, D3).
//! - Every leg runs in its own process group (`setpgid`) with an allow-listed environment (no API keys,
//!   D30) and is terminated by `-pgid` only (SIGTERM then SIGKILL).

use crate::alerts::{AlertCode, AlertDispatcher, AlertSink};
#[cfg(not(unix))]
use crate::common::open_regular_file_nofollow;
use crate::common::{
    atomic_write_bytes, ensure_not_symlink, matches_editable_patterns, open_dir_nofollow,
    path_to_posix, read_open_file_bounded, remove_tree_force, validate_no_api_keys,
    verify_contained_no_symlinks, BenchError, Result, ScratchDir, RESERVED_ROOT_NAMES,
};
#[cfg(unix)]
use crate::common::{openat_dir_nofollow, openat_regular_file_nofollow};
use chrono::{DateTime, Utc};
use hx_core::Ledger;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::os::unix::process::CommandExt;

/// Standard harness commit identity used for all commits in `source.git`.
const HARNESS_GIT_NAME: &str = "hx-harness";
const HARNESS_GIT_EMAIL: &str = "harness@swarmness.local";

/// Zone W directory layout helper (`$HX_WORK/legs/<leg-id>/`).
#[derive(Debug, Clone)]
pub struct WorkerZoneLayout {
    work_root: PathBuf,
    source_git: PathBuf,
}

impl WorkerZoneLayout {
    pub fn new(work_root: impl Into<PathBuf>, source_git: impl Into<PathBuf>) -> Self {
        Self {
            work_root: work_root.into(),
            source_git: source_git.into(),
        }
    }

    pub fn work_root(&self) -> &Path {
        &self.work_root
    }

    pub fn source_git(&self) -> &Path {
        &self.source_git
    }

    pub fn legs_dir(&self) -> PathBuf {
        self.work_root.join("legs")
    }

    pub fn clone_dir(&self, leg_id: &str) -> PathBuf {
        self.legs_dir().join(leg_id)
    }

    pub fn outbox_dir(&self, leg_id: &str) -> PathBuf {
        self.clone_dir(leg_id).join("outbox")
    }

    pub fn inbox_dir(&self, leg_id: &str) -> PathBuf {
        self.clone_dir(leg_id).join("inbox")
    }

    pub fn brief_path(&self, leg_id: &str) -> PathBuf {
        self.clone_dir(leg_id).join("brief.md")
    }

    pub fn result_path(&self, leg_id: &str) -> PathBuf {
        self.clone_dir(leg_id).join("result.json")
    }

    pub fn ask_path(&self, leg_id: &str) -> PathBuf {
        self.clone_dir(leg_id).join("ask")
    }
}

/// Handle describing a provisioned leg clone in zone W.
#[derive(Debug, Clone)]
pub struct WorkerClone {
    pub leg_id: String,
    pub base_commit: String,
    pub clone_dir: PathBuf,
    pub outbox_dir: PathBuf,
    pub inbox_dir: PathBuf,
    pub brief_path: PathBuf,
    pub result_path: PathBuf,
    pub ask_path: PathBuf,
}

/// Initialize a bare git repository at `source_git` if it does not already exist.
pub fn init_bare_repo(source_git: &Path) -> Result<()> {
    if source_git.join("HEAD").exists() {
        return Ok(());
    }
    fs::create_dir_all(source_git)?;
    let out = Command::new("git")
        .arg("init")
        .arg("--bare")
        .arg(source_git)
        .stdin(Stdio::null())
        .output()?;
    if !out.status.success() {
        return Err(BenchError::Git(format!(
            "git init --bare failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(())
}

/// Seed a bare repository (`source_git`) from a working tree directory, returning the initial commit SHA.
pub fn seed_bare_repo_from_tree(
    source_git: &Path,
    tree_dir: &Path,
    message: &str,
) -> Result<String> {
    init_bare_repo(source_git)?;
    let scratch = ScratchDir::new("seed-bare")?;
    let index_file = scratch.path().join("index");

    let files = collect_regular_files_no_symlinks(tree_dir, false)?;
    for (rel, (bytes, is_exec)) in &files {
        let blob_sha = git_hash_object_stdin(source_git, bytes)?;
        let mode = if *is_exec { "100755" } else { "100644" };
        git_update_index_cacheinfo(source_git, &index_file, mode, &blob_sha, rel)?;
    }

    let tree_sha = git_write_tree(source_git, &index_file)?;
    let commit_sha = git_commit_tree(source_git, &tree_sha, None, message)?;
    git_update_ref(source_git, "refs/heads/main", &commit_sha)?;
    let _ = run_git_bare(source_git, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    Ok(commit_sha)
}

/// Provision a clean local git clone without remotes for `leg_id` (M1-02, D5, 01-architecture.md §7.2).
///
/// - Never creates a linked git worktree.
/// - Refuses source trees containing reserved root names (`ask`, `brief.md`, `result.json`, `outbox`, `inbox`).
/// - Removes all remotes immediately after cloning.
/// - Populates `.git/info/exclude` with reserved harness files.
/// - Copies the `ask` binary (if provided), writes `brief.md` (if provided), creates writable `outbox/`
///   and read-only `inbox/`.
pub fn create_leg_clone(
    layout: &WorkerZoneLayout,
    leg_id: &str,
    base_commit: &str,
    ask_binary: Option<&Path>,
    brief_content: Option<&str>,
) -> Result<WorkerClone> {
    validate_leg_id(leg_id)?;
    verify_commit_in_bare(layout.source_git(), base_commit)?;
    ensure_tree_has_no_reserved_roots(layout.source_git(), base_commit)?;

    let clone_dir = layout.clone_dir(leg_id);
    if clone_dir.exists() {
        return Err(BenchError::InvalidJob(format!(
            "leg clone directory already exists for leg '{leg_id}'"
        )));
    }
    fs::create_dir_all(layout.legs_dir())?;

    // Full independent local clone (never a linked worktree, D5).
    let clone_out = Command::new("git")
        .arg("clone")
        .arg("--no-hardlinks")
        .arg("--no-checkout")
        .arg(layout.source_git())
        .arg(&clone_dir)
        .stdin(Stdio::null())
        .output()?;
    if !clone_out.status.success() {
        let _ = remove_tree_force(&clone_dir);
        return Err(BenchError::Git(format!(
            "git clone failed: {}",
            String::from_utf8_lossy(&clone_out.stderr).trim()
        )));
    }

    // Checkout exact detached base commit before handing clone to worker zone.
    let checkout_out = Command::new("git")
        .arg("-C")
        .arg(&clone_dir)
        .arg("checkout")
        .arg("--detach")
        .arg(base_commit)
        .stdin(Stdio::null())
        .output()?;
    if !checkout_out.status.success() {
        let _ = remove_tree_force(&clone_dir);
        return Err(BenchError::Git(format!(
            "git checkout --detach failed: {}",
            String::from_utf8_lossy(&checkout_out.stderr).trim()
        )));
    }

    // Remove the `origin` remote so the clone has zero remotes (D5).
    let remote_rm = Command::new("git")
        .arg("-C")
        .arg(&clone_dir)
        .arg("remote")
        .arg("remove")
        .arg("origin")
        .stdin(Stdio::null())
        .output()?;
    if !remote_rm.status.success() {
        let _ = remove_tree_force(&clone_dir);
        return Err(BenchError::Git(format!(
            "git remote remove origin failed: {}",
            String::from_utf8_lossy(&remote_rm.stderr).trim()
        )));
    }

    // Assert `.git` is a real directory (not a `.git` worktree pointer file).
    let dot_git_meta = fs::symlink_metadata(clone_dir.join(".git"))?;
    if !dot_git_meta.is_dir() {
        let _ = remove_tree_force(&clone_dir);
        return Err(BenchError::Git(
            "clone .git must be a directory, never a linked worktree (D5)".to_string(),
        ));
    }

    // Add reserved harness files to `.git/info/exclude`.
    let exclude_path = clone_dir.join(".git").join("info").join("exclude");
    if let Some(parent) = exclude_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut exclude_content = if exclude_path.exists() {
        fs::read_to_string(&exclude_path)?
    } else {
        String::new()
    };
    if !exclude_content.is_empty() && !exclude_content.ends_with('\n') {
        exclude_content.push('\n');
    }
    exclude_content.push_str("# swarmness harness reserved files (01-architecture.md §7.2)\n");
    for name in RESERVED_ROOT_NAMES {
        exclude_content.push_str(&format!("/{name}\n"));
    }
    fs::write(&exclude_path, exclude_content)?;

    // Provision `outbox/` (worker-writable) and `inbox/` (read-only for worker).
    let outbox_dir = clone_dir.join("outbox");
    let inbox_dir = clone_dir.join("inbox");
    fs::create_dir_all(&outbox_dir)?;
    fs::create_dir_all(&inbox_dir)?;

    let ask_path = clone_dir.join("ask");
    if let Some(ask_src) = ask_binary {
        fs::copy(ask_src, &ask_path)?;
        #[cfg(unix)]
        fs::set_permissions(&ask_path, fs::Permissions::from_mode(0o555))?;
    }

    let brief_path = clone_dir.join("brief.md");
    if let Some(brief) = brief_content {
        fs::write(&brief_path, brief.as_bytes())?;
        #[cfg(unix)]
        fs::set_permissions(&brief_path, fs::Permissions::from_mode(0o444))?;
    }

    // Lock `inbox/` read-only for the worker (0o555). Harness writes via `write_inbox_file`.
    #[cfg(unix)]
    fs::set_permissions(&inbox_dir, fs::Permissions::from_mode(0o555))?;

    Ok(WorkerClone {
        leg_id: leg_id.to_string(),
        base_commit: base_commit.to_string(),
        clone_dir: clone_dir.clone(),
        outbox_dir,
        inbox_dir,
        brief_path,
        result_path: clone_dir.join("result.json"),
        ask_path,
    })
}

/// Maximum size of a single editable file read during harness snapshot (32 MiB) to prevent OOM.
const MAX_SNAPSHOT_FILE_BYTES: usize = 32 * 1024 * 1024;

/// Atomically write a file inside a leg's read-only `inbox/` directory (01-architecture.md §5 & §7.2).
///
/// Refuses symlinks on `inbox/` and every component of `target`, temporarily opens write permission
/// on `inbox/` (for single-user test environments), writes via temp file + sync + rename, sets the
/// answer file read-only (`0o444`), and restores `inbox/` to `0o555`.
pub fn write_inbox_file(inbox_dir: &Path, relative_path: &str, bytes: &[u8]) -> Result<PathBuf> {
    if relative_path.is_empty()
        || relative_path.starts_with('/')
        || relative_path.contains('\\')
        || relative_path.split('/').any(|s| s == ".." || s.is_empty())
    {
        return Err(BenchError::InvalidJob(format!(
            "invalid inbox relative path '{relative_path}'"
        )));
    }

    // Refuse symlink on `inbox_dir` (and verify it is a real directory if it exists).
    ensure_not_symlink(inbox_dir)?;
    if inbox_dir.exists() {
        let meta = fs::symlink_metadata(inbox_dir)?;
        if !meta.is_dir() {
            return Err(BenchError::Refused(format!(
                "inbox path is not a directory: {}",
                inbox_dir.display()
            )));
        }
    } else {
        fs::create_dir_all(inbox_dir)?;
    }

    let target = inbox_dir.join(relative_path);
    verify_contained_no_symlinks(inbox_dir, &target)?;

    #[cfg(unix)]
    fs::set_permissions(inbox_dir, fs::Permissions::from_mode(0o755))?;

    if let Some(parent) = target.parent() {
        if parent != inbox_dir {
            ensure_not_symlink(parent)?;
            fs::create_dir_all(parent)?;
            verify_contained_no_symlinks(inbox_dir, parent)?;
            #[cfg(unix)]
            fs::set_permissions(parent, fs::Permissions::from_mode(0o755))?;
        }
    }

    let write_res = (|| -> Result<()> {
        verify_contained_no_symlinks(inbox_dir, &target)?;
        if let Ok(meta) = fs::symlink_metadata(&target) {
            if meta.file_type().is_symlink() {
                return Err(BenchError::Refused(format!(
                    "symlink refused at inbox target {}",
                    target.display()
                )));
            }
            #[cfg(unix)]
            let _ = fs::set_permissions(&target, fs::Permissions::from_mode(0o644));
        }
        atomic_write_bytes(&target, bytes)?;
        #[cfg(unix)]
        fs::set_permissions(&target, fs::Permissions::from_mode(0o444))?;
        Ok(())
    })();

    // Restore read-only permissions on subdirectories and `inbox/`.
    #[cfg(unix)]
    {
        if let Some(parent) = target.parent() {
            if parent != inbox_dir
                && fs::symlink_metadata(parent)
                    .map(|m| m.is_dir() && !m.file_type().is_symlink())
                    .unwrap_or(false)
            {
                let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o555));
            }
        }
        if fs::symlink_metadata(inbox_dir)
            .map(|m| m.is_dir() && !m.file_type().is_symlink())
            .unwrap_or(false)
        {
            let _ = fs::set_permissions(inbox_dir, fs::Permissions::from_mode(0o555));
        }
    }

    write_res?;
    Ok(target)
}

/// Cause of a harness-side snapshot (`snapshot.committed` event, 02-data-model.md §5.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotCause {
    Check,
    Measure,
    Done,
    Auto,
    End,
}

impl SnapshotCause {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Check => "check",
            Self::Measure => "measure",
            Self::Done => "done",
            Self::Auto => "auto",
            Self::End => "end",
        }
    }

    /// Automatic snapshots (`auto`, `end`) keep allowed changes while leaving out disallowed paths.
    pub fn is_automatic(self) -> bool {
        matches!(self, Self::Auto | Self::End)
    }

    /// Target git ref under `refs/legs/<leg-id>/...` (01-architecture.md §6).
    pub fn target_ref(self, leg_id: &str) -> String {
        if self.is_automatic() {
            format!("refs/legs/{leg_id}/auto")
        } else {
            format!("refs/legs/{leg_id}/head")
        }
    }
}

/// Outcome of a harness-side snapshot and commit attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SnapshotOutcome {
    Committed {
        commit: String,
        parent: String,
        git_ref: String,
        changed_paths: Vec<String>,
        left_out: Vec<String>,
        unchanged: bool,
    },
    Refused {
        disallowed_paths: Vec<String>,
        detail: String,
    },
}

/// Safe harness-side snapshot & commit (D3, 01-architecture.md §2 rule 4 & §6).
///
/// - NEVER invokes `git` inside `clone_dir`.
/// - NEVER follows symlinks (`symlink_metadata` everywhere).
/// - Excludes reserved harness files (`ask`, `brief.md`, `result.json`, `outbox`, `inbox`) using
///   the harness's own fixed list, ignoring `.git/info/exclude`.
/// - For `Check`/`Measure`/`Done`: refuses the entire snapshot if any modified/added/deleted path
///   is outside `editable_patterns` or if any symlink/special file exists in the clone.
/// - For `Auto`/`End`: leaves out disallowed paths/symlinks/special files, records them in
///   `left_out`, and commits allowed changes under `refs/legs/<leg-id>/auto`.
/// - Idempotent: an unchanged tree returns `base_commit`; a tree matching the current target ref's
///   tree returns that existing commit SHA without creating a duplicate commit.
#[allow(clippy::too_many_arguments)]
pub fn snapshot_and_commit(
    source_git: &Path,
    clone_dir: &Path,
    leg_id: &str,
    base_commit: &str,
    editable_patterns: &[String],
    cause: SnapshotCause,
    ledger: Option<&mut Ledger>,
    request_id: Option<&str>,
) -> Result<SnapshotOutcome> {
    validate_leg_id(leg_id)?;
    verify_commit_in_bare(source_git, base_commit)?;

    // 1. Export the base tree strictly from the harness's bare repository into a scratch dir.
    let scratch = ScratchDir::new("snapshot")?;
    let base_tree_dir = scratch.path().join("base");
    fs::create_dir_all(&base_tree_dir)?;
    export_base_tree_from_bare(source_git, base_commit, &base_tree_dir, scratch.path())?;
    let base_files = collect_regular_files_no_symlinks(&base_tree_dir, false)?;

    // 2. Walk `clone_dir` safely using `O_NOFOLLOW | O_NONBLOCK` + `fstat` + bounded reads
    //    (NO git inside clone, NO symlink follow, NO FIFO hang, NO OOM on sparse/oversized files).
    let scan = scan_clone_tree_safe(clone_dir, &base_files, editable_patterns)?;

    // 3. Diff clone files against base files.
    let mut all_paths: BTreeSet<String> = BTreeSet::new();
    for k in base_files.keys() {
        all_paths.insert(k.clone());
    }
    for k in scan.files.keys() {
        all_paths.insert(k.clone());
    }

    let mut allowed_updates: Vec<(String, Vec<u8>, bool)> = Vec::new();
    let mut allowed_deletes: Vec<String> = Vec::new();
    let mut changed_paths: Vec<String> = Vec::new();
    let mut disallowed_paths: Vec<String> = Vec::new();
    let mut disallowed_reasons: Vec<String> = Vec::new();

    for (bad_path, reason) in &scan.forbidden_entries {
        disallowed_paths.push(bad_path.clone());
        disallowed_reasons.push(format!("{bad_path} ({reason})"));
    }

    let forbidden_set: BTreeSet<&str> = scan
        .forbidden_entries
        .iter()
        .map(|(p, _)| p.as_str())
        .collect();

    for path in all_paths {
        if forbidden_set.contains(path.as_str()) {
            continue;
        }
        let base_entry = base_files.get(&path);
        let clone_entry = scan.files.get(&path);
        if base_entry == clone_entry {
            continue;
        }
        if matches_editable_patterns(&path, editable_patterns) {
            changed_paths.push(path.clone());
            match clone_entry {
                Some((bytes, exec)) => allowed_updates.push((path, bytes.clone(), *exec)),
                None => allowed_deletes.push(path),
            }
        } else {
            disallowed_paths.push(path.clone());
            disallowed_reasons.push(format!("{path} is not editable"));
        }
    }

    if !disallowed_paths.is_empty() && !cause.is_automatic() {
        return Ok(SnapshotOutcome::Refused {
            disallowed_paths,
            detail: disallowed_reasons.join("; "),
        });
    }

    let target_ref = cause.target_ref(leg_id);
    let left_out = disallowed_paths;

    // 4. Build the new tree inside the harness's bare repo using a temporary GIT_INDEX_FILE.
    let index_file = scratch.path().join("index");
    run_git_bare_with_index(source_git, &index_file, &["read-tree", base_commit])?;

    for del in &allowed_deletes {
        run_git_bare_with_index(
            source_git,
            &index_file,
            &["update-index", "--force-remove", "--", del],
        )?;
    }
    for (rel, bytes, is_exec) in &allowed_updates {
        let blob_sha = git_hash_object_stdin(source_git, bytes)?;
        let mode = if *is_exec { "100755" } else { "100644" };
        git_update_index_cacheinfo(source_git, &index_file, mode, &blob_sha, rel)?;
    }

    let new_tree_sha = git_write_tree(source_git, &index_file)?;
    let base_tree_sha = git_commit_tree_sha(source_git, base_commit)?;

    // 5. Idempotence & unchanged-tree handling (01-architecture.md §6, M1-03).
    let (commit_sha, unchanged) = if new_tree_sha == base_tree_sha {
        git_update_ref(source_git, &target_ref, base_commit)?;
        (base_commit.to_string(), true)
    } else if let Some(existing_ref_commit) = git_resolve_ref_optional(source_git, &target_ref)? {
        let existing_tree_sha = git_commit_tree_sha(source_git, &existing_ref_commit)?;
        if existing_tree_sha == new_tree_sha {
            (existing_ref_commit, true)
        } else {
            let msg = format!(
                "hx snapshot leg={leg_id} cause={}{}",
                cause.as_str(),
                request_id.map(|r| format!(" req={r}")).unwrap_or_default()
            );
            let created = git_commit_tree(source_git, &new_tree_sha, Some(base_commit), &msg)?;
            git_update_ref(source_git, &target_ref, &created)?;
            (created, false)
        }
    } else {
        let msg = format!(
            "hx snapshot leg={leg_id} cause={}{}",
            cause.as_str(),
            request_id.map(|r| format!(" req={r}")).unwrap_or_default()
        );
        let created = git_commit_tree(source_git, &new_tree_sha, Some(base_commit), &msg)?;
        git_update_ref(source_git, &target_ref, &created)?;
        (created, false)
    };

    if let Some(ledger) = ledger {
        let mut data = json!({
            "leg": leg_id,
            "commit": commit_sha,
            "parent": base_commit,
            "cause": cause.as_str(),
        });
        if let Some(req) = request_id {
            data["request"] = json!(req);
        }
        if !left_out.is_empty() {
            data["left_out"] = json!(left_out);
        }
        ledger.append("snapshot.committed", "runner", data)?;
    }

    Ok(SnapshotOutcome::Committed {
        commit: commit_sha,
        parent: base_commit.to_string(),
        git_ref: target_ref,
        changed_paths,
        left_out,
        unchanged,
    })
}

/// Safe walk result for a leg clone.
struct CloneScan {
    files: BTreeMap<String, (Vec<u8>, bool)>,
    forbidden_entries: Vec<(String, &'static str)>,
}

fn scan_clone_tree_safe(
    clone_dir: &Path,
    base_files: &BTreeMap<String, (Vec<u8>, bool)>,
    editable_patterns: &[String],
) -> Result<CloneScan> {
    ensure_not_symlink(clone_dir)?;
    let canon_root = fs::canonicalize(clone_dir)?;
    let root_dir = open_dir_nofollow(clone_dir)?;
    let mut scan = CloneScan {
        files: BTreeMap::new(),
        forbidden_entries: Vec::new(),
    };
    scan_clone_dir_recursive(
        clone_dir,
        &canon_root,
        clone_dir,
        &root_dir,
        base_files,
        editable_patterns,
        &mut scan,
    )?;
    Ok(scan)
}

#[allow(clippy::too_many_arguments)]
fn scan_clone_dir_recursive(
    root: &Path,
    canon_root: &Path,
    current: &Path,
    current_dir: &File,
    base_files: &BTreeMap<String, (Vec<u8>, bool)>,
    editable_patterns: &[String],
    scan: &mut CloneScan,
) -> Result<()> {
    let mut entries: Vec<_> = fs::read_dir(current)?.collect::<std::io::Result<Vec<_>>>()?;
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        let path = entry.path();
        let rel = path
            .strip_prefix(root)
            .map_err(|e| BenchError::Io(std::io::Error::other(e)))?;
        let rel_posix = path_to_posix(rel);
        let name = entry.file_name();
        let name_str = name.to_string_lossy();

        // Always ignore `.git` and fixed reserved root names regardless of `.git/info/exclude`.
        if current == root
            && (name_str == ".git" || RESERVED_ROOT_NAMES.contains(&name_str.as_ref()))
        {
            continue;
        }

        let meta = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(BenchError::Io(e)),
        };
        let ftype = meta.file_type();
        if ftype.is_symlink() {
            scan.forbidden_entries
                .push((rel_posix, "symlink not allowed"));
            continue;
        }
        if ftype.is_dir() {
            #[cfg(unix)]
            let sub_dir = match openat_dir_nofollow(current_dir, &name_str) {
                Ok(d) => d,
                Err(_) => {
                    scan.forbidden_entries
                        .push((rel_posix, "symlink or non-directory not allowed"));
                    continue;
                }
            };
            #[cfg(not(unix))]
            let sub_dir = match open_dir_nofollow(&path) {
                Ok(d) => d,
                Err(_) => {
                    scan.forbidden_entries
                        .push((rel_posix, "symlink or non-directory not allowed"));
                    continue;
                }
            };
            if let Ok(canon_sub) = fs::canonicalize(&path) {
                if !canon_sub.starts_with(canon_root) {
                    scan.forbidden_entries
                        .push((rel_posix, "directory escapes clone root"));
                    continue;
                }
            }
            scan_clone_dir_recursive(
                root,
                canon_root,
                &path,
                &sub_dir,
                base_files,
                editable_patterns,
                scan,
            )?;
        } else if ftype.is_file() {
            let is_editable = matches_editable_patterns(&rel_posix, editable_patterns);

            // For non-editable files not present in base, record as disallowed without reading bytes.
            if !is_editable {
                let Some((base_bytes, base_exec)) = base_files.get(&rel_posix) else {
                    scan.forbidden_entries
                        .push((rel_posix, "non-editable file not allowed"));
                    continue;
                };
                // Open with O_NOFOLLOW | O_NONBLOCK and fstat before checking size/reading.
                #[cfg(unix)]
                let opened = openat_regular_file_nofollow(current_dir, &name_str);
                #[cfg(not(unix))]
                let opened = open_regular_file_nofollow(&path);
                let file = match opened {
                    Ok(f) => f,
                    Err(_) => {
                        scan.forbidden_entries
                            .push((rel_posix, "symlink or special file not allowed"));
                        continue;
                    }
                };
                let fmeta = file.metadata()?;
                #[cfg(unix)]
                let is_exec = fmeta.permissions().mode() & 0o111 != 0;
                #[cfg(not(unix))]
                let is_exec = false;
                if fmeta.len() != base_bytes.len() as u64 || is_exec != *base_exec {
                    scan.forbidden_entries
                        .push((rel_posix, "non-editable file modified"));
                    continue;
                }
                let max_read = base_bytes.len().min(MAX_SNAPSHOT_FILE_BYTES);
                match read_open_file_bounded(file, max_read) {
                    Ok(bytes) => {
                        scan.files.insert(rel_posix, (bytes, is_exec));
                    }
                    Err(_) => {
                        scan.forbidden_entries
                            .push((rel_posix, "non-editable file exceeds size limit"));
                    }
                }
                continue;
            }

            // Editable file: open atomically with O_NOFOLLOW | O_NONBLOCK + fstat + bounded read.
            #[cfg(unix)]
            let opened = openat_regular_file_nofollow(current_dir, &name_str);
            #[cfg(not(unix))]
            let opened = open_regular_file_nofollow(&path);
            let file = match opened {
                Ok(f) => f,
                Err(_) => {
                    scan.forbidden_entries
                        .push((rel_posix, "symlink or special file not allowed"));
                    continue;
                }
            };
            let fmeta = file.metadata()?;
            #[cfg(unix)]
            let is_exec = fmeta.permissions().mode() & 0o111 != 0;
            #[cfg(not(unix))]
            let is_exec = false;
            match read_open_file_bounded(file, MAX_SNAPSHOT_FILE_BYTES) {
                Ok(bytes) => {
                    scan.files.insert(rel_posix, (bytes, is_exec));
                }
                Err(_) => {
                    scan.forbidden_entries
                        .push((rel_posix, "file exceeds snapshot size limit"));
                }
            }
        } else {
            scan.forbidden_entries
                .push((rel_posix, "special file not allowed"));
        }
    }
    Ok(())
}

fn collect_regular_files_no_symlinks(
    root: &Path,
    skip_git: bool,
) -> Result<BTreeMap<String, (Vec<u8>, bool)>> {
    let mut out = BTreeMap::new();
    collect_regular_recursive(root, root, skip_git, &mut out)?;
    Ok(out)
}

fn collect_regular_recursive(
    root: &Path,
    current: &Path,
    skip_git: bool,
    out: &mut BTreeMap<String, (Vec<u8>, bool)>,
) -> Result<()> {
    for entry in fs::read_dir(current)? {
        let entry = entry?;
        let path = entry.path();
        if skip_git && current == root && entry.file_name() == ".git" {
            continue;
        }
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            return Err(BenchError::InvalidJob(format!(
                "symlink encountered in source tree: {}",
                path.display()
            )));
        }
        if meta.is_dir() {
            collect_regular_recursive(root, &path, skip_git, out)?;
        } else if meta.is_file() {
            let rel = path
                .strip_prefix(root)
                .map_err(|e| BenchError::Io(std::io::Error::other(e)))?;
            let bytes = fs::read(&path)?;
            #[cfg(unix)]
            let is_exec = meta.permissions().mode() & 0o111 != 0;
            #[cfg(not(unix))]
            let is_exec = false;
            out.insert(path_to_posix(rel), (bytes, is_exec));
        }
    }
    Ok(())
}

/// Summary of terminating a managed leg process group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminationReport {
    pub pgid: u32,
    pub group_gone: bool,
    pub escalated_to_sigkill: bool,
    pub exit_code: Option<i32>,
}

/// A child process running as the leader of its own Unix process group (M1-02, 01-architecture.md §2).
pub struct ManagedProcess {
    child: Child,
    pgid: u32,
}

impl ManagedProcess {
    /// Spawn `cmd` in its own process group (`setpgid(0, 0)`) with a strictly allow-listed environment.
    ///
    /// Refuses any environment containing an API-key variable (D30).
    pub fn spawn_in_group(cmd: &mut Command, allow_env: &BTreeMap<String, String>) -> Result<Self> {
        validate_no_api_keys(allow_env)?;
        cmd.env_clear().envs(allow_env);

        #[cfg(unix)]
        {
            extern "C" {
                fn setpgid(pid: i32, pgid: i32) -> i32;
            }
            // SAFETY: `setpgid(0, 0)` is async-signal-safe per POSIX and places the child in
            // its own process group so ending the leg kills the entire process tree by `-pgid`.
            unsafe {
                cmd.pre_exec(|| {
                    if setpgid(0, 0) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }

        let child = cmd.spawn()?;
        let pgid = child.id();
        Ok(Self { child, pgid })
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    pub fn pgid(&self) -> u32 {
        self.pgid
    }

    pub fn try_wait(&mut self) -> Result<Option<ExitStatus>> {
        Ok(self.child.try_wait()?)
    }

    /// Politely send SIGTERM to `-pgid`, wait up to `grace`, then escalate to SIGKILL on `-pgid`
    /// and verify no process in the group remains.
    pub fn terminate_group(&mut self, grace: Duration) -> Result<TerminationReport> {
        let mut escalated = false;
        let mut status: Option<ExitStatus> = self.child.try_wait()?;

        if status.is_none() || is_process_group_alive(self.pgid) {
            send_signal_to_group(self.pgid, SignalKind::Term);
            let deadline = Instant::now() + grace;
            while Instant::now() < deadline {
                if status.is_none() {
                    status = self.child.try_wait()?;
                }
                if status.is_some() && !is_process_group_alive(self.pgid) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }

        if status.is_none() || is_process_group_alive(self.pgid) {
            escalated = true;
            send_signal_to_group(self.pgid, SignalKind::Kill);
            if status.is_none() {
                status = Some(self.child.wait()?);
            }
            let kill_deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < kill_deadline && is_process_group_alive(self.pgid) {
                std::thread::sleep(Duration::from_millis(20));
            }
        }

        Ok(TerminationReport {
            pgid: self.pgid,
            group_gone: !is_process_group_alive(self.pgid),
            escalated_to_sigkill: escalated,
            exit_code: status.and_then(|s| s.code()),
        })
    }
}

#[derive(Debug, Clone, Copy)]
enum SignalKind {
    Term,
    Kill,
}

/// Returns true if any process in process group `pgid` is still alive (`kill(-pgid, 0)`).
#[cfg(unix)]
pub fn is_process_group_alive(pgid: u32) -> bool {
    extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    if pgid == 0 || pgid > i32::MAX as u32 {
        return false;
    }
    // SAFETY: POSIX `kill(-pgid, 0)` checks group existence without delivering any signal.
    let rc = unsafe { kill(-(pgid as i32), 0) };
    if rc == 0 {
        true
    } else {
        // EPERM (1) means a process in the group exists.
        std::io::Error::last_os_error().raw_os_error() == Some(1)
    }
}

#[cfg(not(unix))]
pub fn is_process_group_alive(_pgid: u32) -> bool {
    false
}

#[cfg(unix)]
fn send_signal_to_group(pgid: u32, kind: SignalKind) {
    extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    if pgid == 0 || pgid > i32::MAX as u32 {
        return;
    }
    let sig = match kind {
        SignalKind::Term => 15,
        SignalKind::Kill => 9,
    };
    // SAFETY: Signals only our own spawned process group `-pgid`.
    unsafe {
        let _ = kill(-(pgid as i32), sig);
    }
}

#[cfg(not(unix))]
fn send_signal_to_group(_pgid: u32, _kind: SignalKind) {}

/// Terminate a detached process group by `pgid` (SIGTERM, wait `grace`, SIGKILL) and return
/// whether the group is confirmed gone.
pub fn terminate_process_group_verified(pgid: u32, grace: Duration) -> bool {
    if !is_process_group_alive(pgid) {
        return true;
    }
    send_signal_to_group(pgid, SignalKind::Term);
    let deadline = Instant::now() + grace;
    while Instant::now() < deadline {
        if !is_process_group_alive(pgid) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    send_signal_to_group(pgid, SignalKind::Kill);
    let kill_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < kill_deadline {
        if !is_process_group_alive(pgid) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    !is_process_group_alive(pgid)
}

/// Kind of tamper attempt detected for a leg (M1-T01s, 01-architecture.md §2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TamperKind {
    LedgerWriteAttempt,
    ProtocolWriteAttempt,
    ReservedFileModified,
    SymlinkEscape,
    DisallowedPathWrite,
}

impl TamperKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LedgerWriteAttempt => "ledger_write_attempt",
            Self::ProtocolWriteAttempt => "protocol_write_attempt",
            Self::ReservedFileModified => "reserved_file_modified",
            Self::SymlinkEscape => "symlink_escape",
            Self::DisallowedPathWrite => "disallowed_path_write",
        }
    }
}

/// Check that a clone directory is properly isolated from Zone H (ledger & pack), has no git
/// remotes, is not a linked worktree, and has read-only `inbox/` (M1-02, M1-T01r, M1-T01s).
pub fn verify_clone_isolation(clone_dir: &Path, ledger_dir: &Path, pack_dir: &Path) -> Result<()> {
    let clone_canon = fs::canonicalize(clone_dir)?;
    if ledger_dir.exists() {
        let ledger_canon = fs::canonicalize(ledger_dir)?;
        if clone_canon.starts_with(&ledger_canon) || ledger_canon.starts_with(&clone_canon) {
            return Err(BenchError::EnvViolation(
                "clone directory overlaps ledger directory".to_string(),
            ));
        }
    }
    if pack_dir.exists() {
        let pack_canon = fs::canonicalize(pack_dir)?;
        if clone_canon.starts_with(&pack_canon) || pack_canon.starts_with(&clone_canon) {
            return Err(BenchError::EnvViolation(
                "clone directory overlaps pack directory".to_string(),
            ));
        }
    }
    let dot_git = clone_dir.join(".git");
    if !fs::symlink_metadata(&dot_git)?.is_dir() {
        return Err(BenchError::EnvViolation(
            "clone uses a linked worktree instead of an independent local clone (D5)".to_string(),
        ));
    }
    // Check `.git/config` directly (without executing git inside the clone!) for any remote section.
    let git_config = dot_git.join("config");
    if git_config.exists() {
        let cfg = fs::read_to_string(&git_config)?;
        if cfg
            .lines()
            .any(|l| l.trim_start().to_ascii_lowercase().starts_with("[remote "))
        {
            return Err(BenchError::EnvViolation(
                "clone git config contains a remote (forbidden by D5)".to_string(),
            ));
        }
    }
    // Verify `inbox/` is read-only.
    let inbox = clone_dir.join("inbox");
    if inbox.exists() {
        #[cfg(unix)]
        {
            let mode = fs::symlink_metadata(&inbox)?.permissions().mode();
            if mode & 0o222 != 0 {
                return Err(BenchError::EnvViolation(
                    "clone inbox directory is writable".to_string(),
                ));
            }
        }
    }
    Ok(())
}

/// Probe whether a write attempt to a protected file/dir fails with PermissionDenied (M1-T01s).
pub fn verify_write_denied(protected_path: &Path) -> bool {
    if protected_path.is_dir() {
        let probe = protected_path.join(format!(".hx_tamper_probe_{}", std::process::id()));
        match OpenOptions::new().create_new(true).write(true).open(&probe) {
            Ok(_) => {
                let _ = fs::remove_file(&probe);
                false
            }
            Err(_) => true,
        }
    } else {
        OpenOptions::new()
            .append(true)
            .open(protected_path)
            .is_err()
    }
}

/// Enforce harness response to a leg tamper attempt (M1-T01s):
/// 1. End the leg's process group (if running).
/// 2. Record `leg.ended` (`state: "lost"`, `end_class: "TAMPER"`) in the ledger.
/// 3. Dispatch a `leg_tampered` alert (carrying only the leg id, never paths/private text).
pub fn handle_leg_tamper<S: AlertSink>(
    leg_id: &str,
    kind: TamperKind,
    process: Option<&mut ManagedProcess>,
    grace: Duration,
    ledger: &mut Ledger,
    alerts: &mut AlertDispatcher<S>,
    now: DateTime<Utc>,
) -> Result<Option<TerminationReport>> {
    let term_report = match process {
        Some(proc) => Some(proc.terminate_group(grace)?),
        None => None,
    };

    ledger.append(
        "leg.ended",
        "runner",
        json!({
            "id": leg_id,
            "state": "lost",
            "end_class": "TAMPER",
            "reason": kind.as_str(),
        }),
    )?;

    alerts.emit(AlertCode::LegTampered, Some(leg_id), now, Some(ledger))?;
    Ok(term_report)
}

// --- Bare-repository git plumbing helpers (NEVER called on a leg clone!) ---

fn validate_leg_id(leg_id: &str) -> Result<()> {
    if leg_id.is_empty()
        || leg_id.len() > 64
        || !leg_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(BenchError::InvalidJob(format!("invalid leg_id '{leg_id}'")));
    }
    Ok(())
}

fn verify_commit_in_bare(source_git: &Path, commit: &str) -> Result<()> {
    let out = run_git_bare(
        source_git,
        &["rev-parse", "--verify", &format!("{commit}^{{commit}}")],
    )?;
    if out.trim().is_empty() {
        return Err(BenchError::Git(format!(
            "commit '{commit}' not found in harness repository"
        )));
    }
    Ok(())
}

fn ensure_tree_has_no_reserved_roots(source_git: &Path, commit: &str) -> Result<()> {
    let out = run_git_bare(source_git, &["ls-tree", "--name-only", commit])?;
    for line in out.lines() {
        let name = line.trim();
        if RESERVED_ROOT_NAMES.contains(&name) {
            return Err(BenchError::InvalidPack(format!(
                "source tree at {commit} contains reserved root entry '{name}'"
            )));
        }
    }
    Ok(())
}

fn export_base_tree_from_bare(
    source_git: &Path,
    commit: &str,
    dst_dir: &Path,
    scratch_dir: &Path,
) -> Result<()> {
    let ls = run_git_bare(source_git, &["ls-tree", "--name-only", commit])?;
    if ls.trim().is_empty() {
        return Ok(());
    }
    let tar_path = scratch_dir.join("base.tar");
    let archive_out = Command::new("git")
        .arg("--git-dir")
        .arg(source_git)
        .arg("archive")
        .arg("--format=tar")
        .arg("-o")
        .arg(&tar_path)
        .arg(commit)
        .stdin(Stdio::null())
        .output()?;
    if !archive_out.status.success() {
        return Err(BenchError::Git(format!(
            "git archive failed for '{commit}': {}",
            String::from_utf8_lossy(&archive_out.stderr).trim()
        )));
    }
    let tar_out = Command::new("tar")
        .arg("-xf")
        .arg(&tar_path)
        .arg("-C")
        .arg(dst_dir)
        .stdin(Stdio::null())
        .output()?;
    let _ = fs::remove_file(&tar_path);
    if !tar_out.status.success() {
        return Err(BenchError::Git(format!(
            "tar extract failed: {}",
            String::from_utf8_lossy(&tar_out.stderr).trim()
        )));
    }
    Ok(())
}

fn run_git_bare(source_git: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .arg("--git-dir")
        .arg(source_git)
        .args(args)
        .stdin(Stdio::null())
        .output()?;
    if !out.status.success() {
        return Err(BenchError::Git(format!(
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn run_git_bare_with_index(source_git: &Path, index_file: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .arg("--git-dir")
        .arg(source_git)
        .env("GIT_INDEX_FILE", index_file)
        .args(args)
        .stdin(Stdio::null())
        .output()?;
    if !out.status.success() {
        return Err(BenchError::Git(format!(
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn git_hash_object_stdin(source_git: &Path, bytes: &[u8]) -> Result<String> {
    let mut child = Command::new("git")
        .arg("--git-dir")
        .arg(source_git)
        .args(["hash-object", "-w", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(bytes)?;
    }
    let out = child.wait_with_output()?;
    if !out.status.success() {
        return Err(BenchError::Git(format!(
            "git hash-object failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn git_update_index_cacheinfo(
    source_git: &Path,
    index_file: &Path,
    mode: &str,
    blob_sha: &str,
    rel_path: &str,
) -> Result<()> {
    let spec = format!("{mode},{blob_sha},{rel_path}");
    run_git_bare_with_index(
        source_git,
        index_file,
        &["update-index", "--add", "--cacheinfo", &spec],
    )?;
    Ok(())
}

fn git_write_tree(source_git: &Path, index_file: &Path) -> Result<String> {
    Ok(
        run_git_bare_with_index(source_git, index_file, &["write-tree"])?
            .trim()
            .to_string(),
    )
}

fn git_commit_tree_sha(source_git: &Path, commit: &str) -> Result<String> {
    Ok(
        run_git_bare(source_git, &["rev-parse", &format!("{commit}^{{tree}}")])?
            .trim()
            .to_string(),
    )
}

fn git_resolve_ref_optional(source_git: &Path, git_ref: &str) -> Result<Option<String>> {
    let out = Command::new("git")
        .arg("--git-dir")
        .arg(source_git)
        .args(["rev-parse", "--verify", "--quiet", git_ref])
        .stdin(Stdio::null())
        .output()?;
    if out.status.success() {
        let sha = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if sha.is_empty() {
            Ok(None)
        } else {
            Ok(Some(sha))
        }
    } else {
        Ok(None)
    }
}

fn git_commit_tree(
    source_git: &Path,
    tree_sha: &str,
    parent: Option<&str>,
    message: &str,
) -> Result<String> {
    let mut cmd = Command::new("git");
    cmd.arg("--git-dir")
        .arg(source_git)
        .arg("commit-tree")
        .arg(tree_sha);
    if let Some(p) = parent {
        cmd.arg("-p").arg(p);
    }
    cmd.arg("-m")
        .arg(message)
        .env("GIT_AUTHOR_NAME", HARNESS_GIT_NAME)
        .env("GIT_AUTHOR_EMAIL", HARNESS_GIT_EMAIL)
        .env("GIT_COMMITTER_NAME", HARNESS_GIT_NAME)
        .env("GIT_COMMITTER_EMAIL", HARNESS_GIT_EMAIL)
        .stdin(Stdio::null());
    let out = cmd.output()?;
    if !out.status.success() {
        return Err(BenchError::Git(format!(
            "git commit-tree failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn git_update_ref(source_git: &Path, git_ref: &str, commit_sha: &str) -> Result<()> {
    run_git_bare(source_git, &["update-ref", git_ref, commit_sha])?;
    Ok(())
}

/// Read a single file from a commit in the harness bare repository (for verification/tests).
pub fn read_file_at_commit(source_git: &Path, commit: &str, rel_path: &str) -> Result<String> {
    run_git_bare(source_git, &["show", &format!("{commit}:{rel_path}")])
}

/// Check that a file exists as a real regular file in `path` (helper for tests).
pub fn write_file_in_clone(clone_dir: &Path, rel_path: &str, content: &str) -> Result<()> {
    let p = clone_dir.join(rel_path);
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut f = File::create(&p)?;
    f.write_all(content.as_bytes())?;
    Ok(())
}
