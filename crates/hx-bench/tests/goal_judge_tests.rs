//! The bench measures for a goal only under its locked judge, and a verdict carries that judge's
//! lock (`11-goals-and-judges.md` §6.1, §7.2, §7.5, §12; D44, D56, D57).
//!
//! The judges are locked by hand here, so that each test can break one thing. The road through
//! the `hx` commands is in hx-cli `program_judge_tests.rs`.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use hx_bench::audit::AuditVault;
use hx_bench::bench::{BenchService, MeasureRequest, MeasureSeriesResult};
use hx_bench::common::{BuildUse, JobState};
use hx_bench::eval_agent::EvalAgent;
use hx_bench::judge_suite::{
    build_judge_lock_from_disk, lock_judge, lock_new_judge_version, SUITE_TESTS,
};
use hx_bench::program_suite::judge_files;
use hx_core::{
    close_charter, record_charter, CharterState, JudgeKind, JudgeLock, MeasurementPlan, Pack,
};
use serde_json::{json, Value};
use tempfile::TempDir;

const CHARTER: &str = r#"
[goal]
statement = "Make the toy score higher."

[done]
text = "The toy score is 1501 or more."

[budget]
quota_share = { claude = 0.5 }
owner_minutes_per_week = 30
money = 0
"#;

const PLAN: &str = r#"
[plan]
goal = "g1"
kind = "program"
summary = "The pack's own timed run."

[[stage]]
id = "exact"
type = "gate"
part = "working"
cmd = "./check"
needs = "none"

[[stage]]
id = "timed"
type = "metric"
part = "working"
cmd = "./run"
decides = true
needs = "evaluator"
"#;

struct Set {
    dir: TempDir,
    pack: PathBuf,
    repo: PathBuf,
    base: String,
    eval: EvalAgent,
}

impl Set {
    /// A copy of the toy pack whose scores have no spread, and a repository with its tree.
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let pack = dir.path().join("pack");
        copy_tree(&toy_pack_dir(), &pack);
        let noise = fs::read_to_string(pack.join("noise.toml")).unwrap();
        let quiet = noise
            .replace("run_sd = 0.31", "run_sd = 0.0")
            .replace("arm_sd = 0.085", "arm_sd = 0.0");
        assert_ne!(noise, quiet);
        fs::write(pack.join("noise.toml"), quiet).unwrap();
        let repo = dir.path().join("repo");
        copy_tree(&pack.join("tree"), &repo);
        git(&repo, &["init", "-q", "-b", "main"]);
        let base = commit(&repo, "base");
        let eval = EvalAgent::new(dir.path().join("eval"), "eval-1").unwrap();
        Self {
            dir,
            pack,
            repo,
            base,
            eval,
        }
    }

    fn open(&self) -> BenchService {
        BenchService::open(self.dir.path().join("home"), &self.pack, &self.repo).unwrap()
    }

    /// Commits one overlay of the pack on top of the base.
    fn variant(&self, name: &str) -> String {
        git(&self.repo, &["checkout", "-q", "-B", "try", &self.base]);
        copy_tree(&self.pack.join("variants").join(name), &self.repo);
        commit(&self.repo, name)
    }

    /// Commits other kept items on top of `branch`.
    fn with_items(&self, branch: &str, items: &str) -> String {
        git(&self.repo, &["checkout", "-q", branch]);
        fs::write(self.repo.join("solver/items.txt"), items).unwrap();
        commit(&self.repo, "items")
    }

    fn request(&self, bench: &mut BenchService, commit: &str) -> MeasureRequest {
        let base = bench.prepare_base(&self.base, &self.eval).unwrap();
        MeasureRequest {
            commit_hash: commit.to_string(),
            base_commit: self.base.clone(),
            base_artifact: base.hash,
            base_expected_path: base.expected_path,
            use_kind: BuildUse::Candidate,
            priority: 5,
            evaluator_id: "eval-1".to_string(),
            switch: None,
            force_check: false,
            removes: None,
            blind_spot: None,
            trace_counter: None,
            question: None,
            leg: None,
            device_file: None,
            foreign_pid_file: None,
            poll_interval_ms: 25,
        }
    }

    fn measure(&self, bench: &mut BenchService, commit: &str) -> MeasureSeriesResult {
        let req = self.request(bench, commit);
        bench.measure_to_verdict(req, &self.eval).unwrap()
    }

    /// Locks judge `id`, version `version`, of `goal` as `hx judge lock` does.
    fn lock(&self, bench: &mut BenchService, goal: &str, id: &str, version: u64, how: &Lock) {
        let lock = self.lock_object(bench, goal, id, version, how);
        let vault = AuditVault::new(id, "seed", 20, 0.7);
        lock_judge(bench.ledger_mut(), &lock, &vault, false, "owner").unwrap();
    }

    /// The lock of a judge that has been tested.
    fn lock_object(
        &self,
        bench: &mut BenchService,
        goal: &str,
        id: &str,
        version: u64,
        how: &Lock,
    ) -> JudgeLock {
        let ledger = bench.ledger_mut();
        let plan = ledger.store_blob(how.plan.as_bytes()).unwrap();
        let plan_id = format!("m-{id}");
        ledger
            .append(
                "plan.recorded",
                "owner",
                json!({"id": plan_id, "goal": goal, "kind": "program", "plan": plan, "valid": true}),
            )
            .unwrap();
        for (state, by) in [("proposed", "owner"), ("building", "runner")] {
            let mut ev = json!({"id": id, "goal": goal, "state": state, "version": version});
            ev["plan"] = json!(plan_id);
            ledger.append("judge.changed", by, ev).unwrap();
        }
        let tests: Vec<Value> = SUITE_TESTS
            .iter()
            .take(how.tests)
            .map(|(t, name)| {
                json!({"id": t, "name": name, "status": "pass", "detail": "", "metrics": {}})
            })
            .collect();
        let report = json!({
            "v": 1, "judge_id": id, "goal_id": goal, "kind": "program", "seed": 1,
            "has_outside_anchor": true, "tests": tests, "failed": [], "not_run": [],
            "all_applicable_passed": true, "tripwires": how.levels,
        });
        let report = ledger.store_blob(report.to_string().as_bytes()).unwrap();
        ledger
            .append(
                "judge.changed",
                "bench",
                json!({"id": id, "goal": goal, "state": "tested", "report": report}),
            )
            .unwrap();
        let vault = AuditVault::new(id, "seed", 20, 0.7);
        let all: Vec<String> = {
            let pack = Pack::load(&self.pack, None).unwrap();
            let plan = MeasurementPlan::parse(how.plan).unwrap();
            let files = judge_files(&pack, Some(&plan)).unwrap();
            files.into_iter().map(|f| f.path).collect()
        };
        let all: Vec<&str> = all.iter().map(String::as_str).collect();
        build_judge_lock_from_disk(
            &self.pack,
            id,
            goal,
            version,
            JudgeKind::Program,
            &plan,
            how.files.unwrap_or(&all),
            "rule",
            1,
            None,
            vec![],
            &vault,
            &report,
            vec![],
            vec![],
        )
        .unwrap()
    }
}

struct Lock<'a> {
    plan: &'a str,
    /// Every file that `hx judge lock` covers when there is no list.
    files: Option<&'a [&'a str]>,
    tests: usize,
    levels: Value,
}

impl Default for Lock<'_> {
    fn default() -> Self {
        Self {
            plan: PLAN,
            files: None,
            tests: 12,
            levels: json!([]),
        }
    }
}

fn refused(result: MeasureSeriesResult) -> (String, String) {
    match result {
        MeasureSeriesResult::Refused { reason, detail, .. } => {
            (reason.as_str().to_string(), detail)
        }
        other => panic!("not refused: {other:?}"),
    }
}

/// Outcome, lock and tripwire of the last look.
fn verdict(result: MeasureSeriesResult) -> (String, String, Option<String>) {
    match result {
        MeasureSeriesResult::Candidate { final_verdict, .. } => (
            final_verdict.verdict.outcome.as_str().to_string(),
            final_verdict.judge_lock.clone(),
            final_verdict.verdict.tripwire.clone(),
        ),
        other => panic!("no verdict: {other:?}"),
    }
}

fn text(bench: &BenchService, sql: &str) -> String {
    let conn = bench.ledger().connection();
    conn.query_row(sql, [], |r| r.get(0)).expect(sql)
}

fn lock_hash(bench: &BenchService, judge: &str) -> String {
    let sql = format!("SELECT lock_hash FROM judge WHERE id = '{judge}'");
    text(bench, &sql)
}

#[test]
fn a_goal_is_measured_only_under_its_locked_judge() {
    let s = Set::new();
    let mut bench = s.open();
    let gain = s.variant("gain-1.2");
    let pack_lock = bench.core_pack().judge_lock.clone();

    // A ledger without any goal: as before.
    let (outcome, lock, _) = verdict(s.measure(&mut bench, &gain));
    assert_eq!((outcome.as_str(), lock), ("accepted", pack_lock.clone()));

    // A goal without a locked judge.
    let old_question = json!({
        "id": "q1", "kind": "build", "statement": "before the goal", "class": "private",
        "origin": "owner", "card_allowance": 3, "state": "open", "sources": [],
    });
    let ledger = bench.ledger_mut();
    ledger
        .append("question.created", "owner", old_question)
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(5));
    record_charter(ledger, "g1", CHARTER, "owner").unwrap();
    let (reason, detail) = refused(s.measure(&mut bench, &gain));
    assert_eq!(reason, "no_judge");
    assert_eq!(
        detail,
        "goal 'g1' has no locked judge; no job runs and no verdict is written"
    );

    // A question that belongs to no goal.
    let mut req = s.request(&mut bench, &gain);
    req.question = Some("q1".to_string());
    let (reason, detail) = refused(bench.measure_to_verdict(req, &s.eval).unwrap());
    assert_eq!(reason, "no_charter");
    assert_eq!(
        detail,
        "question 'q1' belongs to no goal; nothing is measured for it"
    );
    // The check of a leg gives no verdict, so it needs no judge.
    let req = s.request(&mut bench, &gain);
    assert_eq!(bench.submit_ungated(req).unwrap().state, JobState::Queued);

    // Locked: the series and the verdict carry the judge's hash and the goal.
    s.lock(&mut bench, "g1", "k1", 1, &Lock::default());
    let (outcome, lock, _) = verdict(s.measure(&mut bench, &gain));
    assert_eq!(outcome, "accepted");
    assert_eq!(lock, lock_hash(&bench, "k1"));
    assert_ne!(lock, pack_lock);
    let events = fs::read_to_string(bench.ledger().events_path()).unwrap();
    let last_verdict = events
        .lines()
        .rfind(|l| l.contains("verdict.recorded"))
        .unwrap();
    let ev: Value = serde_json::from_str(last_verdict).unwrap();
    assert_eq!(ev["data"]["goal"], "g1");
    let last = "FROM verdict ORDER BY rowid DESC LIMIT 1";
    let series = text(&bench, &format!("SELECT series {last}"));
    assert_eq!(
        text(
            &bench,
            &format!("SELECT judge_lock FROM series WHERE id = '{series}'")
        ),
        lock
    );
    let conn = bench.ledger().connection();
    assert_eq!(
        hx_core::goal_for_series(conn, &series).unwrap().as_deref(),
        Some("g1")
    );
    assert!(bench.ledger().verify_verdicts_replay().unwrap().is_empty());

    // Two open goals: one must be named, and it stays with the series.
    record_charter(bench.ledger_mut(), "g2", CHARTER, "owner").unwrap();
    let (reason, detail) = refused(s.measure(&mut bench, &gain));
    assert_eq!(reason, "no_charter");
    assert!(detail.contains("g1") && detail.contains("g2"), "{detail}");
    bench.set_goal(Some("g1".to_string()));
    let req = s.request(&mut bench, &gain);
    let job = bench.submit_measure(req).unwrap();
    assert_eq!(job.state, JobState::Queued);
    drop(bench);
    let mut bench = s.open();
    bench.set_goal(Some("g2".to_string()));
    let kept = &bench.state().series[&job.series];
    assert_eq!(kept.goal.as_deref(), Some("g1"));
    assert_eq!(kept.judge.as_ref().map(|j| j.id.as_str()), Some("k1"));
    bench.set_goal(Some("g1".to_string()));

    // A file of the lock changed: it is named, and nothing runs.
    let run = fs::read(s.pack.join("run")).unwrap();
    fs::write(s.pack.join("run"), [&run[..], b"\n# changed\n"].concat()).unwrap();
    let (reason, detail) = refused(s.measure(&mut bench, &gain));
    assert_eq!(reason, "lock_mismatch");
    assert!(detail.contains("'run'"), "{detail}");
    fs::write(s.pack.join("run"), run).unwrap();

    // A closed goal.
    close_charter(
        bench.ledger_mut(),
        "g1",
        CharterState::Stopped,
        None,
        None,
        "owner",
    )
    .unwrap();
    let (reason, detail) = refused(s.measure(&mut bench, &gain));
    assert_eq!(reason, "goal_closed");
    assert_eq!(
        detail,
        "goal 'g1' is 'stopped'; nothing more is measured for it"
    );
}

#[test]
fn a_judge_locked_before_the_packs_were_tied_gives_no_new_verdict() {
    let words = "this judge was locked before packs were tied to it; test and lock it again";
    let wired = format!(
        "{PLAN}\n[[stage]]\nid = \"kept\"\ntype = \"tripwire\"\npart = \"working\"\n\
         cmd = \"./check\"\nneeds = \"none\"\n\n[[tripwire]]\nid = \"w\"\nstage = \"kept\"\nmax_loss = 0\n"
    );
    let old = [
        // Its report names one test.
        Lock {
            tests: 1,
            ..Lock::default()
        },
        // Its lock does not cover the pack.
        Lock {
            files: Some(&["check", "run"]),
            ..Lock::default()
        },
        // Its report has no level for its tripwire.
        Lock {
            plan: &wired,
            ..Lock::default()
        },
    ];
    let s = Set::new();
    let mut bench = s.open();
    let gain = s.variant("gain-1.2");
    for (i, how) in old.iter().enumerate() {
        let (goal, judge) = (format!("g{i}"), format!("k{i}"));
        record_charter(bench.ledger_mut(), &goal, CHARTER, "owner").unwrap();
        s.lock(&mut bench, &goal, &judge, 1, how);
        bench.set_goal(Some(goal));
        let (reason, detail) = refused(s.measure(&mut bench, &gain));
        assert_eq!(
            (reason.as_str(), detail.as_str()),
            ("no_judge", words),
            "{i}"
        );
        // Its state and its hash stay.
        assert_eq!(
            text(
                &bench,
                &format!("SELECT state FROM judge WHERE id = '{judge}'")
            ),
            "locked"
        );
    }
    assert_eq!(bench.state().trials.len(), 0);
}

#[test]
fn a_check_that_was_cut_off_is_never_timed() {
    let s = Set::new();
    let mut bench = s.open();
    let gain = s.variant("gain-1.2");
    record_charter(bench.ledger_mut(), "g1", CHARTER, "owner").unwrap();
    let req = s.request(&mut bench, &gain);
    let job = bench.submit_ungated(req).unwrap();
    let job = bench.build_and_check_job(&job.id, &s.eval).unwrap();
    assert_eq!(job.state, JobState::Ready);
    // The bench stops before the caller took the job away.
    drop(bench);
    let bench = s.open();
    assert_eq!(bench.state().jobs[&job.id].state, JobState::Void);
}

#[test]
fn a_new_judge_version_starts_its_own_null_history() {
    let s = Set::new();
    let mut bench = s.open();
    let gain = s.variant("gain-1.2");
    record_charter(bench.ledger_mut(), "g1", CHARTER, "owner").unwrap();
    s.lock(&mut bench, "g1", "k1", 1, &Lock::default());
    let used = |bench: &BenchService| {
        let plan = text(
            bench,
            "SELECT plan FROM verdict ORDER BY rowid DESC LIMIT 1",
        );
        serde_json::from_str::<Value>(&plan).unwrap()["null_jobs"].clone()
    };
    verdict(s.measure(&mut bench, &gain));
    assert_eq!(used(&bench), 2);
    verdict(s.measure(&mut bench, &gain));
    assert_eq!(used(&bench), 4);

    s.lock(&mut bench, "g1", "k2", 2, &Lock::default());
    let (_, lock, _) = verdict(s.measure(&mut bench, &gain));
    assert_eq!(lock, lock_hash(&bench, "k2"));
    assert_eq!(used(&bench), 2);
    // The history without a judge is what it was: every done job of the evaluator.
    assert_eq!(bench.ledger().null_history("eval-1", 1).unwrap().len(), 6);
    assert!(bench.ledger().verify_verdicts_replay().unwrap().is_empty());
}

#[test]
fn a_frozen_judge_accepts_nothing() {
    let s = Set::new();
    let mut bench = s.open();
    let gain = s.variant("gain-1.2");
    record_charter(bench.ledger_mut(), "g1", CHARTER, "owner").unwrap();
    s.lock(&mut bench, "g1", "k1", 1, &Lock::default());
    let req = s.request(&mut bench, &gain);
    let job = bench.submit_measure(req).unwrap();
    bench.build_and_check_job(&job.id, &s.eval).unwrap();
    bench
        .run_series_to_done_count(&job.series, 2, 5, &s.eval)
        .unwrap();
    let freeze = |bench: &mut BenchService, frozen: bool| {
        let ev = json!({"judge": "k1", "frozen": frozen, "reason": "issue"});
        bench
            .ledger_mut()
            .append("freeze.changed", "owner", ev)
            .unwrap();
    };
    freeze(&mut bench, true);
    assert!(bench.evaluate_series_look(&job.series).unwrap().is_none());
    // A new request is told so before it uses the evaluator.
    let jobs = bench.state().trials.len();
    let req = s.request(&mut bench, &gain);
    let err = bench.measure_to_verdict(req, &s.eval).unwrap_err();
    assert!(
        err.to_string().contains("judge 'k1' is frozen (issue)"),
        "{err}"
    );
    assert_eq!(bench.state().trials.len(), jobs);

    freeze(&mut bench, false);
    let look = bench.evaluate_series_look(&job.series).unwrap().unwrap();
    assert_eq!(look.verdict.outcome.as_str(), "accepted");
}

/// The reason that ended the series of `job`, when its waiting jobs are gone.
fn ended(bench: &BenchService, series: &str) -> String {
    let jobs = bench.state().jobs.values().filter(|j| j.series == series);
    assert!(jobs.clone().all(|j| j.state.is_terminal()), "{series}");
    jobs.filter_map(|j| j.detail.clone()).next_back().unwrap()
}

#[test]
fn the_lock_covers_every_file_that_the_programs_can_read() {
    let s = Set::new();
    let mut bench = s.open();
    let gain = s.variant("gain-1.2");
    record_charter(bench.ledger_mut(), "g1", CHARTER, "owner").unwrap();
    s.lock(&mut bench, "g1", "k1", 1, &Lock::default());

    // A file that a program reads, and a new one that it could load instead of another.
    let noise = fs::read(s.pack.join("noise.toml")).unwrap();
    fs::write(s.pack.join("noise.toml"), [&noise[..], b"\n"].concat()).unwrap();
    let (reason, detail) = refused(s.measure(&mut bench, &gain));
    assert_eq!(reason, "lock_mismatch");
    assert!(detail.contains("'noise.toml'"), "{detail}");
    fs::write(s.pack.join("noise.toml"), noise).unwrap();
    fs::write(s.pack.join("src/extra.py"), "x = 1\n").unwrap();
    let (reason, detail) = refused(s.measure(&mut bench, &gain));
    assert_eq!(reason, "lock_mismatch");
    assert!(detail.contains("'src/extra.py'"), "{detail}");
    fs::remove_file(s.pack.join("src/extra.py")).unwrap();

    // A text for people is no part of it.
    fs::write(s.pack.join("README.md"), "new words\n").unwrap();
    assert_eq!(verdict(s.measure(&mut bench, &gain)).0, "accepted");
}

#[test]
fn a_file_that_changes_after_the_request_ends_it() {
    let s = Set::new();
    let mut bench = s.open();
    let gain = s.variant("gain-1.2");
    record_charter(bench.ledger_mut(), "g1", CHARTER, "owner").unwrap();
    s.lock(&mut bench, "g1", "k1", 1, &Lock::default());
    let run = fs::read(s.pack.join("run")).unwrap();
    let change = || fs::write(s.pack.join("run"), [&run[..], b"\n# x\n"].concat()).unwrap();

    // Before the build, before a timed run, and before the verdict.
    for jobs in [None, Some(0), Some(2)] {
        fs::write(s.pack.join("run"), &run).unwrap();
        let req = s.request(&mut bench, &gain);
        let job = bench.submit_measure(req).unwrap();
        let trials = |bench: &BenchService| bench.state().trials.len();
        let mut before = trials(&bench);
        if let Some(jobs) = jobs {
            bench.build_and_check_job(&job.id, &s.eval).unwrap();
            bench
                .run_series_to_done_count(&job.series, jobs, 5, &s.eval)
                .unwrap();
            before = trials(&bench);
        }
        change();
        if jobs.is_none() {
            let job = bench.build_and_check_job(&job.id, &s.eval).unwrap();
            assert_eq!(job.state, JobState::Refused);
        }
        bench
            .run_series_to_done_count(&job.series, 2, 5, &s.eval)
            .unwrap();
        assert!(bench.evaluate_series_look(&job.series).unwrap().is_none());
        assert_eq!(trials(&bench), before, "{jobs:?}");
        if jobs != Some(2) {
            let why = ended(&bench, &job.series);
            assert!(why.contains("'run' is not what it was"), "{why}");
        }
        // A job that was added after the end is not run either.
        if jobs.is_some() {
            let late = bench.queue_followup_job(&job.series, 5).unwrap();
            let late = bench
                .dispatch_ready_job_detached(&late.id, &s.eval)
                .unwrap();
            assert_eq!(late.state, JobState::Void);
        }
    }
    let verdicts = text(&bench, "SELECT count(*) || '' FROM verdict");
    assert_eq!(verdicts, "0");
}

#[test]
fn work_that_was_queued_ends_with_its_goal() {
    let s = Set::new();
    let mut bench = s.open();
    let gain = s.variant("gain-1.2");

    // Asked for before there was a goal.
    let req = s.request(&mut bench, &gain);
    let early = bench.submit_measure(req).unwrap();
    record_charter(bench.ledger_mut(), "g1", CHARTER, "owner").unwrap();
    s.lock(&mut bench, "g1", "k1", 1, &Lock::default());
    let job = bench.build_and_check_job(&early.id, &s.eval).unwrap();
    assert_eq!(job.state, JobState::Refused);
    assert_eq!(job.refusal.unwrap().as_str(), "no_charter");
    let why = ended(&bench, &early.series);
    assert!(why.contains("measure it again"), "{why}");

    // Queued when the owner stops the goal; the bench is opened again after that.
    let req = s.request(&mut bench, &gain);
    let late = bench.submit_measure(req).unwrap();
    bench.build_and_check_job(&late.id, &s.eval).unwrap();
    let stopped = CharterState::Stopped;
    close_charter(bench.ledger_mut(), "g1", stopped, None, None, "owner").unwrap();
    drop(bench);
    let bench = s.open();
    assert_eq!(bench.state().jobs[&late.id].state, JobState::Void);
    assert!(ended(&bench, &late.series).contains("goal 'g1' is 'stopped'"));
    assert!(bench.next_ready_job(chrono::Utc::now()).is_none());
    assert_eq!(bench.state().trials.len(), 0);
}

#[test]
fn a_base_holds_what_the_judge_was_tested_on() {
    let (s, mut bench) = limited();
    git(&s.repo, &["checkout", "-q", &s.base]);
    fs::write(s.repo.join("statement.txt"), "easier\n").unwrap();
    let other = commit(&s.repo, "other");
    git(&s.repo, &["checkout", "-q", "-B", "try", &other]);
    fs::write(s.repo.join("solver/items.txt"), "a\nb\nc\nd\ne\nf\n").unwrap();
    let work = commit(&s.repo, "work");
    let s = Set { base: other, ..s };
    let (reason, detail) = refused(s.measure(&mut bench, &work));
    assert_eq!(reason, "path");
    assert!(detail.contains("statement.txt"), "{detail}");
}

#[test]
fn a_check_of_a_leg_runs_the_gates_of_the_judge() {
    let (s, mut bench) = limited();
    s.variant("gain-1.2");
    let breaks = s.with_items("try", "a\nb\nc\nd\ne\nbroken\n");
    let req = s.request(&mut bench, &breaks);
    let job = bench.submit_ungated(req).unwrap();
    let job = bench.build_and_check_job(&job.id, &s.eval).unwrap();
    assert_eq!(job.state, JobState::Refused);
    assert_eq!(job.detail.as_deref(), Some("old test 2 of 2 fails"));
}

#[test]
fn a_busy_evaluator_or_a_broken_job_does_not_hold_the_loop() {
    let s = Set::new();
    let mut bench = s.open();
    let gain = s.variant("gain-1.2");
    record_charter(bench.ledger_mut(), "g1", CHARTER, "owner").unwrap();
    let plan = PLAN.replacen("needs = \"none\"", "needs = \"evaluator\"", 1)
        + "\n[[stage]]\nid = \"again\"\ntype = \"gate\"\npart = \"working\"\n\
           cmd = \"./again\"\nneeds = \"evaluator\"\n";
    write_exe(&s.pack.join("again"), "#!/bin/sh\necho good\n");
    drop(bench);
    let mut bench = s.open();
    let how = Lock {
        plan: &plan,
        ..Lock::default()
    };
    s.lock(&mut bench, "g1", "k1", 1, &how);
    let req = s.request(&mut bench, &gain);
    let job = bench.submit_measure(req).unwrap();
    let held = s.eval.acquire_lock().unwrap();
    let job = bench.build_and_check_unless_busy(&job.id, &s.eval).unwrap();
    assert_eq!(job.state, JobState::Queued);
    drop(held);
    let job = bench.build_and_check_unless_busy(&job.id, &s.eval).unwrap();
    assert_eq!(job.state, JobState::Ready, "{:?}", job.detail);

    // A check that breaks its contract is a fault of the pack: it ends this job.
    let s = Set::new();
    write_exe(&s.pack.join("check"), "#!/bin/sh\necho nonsense\n");
    let mut bench = s.open();
    let gain = s.variant("gain-1.2");
    let req = s.request(&mut bench, &s.base.clone());
    let req = MeasureRequest {
        commit_hash: gain,
        ..req
    };
    let job = bench.submit_measure(req).unwrap();
    let job = bench.build_and_check_unless_busy(&job.id, &s.eval).unwrap();
    assert_eq!(job.state, JobState::Refused);
}

/// The plan with a second gate and a wire on the number of kept items.
fn limited_plan() -> String {
    format!(
        r#"{PLAN}
[[stage]]
id = "old_tests"
type = "gate"
part = "working"
cmd = "./old_tests"
needs = "none"

[[stage]]
id = "kept"
type = "tripwire"
part = "working"
cmd = "./kept"
needs = "none"

[[tripwire]]
id = "kept_items"
stage = "kept"
max_loss = 1
"#
    )
}

/// A set whose goal has a judge with that plan. The starting tree has five kept items.
fn limited() -> (Set, BenchService) {
    let s = Set::new();
    let exe = |name: &str, body: &str| {
        let path = s.pack.join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    };
    exe(
        "old_tests",
        r#"echo "2 tests"
if grep -q broken "$1/solver/items.txt"; then echo "old test 2 of 2 fails"; exit 1; fi
echo "all pass""#,
    );
    exe(
        "kept",
        r#"if grep -q crash "$1/solver/items.txt"; then echo '{"v":1,"value":9}'; exit 3; fi
if grep -q silent "$1/solver/items.txt"; then echo "no idea"; exit 0; fi
echo counting
echo "{\"v\":1,\"value\":$(grep -c . "$1/solver/items.txt")}""#,
    );
    let base = s.with_items("main", "a\nb\nc\nd\ne\n");
    let s = Set { base, ..s };
    let mut bench = s.open();
    record_charter(bench.ledger_mut(), "g1", CHARTER, "owner").unwrap();
    let how = Lock {
        plan: &limited_plan(),
        levels: json!([{"id": "kept_items", "stage": "kept", "reference": 5.0, "max_loss": 1.0}]),
        ..Lock::default()
    };
    s.lock(&mut bench, "g1", "k1", 1, &how);
    (s, bench)
}

#[test]
fn a_gain_that_breaks_a_limit_is_not_accepted() {
    let (s, mut bench) = limited();
    // The same gain: without a loss, with the loss that the owner allows, and with more.
    let keeps = s.variant("gain-1.2");
    let loses_one = s.with_items("try", "a\nb\nc\nd\n");
    let loses_two = s.with_items("try", "a\nb\nc\n");
    for commit in [&keeps, &loses_one] {
        let (outcome, _, wire) = verdict(s.measure(&mut bench, commit));
        assert_eq!((outcome.as_str(), wire), ("accepted", None));
    }
    let (outcome, _, wire) = verdict(s.measure(&mut bench, &loses_two));
    assert_eq!(
        (outcome.as_str(), wire.as_deref()),
        ("worse", Some("kept_items"))
    );
    let last = "FROM verdict ORDER BY rowid DESC LIMIT 1";
    assert_eq!(
        text(&bench, &format!("SELECT tripwire {last}")),
        "kept_items"
    );
    assert!(bench.ledger().verify_verdicts_replay().unwrap().is_empty());

    // A wire that gives no number is no answer: nothing is timed.
    let trials = bench.state().trials.len();
    for (items, words) in [
        ("silent\n", "'kept' did not print"),
        ("crash\n", "'kept' ended with code 3"),
    ] {
        let commit = s.with_items("try", items);
        let (reason, detail) = refused(s.measure(&mut bench, &commit));
        assert_eq!(reason, "gate:kept");
        assert!(detail.contains(words), "{detail}");
    }
    assert_eq!(bench.state().trials.len(), trials);
}

#[test]
fn old_tests_as_a_gate() {
    let (s, mut bench) = limited();
    s.variant("gain-1.2");
    let breaks = s.with_items("try", "a\nb\nc\nd\ne\nbroken\n");
    let (reason, detail) = refused(s.measure(&mut bench, &breaks));
    assert_eq!(
        (reason.as_str(), detail.as_str()),
        ("gate:old_tests", "old test 2 of 2 fails")
    );
    assert_eq!(bench.state().trials.len(), 0);

    // A stop of the bench while the gates ran does not let the job pass without them.
    let req = s.request(&mut bench, &breaks);
    let job = bench.submit_measure(req).unwrap();
    let home = bench.home_dir().to_path_buf();
    drop(bench);
    let file = home.join("bench_state.json");
    let mut state: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    let built = state["jobs"]
        .as_object()
        .unwrap()
        .values()
        .find(|j| j["state"] == "refused")
        .unwrap()["series"]
        .as_str()
        .unwrap()
        .to_string();
    state["series"][&job.series]["artifact"] = state["series"][&built]["artifact"].clone();
    fs::write(&file, state.to_string()).unwrap();
    let mut bench = s.open();
    let job = bench.build_and_check_job(&job.id, &s.eval).unwrap();
    assert_eq!(job.state, JobState::Refused);

    // A program that is no longer the pack's own is not run.
    fs::remove_file(s.pack.join("old_tests")).unwrap();
    std::os::unix::fs::symlink("/usr/bin/true", s.pack.join("old_tests")).unwrap();
    let (reason, _) = refused(s.measure(&mut bench, &breaks));
    assert_eq!(reason, "lock_mismatch");
}

/// A series of `goal` under `lock`, that has no verdict yet, as the bench writes it.
fn open_series(bench: &mut BenchService, id: &str, goal: Option<&str>, lock: &str) {
    let (base, artifact) = (
        text(bench, "SELECT id FROM base"),
        "SELECT artifact FROM base",
    );
    let artifact = text(bench, artifact);
    let mut ev = json!({
        "id": id, "use": "candidate", "base": base, "base_artifact": artifact,
        "artifact": artifact, "evaluator_id": "eval-1", "protocol_version": 1, "judge_lock": lock,
    });
    if let Some(goal) = goal {
        ev["goal"] = json!(goal);
    }
    bench
        .ledger_mut()
        .append("series.opened", "bench", ev)
        .unwrap();
}

#[test]
fn a_new_version_closes_only_the_series_of_its_goal() {
    let s = Set::new();
    let mut bench = s.open();
    let gain = s.variant("gain-1.2");
    for goal in ["g1", "g2"] {
        record_charter(bench.ledger_mut(), goal, CHARTER, "owner").unwrap();
    }
    s.lock(&mut bench, "g1", "k1", 1, &Lock::default());
    bench.set_goal(Some("g1".to_string()));
    let req = s.request(&mut bench, &gain);
    let job = bench.submit_measure(req).unwrap();
    bench.build_and_check_job(&job.id, &s.eval).unwrap();
    // Two goals may have judges with one lock hash.
    let shared = lock_hash(&bench, "k1");
    open_series(&mut bench, "s90", Some("g2"), &shared);
    open_series(&mut bench, "s91", None, &shared);

    let lock2 = s.lock_object(&mut bench, "g1", "k2", 2, &Lock::default());
    let vault = AuditVault::new("k2", "seed", 20, 0.7);
    let done = lock_new_judge_version(
        bench.ledger_mut(),
        "k1",
        &lock2,
        &vault,
        false,
        &[],
        "owner",
    )
    .unwrap();
    assert_eq!(done.closed_open_series, [job.series.as_str(), "s91"]);
    assert_eq!(
        text(&bench, "SELECT state FROM judge WHERE id = 'k1'"),
        "superseded"
    );

    // The bench does not run the jobs of the closed series after it is opened again.
    drop(bench);
    let bench = s.open();
    let job = &bench.state().jobs[&job.id];
    assert_eq!(job.state, JobState::Void);
    assert_eq!(job.detail.as_deref(), Some("judge k1 was replaced by k2"));
    assert!(bench.next_ready_job(chrono::Utc::now()).is_none());
}

fn toy_pack_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packs/toy")
        .canonicalize()
        .unwrap()
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).unwrap();
        }
    }
}

fn commit(repo: &Path, message: &str) -> String {
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-q", "--allow-empty", "-m", message]);
    git(repo, &["rev-parse", "HEAD"])
}

fn git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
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
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[allow(dead_code)]
fn write_exe(path: &Path, text: &str) {
    fs::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}
