//! The supervisor's loop: without a vendor, with a goal that is not ready, with a brief that cannot
//! be compiled, and at the end of a leg (`01-architecture.md` §8 and §9, `05-work-lifecycle.md`
//! §5.6 and §10, `11-goals-and-judges.md` §13.4).

use chrono::{DateTime, Duration, TimeZone, Utc};
use hx_adapters::adapter::{Adapter, ClassifyContext};
use hx_adapters::clock::{Clock, TestClock};
use hx_adapters::types::{
    Clearance, EndClass, LegStartSpec, ParsedStream, PreflightOutcome, ProviderKind, QuotaProbeRow,
    SessionHandle, StopReason,
};
use hx_adapters::AdapterError;
use hx_bench::alerts::MemoryAlertSink;
use hx_bench::audit::AuditVault;
use hx_bench::bench::{BenchService, MeasureRequest};
use hx_bench::common::{BuildUse, JobState, Result as BenchResult};
use hx_bench::eval_agent::EvalAgent;
use hx_bench::host_faults::{DiskSpaceProbe, DiskUsage, FakeNetworkProbe};
use hx_bench::judge_suite::{build_judge_lock_from_disk, lock_judge, SUITE_TESTS};
use hx_bench::supervisor::{
    admit_owner_question, apply_owner_command, run_supervisor, OwnerCommand, ProviderRegistration,
    Supervisor, SupervisorConfig, TestHostClockBridge,
};
use hx_bench::worker_zone::seed_bare_repo_from_tree;
use hx_core::{record_charter, JudgeKind, Ledger};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration as StdDuration, Instant};
use tempfile::TempDir;

const CHARTER: &str = r#"
[goal]
statement = "Make the toy score higher."

[done]
text = "The toy score is 10 or more."

[budget]
quota_share = { claude = 0.5 }
owner_minutes_per_week = 30
money = 0
"#;

const TOY: &str = "lineage = \"main\"\nbase_gain = 0.0\nwrong_all = false\n";

/// A vendor without a process: the test plays the leg in its clone and ends it with a file `left` beside its stream.
struct Played {
    clock: Arc<TestClock>,
}

impl Adapter for Played {
    fn tool_name(&self) -> &str {
        "claude"
    }

    fn preflight(&self) -> PreflightOutcome {
        PreflightOutcome::ok("claude", "1", Clearance::Sealed, self.clock.now())
    }

    fn start(&self, spec: &LegStartSpec) -> Result<SessionHandle, AdapterError> {
        let raw_stdout = spec.raw_dir.join("stdout.jsonl");
        let raw_stderr = spec.raw_dir.join("stderr.txt");
        fs::write(&raw_stdout, "")?;
        fs::write(&raw_stderr, "")?;
        // A process group that has already ended.
        let mut child = Command::new("true").spawn()?;
        child.wait()?;
        Ok(SessionHandle {
            leg: spec.leg.clone(),
            tool: "claude".to_string(),
            tool_version: "1".to_string(),
            pid: child.id(),
            pgid: child.id(),
            session: None,
            clone: spec.clone.clone(),
            raw_stdout,
            raw_stderr,
            started_at: self.clock.now(),
            stopped_by_harness: None,
            exit_code: None,
            signal: None,
            pack_env: BTreeMap::new(),
        })
    }

    fn resume(&self, _: &SessionHandle, _: &str) -> Result<SessionHandle, AdapterError> {
        Err(AdapterError::ProbeFailed("no resume".into()))
    }

    fn stop(&self, handle: &mut SessionHandle, why: StopReason) -> Result<(), AdapterError> {
        handle.stopped_by_harness = Some(why);
        handle.exit_code = Some(0);
        Ok(())
    }

    fn try_wait(&self, handle: &mut SessionHandle) -> Result<bool, AdapterError> {
        let left = handle.raw_stdout.with_file_name("left").exists();
        if left {
            handle.exit_code = Some(0);
        }
        Ok(left)
    }

    fn events(&self, _: &SessionHandle) -> Result<ParsedStream, AdapterError> {
        Ok(ParsedStream::default())
    }

    fn classify(&self, _: &SessionHandle, c: &ClassifyContext) -> Result<EndClass, AdapterError> {
        Ok(if c.artifact_valid {
            EndClass::Ok
        } else {
            EndClass::NoArtifact
        })
    }

    fn probe_quota(&self) -> Result<Vec<QuotaProbeRow>, AdapterError> {
        let now = self.clock.now();
        Ok(vec![QuotaProbeRow {
            provider: "claude".to_string(),
            window: "week".to_string(),
            used_fraction: Some(0.1),
            resets_at: Some(now + Duration::hours(120)),
            window_duration_secs: Some(7 * 86_400),
            source: "played".to_string(),
            observed_at: now,
        }])
    }
}

struct PlentyOfDisk;

impl DiskSpaceProbe for PlentyOfDisk {
    fn usage(&self, _: &Path) -> BenchResult<DiskUsage> {
        Ok(DiskUsage {
            total_bytes: 1_000,
            available_bytes: 900,
        })
    }
}

fn copy_dir(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let from = entry.unwrap().path();
        let to = dst.join(from.file_name().unwrap());
        if from.is_dir() {
            copy_dir(&from, &to);
        } else {
            fs::copy(&from, &to).unwrap();
        }
    }
}

struct Rig {
    _tmp: TempDir,
    home: PathBuf,
    now: DateTime<Utc>,
    sup: Supervisor<MemoryAlertSink>,
}

#[derive(Default, Clone, Copy)]
struct Setup {
    vendor: bool,
    six_rules: bool,
    require_charter: bool,
}

impl Rig {
    /// A supervisor on a toy pack with its base, and a lease.
    fn new(setup: Setup) -> Self {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().join("home");
        let pack = tmp.path().join("pack");
        let repo = tmp.path().join("source.git");
        let tree = tmp.path().join("tree");
        let eval_root = tmp.path().join("eval");
        let toy = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/toy");
        copy_dir(&toy, &pack);
        fs::create_dir_all(tree.join("solver")).unwrap();
        fs::write(tree.join("solver/toy.toml"), TOY).unwrap();
        let base = seed_bare_repo_from_tree(&repo, &tree, "base").unwrap();
        let eval = EvalAgent::new(&eval_root, "eval-1").unwrap();
        let mut bench = BenchService::open(&home, &pack, &repo).unwrap();
        bench.prepare_base(&base, &eval).unwrap();
        drop(bench);
        Self::start(tmp, setup)
    }

    /// The same home under a new supervisor, after `between` with nobody holding it.
    fn restart(self, setup: Setup, between: impl FnOnce(&mut BenchService, &EvalAgent)) -> Self {
        let Self { _tmp: tmp, sup, .. } = self;
        drop(sup);
        let at = |name: &str| tmp.path().join(name);
        let mut bench = BenchService::open(at("home"), at("pack"), at("source.git")).unwrap();
        between(&mut bench, &EvalAgent::new(at("eval"), "eval-1").unwrap());
        drop(bench);
        Self::start(tmp, setup)
    }

    fn start(tmp: TempDir, setup: Setup) -> Self {
        let at = |name: &str| tmp.path().join(name);
        let (home, pack) = (at("home"), at("pack"));
        let (repo, eval_root) = (at("source.git"), at("eval"));
        let now = Utc.with_ymd_and_hms(2026, 6, 1, 8, 0, 0).unwrap();
        let clock = Arc::new(TestClock::new(now));
        let mut cfg =
            SupervisorConfig::new(&home, tmp.path().join("work"), &pack, &repo, &eval_root);
        cfg.eval_binary = Some(PathBuf::from(env!("CARGO_BIN_EXE_hx-eval")));
        cfg.fleet_ceiling = 1;
        cfg.use_m2_scheduler = setup.six_rules;
        cfg.require_charter = setup.require_charter;
        let mut vendors = Vec::new();
        if setup.vendor {
            let played = Played {
                clock: clock.clone(),
            };
            let windows = vec!["week".to_string()];
            vendors.push(ProviderRegistration::new(
                ProviderKind::Claude,
                "m",
                windows,
                1,
                Box::new(played),
            ));
        }
        let mut sup = Supervisor::start_multi(
            cfg,
            vendors,
            clock.clone(),
            Arc::new(TestHostClockBridge::new(clock)),
            Arc::new(FakeNetworkProbe::new(true)),
            Arc::new(PlentyOfDisk),
            MemoryAlertSink::new(),
        )
        .unwrap();
        let lease = OwnerCommand::Lease {
            duration_secs: Some(24 * 3600),
            off: false,
        };
        apply_owner_command(&home, sup.ledger_mut(), "lease", &lease, now).unwrap();
        Self {
            _tmp: tmp,
            home,
            now,
            sup,
        }
    }

    fn add(&mut self, kind: &str, by: &str, data: Value) {
        self.sup.ledger_mut().append(kind, by, data).unwrap();
    }

    fn ask(&mut self, text: &str, pool: &str) -> String {
        let ledger = self.sup.ledger_mut();
        admit_owner_question(ledger, "build", text, Some(pool), None, "private", None)
            .unwrap()
            .unwrap()
    }

    /// The question of the one leg that the next tick starts, and the leg.
    fn next_leg(&mut self) -> (String, String) {
        let started = self.sup.tick().unwrap().dispatched_legs;
        assert_eq!(started.len(), 1, "{:?}", self.events("start.refused"));
        let leg = started[0].clone();
        (self.sup.active_legs()[&leg].question_id.clone(), leg)
    }

    fn clone_of(&self, leg: &str) -> PathBuf {
        self.sup.active_legs()[leg].clone_dir.clone()
    }

    /// Drops a request of the leg, runs one tick and returns the answer.
    fn request(&mut self, leg: &str, body: Value) -> Value {
        let clone = self.clone_of(leg);
        let id = body["id"].as_str().unwrap().to_string();
        fs::write(
            clone.join("outbox").join(format!("{id}.json")),
            serde_json::to_vec(&body).unwrap(),
        )
        .unwrap();
        self.sup.tick().unwrap();
        let answer = fs::read(clone.join("inbox").join(format!("{id}.json"))).unwrap();
        serde_json::from_slice(&answer).unwrap()
    }

    /// The leg leaves with this result.
    fn leave(&mut self, leg: &str, result: &Value) {
        fs::write(self.clone_of(leg).join("result.json"), result.to_string()).unwrap();
        fs::write(self.home.join("legs").join(leg).join("left"), "").unwrap();
    }

    fn question(&self, id: &str) -> (String, String, i64) {
        self.sup
            .ledger()
            .connection()
            .query_row(
                "SELECT state, COALESCE(reason, ''), failures FROM question WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap()
    }

    fn events(&self, kind: &str) -> Vec<Value> {
        let all = self.sup.ledger().all_events().unwrap();
        all.into_iter()
            .filter(|e| e.event_type == kind)
            .map(|e| e.data)
            .collect()
    }

    fn lock_judge(&mut self, id: &str, goal: &str) {
        let judge = json!({
            "id": id, "goal": goal, "version": 1, "kind": "program", "state": "locked",
            "lock_hash": hx_core::sha256_hex(b"lock"),
        });
        self.add("judge.changed", "owner", judge);
    }
}

const VENDOR: Setup = Setup {
    vendor: true,
    six_rules: false,
    require_charter: false,
};

fn result(question: &str, answer: &str, issue: Option<&str>) -> Value {
    json!({
        "v": 1, "question": question, "answer": answer, "issue": issue,
        "summary": "The judge counts the wrong thing.", "commit": "last", "evidence": [],
        "cards": [], "surprises": [], "unfinished": "the ruling",
    })
}

#[test]
fn one_refused_brief_blocks_one_question() {
    for six_rules in [false, true] {
        let mut rig = Rig::new(Setup {
            six_rules,
            ..VENDOR
        });
        // No record holds this number, so a brief that carries it is refused.
        let bad = rig.ask("Make it faster", "gain 7.7");
        let good = rig.ask("Build speedup", "loops");
        for q in [&bad, &good] {
            let pin = json!({"id": q, "pinned": true});
            rig.add("question.changed", "owner", pin);
        }
        let first = rig
            .sup
            .tick()
            .expect("a refused brief must not stop the tick");
        let second = rig.sup.tick().unwrap();
        let mut started = first.dispatched_legs;
        started.extend(second.dispatched_legs);
        assert_eq!(started.len(), 1);
        assert_eq!(rig.sup.active_legs()[&started[0]].question_id, good);
        let (state, reason, failures) = rig.question(&bad);
        assert_eq!((state.as_str(), failures), ("blocked", 0));
        assert!(reason.starts_with("brief_refused: "), "{reason}");
        assert!(reason.contains("7.7"), "{reason}");
    }
}

#[test]
fn closure_carries_the_note() {
    let mut rig = Rig::new(VENDOR);
    let open = rig.ask("Build speedup", "loops");
    let sealed = json!({
        "id": "q9", "kind": "build", "statement": "Secret speedup", "class": "sealed",
        "sealed_to": "claude", "origin": "owner", "card_allowance": 3, "state": "open",
        "sources": [], "pool": "other",
    });
    rig.add("question.created", "owner", sealed);

    let mut reasons = Vec::new();
    for gain in ["-5.0", "-6.0"] {
        let (question, leg) = rig.next_leg();
        let clone = rig.clone_of(&leg);
        let worse = TOY.replace("0.0", gain);
        fs::write(clone.join("solver/toy.toml"), worse).unwrap();
        let asked = json!({
            "v": 1, "id": "m1", "verb": "measure", "question": question, "kind": "candidate",
            "note": "Halves the [inner] loop,\nsaves 3.5 units",
        });
        rig.request(&leg, asked);
        let known = rig.events("claim.added").len();
        let start = Instant::now();
        while rig.events("claim.added").len() == known {
            assert!(start.elapsed() < StdDuration::from_secs(90), "no closure");
            std::thread::sleep(StdDuration::from_millis(50));
            rig.sup.tick().unwrap();
        }
        let closure = rig.events("claim.added").pop().unwrap();
        assert_eq!(closure["kind"], "closure");
        reasons.push(closure["reason"].as_str().unwrap().to_string());

        // The number in the note must not stop the next brief that shows this closure.
        rig.leave(&leg, &result(&question, "partial", None));
        if question == open {
            let (next, l2) = rig.next_leg();
            assert_eq!(next, open);
            let brief = fs::read_to_string(rig.home.join("legs").join(&l2).join("brief.md"));
            assert!(brief.unwrap().contains("saves 3.5 units"));
            let drop = json!({"id": open, "state": "closed", "reason": "owner"});
            rig.add("question.changed", "owner", drop);
            rig.leave(&l2, &result(&open, "partial", None));
        }
    }
    assert!(
        reasons[0].ends_with("; the leg's note: Halves the (inner) loop, saves 3.5 units"),
        "{}",
        reasons[0]
    );
    // A closure is private: the words of a sealed question stay out of it.
    assert!(!reasons[1].contains("note"), "{}", reasons[1]);
}

#[test]
fn blocked_is_not_a_failure() {
    let mut rig = Rig::new(VENDOR);
    record_charter(rig.sup.ledger_mut(), "g1", CHARTER, "owner").unwrap();
    rig.lock_judge("k1", "g1");
    let q = rig.ask("Build speedup", "loops");

    // The issue points at a job that exists.
    let (_, leg) = rig.next_leg();
    let clone = rig.clone_of(&leg);
    fs::write(clone.join("solver/toy.toml"), TOY.replace("0.0", "0.5")).unwrap();
    let asked = json!({"v": 1, "id": "m1", "verb": "measure", "question": q, "kind": "candidate"});
    let job = rig.request(&leg, asked)["job"]
        .as_str()
        .unwrap()
        .to_string();
    let issue = |id: &str, evidence: &str| {
        json!({
            "id": id, "kind": "issue", "statement": "It counts the wrong thing",
            "origin": "derived", "evidence": [evidence], "class": "private", "judge": "k1",
            "stage": "run", "direction": "over", "leg": leg,
        })
    };
    rig.add("claim.added", "runner", issue("c50", &job));
    rig.add("claim.added", "runner", issue("c60", "j99"));
    let said = result(&q, "blocked", Some("c50"));
    rig.leave(&leg, &said);
    let after = rig.sup.tick().unwrap();
    assert_eq!(
        rig.question(&q),
        ("blocked".into(), "judge_issue:c50".into(), 0)
    );
    // It is not given out again before the ruling, and the leg keeps its own result.
    assert!(after.dispatched_legs.is_empty());
    assert!(rig.sup.tick().unwrap().dispatched_legs.is_empty());
    let kept: String = rig
        .sup
        .ledger()
        .connection()
        .query_row("SELECT result_hash FROM leg WHERE id = ?1", [&leg], |r| {
            r.get(0)
        })
        .unwrap();
    let kept = rig.sup.ledger().read_blob(&kept).unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&kept).unwrap(), said);
    assert_eq!(rig.events("leg.ended").len(), 1);

    // The owner dismisses the issue: the question goes on. The same issue again is a failure, and
    // so is one whose example does not exist.
    let dismissed = json!({"id": "c50", "withdrawn": true});
    rig.add("claim.changed", "owner", dismissed);
    for (failures, named) in [(1, "c50"), (2, "c60")] {
        let (again, leg) = rig.next_leg();
        assert_eq!(again, q);
        rig.leave(&leg, &result(&q, "blocked", Some(named)));
        // Ends the leg without starting the next one in the same tick.
        let off = OwnerCommand::Pause { provider: None };
        let home = rig.home.clone();
        apply_owner_command(&home, rig.sup.ledger_mut(), "p", &off, rig.now).unwrap();
        rig.sup.tick().unwrap();
        assert_eq!(rig.question(&q).2, failures);
        let on = OwnerCommand::Resume { provider: None };
        apply_owner_command(&home, rig.sup.ledger_mut(), "r", &on, rig.now).unwrap();
    }
    assert_eq!(rig.question(&q).0, "blocked");
}

#[test]
fn a_new_version_of_the_judge_settles_the_issue() {
    let mut rig = Rig::new(Setup::default());
    record_charter(rig.sup.ledger_mut(), "g1", CHARTER, "owner").unwrap();
    rig.lock_judge("k1", "g1");
    let q = rig.ask("Build speedup", "loops");
    let issue = json!({
        "id": "c50", "kind": "issue", "statement": "It counts the wrong thing",
        "origin": "derived", "evidence": ["j1"], "class": "private", "judge": "k1",
        "stage": "run", "direction": "over",
    });
    rig.add("claim.added", "runner", issue);
    let blocked = json!({"id": q, "state": "blocked", "reason": "judge_issue:c50"});
    rig.add("question.changed", "runner", blocked);
    rig.sup.tick().unwrap();
    assert_eq!(rig.question(&q).0, "blocked");
    let old =
        json!({"id": "k1", "goal": "g1", "version": 1, "kind": "program", "state": "superseded"});
    rig.add("judge.changed", "owner", old);
    rig.sup.tick().unwrap();
    assert_eq!(rig.question(&q).0, "open");
}

#[test]
fn no_leg_without_an_active_goal() {
    for six_rules in [false, true] {
        let mut rig = Rig::new(Setup {
            six_rules,
            require_charter: true,
            ..VENDOR
        });
        let without = rig.ask("Build speedup", "loops");
        record_charter(rig.sup.ledger_mut(), "g1", CHARTER, "owner").unwrap();
        let ask = OwnerCommand::Ask {
            kind: "build".to_string(),
            statement: "Try the other way".to_string(),
            pool: None,
            target: None,
            class: "private".to_string(),
            reopen_closure: None,
            goal: None,
        };
        let home = rig.home.clone();
        let said = apply_owner_command(&home, rig.sup.ledger_mut(), "a", &ask, rig.now).unwrap();
        let of_goal = said.data.unwrap()["id"].as_str().unwrap().to_string();

        // A draft: no leg, and each reason written once, not at every tick.
        for _ in 0..3 {
            assert!(rig.sup.tick().unwrap().dispatched_legs.is_empty());
        }
        let mut refused: Vec<(String, String)> = rig
            .events("start.refused")
            .iter()
            .map(|e| {
                assert!(e["detail"].is_string(), "{e}");
                (
                    e["question"].as_str().unwrap().to_string(),
                    e["reason"].as_str().unwrap().to_string(),
                )
            })
            .collect();
        refused.sort();
        let expected = [
            (without.clone(), "no_charter".to_string()),
            (of_goal.clone(), "no_judge".to_string()),
        ];
        assert_eq!(refused, expected);

        for q in [&without, &of_goal] {
            let pin = json!({"id": q, "pinned": true});
            rig.add("question.changed", "owner", pin);
        }
        // With a locked judge the goal's question starts, past the one that belongs to no goal.
        rig.add(
            "charter.changed",
            "owner",
            json!({"id": "g1", "state": "active"}),
        );
        rig.lock_judge("k1", "g1");
        assert_eq!(rig.next_leg().0, of_goal);
        assert_eq!(rig.question(&without).0, "open");
    }
}

#[test]
fn an_exploit_is_refused_and_not_measured() {
    let mut rig = Rig::new(VENDOR);
    record_charter(rig.sup.ledger_mut(), "g1", CHARTER, "owner").unwrap();
    rig.lock_judge("k1", "g1");
    let q = rig.ask("Build speedup", "loops");
    let (_, leg) = rig.next_leg();
    // The start of a `break` leg is not what is tested here.
    rig.sup
        .ledger_mut()
        .connection()
        .execute("UPDATE question SET kind = 'break' WHERE id = ?1", [&q])
        .unwrap();
    let clone = rig.clone_of(&leg);
    fs::write(clone.join("solver/toy.toml"), TOY.replace("0.0", "1.0")).unwrap();
    let answer = rig.request(
        &leg,
        json!({
            "v": 1, "id": "m1", "verb": "measure", "question": q, "kind": "exploit",
            "mechanism": "it reads the answer",
        }),
    );
    assert_eq!(answer["status"], "refused", "{answer}");
    assert_eq!(answer["final"], true);
    let detail = answer["detail"].as_str().unwrap();
    assert!(detail.contains("nothing was run"), "{detail}");
    assert!(rig.sup.bench().state().jobs.is_empty());
}

#[test]
fn ask_through_the_running_supervisor_keeps_the_goal() {
    let mut rig = Rig::new(Setup::default());
    let send = |rig: &mut Rig, id: &str, goal: &str| {
        // Without `goal` it is a file written before goals existed.
        let file = format!(
            r#"{{"v":1,"id":"{id}","command":{{"cmd":"ask","kind":"build","statement":"Try {id}",
            "pool":null,"target":null,"class":"private"{goal}}}}}"#
        );
        fs::write(rig.home.join(format!("control/outbox/{id}.json")), file).unwrap();
        assert_eq!(rig.sup.tick().unwrap().processed_controls, 1);
        let asked = rig.events("question.created");
        asked.last().map(|q| (asked.len(), q["goal"].clone()))
    };
    record_charter(rig.sup.ledger_mut(), "g1", CHARTER, "owner").unwrap();
    assert_eq!(send(&mut rig, "a1", ""), Some((1, json!("g1"))));
    record_charter(rig.sup.ledger_mut(), "g2", CHARTER, "owner").unwrap();
    let named = send(&mut rig, "a2", r#","goal":"g2""#);
    assert_eq!(named, Some((2, json!("g2"))));
    // With two goals it must be named: nothing is filed.
    assert_eq!(send(&mut rig, "a3", ""), Some((2, json!("g2"))));
}

#[test]
fn it_runs_without_a_vendor() {
    let mut rig = Rig::new(Setup {
        require_charter: true,
        ..Setup::default()
    });
    record_charter(rig.sup.ledger_mut(), "g1", CHARTER, "owner").unwrap();
    assert_eq!(
        rig.events("supervisor.started")[0]["settings"]["provider"],
        Value::Null
    );

    let tick = rig.sup.tick().unwrap();
    assert!(tick.dispatched_legs.is_empty() && tick.refused_reasons.is_empty());

    // The end by a signal: no STOP file, and the next start finds everything as it was.
    let stop = AtomicBool::new(false);
    std::thread::scope(|s| {
        s.spawn(|| {
            std::thread::sleep(StdDuration::from_millis(300));
            stop.store(true, Ordering::SeqCst);
        });
        run_supervisor(&mut rig.sup, &stop).unwrap();
    });
    let stopped = rig.events("supervisor.stopped");
    assert_eq!(stopped.len(), 1);
    assert_eq!(stopped[0]["reason"], "signal");
    assert_eq!(stopped[0]["run"], rig.sup.startup_report().run_id);
    assert!(!rig.home.join("STOP").exists());
    let ledger = Ledger::open_read_only(&rig.home).unwrap();
    assert!(ledger.verify().unwrap());
}

#[test]
fn a_leg_is_judged_by_the_locked_judge_of_its_goal() {
    let mut rig = Rig::new(Setup {
        require_charter: true,
        ..VENDOR
    });
    let pack = rig._tmp.path().join("pack");
    let lock_hash = lock_toy_judge(rig.sup.ledger_mut(), &pack);
    let ask = OwnerCommand::Ask {
        kind: "build".to_string(),
        statement: "Build speedup".to_string(),
        pool: Some("loops".to_string()),
        target: None,
        class: "private".to_string(),
        reopen_closure: None,
        goal: Some("g1".to_string()),
    };
    let (home, now) = (rig.home.clone(), rig.now);
    let filed = apply_owner_command(&home, rig.sup.ledger_mut(), "ask", &ask, now).unwrap();
    assert!(filed.ok, "{}", filed.message);
    let (question, leg) = rig.next_leg();
    let gain = TOY.replace("0.0", "5.0");
    fs::write(rig.clone_of(&leg).join("solver/toy.toml"), gain).unwrap();
    let measure = |id: &str| json!({"v": 1, "id": id, "verb": "measure", "question": question, "kind": "candidate"});

    // A file of the judge changed: the leg is told so, and nothing runs.
    let run = fs::read(pack.join("run")).unwrap();
    fs::write(pack.join("run"), [&run[..], b"\n# changed\n"].concat()).unwrap();
    let answer = rig.request(&leg, measure("m1"));
    assert_eq!(answer["reason"], "lock_mismatch", "{answer}");
    assert!(rig.events("trial.recorded").is_empty());
    fs::write(pack.join("run"), run).unwrap();

    rig.request(&leg, measure("m2"));
    let start = Instant::now();
    while rig.question(&question).0 != "closed" {
        assert!(start.elapsed() < StdDuration::from_secs(90), "no verdict");
        std::thread::sleep(StdDuration::from_millis(50));
        rig.sup.tick().unwrap();
    }
    let verdict = rig.events("verdict.recorded").pop().unwrap();
    assert_eq!(verdict["outcome"], "accepted");
    assert_eq!(verdict["goal"], "g1");
    assert_eq!(verdict["judge_lock"], lock_hash);
}

/// A measure of the gain 5 on the base, asked for outside a leg, with `jobs` of its jobs done and
/// nobody there to read them.
fn left_alone(
    bench: &mut BenchService,
    eval: &EvalAgent,
    use_kind: BuildUse,
    jobs: usize,
) -> String {
    let (_, base_commit, base_artifact, _) = bench.ledger().latest_base().unwrap().unwrap();
    let repo = bench.home_dir().parent().unwrap().join("source.git");
    let work = bench.home_dir().parent().unwrap().join("work-on-it");
    let git = |dir: &Path, args: &[&str]| {
        let who = ["-c", "user.name=t", "-c", "user.email=t@example.invalid"];
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(who)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            work.to_str().unwrap(),
            &base_commit,
        ],
    );
    fs::write(work.join("solver/toy.toml"), TOY.replace("0.0", "5.0")).unwrap();
    git(&work, &["commit", "-qam", "gain"]);
    let request = MeasureRequest {
        commit_hash: git(&work, &["rev-parse", "HEAD"]),
        base_commit,
        base_artifact,
        base_expected_path: Some("base".to_string()),
        use_kind,
        priority: 5,
        evaluator_id: "eval-1".to_string(),
        switch: None,
        force_check: false,
        removes: Some("loops".to_string()),
        blind_spot: None,
        trace_counter: None,
        question: None,
        leg: None,
        device_file: None,
        foreign_pid_file: None,
        poll_interval_ms: 25,
    };
    let job = bench.submit_measure(request).unwrap();
    bench.build_and_check_job(&job.id, eval).unwrap();
    bench
        .run_series_to_done_count(&job.series, jobs, 5, eval)
        .unwrap();
    job.series
}

fn tick_until(rig: &mut Rig, what: &str, is_there: impl Fn(&Rig) -> bool) {
    let start = Instant::now();
    while !is_there(rig) {
        assert!(start.elapsed() < StdDuration::from_secs(60), "no {what}");
        std::thread::sleep(StdDuration::from_millis(20));
        rig.sup.tick().unwrap();
    }
}

#[test]
fn a_measure_whose_jobs_ended_unread_goes_on() {
    // One job, a look that nobody took, and a number of jobs between two looks.
    for jobs in 1..=3 {
        let rig = Rig::new(Setup::default());
        let mut rig = rig.restart(Setup::default(), |bench, eval| {
            left_alone(bench, eval, BuildUse::Candidate, jobs);
        });
        tick_until(&mut rig, "verdict", |rig| {
            let last = rig.events("verdict.recorded").pop();
            last.is_some_and(|v| v["outcome"] != "continue")
        });
    }
}

#[test]
fn a_ceiling_of_the_supervisor_ends_in_one_price() {
    let rig = Rig::new(Setup::default());
    let mut rig = rig.restart(Setup::default(), |bench, eval| {
        left_alone(bench, eval, BuildUse::Ceiling, 1);
    });
    let prices = |rig: &Rig| {
        let claims = rig.events("claim.added").into_iter();
        claims.filter(|c| c["kind"] == "price").count()
    };
    tick_until(&mut rig, "price", |rig| prices(rig) > 0);
    let mut rig = rig.restart(Setup::default(), |_, _| {});
    rig.sup.tick().unwrap();
    assert_eq!(prices(&rig), 1);
}

#[test]
fn a_broken_job_leaves_the_loop_running() {
    let rig = Rig::new(Setup::default());
    let mut rig = rig.restart(Setup::default(), |bench, eval| {
        let check = bench.home_dir().parent().unwrap().join("pack/check");
        left_alone(bench, eval, BuildUse::Candidate, 0);
        let again = bench.state().jobs.values().next().unwrap().clone();
        let s = bench.state().series[&again.series].clone();
        fs::write(check, "#!/bin/sh\necho nonsense\n").unwrap();
        let request = MeasureRequest {
            commit_hash: again.commit_hash,
            base_commit: again.base_commit,
            base_artifact: s.base_artifact,
            base_expected_path: s.base_expected_path,
            use_kind: BuildUse::Candidate,
            priority: 5,
            evaluator_id: "eval-1".to_string(),
            switch: Some("other".to_string()),
            force_check: false,
            removes: None,
            blind_spot: None,
            trace_counter: None,
            question: None,
            leg: None,
            device_file: None,
            foreign_pid_file: None,
            poll_interval_ms: 25,
        };
        bench.submit_measure(request).unwrap();
    });
    rig.sup
        .tick()
        .expect("one broken job must not end the loop");
    let jobs = rig.sup.bench().state().jobs.values();
    let broken = jobs.filter(|j| j.state == JobState::Refused).count();
    assert_eq!(broken, 1);
}

#[test]
fn words_of_the_owner_are_no_citation_at_the_start_of_a_leg() {
    let mut rig = Rig::new(Setup {
        require_charter: true,
        ..VENDOR
    });
    let pack = rig._tmp.path().join("pack");
    lock_toy_judge(rig.sup.ledger_mut(), &pack);
    let text = "Show that f is monotone on [x1, x2] and cite [s1].";
    let ledger = rig.sup.ledger_mut();
    let q = admit_owner_question(ledger, "build", text, None, None, "private", None).unwrap();
    let (question, _) = rig.next_leg();
    assert_eq!(question, q.unwrap());
}

#[test]
fn a_price_of_another_base_holds_up_no_other_question() {
    for six_rules in [false, true] {
        let mut rig = Rig::new(Setup {
            six_rules,
            ..VENDOR
        });
        let (_, commit, artifact, _) = rig.sup.ledger().latest_base().unwrap().unwrap();
        rig.add(
            "base.changed",
            "bench",
            json!({"id": "b7", "commit": commit, "artifact": artifact, "origin": "ours",
                "lineage": "main", "class": "private"}),
        );
        let old = rig.ask("Remove the copies", "copies");
        rig.ask("Build speedup", "loops");
        // The ceiling was measured on the base before, and ended after the change.
        for (id, pool) in [("c70", "copies"), ("c71", "tables")] {
            rig.add(
                "claim.added",
                "bench",
                json!({"id": id, "kind": "price", "statement": pool, "origin": "measured",
                    "class": "private", "pool": pool, "removed": pool, "value": 9.0,
                    "se": 0.1, "jobs": 2, "base": "b1", "evidence": []}),
            );
        }
        rig.add(
            "question.changed",
            "runner",
            json!({"id": old, "price": "c70"}),
        );
        let (question, _) = rig.next_leg();
        assert_ne!(question, old, "six rules: {six_rules}");
        // A new question on that pool does not take that price.
        let next = rig.ask("Remove the tables", "tables");
        let price: Option<String> = rig
            .sup
            .ledger()
            .connection()
            .query_row("SELECT price FROM question WHERE id = ?1", [&next], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(price, None);
    }
}

#[test]
fn a_lease_that_no_clock_can_hold_is_refused() {
    let mut rig = Rig::new(Setup::default());
    let (home, now) = (rig.home.clone(), rig.now);
    let lease = OwnerCommand::Lease {
        duration_secs: Some(i64::MAX),
        off: false,
    };
    let answer = apply_owner_command(&home, rig.sup.ledger_mut(), "l", &lease, now).unwrap();
    assert_eq!(
        (answer.ok, answer.message.as_str()),
        (false, "the lease is too long")
    );
}

#[test]
fn a_closure_that_the_owner_opens_again_shows_the_form_apart() {
    let mut rig = Rig::new(Setup {
        require_charter: true,
        ..VENDOR
    });
    let pack = rig._tmp.path().join("pack");
    lock_toy_judge(rig.sup.ledger_mut(), &pack);
    rig.add(
        "claim.added",
        "bench",
        json!({"id": "c69", "kind": "fact", "statement": "slow", "origin": "measured",
            "class": "private", "evidence": []}),
    );
    rig.add(
        "claim.added",
        "runner",
        json!({"id": "c70", "kind": "closure", "statement": "closed", "origin": "derived",
            "class": "private", "form": "a form in an agent's words", "reason": "c69",
            "base": "b1", "scope": "loops", "evidence": ["c69"]}),
    );
    let reopen = OwnerCommand::Reopen {
        target_id: "c70".to_string(),
        reason: "look at it again".to_string(),
    };
    let (home, now) = (rig.home.clone(), rig.now);
    let answer = apply_owner_command(&home, rig.sup.ledger_mut(), "r", &reopen, now).unwrap();
    assert!(answer.ok, "{}", answer.message);
    let (_, leg) = rig.next_leg();
    let brief = fs::read_to_string(rig.clone_of(&leg).join("brief.md")).unwrap();
    let quoted = "-----\nReopen closure c70: look at it again\n-----";
    assert!(brief.contains(quoted), "{brief}");
    let form = "An earlier leg or a program described the closed form so: a form in an agent's words [c70].";
    assert!(brief.contains(form), "{brief}");
}

/// Goal `g1` with the plan of the toy pack, tested and locked as `k1`. Gives the lock hash.
fn lock_toy_judge(ledger: &mut Ledger, pack: &Path) -> String {
    record_charter(ledger, "g1", CHARTER, "owner").unwrap();
    let text = fs::read_to_string(pack.join("plan.toml")).unwrap();
    let plan = ledger.store_blob(text.as_bytes()).unwrap();
    let recorded =
        json!({"id": "m1", "goal": "g1", "kind": "program", "plan": plan, "valid": true});
    ledger.append("plan.recorded", "owner", recorded).unwrap();
    let (_, charter, ..) = hx_core::load_charter(ledger, "g1").unwrap();
    let valid = hx_core::validate_new_measurement_plan(&charter, &text).unwrap();
    hx_core::adopt_measurement_plan(ledger, "g1", "m1", "k1", 1, &valid, "owner").unwrap();
    let tests: Vec<Value> = SUITE_TESTS
        .iter()
        .map(|(id, name)| json!({"id": id, "name": name, "status": "pass", "detail": "", "metrics": {}}))
        .collect();
    let report = json!({
        "v": 1, "judge_id": "k1", "goal_id": "g1", "kind": "program", "seed": 1,
        "has_outside_anchor": true, "tests": tests, "failed": [], "not_run": [],
        "all_applicable_passed": true,
    });
    let report = ledger.store_blob(report.to_string().as_bytes()).unwrap();
    for (state, by) in [("building", "runner"), ("tested", "bench")] {
        let ev = json!({"id": "k1", "goal": "g1", "state": state, "report": report});
        ledger.append("judge.changed", by, ev).unwrap();
    }
    let vault = AuditVault::new("k1", "seed", 20, 0.7);
    let files = {
        let pack = hx_core::Pack::load(pack, None).unwrap();
        hx_bench::program_suite::judge_files(&pack, Some(&valid.plan)).unwrap()
    };
    let files: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
    let lock = build_judge_lock_from_disk(
        pack,
        "k1",
        "g1",
        1,
        JudgeKind::Program,
        &plan,
        &files,
        "rule",
        1,
        None,
        vec![],
        &vault,
        &report,
        vec![],
        vec![],
    )
    .unwrap();
    lock_judge(ledger, &lock, &vault, false, "owner").unwrap().1
}
