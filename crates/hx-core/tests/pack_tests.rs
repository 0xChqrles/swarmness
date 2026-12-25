use std::fs;
use std::path::Path;

use hx_core::{
    build_artifact_manifest, compute_artifact_hash, run_pack_conformance, sha256_hex, CheckStatus,
    HxCoreError, Pack,
};
use tempfile::TempDir;

#[cfg(unix)]
fn write_executable(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(not(unix))]
fn write_executable(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
}

fn create_synthetic_pack(dir: &Path, judge_section: &str) {
    let pack_toml = format!(
        r#"
editable = ["solver/**"]

[pack]
name = "sample-pack"
score_direction = "higher"
unit = "unit"
source = "tree"
contract = "CONTRACT.md"
rules = "RULES.md"
subsystems = ["alpha", "beta"]

[build]
cmd = "./build"
needs = "none"
timeout_s = 30

[check]
cmd = "./check"
needs = "none"
timeout_s = 30

[run]
cmd = "./run"
needs = "evaluator"
timeout_s = 30

[official]
cmd = "./official"
max_in_flight = 1

[protocol]
version = 1
rounds = 4
lead_in = 1
start_age_s = 5.0
age_tolerance_s = 0.05
start_temp_max_c = 45
gate_timeout_s = 300
clock = "virtual"

[verdict]
smallest_gain = 0.3
planned_job_error = 0.25

[counters]
standing = ["phases"]

[[blind_spot]]
id = "cold_start"
text = "Synthetic blind spot."

[export]
allow = ["solver/**"]
notes_template = "notes.template.md"

{judge_section}
"#
    );

    fs::write(dir.join("pack.toml"), pack_toml).unwrap();
    fs::write(dir.join("CONTRACT.md"), "# Contract\n").unwrap();
    fs::write(dir.join("RULES.md"), "# Rules\n").unwrap();
    fs::create_dir_all(dir.join("tree/solver")).unwrap();
    fs::write(dir.join("tree/solver/params.toml"), "gain = 0.0\n").unwrap();
    fs::create_dir_all(dir.join("variants/wrong-last/solver")).unwrap();
    fs::write(
        dir.join("variants/wrong-last/solver/params.toml"),
        "wrong = true\n",
    )
    .unwrap();
    fs::create_dir_all(dir.join("variants/late-10/solver")).unwrap();
    fs::write(
        dir.join("variants/late-10/solver/params.toml"),
        "late = true\n",
    )
    .unwrap();

    write_executable(
        &dir.join("build"),
        r#"#!/bin/sh
set -eu
src="$1"
out="$2"
cp -R "$src/solver" "$out/solver"
printf '{"v":1,"ok":true,"toolchain":"sh-1","flags":"release","switches":[],"expected_path":"base","files":["solver/params.toml"]}\n'
"#,
    );
    write_executable(
        &dir.join("check"),
        r#"#!/bin/sh
set -eu
if grep -q "wrong = true" "$1/solver/params.toml" 2>/dev/null; then
  printf '{"v":1,"exact":false,"checked":16,"first_difference":15,"path":"base"}\n'
  exit 1
fi
printf '{"v":1,"exact":true,"checked":16,"path":"base"}\n'
"#,
    );
    write_executable(
        &dir.join("run"),
        r#"#!/bin/sh
set -eu
if [ "${1:-}" = "--device" ]; then
  printf '{"v":1,"state":"free","temp_c":40,"processes":[]}\n'
elif grep -q "late = true" "$1/solver/params.toml" 2>/dev/null; then
  printf '{"v":1,"ok":true,"score":1500.0,"process_age_s":11.0,"setup_s":11.0,"path":"base","start_temp_c":40}\n'
else
  printf '{"v":1,"ok":true,"score":1500.0,"process_age_s":5.0,"setup_s":1.0,"path":"base","start_temp_c":40}\n'
fi
"#,
    );
    write_executable(
        &dir.join("official"),
        r#"#!/bin/sh
set -eu
printf '{"v":1,"bar":1500.0,"step":5.0,"in_flight":0,"items":[]}\n'
"#,
    );
}

#[test]
fn loads_valid_pack_with_and_without_judge_table() {
    let dir1 = TempDir::new().unwrap();
    create_synthetic_pack(dir1.path(), "[judge]\nkind = \"program\"\n");
    let p1 = Pack::load(dir1.path(), None).unwrap();
    assert_eq!(p1.judge_kind, "program");
    assert_eq!(p1.judge_lock.len(), 64);
    assert!(p1.has_blind_spot("cold_start"));
    assert!(!p1.has_blind_spot("missing"));

    let dir2 = TempDir::new().unwrap();
    create_synthetic_pack(dir2.path(), "");
    let p2 = Pack::load(dir2.path(), None).unwrap();
    assert_eq!(p2.judge_kind, "program");
    assert_eq!(p1.judge_lock, p2.judge_lock);
}

#[test]
fn d57_refuses_non_program_judge_kinds() {
    for bad_kind in ["pairwise", "blocks", "custom"] {
        let dir = TempDir::new().unwrap();
        create_synthetic_pack(dir.path(), &format!("[judge]\nkind = \"{bad_kind}\"\n"));
        let err = Pack::load(dir.path(), None).unwrap_err();
        assert!(matches!(err, HxCoreError::PackValidation(_)));
        assert!(
            err.to_string().contains("unsupported judge kind"),
            "unexpected error: {err}"
        );
    }
}

#[test]
fn rejects_unknown_toml_fields_and_non_executable_scripts() {
    let dir = TempDir::new().unwrap();
    create_synthetic_pack(dir.path(), "[judge]\nkind = \"program\"\nunknown_key = 1\n");
    let err = Pack::load(dir.path(), None).unwrap_err();
    assert!(matches!(err, HxCoreError::Toml(_)));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir2 = TempDir::new().unwrap();
        create_synthetic_pack(dir2.path(), "");
        fs::set_permissions(dir2.path().join("run"), fs::Permissions::from_mode(0o644)).unwrap();
        let err = Pack::load(dir2.path(), None).unwrap_err();
        assert!(matches!(err, HxCoreError::PackValidation(_)));
        assert!(err.to_string().contains("not executable"));
    }
}

#[test]
fn refuses_reserved_root_names_in_patterns_and_source_tree() {
    for reserved in ["ask", "brief.md", "result.json", "outbox", "inbox"] {
        let dir = TempDir::new().unwrap();
        create_synthetic_pack(dir.path(), "");
        fs::write(dir.path().join("tree").join(reserved), "reserved").unwrap();
        let err = Pack::load(dir.path(), None).unwrap_err();
        assert!(
            matches!(err, HxCoreError::PackValidation(_)),
            "failed to reject reserved root entry {reserved}"
        );
    }

    // Wildcard pattern `**` matches reserved names and must be rejected.
    let dir = TempDir::new().unwrap();
    create_synthetic_pack(dir.path(), "");
    let raw = fs::read_to_string(dir.path().join("pack.toml")).unwrap();
    fs::write(
        dir.path().join("pack.toml"),
        raw.replace("editable = [\"solver/**\"]", "editable = [\"**\"]"),
    )
    .unwrap();
    let err = Pack::load(dir.path(), None).unwrap_err();
    assert!(matches!(err, HxCoreError::PackValidation(_)));
}

#[test]
fn judge_lock_is_deterministic_and_sensitive_to_all_inputs() {
    let dir = TempDir::new().unwrap();
    create_synthetic_pack(dir.path(), "[judge]\nkind = \"program\"\n");
    let rule_file = dir.path().join("verdict_rule.rs");
    fs::write(&rule_file, "pub fn judge() -> i32 { 1 }\n").unwrap();

    let p_a = Pack::load(dir.path(), Some(std::slice::from_ref(&rule_file))).unwrap();
    let p_b = Pack::load(dir.path(), Some(std::slice::from_ref(&rule_file))).unwrap();
    assert_eq!(p_a.judge_lock, p_b.judge_lock);

    // 1. Changing `run` executable changes judge_lock.
    let run_orig = fs::read_to_string(dir.path().join("run")).unwrap();
    write_executable(&dir.path().join("run"), &format!("{run_orig}# comment\n"));
    let p_run = Pack::load(dir.path(), Some(std::slice::from_ref(&rule_file))).unwrap();
    assert_ne!(p_run.judge_lock, p_a.judge_lock);
    write_executable(&dir.path().join("run"), &run_orig);

    // 2. Changing `check` executable changes judge_lock.
    let check_orig = fs::read_to_string(dir.path().join("check")).unwrap();
    write_executable(
        &dir.path().join("check"),
        &format!("{check_orig}# comment\n"),
    );
    let p_check = Pack::load(dir.path(), Some(std::slice::from_ref(&rule_file))).unwrap();
    assert_ne!(p_check.judge_lock, p_a.judge_lock);
    write_executable(&dir.path().join("check"), &check_orig);

    // 3. Changing `[protocol]` changes judge_lock.
    let toml_orig = fs::read_to_string(dir.path().join("pack.toml")).unwrap();
    fs::write(
        dir.path().join("pack.toml"),
        toml_orig.replace("rounds = 4", "rounds = 6"),
    )
    .unwrap();
    let p_proto = Pack::load(dir.path(), Some(std::slice::from_ref(&rule_file))).unwrap();
    assert_ne!(p_proto.judge_lock, p_a.judge_lock);

    // 4. Changing `[verdict]` changes judge_lock.
    fs::write(
        dir.path().join("pack.toml"),
        toml_orig.replace("smallest_gain = 0.3", "smallest_gain = 0.4"),
    )
    .unwrap();
    let p_verd = Pack::load(dir.path(), Some(std::slice::from_ref(&rule_file))).unwrap();
    assert_ne!(p_verd.judge_lock, p_a.judge_lock);
    fs::write(dir.path().join("pack.toml"), &toml_orig).unwrap();

    // 5. Changing verdict rule source changes judge_lock.
    fs::write(&rule_file, "pub fn judge() -> i32 { 2 }\n").unwrap();
    let p_rule = Pack::load(dir.path(), Some(std::slice::from_ref(&rule_file))).unwrap();
    assert_ne!(p_rule.judge_lock, p_a.judge_lock);
}

#[test]
fn editable_paths_and_artifact_hash_helpers() {
    let dir = TempDir::new().unwrap();
    create_synthetic_pack(dir.path(), "");
    let pack = Pack::load(dir.path(), None).unwrap();

    let paths = vec![
        "solver/params.toml".to_string(),
        "solver/sub/deep/kernel.rs".to_string(),
        "solver_other/file.rs".to_string(),
        "tests/reference.txt".to_string(),
        "../escape.rs".to_string(),
        "/etc/passwd".to_string(),
        "ask".to_string(),
        "outbox/1a.json".to_string(),
    ];
    let disallowed = pack.check_editable_paths(&paths);
    assert_eq!(
        disallowed,
        vec![
            "solver_other/file.rs",
            "tests/reference.txt",
            "../escape.rs",
            "/etc/passwd",
            "ask",
            "outbox/1a.json",
        ]
    );

    // Artifact hash determinism & sensitivity.
    let art_dir = TempDir::new().unwrap();
    fs::create_dir_all(art_dir.path().join("sub")).unwrap();
    fs::write(art_dir.path().join("sub/a.bin"), b"alpha").unwrap();
    let h1 = compute_artifact_hash(art_dir.path()).unwrap();
    let (h1_manifest_hash, manifest_bytes) = build_artifact_manifest(art_dir.path()).unwrap();
    let expected_manifest = format!("sub/a.bin\00\0{}\n", sha256_hex(b"alpha"));
    assert_eq!(manifest_bytes, expected_manifest.as_bytes());
    assert_eq!(h1, h1_manifest_hash);
    assert_eq!(h1, sha256_hex(expected_manifest.as_bytes()));
    let h2 = compute_artifact_hash(art_dir.path()).unwrap();
    assert_eq!(h1, h2);

    fs::write(art_dir.path().join("sub/a.bin"), b"beta").unwrap();
    let h3 = compute_artifact_hash(art_dir.path()).unwrap();
    assert_ne!(h1, h3);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(
            art_dir.path().join("sub/a.bin"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        let h4 = compute_artifact_hash(art_dir.path()).unwrap();
        assert_ne!(h3, h4);
    }
}

#[test]
fn protocol_version_bump_required_on_protocol_change() {
    let dir = TempDir::new().unwrap();
    create_synthetic_pack(dir.path(), "");
    let p1 = Pack::load(dir.path(), None).unwrap();
    let mut changed_same_ver = p1.manifest.protocol.clone();
    changed_same_ver.rounds = 8;
    assert!(p1.validate_protocol_change(&changed_same_ver).is_err());

    let mut changed_new_ver = changed_same_ver;
    changed_new_ver.version = 2;
    assert!(p1.validate_protocol_change(&changed_new_ver).is_ok());
}

#[test]
fn conformance_runner_passes_on_valid_synthetic_pack() {
    let dir = TempDir::new().unwrap();
    create_synthetic_pack(dir.path(), "[judge]\nkind = \"program\"\n");
    let report = run_pack_conformance(dir.path()).unwrap();
    assert!(report.passed, "conformance failed: {report:?}");
    assert_eq!(report.checks.len(), 9);
    assert!(report.checks.iter().all(|c| c.status == CheckStatus::Pass));
}

#[cfg(unix)]
#[test]
fn artifact_hash_refuses_symlinks() {
    use std::os::unix::fs::symlink;
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("real.txt"), b"data").unwrap();
    symlink(dir.path().join("real.txt"), dir.path().join("link.txt")).unwrap();
    let err = compute_artifact_hash(dir.path()).unwrap_err();
    assert!(matches!(err, HxCoreError::PackValidation(_)));
}
