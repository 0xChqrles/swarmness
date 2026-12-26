//! Shared set-up of the tests of a judge of kind `program`: a copy of the toy pack, a small
//! repository, a goal and a plan, all driven through the `hx` binary.

#![allow(dead_code)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use hx_core::Ledger;
use serde_json::Value;
use tempfile::TempDir;

pub const CHARTER: &str = r#"
[goal]
statement = "Make the toy score higher."

[done]
text = "The toy score is 1501 or more."

[budget]
quota_share = { claude = 0.5 }
owner_minutes_per_week = 30
money = 0
"#;

pub const LIMIT: &str = "The number of kept items must not fall.";

/// The plan that the toy pack ships, with `extra` stages, tripwires and planted cases.
pub fn plan(extra: &str) -> String {
    let shipped = fs::read_to_string(toy_pack_dir().join("plan.toml")).expect("plan.toml");
    let (head, rest) = shipped.split_once("[[exploit]]").expect("an exploit");
    format!("{head}{extra}\n[[exploit]]{rest}")
}

/// A stage `kept` and a wire on it that measures [`LIMIT`], with a planted case that breaks it.
pub fn wire(max_loss: f64) -> String {
    format!(
        r#"
[[stage]]
id = "kept"
type = "tripwire"
part = "working"
cmd = "./kept"
needs = "none"
cost = {{ seconds = 1 }}

[[tripwire]]
id = "kept_items"
stage = "kept"
limit = "{LIMIT}"
max_loss = {max_loss}

[[planted]]
id = "fewer"
made_by = "variants/fewer"
expect = "worse"
caught_by = "tripwire:kept_items"
"#
    )
}

pub fn charter_with_limit() -> String {
    format!("{CHARTER}\n[[limit]]\ntext = \"{LIMIT}\"\n")
}

pub struct Setup {
    pub dir: TempDir,
    pub home: PathBuf,
    pub pack: PathBuf,
    pub repo: PathBuf,
}

impl Setup {
    /// A home with nothing in it, a copy of the toy pack and a repository that holds its tree.
    pub fn new() -> Self {
        Self::with_pack(|_| {})
    }

    /// Same, with changes to the pack made before the repository is created from its tree.
    pub fn with_pack(change: impl FnOnce(&Path)) -> Self {
        Self::from_pack(&toy_pack_dir(), change)
    }

    /// Same, with a copy of another pack.
    pub fn from_pack(from: &Path, change: impl FnOnce(&Path)) -> Self {
        let dir = TempDir::new().expect("temp dir");
        let pack = dir.path().join("pack");
        copy_tree(from, &pack);
        change(&pack);
        let repo = dir.path().join("repo");
        copy_tree(&pack.join("tree"), &repo);
        git(&repo, &["init", "-q", "-b", "main"]);
        let setup = Self {
            home: dir.path().join("home"),
            dir,
            pack,
            repo,
        };
        setup.commit("base");
        setup
    }

    pub fn hx(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_hx"))
            .arg("--home")
            .arg(&self.home)
            .arg("--pack")
            .arg(&self.pack)
            .arg("--repo")
            .arg(&self.repo)
            .args(args)
            .current_dir(self.dir.path())
            .env_remove("HX_HOME")
            .env_remove("HX_PACK")
            .env_remove("HX_REPO")
            .output()
            .expect("run hx")
    }

    /// Runs `hx`, checks its exit code and gives what it printed on both streams.
    pub fn exits(&self, code: i32, args: &[&str]) -> String {
        let out = self.hx(args);
        let text = said(&out);
        assert_eq!(out.status.code(), Some(code), "hx {args:?}\n{text}");
        text
    }

    /// Runs `hx --json` and reads the object it printed.
    pub fn json(&self, code: i32, args: &[&str]) -> Value {
        let mut all = vec!["--json"];
        all.extend_from_slice(args);
        let out = self.hx(&all);
        assert_eq!(out.status.code(), Some(code), "hx {args:?}\n{}", said(&out));
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}\n{}", said(&out)))
    }

    pub fn write(&self, name: &str, text: &str) -> String {
        let path = self.dir.path().join(name);
        fs::write(&path, text).expect("write file");
        path.to_string_lossy().into_owned()
    }

    pub fn goal(&self, id: &str, charter: &str) {
        let file = self.write(&format!("{id}.toml"), charter);
        self.exits(0, &["goal", "new", &file, "--id", id]);
    }

    /// Records and adopts `plan` for the goal it names; the judge's id comes back.
    pub fn adopt(&self, goal: &str, plan: &str) -> String {
        let file = self.write("plan.toml", &plan.replace("\"g1\"", &format!("\"{goal}\"")));
        let recorded = self.json(0, &["judge", "plan", goal, &file]);
        let id = recorded["plan"].as_str().expect("plan id").to_string();
        let adopted = self.json(0, &["judge", "adopt", &id]);
        adopted["judge"].as_str().expect("judge id").to_string()
    }

    /// Goal `g1` with `plan` adopted, tested and locked as `k1`.
    pub fn locked(&self, charter: &str, plan: &str) {
        self.goal("g1", charter);
        assert_eq!(self.adopt("g1", plan), "k1");
        self.exits(0, &["judge", "test", "k1"]);
        self.exits(0, &["judge", "lock", "k1"]);
    }

    pub fn commit(&self, message: &str) -> String {
        git(&self.repo, &["add", "-A"]);
        git(
            &self.repo,
            &["commit", "-q", "--allow-empty", "-m", message],
        );
        git(&self.repo, &["rev-parse", "HEAD"])
    }

    /// Commits the folder `overlay` of the pack on top of the first commit.
    pub fn variant(&self, overlay: &str) -> String {
        git(&self.repo, &["checkout", "-q", "main"]);
        git(&self.repo, &["checkout", "-q", "-B", "try"]);
        copy_tree(&self.pack.join("variants").join(overlay), &self.repo);
        let commit = self.commit(overlay);
        git(&self.repo, &["checkout", "-q", "main"]);
        commit
    }

    pub fn ledger(&self) -> Ledger {
        Ledger::open_read_only(&self.home).expect("open the ledger")
    }

    /// Every event of the ledger, as written.
    pub fn events(&self) -> Vec<Value> {
        fs::read_to_string(self.home.join("ledger/events.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).expect("event"))
            .collect()
    }

    pub fn events_of(&self, kind: &str) -> Vec<Value> {
        self.events()
            .into_iter()
            .filter(|e| e["type"] == kind)
            .collect()
    }

    pub fn text(&self, sql: &str) -> Option<String> {
        self.ledger()
            .connection()
            .query_row(sql, [], |r| r.get(0))
            .expect(sql)
    }

    pub fn judge_state(&self, judge: &str) -> String {
        self.text(&format!("SELECT state FROM judge WHERE id = '{judge}'"))
            .expect("state")
    }
}

/// Adds `./kept`, which counts the kept items of an artifact, and two overlays: one that gains
/// 1.2 and keeps every item, one that gains 1.2 and loses three.
pub fn add_kept_items(pack: &Path) {
    write_exe(
        &pack.join("kept"),
        r#"#!/usr/bin/env python3
import json, pathlib, sys
lines = (pathlib.Path(sys.argv[1]) / "solver" / "items.txt").read_text().split()
print("counting")
print(json.dumps({"v": 1, "value": len(lines)}))
"#,
    );
    fs::write(pack.join("tree/solver/items.txt"), "a\nb\nc\nd\ne\n").unwrap();
    copy_tree(
        &pack.join("variants/gain-1.2"),
        &pack.join("variants/fewer"),
    );
    fs::write(pack.join("variants/fewer/solver/items.txt"), "a\nb\n").unwrap();
}

pub fn write_exe(path: &Path, text: &str) {
    fs::write(path, text).expect("write program");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod");
}

pub fn said(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

pub fn toy_pack_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packs/toy")
        .canonicalize()
        .expect("toy pack")
}

pub fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=toy",
            "-c",
            "user.email=toy@example.invalid",
        ])
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .output()
        .expect("run git");
    assert!(out.status.success(), "git {args:?}\n{}", said(&out));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

pub fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("create folder");
    for entry in fs::read_dir(from).expect("read folder") {
        let entry = entry.expect("entry");
        let target = to.join(entry.file_name());
        if entry.file_name() == "__pycache__" {
            continue;
        }
        if entry.path().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).expect("copy file");
        }
    }
}
