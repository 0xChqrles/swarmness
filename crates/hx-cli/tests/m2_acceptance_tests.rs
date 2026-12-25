//! End-to-end M2 acceptance tests covering `hx class` (online & offline),
//! `hx test m2 M2-T01` .. `M2-T07`, `--real-soak` honesty check, and multi-family supervisor
//! privacy clearance + control channel integration.

use chrono::{TimeZone, Utc};
use hx_adapters::clock::TestClock;
use hx_adapters::codex::DEFAULT_CODEX_VERSION;
use hx_adapters::stub::{
    build_agy_stub_adapter, build_claude_stub_adapter, build_codex_stub_adapter,
    scenario_agy_normal_leg, scenario_codex_normal_leg, scenario_m1_t01c_throttle_with_quota_left,
};
use hx_adapters::types::ProviderKind;
use hx_adapters::DEFAULT_AGY_VERSION;
use hx_bench::alerts::MemoryAlertSink;
use hx_bench::host_faults::{DiskSpaceProbe, DiskUsage, FakeNetworkProbe};
use hx_bench::supervisor::{
    admit_owner_question, apply_owner_command, OwnerCommand, ProviderRegistration, Supervisor,
    SupervisorConfig, TestHostClockBridge,
};
use hx_bench::worker_zone::seed_bare_repo_from_tree;
use hx_core::Ledger;
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;
use tempfile::TempDir;

fn hx_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_hx"))
}

fn toy_pack_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packs/toy")
        .canonicalize()
        .expect("canonicalize packs/toy")
}

fn find_target_bin(name: &str) -> PathBuf {
    let hx = hx_bin();
    let dir = hx.parent().expect("hx parent");
    let direct = dir.join(name);
    if direct.is_file() {
        return direct;
    }
    let parent = dir.parent().expect("target debug dir").join(name);
    if parent.is_file() {
        return parent;
    }
    panic!("binary '{name}' not found next to {}", hx.display());
}

fn run_hx(home: &Path, args: &[&str]) -> Output {
    Command::new(hx_bin())
        .arg("--home")
        .arg(home)
        .arg("--pack")
        .arg(toy_pack_dir())
        .args(args)
        .output()
        .expect("spawn hx")
}

struct PlentyDiskProbe;
impl DiskSpaceProbe for PlentyDiskProbe {
    fn usage(&self, _path: &Path) -> hx_bench::common::Result<DiskUsage> {
        Ok(DiskUsage {
            total_bytes: 100 * 1024 * 1024 * 1024,
            available_bytes: 80 * 1024 * 1024 * 1024,
        })
    }
}

#[test]
fn hx_class_cli_enforces_lowering_raising_sealed_d35_and_exit_codes() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");

    // Seed an open base b1, an open question q1, a private claim c1 (derived, no stricter source),
    // a private question q2 derived from c1, and a measured private claim c2 (D35).
    {
        let mut ledger = Ledger::open(&home).unwrap();
        let art = "a".repeat(64);
        let commit = "b".repeat(40);
        ledger
            .append(
                "artifact.built",
                "bench",
                json!({
                    "hash": art,
                    "commit": commit,
                    "use": "base",
                    "toolchain": "toy 1",
                    "flags": "rel",
                }),
            )
            .unwrap();
        ledger
            .append(
                "base.changed",
                "bench",
                json!({
                    "id": "b1",
                    "commit": commit,
                    "artifact": art,
                    "origin": "public",
                    "lineage": "main",
                    "class": "open",
                }),
            )
            .unwrap();
        ledger
            .append(
                "claim.added",
                "owner",
                json!({
                    "id": "c1",
                    "kind": "fact",
                    "statement": "Owner observation without private sources",
                    "origin": "read",
                    "evidence": [],
                    "base": "b1",
                    "class": "private",
                    "source_line": "notes.md:1",
                }),
            )
            .unwrap();
        ledger
            .append(
                "claim.added",
                "bench",
                json!({
                    "id": "c2",
                    "kind": "price",
                    "statement": "Measured price 2.0 units",
                    "origin": "measured",
                    "evidence": [],
                    "base": "b1",
                    "scope": "alpha on b1",
                    "class": "private",
                    "removed": "alpha",
                    "value": 2.0,
                    "se": 0.1,
                    "jobs": 2,
                    "pool": "alpha",
                }),
            )
            .unwrap();
        ledger
            .append(
                "question.created",
                "owner",
                json!({
                    "id": "q1",
                    "kind": "account",
                    "statement": "Account derived from c1",
                    "class": "private",
                    "origin": "owner",
                    "card_allowance": 3,
                    "state": "open",
                    "base": "b1",
                    "sources": ["c1"],
                }),
            )
            .unwrap();
    }

    // 1. Invalid class name -> exit 2.
    let bad_cls = run_hx(&home, &["class", "c1", "top_secret", "--reason", "test"]);
    assert_eq!(bad_cls.status.code(), Some(2));

    // 2. Invalid --to-family -> exit 2.
    let bad_fam = run_hx(&home, &["class", "c1", "sealed", "--to-family", "unknown"]);
    assert_eq!(bad_fam.status.code(), Some(2));

    // 3. Unknown record -> exit 1.
    let unknown = run_hx(&home, &["class", "q999", "open", "--reason", "nope"]);
    assert_eq!(unknown.status.code(), Some(1));

    // 4. Lowering without --reason -> exit 1.
    let no_reason = run_hx(&home, &["class", "c1", "open"]);
    assert_eq!(no_reason.status.code(), Some(1));

    // 5. Lowering q1 while its source c1 is still stricter (`private`) -> exit 1!
    let stricter_src = run_hx(
        &home,
        &["class", "q1", "open", "--reason", "attempt before source"],
    );
    assert_eq!(
        stricter_src.status.code(),
        Some(1),
        "must refuse lowering q1 while source c1 is private"
    );

    // 6. D35: lowering measured claim c2 to open -> exit 1!
    let d35_refuse = run_hx(&home, &["class", "c2", "open", "--reason", "try d35"]);
    assert_eq!(
        d35_refuse.status.code(),
        Some(1),
        "D35 must refuse lowering measured claim c2 to open"
    );

    // 7. Lower c1 to open with --reason -> exit 0, writes class.lowered, and q1 stays private!
    let lower_c1 = run_hx(
        &home,
        &[
            "--json",
            "class",
            "c1",
            "open",
            "--reason",
            "verified public source",
        ],
    );
    assert_eq!(
        lower_c1.status.code(),
        Some(0),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&lower_c1.stdout),
        String::from_utf8_lossy(&lower_c1.stderr)
    );
    let resp_json: Value = serde_json::from_slice(&lower_c1.stdout).unwrap();
    assert_eq!(resp_json["ok"], json!(true));
    assert_eq!(resp_json["data"]["event_type"], json!("class.lowered"));
    assert_eq!(resp_json["data"]["from"], json!("private"));
    assert_eq!(resp_json["data"]["to"], json!("open"));

    {
        let ledger = Ledger::open(&home).unwrap();
        let c1_cls: String = ledger
            .connection()
            .query_row("SELECT class FROM claim WHERE id = 'c1'", [], |r| r.get(0))
            .unwrap();
        let q1_cls: String = ledger
            .connection()
            .query_row("SELECT class FROM question WHERE id = 'q1'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(c1_cls, "open");
        assert_eq!(
            q1_cls, "private",
            "lowering c1 must NOT travel to derived q1"
        );
    }

    // 8. Raising q1 to sealed WITHOUT --to-family -> exit 1.
    let seal_missing_fam = run_hx(&home, &["class", "q1", "sealed"]);
    assert_eq!(seal_missing_fam.status.code(), Some(1));

    // 9. Raising q1 to sealed WITH --to-family claude (no reason required) -> exit 0!
    let seal_ok = run_hx(&home, &["class", "q1", "sealed", "--to-family", "claude"]);
    assert_eq!(
        seal_ok.status.code(),
        Some(0),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&seal_ok.stdout),
        String::from_utf8_lossy(&seal_ok.stderr)
    );
    {
        let ledger = Ledger::open(&home).unwrap();
        let (q1_cls, q1_sealed_to): (String, Option<String>) = ledger
            .connection()
            .query_row(
                "SELECT class, sealed_to FROM question WHERE id = 'q1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(q1_cls, "sealed");
        assert_eq!(q1_sealed_to.as_deref(), Some("claude"));
        assert!(ledger.verify().unwrap());
    }
}

#[test]
fn hx_test_m2_t01_through_t07_all_pass_via_cli() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");

    for id in [
        "M2-T01", "M2-T02", "M2-T03", "M2-T04", "M2-T05", "M2-T06", "M2-T07",
    ] {
        let out = run_hx(&home, &["test", "m2", id]);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            out.status.code(),
            Some(0),
            "hx test m2 {id} failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
        assert!(
            stdout.contains(&format!("{id} pass")),
            "expected '{id} pass' in stdout:\n{stdout}"
        );
        assert!(
            !stdout.contains(" fail "),
            "unexpected failure in {id}:\n{stdout}"
        );
        if id == "M2-T07" {
            assert!(
                stdout.contains("NOT a real-plan run"),
                "M2-T07 must honestly report that simulated soak is not a real-plan run:\n{stdout}"
            );
        }
    }

    // Unknown M2 test id must exit 1 (Spec 09 §2: hx test uses only 0 and 1).
    let bad = run_hx(&home, &["test", "m2", "M2-T99"]);
    assert_eq!(bad.status.code(), Some(1));
}

#[test]
fn hx_test_m2_t07_real_soak_flag_rejects_short_ledger_honestly() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let fake_soak = tmp.path().join("short_soak");

    // Seed a tiny 1-second ledger (NOT 48 hours!).
    {
        let mut ledger = Ledger::open(&fake_soak).unwrap();
        ledger
            .append(
                "question.created",
                "owner",
                json!({
                    "id": "q1",
                    "kind": "account",
                    "statement": "Too short",
                    "class": "open",
                    "origin": "owner",
                    "card_allowance": 3,
                    "state": "open",
                    "sources": [],
                }),
            )
            .unwrap();
    }

    let out = run_hx(
        &home,
        &[
            "test",
            "m2",
            "M2-T07",
            "--real-soak",
            fake_soak.to_str().unwrap(),
        ],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        out.status.code(),
        Some(1),
        "short real-soak ledger must fail honestly, stdout:\n{stdout}"
    );
    assert!(
        stdout.contains("M2-T07 fail") && stdout.contains("48.0h"),
        "expected honest <48h failure, got:\n{stdout}"
    );
}

#[test]
fn multi_family_supervisor_blocks_unattested_agy_from_private_work() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let home = root.join("home");
    let work = root.join("work");
    let repo = root.join("source.git");
    let eval = root.join("eval");
    let scenarios = root.join("scenarios");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&work).unwrap();
    fs::create_dir_all(&eval).unwrap();
    fs::create_dir_all(&scenarios).unwrap();

    let seed_tree = root.join("seed_tree");
    fs::create_dir_all(seed_tree.join("solver")).unwrap();
    fs::write(
        seed_tree.join("solver/toy.toml"),
        "lineage = \"main\"\nbase_gain = 0.0\nsetup_s = 1.0\nwrong_output = -1\nwrong_all = false\nfail_build = false\nbuild_seconds = 0.0\nrun_seconds = 0.0\ncrash_at_trial = -1\n",
    )
    .unwrap();
    let base_commit = seed_bare_repo_from_tree(&repo, &seed_tree, "base").unwrap();

    let now = Utc.with_ymd_and_hms(2027, 3, 2, 10, 0, 0).unwrap();
    let clock = Arc::new(TestClock::new(now));
    let stub_bin = find_target_bin("hx-stub");

    let sc_agy = scenarios.join("agy.json");
    scenario_agy_normal_leg().write_to_path(&sc_agy).unwrap();
    let sc_cx = scenarios.join("cx.json");
    scenario_codex_normal_leg().write_to_path(&sc_cx).unwrap();
    let sc_cl = scenarios.join("cl.json");
    scenario_m1_t01c_throttle_with_quota_left()
        .write_to_path(&sc_cl)
        .unwrap();

    let agy_adapter = build_agy_stub_adapter(
        stub_bin.clone(),
        &sc_agy,
        None,
        DEFAULT_AGY_VERSION,
        clock.clone(),
    );
    let cx_adapter = build_codex_stub_adapter(
        stub_bin.clone(),
        &sc_cx,
        None,
        DEFAULT_CODEX_VERSION,
        clock.clone(),
    );
    let cl_adapter = build_claude_stub_adapter(stub_bin, &sc_cl, None, "2.1.358", clock.clone());

    let mut cfg = SupervisorConfig::new(&home, &work, toy_pack_dir(), &repo, &eval);
    cfg.eval_binary = Some(find_target_bin("hx-eval"));
    cfg.use_m2_scheduler = true;
    cfg.enforce_ledger_attestations = true;
    cfg.fleet_ceiling = 3;

    // Register ONLY agy (open-only by D36) + unattested claude + unattested codex.
    let mut sup = Supervisor::start_multi(
        cfg,
        vec![
            ProviderRegistration::new(
                ProviderKind::Agy,
                "gemini-2.5-pro",
                vec!["five_hour".to_string(), "week".to_string()],
                1,
                Box::new(agy_adapter),
            ),
            ProviderRegistration::new(
                ProviderKind::Codex,
                "gpt-5-codex",
                vec!["week".to_string()],
                2,
                Box::new(cx_adapter),
            ),
            ProviderRegistration::new(
                ProviderKind::Claude,
                "claude-sonnet",
                vec!["week".to_string()],
                2,
                Box::new(cl_adapter),
            ),
        ],
        clock.clone(),
        Arc::new(TestHostClockBridge::new(clock)),
        Arc::new(FakeNetworkProbe::new(true)),
        Arc::new(PlentyDiskProbe),
        MemoryAlertSink::new(),
    )
    .unwrap();

    let eval_agent = sup.eval_agent().clone();
    sup.bench_mut()
        .prepare_base(&base_commit, &eval_agent)
        .unwrap();
    apply_owner_command(
        &home,
        sup.ledger_mut(),
        "l1",
        &OwnerCommand::Lease {
            duration_secs: Some(3600 * 12),
            off: false,
        },
        now,
    )
    .unwrap();

    // Open a PRIVATE question without ANY private attestation recorded yet -> ZERO legs may start!
    let _qid = admit_owner_question(
        sup.ledger_mut(),
        "account",
        "Private account requiring attested clearance",
        Some("priv_pool"),
        None,
        "private",
        None,
    )
    .unwrap()
    .unwrap();

    let t1 = sup.tick().unwrap();
    assert!(
        t1.dispatched_legs.is_empty(),
        "missing dated private attestations must block private dispatch to ALL providers, dispatched={:?}",
        t1.dispatched_legs
    );
    let _ = sup.execute_stop();
}
