//! What a pack of kind `program` says about its timed run (`03-pack-interface.md` §2.4, §9).

use hx_core::{run_pack_conformance, CheckStatus, Pack};
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

/// A copy of the toy pack with one line of `pack.toml` changed.
fn toy(from: &str, to: &str) -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let pack = dir.path().join("pack");
    copy_tree(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/toy"),
        &pack,
    );
    let text = fs::read_to_string(pack.join("pack.toml")).unwrap();
    assert!(text.contains(from), "{from}");
    fs::write(pack.join("pack.toml"), text.replace(from, to)).unwrap();
    (dir, pack)
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

#[test]
fn odd_rounds_do_not_load() {
    let (_dir, pack) = toy("rounds = 4", "rounds = 3");
    let said = Pack::load(&pack, None).unwrap_err().to_string();
    assert!(
        said.contains("protocol.rounds must be a positive even integer, got 3"),
        "{said}"
    );
    let (_dir, pack) = toy("rounds = 4", "rounds = 2");
    assert_eq!(Pack::load(&pack, None).unwrap().manifest.protocol.rounds, 2);
}

#[test]
fn a_run_that_waits_for_no_age_cannot_be_late() {
    // The toy's set-up takes a second, which such a pack has to allow.
    let (_dir, pack) = toy(
        "start_age_s = 5.0\nage_tolerance_s = 0.05",
        "start_age_s = 0\nage_tolerance_s = 1.5",
    );
    let report = run_pack_conformance(&pack).unwrap();
    let late = report.checks.iter().find(|c| c.name == "late").unwrap();
    assert_eq!(late.status, CheckStatus::NotApplicable, "{report:?}");
    assert!(report.passed, "{report:?}");
}
