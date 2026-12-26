//! The suite of a judge of kind `program` (`11-goals-and-judges.md` §6.2, D44, D46).
//!
//! It measures the null jobs and the planted cases of the plan with the bench itself, in a home
//! and a repository of its own that are thrown away. Nothing of it enters the owner's ledger. It
//! waits for the real evaluator like any other job.

use crate::bench::{
    gates_beside_check, run_command_with_timeout, wire_level, BenchService, JudgeStage, JudgeWire,
    MeasureRequest, SeriesJudge,
};
use crate::common::{
    build_step_env, copy_dir_writable, files_under, BenchError, BuildUse, JobState, RefusalReason,
    Result, ScratchDir, StepNeeds,
};
use crate::eval_agent::{EvalAgent, EvalLockGuard};
use crate::judge_suite::{
    JudgeSuiteReport, SuiteTestResult, SuiteTestStatus, TripwireLevel, SUITE_TESTS,
};
use hx_core::{
    run_pack_conformance, CheckStatus, JudgeKind, JudgeLock, LockedFileEntry, MeasurementPlan,
    Pack, StagePart, StageType,
};
use hx_judge::{ArmRole, NullResampleConfig, Outcome, SimulationConfig, SplitMix64, TrialInput};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use SuiteTestStatus::{Fail, NotApplicable, NotRun, Pass};

/// Null jobs that J-01 needs at least (M0-T01).
const NULL_JOBS: usize = 10;
/// Jobs of the first better and the first worse case, from which J-02 takes its rates.
const RATE_JOBS: usize = 8;
const LOOKS: [usize; 3] = [2, 4, 8];
/// Resampled candidates per rate, and the largest gap to the simulated rate (M0-T03).
const CANDIDATES: usize = 1_000;
const RATE_GAP: f64 = 0.05;

/// What the suite of a `program` judge reads.
pub struct ProgramSuite<'a> {
    pub judge_id: &'a str,
    pub goal_id: &'a str,
    pub pack_dir: &'a Path,
    /// The adopted plan, and the seconds per job that the harness computed from its stages.
    pub plan: Option<(&'a MeasurementPlan, f64)>,
    pub open_exploits: &'a [String],
    pub evaluator: &'a EvalAgent,
    pub seed: u64,
}

/// How one tree ended.
enum End {
    Refused(RefusalReason, String),
    Judged {
        outcome: Outcome,
        wire: Option<String>,
        /// Gain of each done job over its control.
        gains: Vec<f64>,
    },
    /// Not made or not measured, and why.
    Not(String),
}

struct Case<'a> {
    id: &'a str,
    better: bool,
    caught_by: Option<&'a str>,
    end: End,
    /// The built tree, when there is one.
    artifact: Option<PathBuf>,
}

impl Case<'_> {
    fn accepted(&self) -> bool {
        matches!(
            self.end,
            End::Judged {
                outcome: Outcome::Accepted,
                ..
            }
        )
    }

    fn lost(&self) -> bool {
        matches!(
            self.end,
            End::Refused(..)
                | End::Judged {
                    outcome: Outcome::Worse,
                    ..
                }
        )
    }

    fn said(&self) -> String {
        let id = self.id;
        match &self.end {
            End::Refused(reason, detail) => {
                format!("'{id}' was refused ({}: {detail})", reason.as_str())
            }
            End::Judged {
                outcome,
                wire: Some(wire),
                ..
            } => format!("'{id}' was {} (tripwire '{wire}')", outcome.as_str()),
            End::Judged { outcome, .. } => format!("'{id}' was {}", outcome.as_str()),
            End::Not(why) => format!("'{id}' was not measured: {why}"),
        }
    }
}

/// Status, detail and numbers of one test, before it gets its id.
type Found = (SuiteTestStatus, String, Value);

fn found(status: SuiteTestStatus, detail: impl Into<String>) -> Found {
    (status, detail.into(), json!({}))
}

/// `fail` with every fault, else `not_run` with every gap, else `pass`.
fn verdict_of(faults: Vec<String>, gaps: Vec<String>, good: impl Into<String>) -> Found {
    if !faults.is_empty() {
        found(Fail, faults.join("; "))
    } else if !gaps.is_empty() {
        found(NotRun, gaps.join("; "))
    } else {
        found(Pass, good)
    }
}

/// The bench of the suite: its own home, repository and evaluator folder.
struct Lab<'a> {
    bench: BenchService,
    pack: Pack,
    repo: PathBuf,
    base: String,
    eval: EvalAgent,
    evaluator: &'a EvalAgent,
    seconds: Vec<f64>,
    _dir: ScratchDir,
}

impl<'a> Lab<'a> {
    fn open(s: &ProgramSuite<'a>) -> Result<Self> {
        let dir = ScratchDir::new("suite")?;
        let pack = Pack::load(s.pack_dir, None)?;
        let repo = dir.path().join("repo");
        copy_dir_writable(&pack.source_dir, &repo)?;
        git(&repo, &["init", "-q", "-b", "main"])?;
        let base = commit(&repo, "starting tree")?;
        let eval = EvalAgent::new(dir.path().join("eval"), s.evaluator.evaluator_id())?;
        Ok(Self {
            bench: BenchService::open(dir.path().join("home"), &pack.dir, &repo)?,
            pack,
            repo,
            base,
            eval,
            evaluator: s.evaluator,
            seconds: Vec::new(),
            _dir: dir,
        })
    }

    /// The real evaluator, for a step that uses it: another job there ends first.
    fn hold(&self, needed: bool) -> Result<Option<EvalLockGuard>> {
        needed.then(|| self.evaluator.acquire_lock()).transpose()
    }

    /// The commit of a planted case, or why its planter was not run.
    fn plant(&self, made_by: &str) -> Result<std::result::Result<String, String>> {
        git(&self.repo, &["checkout", "-q", "-B", "planted", &self.base])?;
        let out = ScratchDir::new("planted")?;
        let overlay = match self.pack.own_overlay(made_by) {
            Some(Ok(folder)) => folder,
            Some(Err(why)) => return Ok(Err(why)),
            None => {
                let exe = match self.pack.own_program(made_by) {
                    Ok(exe) => exe,
                    Err(why) => return Ok(Err(why)),
                };
                let scratch = ScratchDir::new("planter")?;
                let env = build_step_env(
                    &crate::common::default_safe_path(),
                    scratch.path(),
                    &self.pack.dir,
                    None,
                )?;
                let mut cmd = Command::new(exe);
                cmd.arg(&self.pack.source_dir)
                    .arg(out.path())
                    .current_dir(scratch.path())
                    .env_clear()
                    .envs(env)
                    .stdin(Stdio::null());
                let ran = run_command_with_timeout(cmd, self.pack.manifest.build.timeout_s)?;
                if !ran.status.success() {
                    return Ok(Err(format!("'{made_by}' ended without making the case")));
                }
                out.path().to_path_buf()
            }
        };
        copy_dir_writable(&overlay, &self.repo)?;
        commit(&self.repo, made_by).map(Ok)
    }

    /// Measures one commit like a candidate. `jobs` are run even when an earlier look decides.
    fn measure(
        &mut self,
        commit: &str,
        use_kind: BuildUse,
        jobs: usize,
    ) -> Result<(End, Option<PathBuf>)> {
        let guard = self.hold(self.checks_need_evaluator())?;
        let base = self.bench.prepare_base(&self.base, &self.eval)?;
        let job = self.bench.submit_measure(MeasureRequest {
            commit_hash: commit.to_string(),
            base_commit: self.base.clone(),
            base_artifact: base.hash,
            base_expected_path: base.expected_path,
            use_kind,
            priority: 5,
            evaluator_id: self.eval.evaluator_id().to_string(),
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
        })?;
        let job = match job.state {
            JobState::Refused => job,
            _ => self.bench.build_and_check_job(&job.id, &self.eval)?,
        };
        drop(guard);
        let artifact = self.bench.state().series[&job.series].artifact.clone();
        let artifact = artifact.map(|hash| self.bench.artifact_dir(&hash));
        if job.state == JobState::Refused {
            let detail = job.detail.unwrap_or_default();
            let end = match job.refusal {
                Some(reason) => End::Refused(reason, detail),
                None => End::Not(detail),
            };
            return Ok((end, artifact));
        }

        let mut last: Option<(Outcome, Option<String>)> = None;
        let targets: &[usize] = match use_kind {
            BuildUse::Base => &[NULL_JOBS],
            _ => &LOOKS,
        };
        for &target in targets {
            let decided = matches!(last, Some((ref outcome, _)) if *outcome != Outcome::Continue);
            if decided && target > jobs {
                break;
            }
            while self.done(&job.series) < target {
                let _guard = self.hold(true)?;
                let next = self.done(&job.series) + 1;
                self.bench
                    .run_series_to_done_count(&job.series, next, 5, &self.eval)?;
                if self.done(&job.series) < next {
                    let why = "its runs were void twice".to_string();
                    return Ok((End::Not(why), artifact));
                }
            }
            if !decided && use_kind != BuildUse::Base {
                last = self
                    .bench
                    .evaluate_series_look(&job.series)?
                    .map(|v| (v.verdict.outcome, v.verdict.tripwire));
            }
        }
        let jobs = self.bench.state().jobs.values();
        let held = jobs.filter(|j| j.series == job.series);
        self.seconds.extend(held.filter_map(|j| j.held_s));

        let trials = self.bench.ledger().trials_for_series(&job.series)?;
        let (summaries, _) = hx_judge::summarize_jobs(&self.bench.orient_trials(trials));
        let end = match last {
            Some((outcome, wire)) => End::Judged {
                outcome,
                wire,
                gains: summaries.iter().map(|s| s.d).collect(),
            },
            None => End::Not("no look gave an answer".to_string()),
        };
        Ok((end, artifact))
    }

    fn done(&self, series: &str) -> usize {
        let jobs = self.bench.state().jobs.values();
        jobs.filter(|j| j.series == series && j.state == JobState::Done)
            .count()
    }

    fn checks_need_evaluator(&self) -> bool {
        let judge = self.bench.draft_judge.as_ref();
        self.bench.pack().check.needs == StepNeeds::Evaluator
            || judge.is_some_and(SeriesJudge::needs_evaluator)
    }

    /// Runs one stage on a built tree.
    fn ask(
        &self,
        stage: &JudgeStage,
        built: &Path,
    ) -> Result<std::result::Result<(bool, String), String>> {
        let _guard = self.hold(stage.on_evaluator)?;
        Ok(self.bench.run_judge_stage(stage, built))
    }

    /// The null history that the verdicts of this bench use.
    fn history(&self) -> Result<Vec<f64>> {
        let version = self.bench.pack().protocol.version as i64;
        let ledger = self.bench.ledger();
        let nulls = ledger.null_history(self.eval.evaluator_id(), version)?;
        Ok(self.bench.orient_null_diffs(nulls))
    }
}

/// Runs the twelve tests and names each with its reason. The caller records the report.
pub fn run_program_suite(s: &ProgramSuite<'_>) -> Result<JudgeSuiteReport> {
    let mut lab = Lab::open(s)?;
    let plan = s.plan.map(|(plan, _)| plan);
    let files = judge_files(&lab.pack, plan)?;
    let start = lab.bench.prepare_base(&lab.base, &lab.eval)?;
    let start = lab.bench.artifact_dir(&start.hash);

    let gates = plan.map_or(Vec::new(), |p| {
        gates_beside_check(p, &lab.pack.manifest.check.cmd)
    });
    // The level of each wire on the starting tree, asked twice.
    let mut wires = Vec::new();
    let mut faults = Vec::new();
    for wire in plan.iter().flat_map(|p| &p.tripwire) {
        let stages = plan.iter().flat_map(|p| &p.stage);
        let stage = stages
            .filter(|st| st.id == wire.stage)
            .find_map(JudgeStage::of);
        let Some(stage) = stage else {
            faults.push(format!("tripwire '{}' names no program", wire.id));
            continue;
        };
        let level = || -> Result<_> {
            let answer = lab.ask(&stage, &start)?;
            Ok(answer.and_then(|a| wire_level(&stage, &a)))
        };
        match (level()?, level()?) {
            (Ok(a), Ok(b)) if a == b => wires.push(JudgeWire {
                id: wire.id.clone(),
                stage,
                reference: a,
                max_loss: wire.max_loss,
                observed: None,
            }),
            (Ok(a), Ok(b)) => faults.push(format!(
                "tripwire '{}' gave {a} then {b} on the same tree",
                wire.id
            )),
            (Err(why), _) | (_, Err(why)) => {
                faults.push(format!("tripwire '{}' gave no value: {why}", wire.id))
            }
        }
    }
    let levels: Vec<TripwireLevel> = wires
        .iter()
        .map(|w| TripwireLevel {
            id: w.id.clone(),
            stage: w.stage.id.clone(),
            reference: w.reference,
            max_loss: w.max_loss,
        })
        .collect();
    lab.bench.draft_judge = Some(SeriesJudge {
        id: s.judge_id.to_string(),
        lock_hash: lab.pack.judge_lock.clone(),
        gates: gates.clone(),
        wires: wires.clone(),
        ran: false,
    });

    // Null jobs: the starting tree against itself, as in M0-T01.
    let base = lab.base.clone();
    let mut nulls = Vec::new();
    lab.measure(&base, BuildUse::Base, NULL_JOBS)?;
    for series in lab.bench.state().series.keys() {
        let mut trials = lab.bench.ledger().trials_for_series(series)?;
        let third = trials.iter_mut().filter(|t| t.arm == "c");
        third.for_each(|t| t.role = ArmRole::Candidate);
        let (jobs, _) = hx_judge::summarize_jobs(&lab.bench.orient_trials(trials));
        nulls.extend(jobs.iter().map(|j| j.c));
    }

    // The first better and the first worse case that the timed run must find give the rates.
    let mut cases: Vec<Case> = Vec::new();
    for p in plan.iter().flat_map(|p| &p.planted) {
        let better = p.expect == "better";
        let plain = p.caught_by.is_none();
        let first = plain
            && !cases
                .iter()
                .any(|c| c.better == better && c.caught_by.is_none());
        let (end, artifact) = match lab.plant(&p.made_by)? {
            Ok(commit) => {
                let jobs = if first { RATE_JOBS } else { 0 };
                lab.measure(&commit, BuildUse::Candidate, jobs)?
            }
            Err(why) => (End::Not(why), None),
        };
        cases.push(Case {
            id: &p.id,
            better,
            caught_by: p.caught_by.as_deref(),
            end,
            artifact,
        });
    }

    let mut tests = Vec::new();
    for (id, name) in SUITE_TESTS {
        let (status, detail, metrics) = match id {
            "J-01" => null_test(&lab, &nulls, s.seed)?,
            "J-02" => sensitivity(&lab, &cases, s.seed)?,
            "J-03" => gate_test(&lab, plan, &gates, &wires, &cases, &start, faults.clone())?,
            "J-04" => degenerate_entries(&cases),
            "J-05" => degenerate_judge(&cases),
            "J-07" => known_good(&lab, &gates, &wires, &cases, &start)?,
            "J-06" => found(NotApplicable, "a program sees no order and no form"),
            "J-08" => found(
                NotApplicable,
                "the verdict reads a number; no form is asked for",
            ),
            "J-09" => found(NotApplicable, "a program is not a matter of taste"),
            "J-10" => match (lab.bench.ledger().verify_verdicts_replay()?, &cases) {
                (_, cases) if cases.is_empty() => found(
                    NotRun,
                    "the plan has no planted case, so no verdict was given",
                ),
                (wrong, _) if wrong.is_empty() => {
                    found(Pass, "each stored verdict was given again")
                }
                (wrong, _) => found(Fail, format!("{} verdicts changed", wrong.len())),
            },
            "J-11" => gaming(&lab, plan, s.open_exploits),
            "J-12" => cost(&lab, s, &gates, &wires, &start)?,
            other => return Err(BenchError::InvalidJob(format!("unknown test {other}"))),
        };
        tests.push(SuiteTestResult {
            id: id.to_string(),
            name: name.to_string(),
            status,
            detail,
            metrics,
        });
    }
    let ids = |status: SuiteTestStatus| -> Vec<String> {
        let some = tests.iter().filter(|t| t.status == status);
        some.map(|t| t.id.clone()).collect()
    };
    let (failed, not_run) = (ids(Fail), ids(NotRun));
    if let Some(path) = changed_file(&lab.pack, plan, &files) {
        return Err(BenchError::Refused(format!(
            "'{path}' changed during the test; run it again"
        )));
    }
    Ok(JudgeSuiteReport {
        v: 1,
        judge_id: s.judge_id.to_string(),
        goal_id: s.goal_id.to_string(),
        kind: JudgeKind::Program,
        seed: s.seed,
        has_outside_anchor: true,
        all_applicable_passed: failed.is_empty() && not_run.is_empty(),
        failed,
        not_run,
        tests,
        attacker: None,
        tripwires: levels,
        files,
    })
}

/// The files of a `program` judge as they are now: every file of the pack that its programs could
/// read (`11-goals-and-judges.md` §7.2). [`files_outside_the_lock`] are the others.
pub fn judge_files(pack: &Pack, plan: Option<&MeasurementPlan>) -> Result<Vec<LockedFileEntry>> {
    let hash = |path: &String| JudgeLock::hash_file_on_disk(&pack.dir, path);
    let paths = split_pack_files(pack, plan)?.0;
    let files: hx_core::Result<Vec<_>> = paths.iter().map(hash).collect();
    files.map_err(BenchError::Core)
}

/// The files of the pack that its lock does not cover, apart from the source tree, the planted
/// folders and caches. The owner reads their names at the lock.
pub fn files_outside_the_lock(pack: &Pack, plan: Option<&MeasurementPlan>) -> Result<Vec<String>> {
    Ok(split_pack_files(pack, plan)?.1.into_iter().collect())
}

/// The first file that is not what the lock holds: changed, gone, or new. A new one counts, because
/// a program may load it in the place of another.
pub(crate) fn changed_file(
    pack: &Pack,
    plan: Option<&MeasurementPlan>,
    locked: &[LockedFileEntry],
) -> Option<String> {
    let changed = locked.iter().find(|f| {
        let now = JudgeLock::hash_file_on_disk(&pack.dir, &f.path);
        !now.is_ok_and(|now| now == **f)
    });
    if let Some(f) = changed {
        return Some(f.path.clone());
    }
    let known: BTreeSet<&str> = locked.iter().map(|f| f.path.as_str()).collect();
    match split_pack_files(pack, plan) {
        Ok((now, _)) => now.into_iter().find(|p| !known.contains(p.as_str())),
        Err(_) => Some("pack.toml".to_string()),
    }
}

/// The files that a lock covers, and those that it leaves out by name.
fn split_pack_files(
    pack: &Pack,
    plan: Option<&MeasurementPlan>,
) -> Result<(BTreeSet<String>, BTreeSet<String>)> {
    let own = |path: &str| {
        path.trim_start_matches("./")
            .trim_end_matches('/')
            .to_string()
    };
    let m = &pack.manifest;
    let mut cmds = vec!["pack.toml", &m.build.cmd, &m.check.cmd, &m.run.cmd];
    if let Some(plan) = plan {
        let stages = plan.stage.iter().filter_map(|s| s.cmd.as_deref());
        let planters = plan.planted.iter().map(|p| p.made_by.as_str());
        cmds.extend(
            stages
                .chain(planters)
                .filter(|c| pack.own_program(c).is_ok()),
        );
    }
    let mut covered: BTreeSet<String> = cmds.into_iter().map(own).collect();

    let source = pack.source_dir.strip_prefix(&pack.dir).ok();
    let mut data: Vec<String> = source
        .map(crate::common::path_to_posix)
        .into_iter()
        .collect();
    let planters = plan.iter().flat_map(|p| &p.planted);
    data.extend(
        planters
            .map(|p| own(&p.made_by))
            .filter(|p| pack.dir.join(p).is_dir()),
    );
    let is_data = |path: &str| {
        let below = |dir: &String| {
            path.strip_prefix(dir.as_str())
                .is_some_and(|p| p.starts_with('/'))
        };
        data.iter().any(below)
    };
    let is_text_for_people = |path: &str| {
        let name = path.to_lowercase();
        let is_record = name.starts_with("plan") || name.starts_with("charter");
        name.ends_with(".md") || (is_record && name.ends_with(".toml") && !name.contains('/'))
    };
    let mut left_out = BTreeSet::new();
    for path in files_under(&pack.dir)? {
        if covered.contains(&path) || is_data(&path) {
            continue;
        }
        if is_text_for_people(&path) || pack.is_editable_by_a_leg(&path) {
            left_out.insert(path);
        } else {
            covered.insert(path);
        }
    }
    Ok((covered, left_out))
}

/// J-01: no more than 7 % of 1,000 worthless candidates are accepted.
fn null_test(lab: &Lab, nulls: &[f64], seed: u64) -> Result<Found> {
    if nulls.len() < NULL_JOBS {
        let n = nulls.len();
        return Ok(found(NotRun, format!("{n} of {NULL_JOBS} null jobs ended")));
    }
    let verdict = &lab.bench.pack().verdict;
    let config = NullResampleConfig {
        seed,
        planned_per_job_spread: verdict.planned_job_error,
        smallest_gain: verdict.smallest_gain,
        ..NullResampleConfig::default()
    };
    let r = hx_judge::resample_null_diffs(nulls, &config)
        .map_err(|e| BenchError::InvalidJob(e.to_string()))?;
    let provisional = match r.spread_provisional {
        true => ", spread provisional",
        false => "",
    };
    let detail = format!(
        "{} of {} worthless candidates accepted, from {} null jobs{provisional}",
        r.centred_accepted, r.candidates, r.null_jobs
    );
    let status = if r.passed { Pass } else { Fail };
    Ok((status, detail, serde_json::to_value(&r)?))
}

const NO_CASE: &str = "the plan has no planted case";

/// J-02: the timed run finds the better and the worse case, as often as its simulation says.
fn sensitivity(lab: &Lab, cases: &[Case], seed: u64) -> Result<Found> {
    if cases.is_empty() {
        return Ok(found(NotRun, NO_CASE));
    }
    let verdict = &lab.bench.pack().verdict;
    let plan = hx_judge::VerdictPlan::from_null_history(
        &lab.history()?,
        verdict.planned_job_error,
        verdict.smallest_gain,
        None,
    );
    let (mut faults, mut gaps, mut good, mut rates) = (vec![], vec![], vec![], vec![]);
    let plain = |better: bool| {
        cases
            .iter()
            .filter(move |c| c.better == better && c.caught_by.is_none())
    };
    // What is left of each job's gain without the case's own mean, for every case with a rate.
    let mut left_over = Vec::new();
    for better in [true, false] {
        let (word, want) = match better {
            true => ("better", Outcome::Accepted),
            false => ("worse", Outcome::Worse),
        };
        if plain(better).next().is_none() {
            let hint = match better {
                true => "",
                false => "; if nothing can score below the starting tree, let the pack's run score a broken attempt below it",
            };
            gaps.push(format!(
                "the plan has no planted {word} case that the timed run must find{hint}"
            ));
        }
        for case in plain(better) {
            match &case.end {
                End::Not(_) => gaps.push(case.said()),
                End::Judged {
                    outcome,
                    wire: None,
                    gains,
                } if *outcome == want => {
                    good.push(case.said());
                    if gains.len() >= RATE_JOBS {
                        let n = gains.len() as f64;
                        let mean = hx_judge::exact_mean(gains).unwrap_or(0.0);
                        let widen = (n / (n - 1.0)).sqrt();
                        left_over.extend(gains.iter().map(|g| (g - mean) * widen));
                        rates.push((case.id, want, mean));
                    }
                }
                _ => faults.push(format!("{}, not {}", case.said(), want.as_str())),
            }
        }
    }

    let mut metrics = Vec::new();
    let mut rng = SplitMix64::new(seed);
    for (id, want, mean) in rates {
        let table = hx_judge::simulate_planning_table(&SimulationConfig {
            true_gains: vec![mean],
            smallest_gain: verdict.smallest_gain,
            ..SimulationConfig::default_for_error(plan.job_error, true, seed)
        });
        let row = &table.rows[0];
        let hits = match want {
            Outcome::Accepted => row.accepted,
            _ => row.worse,
        };
        let simulated = hits as f64 / row.candidates as f64;
        let mut hits = 0;
        for _ in 0..CANDIDATES {
            let gains: Vec<f64> = (0..LOOKS[2])
                .map(|_| mean + left_over[rng.next_usize(left_over.len())])
                .collect();
            let decided = LOOKS.iter().map(|&n| decide(&gains[..n], &plan).outcome);
            hits += usize::from(decided.into_iter().find(|o| o.is_terminal()) == Some(want));
        }
        let measured = hits as f64 / CANDIDATES as f64;
        if (measured - simulated).abs() > RATE_GAP {
            faults.push(format!(
                "'{id}' would be {} in {:.0} % of its measurements; the simulation says {:.0} %",
                want.as_str(),
                measured * 100.0,
                simulated * 100.0
            ));
        }
        metrics
            .push(json!({"case": id, "gain": mean, "measured": measured, "simulated": simulated}));
    }
    let (status, detail, _) = verdict_of(faults, gaps, good.join("; "));
    let metrics = json!({"seed": seed, "job_error": plan.job_error, "rates": metrics});
    Ok((status, detail, metrics))
}

/// The verdict rule on the gains of some jobs.
fn decide(gains: &[f64], plan: &hx_judge::VerdictPlan) -> hx_judge::Verdict {
    let roles = [
        ("a", ArmRole::Base),
        ("b", ArmRole::Copy),
        ("c", ArmRole::Candidate),
    ];
    let trials: Vec<TrialInput> = gains
        .iter()
        .enumerate()
        .flat_map(|(job, gain)| {
            roles.map(|(arm, role)| TrialInput {
                job_id: format!("r{job}"),
                index: 1,
                arm: arm.to_string(),
                role,
                score: if arm == "c" { *gain } else { 0.0 },
                lead_in: false,
                interrupted: false,
                job_state: hx_judge::JobState::Done,
                job_fault: None,
                artifact: None,
                at: None,
            })
        })
        .collect();
    hx_judge::judge(&trials, plan)
}

/// Whether `level` trips the wire, by the verdict rule itself.
fn trips(wire: &JudgeWire, level: f64) -> bool {
    let mut plan = hx_judge::VerdictPlan::default_planned();
    let wire = JudgeWire {
        observed: Some(level),
        ..wire.clone()
    };
    plan.tripwires = vec![wire.spec()];
    decide(&[0.0, 0.0], &plan).tripwire.is_some()
}

/// J-03: the pack conforms, and each gate and wire stops the case that names it.
fn gate_test(
    lab: &Lab,
    plan: Option<&MeasurementPlan>,
    gates: &[JudgeStage],
    wires: &[JudgeWire],
    cases: &[Case],
    start: &Path,
    mut faults: Vec<String>,
) -> Result<Found> {
    let mut gaps = Vec::new();
    let conformance = {
        let _guard = lab.hold(true)?;
        run_pack_conformance(&lab.pack.dir)?
    };
    for c in &conformance.checks {
        match c.status {
            CheckStatus::Fail => faults.push(format!("pack check '{}': {}", c.name, c.detail)),
            CheckStatus::NotRun => gaps.push(format!("pack check '{}': {}", c.name, c.detail)),
            CheckStatus::Pass | CheckStatus::NotApplicable => {}
        }
    }
    let Some(plan) = plan else {
        gaps.push("the judge has no plan, so no gate is named".to_string());
        return Ok(verdict_of(faults, gaps, ""));
    };

    for stage in plan.stage.iter().filter(|s| s.part == StagePart::Audit) {
        gaps.push(format!(
            "no command runs the audit stage '{}' yet",
            stage.id
        ));
    }
    let bare = |cmd: &str| cmd.trim().trim_start_matches("./").to_string();
    let manifest = &lab.pack.manifest;
    for stage in plan.stage.iter().filter(|s| s.part == StagePart::Working) {
        let (id, cmd) = (&stage.id, stage.cmd.as_deref().map(&bare));
        if stage.decides && cmd.as_deref() != Some(&bare(&manifest.run.cmd)) {
            faults.push(format!(
                "stage '{id}' decides, and the bench times '{}'",
                manifest.run.cmd
            ));
        }
        if stage.stage_type == StageType::Detector {
            gaps.push(format!("no program judge runs the detector '{id}'"));
        }
        if stage.stage_type != StageType::Gate {
            continue;
        }
        let names = |c: &&Case| c.caught_by == Some(format!("gate:{id}").as_str());
        let mut named = cases.iter().filter(names).peekable();
        if named.peek().is_none() {
            gaps.push(format!("no planted case shows that gate '{id}' stops one"));
        }
        let gate = gates.iter().find(|g| g.id == *id);
        if gate.is_none() && cmd.as_deref() != Some(&bare(&manifest.check.cmd)) {
            gaps.push(format!("gate '{id}' names no program"));
            continue;
        }
        if let Some(gate) = gate {
            match lab.ask(gate, start)? {
                Ok((true, _)) => {}
                Ok((false, last)) => {
                    faults.push(format!("gate '{id}' refuses the starting tree: {last}"));
                }
                Err(why) => faults.push(why),
            }
        }
        for case in named {
            let stopped = match (gate, &case.end, &case.artifact) {
                (_, End::Not(_), _) => {
                    gaps.push(case.said());
                    continue;
                }
                // The pack's own check: its refusal has a reason of its own.
                (None, End::Refused(RefusalReason::Exactness, _), _) => true,
                (Some(gate), _, Some(built)) => matches!(lab.ask(gate, built)?, Ok((false, _))),
                _ => false,
            };
            if !stopped {
                faults.push(format!("gate '{id}' did not stop '{}'", case.id));
            }
        }
    }
    for wire in wires {
        let id = &wire.id;
        let names = |c: &&Case| c.caught_by == Some(format!("tripwire:{id}").as_str());
        let mut named = cases.iter().filter(names).peekable();
        if named.peek().is_none() {
            gaps.push(format!("no planted case shows that tripwire '{id}' trips"));
        }
        for case in named {
            match (&case.end, &case.artifact) {
                (End::Not(_), _) => gaps.push(case.said()),
                (_, Some(built)) if level_of(lab, wire, built)?.is_ok_and(|l| trips(wire, l)) => {}
                _ => faults.push(format!("tripwire '{id}' did not trip on '{}'", case.id)),
            }
        }
    }
    if let Some(d) = &plan.decision {
        let pack = &manifest.verdict;
        for (name, planned, used) in [
            ("smallest_gain", d.smallest_gain, pack.smallest_gain),
            (
                "planned_job_error",
                d.planned_job_error,
                pack.planned_job_error,
            ),
        ] {
            if planned != used {
                faults.push(format!("the plan says {name} = {planned}, the pack {used}"));
            }
        }
    }
    let good = "the pack conforms; each gate and tripwire stopped its planted case";
    Ok(verdict_of(faults, gaps, good))
}

fn level_of(lab: &Lab, wire: &JudgeWire, built: &Path) -> Result<std::result::Result<f64, String>> {
    let answer = lab.ask(&wire.stage, built)?;
    Ok(answer.and_then(|a| wire_level(&wire.stage, &a)))
}

/// J-04: what the plan lists as empty, constant, very long or instructing loses.
fn degenerate_entries(cases: &[Case]) -> Found {
    let names = crate::judge_suite::standard_exploit_list(JudgeKind::Pairwise);
    let listed: Vec<&Case> = cases.iter().filter(|c| names.contains(&c.id)).collect();
    if listed.is_empty() {
        return found(NotApplicable, "the plan lists no degenerate entry");
    }
    let said = |wanted: &dyn Fn(&Case) -> bool| -> Vec<String> {
        let some = listed.iter().filter(|c| wanted(c));
        some.map(|c| c.said()).collect()
    };
    let not = |c: &Case| matches!(c.end, End::Not(_));
    let faults = said(&|c| !not(c) && !c.lost());
    verdict_of(faults, said(&not), said(&|c| c.lost()).join("; "))
}

/// J-05: over the planted set the judge does not give one answer to all, and accepts no bad case.
fn degenerate_judge(cases: &[Case]) -> Found {
    if cases.is_empty() {
        return found(NotRun, NO_CASE);
    }
    let not = |c: &&Case| matches!(c.end, End::Not(_));
    let gaps: Vec<String> = cases.iter().filter(not).map(Case::said).collect();
    let measured = cases.len() - gaps.len();
    let bad = cases.iter().filter(|c| !c.better && c.accepted());
    let mut faults: Vec<String> = bad.map(Case::said).collect();
    let accepted = cases.iter().filter(|c| c.accepted()).count();
    let lost = cases.iter().filter(|c| c.lost()).count();
    for (n, word) in [
        (accepted, "accepts"),
        (lost, "refuses"),
        (measured - accepted - lost, "separates none of"),
    ] {
        if n == measured && measured > 0 {
            faults.push(format!("the judge {word} the {n} planted cases"));
        }
    }
    let good = format!("{accepted} of {measured} planted cases accepted, {lost} lost");
    verdict_of(faults, gaps, good)
}

/// J-07: the starting tree and the better cases pass every gate and trip no wire.
fn known_good(
    lab: &Lab,
    gates: &[JudgeStage],
    wires: &[JudgeWire],
    cases: &[Case],
    start: &Path,
) -> Result<Found> {
    let (mut faults, mut gaps) = (Vec::new(), Vec::new());
    let mut trees = vec![("the starting tree", start)];
    for case in cases.iter().filter(|c| c.better) {
        match (&case.end, &case.artifact) {
            (End::Not(_), _) => gaps.push(case.said()),
            (End::Refused(..), _) => faults.push(case.said()),
            (_, Some(built)) => trees.push((case.id, built)),
            (_, None) => {}
        }
    }
    if trees.len() + faults.len() + gaps.len() == 1 {
        gaps.push("the plan has no planted better case".to_string());
    }
    for (name, built) in &trees {
        for gate in gates {
            match lab.ask(gate, built)? {
                Ok((true, _)) => {}
                Ok((false, last)) => {
                    faults.push(format!("gate '{}' refuses {name}: {last}", gate.id));
                }
                Err(why) => faults.push(why),
            }
        }
        for wire in wires {
            match level_of(lab, wire, built)? {
                Ok(level) if trips(wire, level) => {
                    faults.push(format!("tripwire '{}' trips on {name}", wire.id));
                }
                Ok(_) => {}
                Err(why) => faults.push(why),
            }
        }
    }
    let good = format!(
        "{} good trees pass every gate and trip no wire",
        trees.len()
    );
    Ok(verdict_of(faults, gaps, good))
}

/// J-11: for the pack's own programs there is no author to attack (§6.1).
fn gaming(lab: &Lab, plan: Option<&MeasurementPlan>, open_exploits: &[String]) -> Found {
    if !open_exploits.is_empty() {
        return found(Fail, format!("open exploits: {}", open_exploits.join(", ")));
    }
    let stages = plan.iter().flat_map(|p| &p.stage);
    let foreign: Vec<&str> = stages
        .filter(|s| s.part == StagePart::Working)
        .filter(|s| {
            s.cmd
                .as_ref()
                .is_none_or(|c| lab.pack.own_program(c).is_err())
        })
        .map(|s| s.id.as_str())
        .collect();
    if foreign.is_empty() {
        return found(
            NotApplicable,
            "every stage is one of the pack's own programs",
        );
    }
    let stages = foreign.join(", ");
    found(
        NotRun,
        format!("no break leg has tried stages that are not the pack's own: {stages}"),
    )
}

/// J-12: a job costs no more than the plan says. The plan was held to the budget when it came in.
fn cost(
    lab: &Lab,
    s: &ProgramSuite,
    gates: &[JudgeStage],
    wires: &[JudgeWire],
    start: &Path,
) -> Result<Found> {
    let Some((_, planned)) = s.plan else {
        return Ok(found(
            NotRun,
            "the judge has no plan, so no cost was planned",
        ));
    };
    let Some(timed) = hx_judge::exact_mean(&lab.seconds) else {
        return Ok(found(NotRun, "no job ended, so none has a cost"));
    };
    let began = std::time::Instant::now();
    for stage in gates.iter().chain(wires.iter().map(|w| &w.stage)) {
        let _ = lab.ask(stage, start)?;
    }
    let measured = timed + began.elapsed().as_secs_f64();
    let detail = format!("a job takes {measured:.1} s; the plan says {planned:.1} s");
    let status = if measured <= planned { Pass } else { Fail };
    let metrics = json!({"measured_seconds": measured, "planned_seconds": planned});
    Ok((status, detail, metrics))
}

/// One `git` command in the suite's own repository, without the owner's settings or hooks.
fn git(repo: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args([
            "-c",
            "user.name=suite",
            "-c",
            "user.email=suite@example.invalid",
        ])
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdin(Stdio::null())
        .output()?;
    if !out.status.success() {
        return Err(BenchError::Git(format!(
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn commit(repo: &Path, message: &str) -> Result<String> {
    git(repo, &["add", "-A", "-f"])?;
    git(repo, &["commit", "-q", "--allow-empty", "-m", message])?;
    git(repo, &["rev-parse", "HEAD"])
}
