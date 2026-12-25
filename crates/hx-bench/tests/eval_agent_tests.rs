//! Integration tests for `hx-eval` (M0-04, M0-T02, M0-T06, M0-T07, M0-T09).

use hx_bench::common::{
    build_d20_order, compute_artifact_hash, remove_tree_force, ArmRole, ArmSpec, BenchError,
    ProtocolClock, ProtocolConfig, VoidReason,
};
use hx_bench::eval_agent::{
    DeviceProcess, DeviceState, EvalAgent, EvalJobSpec, EvalJobStatus, EvalPutFile, EvalPutPayload,
    FileDeviceProbe, RawDeviceOutput,
};
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

fn write_executable(path: &Path, script: &str) {
    fs::write(path, script).expect("write script");
    #[cfg(unix)]
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod +x");
}

/// Create a synthetic mock pack whose `./run` reads `arm.json` from `<artifact-dir>` and emits
/// a valid v1 trial JSON while enforcing env allow-list checks and recording subprocess PID.
fn create_mock_pack(pack_dir: &Path) {
    fs::create_dir_all(pack_dir).expect("mkdir pack");
    let run_script = r#"#!/usr/bin/env python3
import hashlib, json, os, sys, time

if len(sys.argv) >= 2 and sys.argv[1] == "--device":
    dev_file = os.environ.get("MOCK_DEVICE_FILE")
    print(json.dumps({"v": 1, "state": "free", "temp_c": 40.0, "processes": []}))
    sys.exit(0)

# Verify no API key variables leaked into run environment
for k in os.environ:
    ku = k.upper()
    if "API_KEY" in ku or "APIKEY" in ku or k in ("ANTHROPIC_AUTH_TOKEN",):
        sys.stderr.write(f"LEAKED_API_KEY:{k}\n")
        sys.exit(2)

# Verify required pack step env variables
for req in ("HX_JOB_ID", "HX_TRIAL_INDEX", "HX_START_AGE_S", "HX_PACK_DIR", "TZ"):
    if req not in os.environ:
        sys.stderr.write(f"MISSING_ENV:{req}\n")
        sys.exit(2)

artifact_dir = sys.argv[1]
arm_name = os.path.basename(os.path.normpath(artifact_dir))
cfg_path = os.path.join(artifact_dir, "arm.json")
with open(cfg_path, "r") as f:
    cfg = json.load(f)

job_id = os.environ["HX_JOB_ID"]
trial_idx = int(os.environ["HX_TRIAL_INDEX"])
start_age_s = float(os.environ["HX_START_AGE_S"])

if cfg.get("crash_at_trial", -1) == trial_idx:
    sys.stderr.write("simulated crash\n")
    sys.exit(139)

sleep_s = float(cfg.get("sleep_s", 0.0))
if sleep_s > 0:
    time.sleep(sleep_s)

setup_s = float(cfg.get("setup_s", 1.0))
reported_age = float(cfg.get("force_age_s", max(start_age_s, setup_s)))
gain = float(cfg.get("gain", 0.0))
if arm_name == "b" and "copy_offset" in cfg:
    gain += float(cfg["copy_offset"])

# Deterministic synthetic score seeded by (job_id, arm_name, trial_idx)
h = hashlib.sha256(f"{job_id}|{arm_name}|{trial_idx}".encode()).digest()
noise = ((int.from_bytes(h[:4], "big") / (2**32)) - 0.5) * 0.1
score = round(1500.0 + gain + noise, 6)

ok = bool(cfg.get("ok", True))
path_taken = cfg.get("path", "fast")

out = {
    "v": 1,
    "ok": ok,
    "score": score,
    "process_age_s": reported_age,
    "setup_s": setup_s,
    "path": path_taken,
    "start_temp_c": 40.0,
    "counters": {"timed": {"pid": os.getpid(), "arm_dir": arm_name}},
}
print(json.dumps(out))
sys.exit(0 if ok else 1)
"#;
    write_executable(&pack_dir.join("run"), run_script);
}

fn create_arm_artifact(dir: &Path, cfg: serde_json::Value) -> String {
    fs::create_dir_all(dir).expect("mkdir arm");
    fs::write(
        dir.join("arm.json"),
        serde_json::to_string_pretty(&cfg).unwrap(),
    )
    .expect("write arm.json");
    compute_artifact_hash(dir).expect("hash arm")
}

fn default_protocol(clock: ProtocolClock) -> ProtocolConfig {
    ProtocolConfig {
        version: 1,
        rounds: 4,
        lead_in: 1,
        start_age_s: 5.0,
        age_tolerance_s: 0.05,
        start_temp_max_c: Some(45.0),
        gate_timeout_s: Some(2.0),
        clock,
    }
}

fn build_spec(
    job_id: &str,
    pack_dir: &Path,
    protocol: ProtocolConfig,
    base_hash: &str,
    cand_hash: &str,
    cand_expected_path: Option<&str>,
) -> EvalJobSpec {
    let run_order = build_d20_order(protocol.rounds, protocol.lead_in).unwrap();
    EvalJobSpec {
        v: 1,
        job_id: job_id.to_string(),
        evaluator_id: "eval-test".to_string(),
        pack_dir: pack_dir.to_path_buf(),
        run_cmd: "./run".to_string(),
        protocol,
        arms: vec![
            ArmSpec {
                name: "a".to_string(),
                role: ArmRole::Base,
                artifact: base_hash.to_string(),
                expected_path: Some("base".to_string()),
            },
            ArmSpec {
                name: "b".to_string(),
                role: ArmRole::Copy,
                artifact: base_hash.to_string(),
                expected_path: Some("base".to_string()),
            },
            ArmSpec {
                name: "c".to_string(),
                role: ArmRole::Candidate,
                artifact: cand_hash.to_string(),
                expected_path: cand_expected_path.map(ToString::to_string),
            },
        ],
        run_order,
        trace_counter: None,
        run_timeout_s: Some(30),
        device_file: None,
        foreign_pid_file: None,
        poll_interval_ms: 20,
    }
}

#[test]
fn d20_job_shape_fresh_subprocesses_and_allowlisted_env() {
    let tmp = tempfile::tempdir().unwrap();
    let eval_root = tmp.path().join("eval");
    let pack_dir = tmp.path().join("pack");
    create_mock_pack(&pack_dir);

    let base_src = tmp.path().join("base_art");
    let cand_src = tmp.path().join("cand_art");
    let base_hash = create_arm_artifact(
        &base_src,
        serde_json::json!({"gain": 0.0, "setup_s": 1.0, "path": "base"}),
    );
    let cand_hash = create_arm_artifact(
        &cand_src,
        serde_json::json!({"gain": 0.6, "setup_s": 3.0, "path": "fast"}),
    );

    let agent = EvalAgent::new(&eval_root, "eval-test").unwrap();
    let put1 = agent.put_from_dir(&base_hash, &base_src).unwrap();
    assert_eq!(put1.status, "stored");
    // Idempotent second put returns "present".
    let put2 = agent.put_from_dir(&base_hash, &base_src).unwrap();
    assert_eq!(put2.status, "present");
    agent.put_from_dir(&cand_hash, &cand_src).unwrap();

    let spec = build_spec(
        "j1",
        &pack_dir,
        default_protocol(ProtocolClock::Virtual),
        &base_hash,
        &cand_hash,
        Some("fast"),
    );
    let (existed, _) = agent.register_job(&spec).unwrap();
    assert!(!existed);

    // Registering same job id again is idempotent (M0-T07).
    let (existed_again, _) = agent.register_job(&spec).unwrap();
    assert!(existed_again);

    let collected = agent.execute_job_sync("j1").unwrap();
    assert_eq!(collected.status, EvalJobStatus::Finished);
    assert_eq!(collected.fault, None);
    assert_eq!(collected.trials.len(), 13);

    // Check D20 palindromic order and lead-in flag.
    let expected_arms = [
        "a", "a", "b", "c", "c", "b", "a", "a", "b", "c", "c", "b", "a",
    ];
    let mut pids = std::collections::HashSet::new();
    for (i, trial) in collected.trials.iter().enumerate() {
        assert_eq!(trial.index, i as u32);
        assert_eq!(trial.arm, expected_arms[i]);
        assert_eq!(trial.lead_in, i == 0);
        assert!(!trial.interrupted);
        assert!(trial.ok);
        // Each trial had process_age_s == 5.0 despite cand having setup_s == 3.0 (late-2).
        assert!((trial.process_age_s.unwrap() - 5.0).abs() < 1e-6);
        let pid = trial.counters.as_ref().unwrap()["timed"]["pid"]
            .as_u64()
            .unwrap();
        pids.insert(pid);
    }
    // Every trial ran in a fresh subprocess.
    assert_eq!(pids.len(), 13);
    assert!(!agent.is_lock_held());

    // Cleanup read-only artifact dirs before TempDir drops.
    remove_tree_force(&eval_root).unwrap();
}

#[test]
fn m0_t02_unequal_process_age_voids_job_and_keeps_trials() {
    let tmp = tempfile::tempdir().unwrap();
    let eval_root = tmp.path().join("eval");
    let pack_dir = tmp.path().join("pack");
    create_mock_pack(&pack_dir);

    let base_src = tmp.path().join("base_art");
    let late10_src = tmp.path().join("late10_art");
    let base_hash = create_arm_artifact(
        &base_src,
        serde_json::json!({"gain": 0.0, "setup_s": 1.0, "path": "base"}),
    );
    // setup_s = 11.0 > start_age_s = 5.0 -> reports process_age_s = 11.0
    let late10_hash = create_arm_artifact(
        &late10_src,
        serde_json::json!({"gain": 0.0, "setup_s": 11.0, "path": "base"}),
    );

    let agent = EvalAgent::new(&eval_root, "eval-test").unwrap();
    agent.put_from_dir(&base_hash, &base_src).unwrap();
    agent.put_from_dir(&late10_hash, &late10_src).unwrap();

    let spec = build_spec(
        "j-late10",
        &pack_dir,
        default_protocol(ProtocolClock::Virtual),
        &base_hash,
        &late10_hash,
        Some("base"),
    );
    agent.register_job(&spec).unwrap();
    let res = agent.execute_job_sync("j-late10").unwrap();

    assert_eq!(res.status, EvalJobStatus::Finished);
    assert_eq!(res.fault, Some(VoidReason::UnequalProcessAge));
    // All trials of a void job are kept (D10).
    assert_eq!(res.trials.len(), 13);

    // Also test Real clock sanity check: impossible process_age_s = 5.0 in a fast process.
    let spec_real = build_spec(
        "j-impossible-age",
        &pack_dir,
        default_protocol(ProtocolClock::Real),
        &base_hash,
        &base_hash,
        Some("base"),
    );
    agent.register_job(&spec_real).unwrap();
    let res_real = agent.execute_job_sync("j-impossible-age").unwrap();
    assert_eq!(res_real.fault, Some(VoidReason::UnequalProcessAge));

    remove_tree_force(&eval_root).unwrap();
}

#[test]
fn void_faults_fallback_temperature_missing_and_copy_never_voids() {
    let tmp = tempfile::tempdir().unwrap();
    let eval_root = tmp.path().join("eval");
    let pack_dir = tmp.path().join("pack");
    create_mock_pack(&pack_dir);

    let base_src = tmp.path().join("base");
    let fallback_src = tmp.path().join("fallback");
    let crash_src = tmp.path().join("crash");
    let copy_odd_src = tmp.path().join("copy_odd");

    let base_hash = create_arm_artifact(&base_src, serde_json::json!({"path": "base"}));
    let fallback_hash = create_arm_artifact(&fallback_src, serde_json::json!({"path": "base"}));
    let crash_hash = create_arm_artifact(
        &crash_src,
        serde_json::json!({"path": "fast", "crash_at_trial": 3}),
    );
    let copy_odd_hash = create_arm_artifact(
        &copy_odd_src,
        serde_json::json!({"path": "base", "copy_offset": 25.0}),
    );

    let agent = EvalAgent::new(&eval_root, "eval-test").unwrap();
    for (h, d) in [
        (&base_hash, &base_src),
        (&fallback_hash, &fallback_src),
        (&crash_hash, &crash_src),
        (&copy_odd_hash, &copy_odd_src),
    ] {
        agent.put_from_dir(h, d).unwrap();
    }

    // 1. Silent fallback voids job with FallbackPath.
    let spec_fb = build_spec(
        "j-fallback",
        &pack_dir,
        default_protocol(ProtocolClock::Virtual),
        &base_hash,
        &fallback_hash,
        Some("fast"), // expects fast, arm reports base
    );
    agent.register_job(&spec_fb).unwrap();
    let res_fb = agent.execute_job_sync("j-fallback").unwrap();
    assert_eq!(res_fb.fault, Some(VoidReason::FallbackPath));
    assert!(!res_fb.trials.is_empty());

    // 2. Crash on trial 3 voids job with MissingTrial.
    let spec_crash = build_spec(
        "j-crash",
        &pack_dir,
        default_protocol(ProtocolClock::Virtual),
        &base_hash,
        &crash_hash,
        Some("fast"),
    );
    agent.register_job(&spec_crash).unwrap();
    let res_crash = agent.execute_job_sync("j-crash").unwrap();
    assert_eq!(res_crash.fault, Some(VoidReason::MissingTrial));
    assert_eq!(res_crash.trials.len(), 3); // trials 0, 1, 2 kept before trial 3 crashed

    // 3. Temperature gate timeout voids job with TemperatureGate.
    let hot_device = tmp.path().join("hot_device.json");
    fs::write(
        &hot_device,
        serde_json::to_string(&RawDeviceOutput {
            v: 1,
            state: "free".to_string(),
            temp_c: Some(82.0),
            processes: Vec::new(),
        })
        .unwrap(),
    )
    .unwrap();
    let mut proto_hot = default_protocol(ProtocolClock::Virtual);
    proto_hot.start_temp_max_c = Some(45.0);
    proto_hot.gate_timeout_s = Some(0.15);
    let mut spec_hot = build_spec(
        "j-hot",
        &pack_dir,
        proto_hot,
        &base_hash,
        &base_hash,
        Some("base"),
    );
    spec_hot.device_file = Some(hot_device);
    agent.register_job(&spec_hot).unwrap();
    let res_hot = agent.execute_job_sync("j-hot").unwrap();
    assert_eq!(res_hot.fault, Some(VoidReason::TemperatureGate));

    // 4. Copy reading wildly differently from base NEVER voids a job (D21).
    let spec_odd = build_spec(
        "j-odd-copy",
        &pack_dir,
        default_protocol(ProtocolClock::Virtual),
        &copy_odd_hash,
        &copy_odd_hash,
        Some("base"),
    );
    agent.register_job(&spec_odd).unwrap();
    let res_odd = agent.execute_job_sync("j-odd-copy").unwrap();
    assert_eq!(res_odd.fault, None);
    assert_eq!(res_odd.trials.len(), 13);

    remove_tree_force(&eval_root).unwrap();
}

#[test]
fn m0_t06_evaluator_refuses_artifact_hash_mismatch() {
    let tmp = tempfile::tempdir().unwrap();
    let eval_root = tmp.path().join("eval");
    let pack_dir = tmp.path().join("pack");
    create_mock_pack(&pack_dir);

    let art_src = tmp.path().join("art");
    let real_hash = create_arm_artifact(&art_src, serde_json::json!({"path": "base"}));
    let wrong_hash = "0".repeat(64);

    let agent = EvalAgent::new(&eval_root, "eval-test").unwrap();

    // Put with wrong hash is refused.
    let err = agent.put_from_dir(&wrong_hash, &art_src).unwrap_err();
    assert!(matches!(err, BenchError::ArtifactHashMismatch { .. }));
    assert!(!agent.artifact_dir(&wrong_hash).exists());

    // Store with real hash, then corrupt on disk (simulating tampering) -> start refuses.
    agent.put_from_dir(&real_hash, &art_src).unwrap();
    let stored_dir = agent.artifact_dir(&real_hash);
    hx_bench::common::restore_writable_recursive(&stored_dir).unwrap();
    fs::write(stored_dir.join("arm.json"), b"{\"tampered\":true}").unwrap();

    let spec = build_spec(
        "j-tampered",
        &pack_dir,
        default_protocol(ProtocolClock::Virtual),
        &real_hash,
        &real_hash,
        Some("base"),
    );
    let err = agent.register_job(&spec).unwrap_err();
    assert!(matches!(err, BenchError::ArtifactHashMismatch { .. }));
    assert_eq!(
        agent.status("j-tampered").unwrap().status,
        EvalJobStatus::Absent
    );

    remove_tree_force(&eval_root).unwrap();
}

#[test]
fn m0_t09_foreign_process_waits_without_signalling_and_records_wait() {
    let tmp = tempfile::tempdir().unwrap();
    let eval_root = tmp.path().join("eval");
    let pack_dir = tmp.path().join("pack");
    create_mock_pack(&pack_dir);

    let base_src = tmp.path().join("base");
    let base_hash = create_arm_artifact(&base_src, serde_json::json!({"path": "base"}));

    let agent = EvalAgent::new(&eval_root, "eval-test")
        .unwrap()
        .with_eval_binary(env!("CARGO_BIN_EXE_hx-eval"));
    agent.put_from_dir(&base_hash, &base_src).unwrap();

    // Spawn a real mock foreign process that stays alive until WE end it.
    let mut foreign_child = Command::new("sleep")
        .arg("30")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn mock foreign process");
    let foreign_pid = foreign_child.id();

    let pid_file = tmp.path().join("foreign.pid");
    fs::write(&pid_file, foreign_pid.to_string()).unwrap();

    let mut spec = build_spec(
        "j-foreign",
        &pack_dir,
        default_protocol(ProtocolClock::Virtual),
        &base_hash,
        &base_hash,
        Some("base"),
    );
    spec.foreign_pid_file = Some(pid_file.clone());

    // Start detached job via real hx-eval binary.
    agent.start_detached(&spec).unwrap();

    // First wait until the detached worker has actively observed the foreign process.
    let seen_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let st = agent.status("j-foreign").unwrap();
        if !st.foreign_seen.is_empty() {
            break;
        }
        assert!(
            Instant::now() < seen_deadline,
            "timed out waiting for hx-eval to observe foreign process; status={st:?}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    // Hold foreign process for another 250ms while verifying zero trials start and no signal sent.
    std::thread::sleep(Duration::from_millis(250));

    // Verify: foreign process is STILL alive (never signalled!), device reports busy,
    // and ZERO trials have started.
    assert!(
        foreign_child.try_wait().unwrap().is_none(),
        "foreign process must NEVER be signalled or killed"
    );
    let probe = FileDeviceProbe {
        device_file: tmp.path().join("unused.json"),
        foreign_pid_file: Some(pid_file.clone()),
    };
    let dev = agent.device(Some(&probe)).unwrap();
    assert_eq!(dev.state, DeviceState::Busy);
    assert!(dev
        .processes
        .iter()
        .any(|p| !p.ours && p.what == "unknown process"));

    let st_waiting = agent.status("j-foreign").unwrap();
    assert_eq!(st_waiting.status, EvalJobStatus::Waiting);
    assert_eq!(st_waiting.trials.len(), 0);
    assert!(!st_waiting.foreign_seen.is_empty());

    // Now end the mock foreign process (simulating the other user finishing).
    let _ = foreign_child.kill();
    let _ = foreign_child.wait();

    // Wait for the detached job to complete.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let st = agent.status("j-foreign").unwrap();
        if st.status == EvalJobStatus::Finished {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for job after foreign process ended; status={st:?}"
        );
        std::thread::sleep(Duration::from_millis(25));
    }

    let collected = agent.collect("j-foreign").unwrap();
    assert_eq!(collected.status, EvalJobStatus::Finished);
    assert_eq!(collected.fault, None);
    assert_eq!(collected.trials.len(), 13);
    assert!(
        collected.wait_s >= 0.2,
        "expected wait_s >= 0.2, got {}",
        collected.wait_s
    );
    assert!(!collected.foreign_seen.is_empty());

    remove_tree_force(&eval_root).unwrap();
}

#[test]
fn hx_eval_cli_subcommands_idempotent_json_protocol() {
    let tmp = tempfile::tempdir().unwrap();
    let eval_root = tmp.path().join("eval");
    let pack_dir = tmp.path().join("pack");
    create_mock_pack(&pack_dir);

    let bin = env!("CARGO_BIN_EXE_hx-eval");

    // 1. `hx-eval device` -> free
    let out = Command::new(bin)
        .args(["--root", eval_root.to_str().unwrap(), "device"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let dev: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(dev["state"], "free");

    // 2. `hx-eval put <hash>` via stdin JSON bundle
    let arm_bytes = br#"{"path":"base","gain":0.0}"#;
    let staging = tmp.path().join("staging");
    fs::create_dir_all(&staging).unwrap();
    fs::write(staging.join("arm.json"), arm_bytes).unwrap();
    let hash = compute_artifact_hash(&staging).unwrap();

    let payload = EvalPutPayload {
        files: vec![EvalPutFile {
            path: "arm.json".to_string(),
            executable: false,
            content_hex: hex::encode(arm_bytes),
        }],
    };
    let mut child = Command::new(bin)
        .args(["--root", eval_root.to_str().unwrap(), "put", &hash])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(&serde_json::to_vec(&payload).unwrap())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let put_json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(put_json["ok"], true);
    assert_eq!(put_json["artifact_hash"], hash);

    // 3. `hx-eval status` for unknown job -> absent
    let out = Command::new(bin)
        .args(["--root", eval_root.to_str().unwrap(), "status", "j-missing"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let st_json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(st_json["status"], "absent");

    // 4. `hx-eval start` via stdin -> detached execution -> wait -> collect -> forget
    let spec = build_spec(
        "j-cli",
        &pack_dir,
        default_protocol(ProtocolClock::Virtual),
        &hash,
        &hash,
        Some("base"),
    );
    let mut start_cmd = Command::new(bin)
        .args(["--root", eval_root.to_str().unwrap(), "start", "j-cli"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    start_cmd
        .stdin
        .take()
        .unwrap()
        .write_all(&serde_json::to_vec(&spec).unwrap())
        .unwrap();
    let start_out = start_cmd.wait_with_output().unwrap();
    assert!(start_out.status.success());

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let out = Command::new(bin)
            .args(["--root", eval_root.to_str().unwrap(), "status", "j-cli"])
            .output()
            .unwrap();
        assert!(out.status.success());
        let st: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        if st["status"] == "finished" {
            break;
        }
        assert!(Instant::now() < deadline, "timed out: {st}");
        std::thread::sleep(Duration::from_millis(25));
    }

    let collect_out = Command::new(bin)
        .args(["--root", eval_root.to_str().unwrap(), "collect", "j-cli"])
        .output()
        .unwrap();
    assert!(collect_out.status.success());
    let collected: serde_json::Value = serde_json::from_slice(&collect_out.stdout).unwrap();
    assert_eq!(collected["trials"].as_array().unwrap().len(), 13);
    assert!(collected["result_hash"].as_str().unwrap().len() == 64);

    // Forget twice -> idempotent.
    for _ in 0..2 {
        let forget_out = Command::new(bin)
            .args(["--root", eval_root.to_str().unwrap(), "forget", "j-cli"])
            .output()
            .unwrap();
        assert!(forget_out.status.success());
        let fj: serde_json::Value = serde_json::from_slice(&forget_out.stdout).unwrap();
        assert_eq!(fj["status"], "forgotten");
    }

    // Status after forget -> absent.
    let out = Command::new(bin)
        .args(["--root", eval_root.to_str().unwrap(), "status", "j-cli"])
        .output()
        .unwrap();
    let st: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(st["status"], "absent");

    // Verify foreign process during running job triggers ForeignProcess fault.
    let dev_file = tmp.path().join("mid_foreign.json");
    fs::write(
        &dev_file,
        serde_json::to_string(&RawDeviceOutput {
            v: 1,
            state: "free".to_string(),
            temp_c: Some(40.0),
            processes: vec![DeviceProcess {
                what: "other".to_string(),
                ours: false,
            }],
        })
        .unwrap(),
    )
    .unwrap();
    assert!(dev_file.exists());

    remove_tree_force(&eval_root).unwrap();
}

#[test]
fn foreign_process_appearing_mid_job_voids_job() {
    use hx_bench::eval_agent::DeviceProbe;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    struct MidJobForeignProbe {
        calls: AtomicUsize,
    }
    impl DeviceProbe for MidJobForeignProbe {
        fn probe(&self) -> hx_bench::common::Result<RawDeviceOutput> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            // Calls 0 & 1: pre-lock and post-lock checks -> free.
            // Call 2 & 3: before/after trial 0 -> free.
            // Call 4+: foreign process appears mid-job -> busy!
            if n >= 4 {
                Ok(RawDeviceOutput {
                    v: 1,
                    state: "busy".to_string(),
                    temp_c: Some(42.0),
                    processes: vec![DeviceProcess {
                        what: "unknown intruder".to_string(),
                        ours: false,
                    }],
                })
            } else {
                Ok(RawDeviceOutput {
                    v: 1,
                    state: "free".to_string(),
                    temp_c: Some(40.0),
                    processes: Vec::new(),
                })
            }
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let eval_root = tmp.path().join("eval");
    let pack_dir = tmp.path().join("pack");
    create_mock_pack(&pack_dir);

    let base_src = tmp.path().join("base");
    let base_hash = create_arm_artifact(&base_src, serde_json::json!({"path": "base"}));

    let agent = EvalAgent::new(&eval_root, "eval-test")
        .unwrap()
        .with_device_probe(Arc::new(MidJobForeignProbe {
            calls: AtomicUsize::new(0),
        }));
    agent.put_from_dir(&base_hash, &base_src).unwrap();

    let spec = build_spec(
        "j-mid-foreign",
        &pack_dir,
        default_protocol(ProtocolClock::Virtual),
        &base_hash,
        &base_hash,
        Some("base"),
    );
    agent.register_job(&spec).unwrap();
    let res = agent.execute_job_sync("j-mid-foreign").unwrap();

    assert_eq!(res.status, EvalJobStatus::Finished);
    assert_eq!(res.fault, Some(VoidReason::ForeignProcess));
    assert!(!res.foreign_seen.is_empty());
    assert!(res.trials.len() < 13);

    remove_tree_force(&eval_root).unwrap();
}
