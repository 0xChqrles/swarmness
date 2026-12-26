//! A question belongs to a goal, whoever files it (`11-goals-and-judges.md` §3): the scheduler, the
//! stacks, the watcher, a new fact, the owner. And a stack holds the pieces of one goal.

use chrono::Utc;
use hx_adapters::types::{Clearance, ProviderKind};
use hx_bench::bench::BenchService;
use hx_bench::common::BenchError;
use hx_bench::eval_agent::EvalAgent;
use hx_bench::filedrop::{
    DefaultFileDropHooks, FileDropM5Policy, FileDropProcessor, FileDropRequest, LegFileDropContext,
};
use hx_bench::scheduler::{
    ConflictingPiecePair, ProviderSlot, SchedulePassInput, SchedulePassOutput, Scheduler,
    SchedulerConfig,
};
use hx_bench::stacks::{
    NewPublicBaseSpec, PieceEntry, PieceState, RegisterPieceRequest, StackManager,
};
use hx_bench::supervisor::{apply_owner_command, OwnerCommand};
use hx_bench::watcher::file_lift_question_if_admitted;
use hx_bench::worker_zone::{create_leg_clone, seed_bare_repo_from_tree, WorkerZoneLayout};
use hx_core::{
    check_and_file_reopens, close_charter, record_charter, CharterState, Ledger, PrivacyClass,
};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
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

fn add(ledger: &mut Ledger, kind: &str, by: &str, data: Value) {
    ledger.append(kind, by, data).unwrap();
}

/// A ledger with the open goals g1 and g2, and one question of each: q1 and q2.
fn two_goals(home: &Path) -> Ledger {
    let mut ledger = Ledger::open(home).unwrap();
    for (goal, q) in [("g1", "q1"), ("g2", "q2")] {
        record_charter(&mut ledger, goal, CHARTER, "owner").unwrap();
        ask(&mut ledger, q, Some(goal), &[]);
    }
    ledger
}

fn ask(ledger: &mut Ledger, id: &str, goal: Option<&str>, sources: &[&str]) {
    let data = json!({
        "id": id, "kind": "build", "statement": format!("work {id}"), "class": "private",
        "origin": "owner", "card_allowance": 3, "state": "open", "sources": sources,
        "pool": format!("pool-{id}"), "goal": goal,
    });
    add(ledger, "question.created", "owner", data);
}

/// A leg that worked on `question`.
fn leg(ledger: &mut Ledger, id: &str, question: &str) {
    let data = json!({
        "id": id, "question": question, "provider": "claude", "family": "claude",
        "model": "m", "tool_version": "1", "session": "s", "clone": "c", "brief": "",
    });
    add(ledger, "leg.started", "supervisor", data);
}

fn base(ledger: &mut Ledger) {
    let art = hx_core::sha256_hex(b"base");
    let built = json!({
        "hash": art, "commit": "c0", "use": "base", "toolchain": "toy", "flags": "release",
    });
    add(ledger, "artifact.built", "bench", built);
    let base = json!({
        "id": "b1", "commit": "c0", "artifact": art, "origin": "public", "lineage": "main",
        "class": "open",
    });
    add(ledger, "base.changed", "bench", base);
}

fn closure(ledger: &mut Ledger, id: &str, leg: &str, form: &str) {
    let data = json!({
        "id": id, "kind": "closure", "statement": "it does not help", "origin": "derived",
        "evidence": ["v1"], "class": "private", "scope": "on this base", "base": "b1", "form": form,
        "reason": "c9", "depends_on": [], "leg": leg,
    });
    add(ledger, "claim.added", "runner", data);
}

fn fact(ledger: &mut Ledger, id: &str, evidence: &str) {
    let data = json!({
        "id": id, "kind": "fact", "statement": "it is otherwise", "origin": "derived",
        "evidence": [evidence], "class": "private",
    });
    add(ledger, "claim.added", "runner", data);
}

fn goal_of(ledger: &Ledger, question: &str) -> Option<String> {
    ledger
        .connection()
        .query_row("SELECT goal FROM question WHERE id = ?1", [question], |r| {
            r.get(0)
        })
        .unwrap()
}

fn is_of(ledger: &Ledger, question: &str, goal: &str) {
    assert_eq!(
        goal_of(ledger, question).as_deref(),
        Some(goal),
        "{question}"
    );
}

fn pass(ledger: &mut Ledger, pairs: Vec<ConflictingPiecePair>) -> SchedulePassOutput {
    pass_with(ledger, pairs, false)
}

fn pass_with(
    ledger: &mut Ledger,
    pairs: Vec<ConflictingPiecePair>,
    require_charter: bool,
) -> SchedulePassOutput {
    let input = SchedulePassInput {
        providers: vec![ProviderSlot {
            provider: ProviderKind::Claude,
            family: "claude".to_string(),
            clearance: Clearance::Private,
            active_sessions: 0,
            session_limit: 4,
            available: true,
            quota_on_pace: true,
        }],
        fleet_size: 1,
        free_slots: 1,
        active_card_lanes: 0,
        d17_lane_occupied: false,
        conflicting_piece_pairs: pairs,
    };
    let config = SchedulerConfig {
        require_charter,
        ..SchedulerConfig::default()
    };
    Scheduler::new(config)
        .schedule_pass(ledger, &input)
        .unwrap()
}

#[test]
fn a_reopened_closure_keeps_the_goal_of_its_question() {
    let tmp = TempDir::new().unwrap();
    let mut ledger = two_goals(tmp.path());
    leg(&mut ledger, "l1", "q2");
    base(&mut ledger);
    let said = json!({
        "id": "c9", "kind": "fact", "statement": "it was tried", "origin": "owner",
        "evidence": [], "class": "private",
    });
    add(&mut ledger, "claim.added", "owner", said);
    closure(&mut ledger, "c1", "l1", "first form");
    fact(&mut ledger, "c2", "c1");
    let filed = check_and_file_reopens(&mut ledger, "c2").unwrap();
    assert_eq!(filed.len(), 1);
    is_of(&ledger, &filed[0], "g2");

    // The scheduler finds a fact that nobody looked at.
    closure(&mut ledger, "c3", "l1", "second form");
    fact(&mut ledger, "c4", "c3");
    let filed = pass(&mut ledger, vec![]).reopen_questions_filed;
    assert_eq!(filed.len(), 1);
    is_of(&ledger, &filed[0], "g2");

    // The owner reopens one by hand.
    closure(&mut ledger, "c5", "l1", "third form");
    let command = OwnerCommand::Reopen {
        target_id: "c5".to_string(),
        reason: "look again".to_string(),
    };
    let said = apply_owner_command(tmp.path(), &mut ledger, "r1", &command, Utc::now()).unwrap();
    assert!(said.ok, "{}", said.message);
    let filed = said.data.unwrap()["question"].as_str().unwrap().to_string();
    is_of(&ledger, &filed, "g2");
}

#[test]
fn a_pair_is_combined_inside_one_goal() {
    let tmp = TempDir::new().unwrap();
    let mut ledger = two_goals(tmp.path());
    ask(&mut ledger, "q3", Some("g1"), &[]);
    for (piece, q) in [("p1", "q1"), ("p2", "q2"), ("p3", "q3")] {
        let data = json!({
            "id": piece, "state": "provisional", "question": q, "patch": "x", "switch": piece,
        });
        add(&mut ledger, "piece.changed", "bench", data);
    }
    for (l, q) in [("l1", "q1"), ("l2", "q2"), ("l3", "q3")] {
        leg(&mut ledger, l, q);
        let data = json!({
            "id": format!("c{}", &l[1..]), "kind": "card", "statement": "do this",
            "origin": "derived", "evidence": ["v1"], "class": "private", "leg": l,
            "pool": "shared", "mechanism": "m", "count_behind": "3 of 4",
            "cheapest_test": "one run", "first_step": "s", "patch": "x",
        });
        add(&mut ledger, "claim.added", "runner", data);
    }
    let pair = |a: &str, b: &str| ConflictingPiecePair {
        piece_a: a.to_string(),
        piece_b: b.to_string(),
        family_a: None,
        family_b: None,
        class: PrivacyClass::Private,
        sealed_to: None,
    };
    let filed = pass(&mut ledger, vec![pair("p1", "p2"), pair("p1", "p3")]).combine_questions_filed;
    let sources: Vec<String> = filed
        .iter()
        .map(|q| {
            is_of(&ledger, q, "g1");
            ledger
                .connection()
                .query_row("SELECT sources FROM question WHERE id = ?1", [q], |r| {
                    r.get(0)
                })
                .unwrap()
        })
        .collect();
    assert_eq!(sources, [r#"["p1","p3"]"#, r#"["c1","c3"]"#]);
}

#[test]
fn a_check_of_a_shared_fact_belongs_to_the_question_that_waits() {
    let tmp = TempDir::new().unwrap();
    let mut ledger = two_goals(tmp.path());
    fact(&mut ledger, "c1", "t1");
    for q in ["q3", "q4", "q5"] {
        ask(&mut ledger, q, Some("g1"), &["c1"]);
        let data = json!({"id": q, "state": "active"});
        add(&mut ledger, "question.changed", "runner", data);
    }
    for q in ["q1", "q2"] {
        let data = json!({"id": q, "state": "closed", "answer": "decisive"});
        add(&mut ledger, "question.changed", "runner", data);
    }
    let data = json!({
        "id": "c2", "kind": "price", "statement": "worth it", "origin": "measured",
        "evidence": ["c1"], "class": "private", "scope": "here", "removed": "pool-q6",
        "value": 2.5, "se": 0.2, "jobs": 2, "pool": "pool-q6",
    });
    add(&mut ledger, "claim.added", "bench", data);
    let data = json!({
        "id": "q6", "kind": "build", "statement": "work q6", "class": "private", "origin": "owner",
        "card_allowance": 3, "state": "open", "sources": ["c1"], "price": "c2", "goal": "g2",
    });
    add(&mut ledger, "question.created", "owner", data);
    let filed = pass(&mut ledger, vec![]).d19_probes_filed;
    assert_eq!(filed.len(), 1);
    is_of(&ledger, &filed[0], "g2");
}

#[test]
fn a_question_without_a_parent_takes_the_only_open_goal() {
    let tmp = TempDir::new().unwrap();
    let mut ledger = Ledger::open(tmp.path()).unwrap();
    record_charter(&mut ledger, "g1", CHARTER, "owner").unwrap();
    let filed = pass(&mut ledger, vec![]).account_questions_filed;
    assert_eq!(filed.len(), 1);
    is_of(&ledger, &filed[0], "g1");
    let lift = file_lift_question_if_admitted(&mut ledger, "u1", "o1", "abc", None)
        .unwrap()
        .unwrap();
    is_of(&ledger, &lift, "g1");

    // With two open goals nothing says which one: no guess.
    record_charter(&mut ledger, "g2", CHARTER, "owner").unwrap();
    let lift = file_lift_question_if_admitted(&mut ledger, "u2", "o2", "def", None)
        .unwrap()
        .unwrap();
    assert_eq!(goal_of(&ledger, &lift), None);
}

fn activate(ledger: &mut Ledger, goal: &str) {
    let state = json!({"id": goal, "state": "active"});
    add(ledger, "charter.changed", "owner", state);
    let judge = json!({
        "id": format!("k-{goal}"), "goal": goal, "version": 1, "kind": "program",
        "state": "locked", "lock_hash": hx_core::sha256_hex(goal.as_bytes()),
    });
    add(ledger, "judge.changed", "owner", judge);
}

fn chosen(out: &SchedulePassOutput) -> Vec<&str> {
    out.assignments
        .iter()
        .map(|a| a.question_id.as_str())
        .collect()
}

#[test]
fn a_refused_question_takes_no_slot_and_is_no_barrier() {
    let tmp = TempDir::new().unwrap();
    let mut ledger = two_goals(tmp.path());
    activate(&mut ledger, "g1");
    base(&mut ledger);
    // Of g2, a draft: what comes before every other work, and what makes it wait.
    let account = json!({
        "id": "q3", "kind": "account", "statement": "the new base", "class": "private",
        "origin": "scheduler", "card_allowance": 3, "state": "open", "sources": [],
        "pool": "base_account:b1", "goal": "g2",
    });
    add(&mut ledger, "question.created", "runner", account);
    let lift = json!({
        "id": "q4", "kind": "lift", "statement": "port it", "class": "open",
        "origin": "watcher", "card_allowance": 3, "state": "open", "sources": [], "goal": "g2",
    });
    add(&mut ledger, "question.created", "watcher", lift);
    let pin = json!({"id": "q2", "pinned": true});
    add(&mut ledger, "question.changed", "owner", pin);

    assert_eq!(chosen(&pass(&mut ledger, vec![])), ["q2"]);
    let out = pass_with(&mut ledger, vec![], true);
    assert_eq!(chosen(&out), ["q1"]);
    assert!(out.account_questions_filed.is_empty());

    // Nothing that can start: no question is filed that could not start either.
    let done = json!({"id": "q1", "state": "closed", "reason": "owner"});
    add(&mut ledger, "question.changed", "owner", done);
    let out = pass_with(&mut ledger, vec![], true);
    assert!(chosen(&out).is_empty() && out.account_questions_filed.is_empty());
}

#[test]
fn the_check_of_a_fact_for_a_closed_goal_holds_up_no_other() {
    let tmp = TempDir::new().unwrap();
    let mut ledger = two_goals(tmp.path());
    activate(&mut ledger, "g1");
    fact(&mut ledger, "c1", "t1");
    for q in ["q3", "q4", "q5"] {
        ask(&mut ledger, q, Some("g2"), &["c1"]);
    }
    let probe = json!({
        "id": "q6", "kind": "account", "statement": "check c1", "class": "private",
        "origin": "scheduler", "card_allowance": 3, "state": "open", "sources": ["c1"],
        "pool": "probe:c1", "goal": "g2",
    });
    add(&mut ledger, "question.created", "runner", probe);
    let state = CharterState::Stopped;
    close_charter(&mut ledger, "g2", state, None, None, "owner").unwrap();
    let done = json!({"id": "q1", "state": "closed", "reason": "owner"});
    add(&mut ledger, "question.changed", "owner", done);
    ask(&mut ledger, "q7", Some("g1"), &["c1"]);
    let pin = json!({"id": "q7", "pinned": true});
    add(&mut ledger, "question.changed", "owner", pin);

    let filed = pass_with(&mut ledger, vec![], true).d19_probes_filed;
    assert_eq!(filed.len(), 1);
    assert_ne!(filed[0], "q6");
    is_of(&ledger, &filed[0], "g1");
}

#[test]
fn an_honest_blocked_exit_does_not_count_as_a_try() {
    let tmp = TempDir::new().unwrap();
    let mut ledger = Ledger::open(tmp.path()).unwrap();
    for (question, issue) in [("q1", None), ("q2", Some("c1"))] {
        ask(&mut ledger, question, None, &[]);
        let pin = json!({"id": question, "pinned": true});
        add(&mut ledger, "question.changed", "owner", pin);
        for n in 1..=4 {
            let id = format!("l-{question}-{n}");
            leg(&mut ledger, &id, question);
            let result = json!({"answer": "blocked", "issue": issue}).to_string();
            let result = ledger.store_blob(result.as_bytes()).unwrap();
            let end = json!({"id": id, "state": "closed", "end_class": "OK", "result": result});
            add(&mut ledger, "leg.ended", "runner", end);
        }
    }
    let issue = json!({
        "id": "c1", "kind": "issue", "statement": "it counts the wrong thing",
        "origin": "derived", "evidence": ["j1"], "class": "private", "judge": "k1",
        "stage": "run", "direction": "over",
    });
    add(&mut ledger, "claim.added", "runner", issue);
    let first = pass(&mut ledger, vec![]);
    assert_eq!(first.d16_blocked_questions, ["q1"]);
    let second = pass(&mut ledger, vec![]);
    assert!(second.d16_blocked_questions.is_empty());
    assert_eq!(chosen(&second), ["q2"]);
}

// ---------------------------------------------------------------------------
// Stacks
// ---------------------------------------------------------------------------

struct Shop {
    _tmp: TempDir,
    repo: PathBuf,
    bench: BenchService,
    eval: EvalAgent,
    base: String,
    base_id: String,
    base_artifact: String,
}

fn git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["-c", "user.name=test", "-c", "user.email=test@invalid"])
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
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

fn toy_toml(base: &str, more: &str) -> String {
    format!(
        "base = {base}\nrun_sd = 0.02\narm_sd = 0.005\nlineage = \"main\"\nwrong_all = false\n{more}"
    )
}

impl Shop {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        let pack = tmp.path().join("pack");
        let toy = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/toy");
        copy_dir(&toy, &pack);
        fs::create_dir_all(repo.join("solver")).unwrap();
        fs::write(repo.join("solver/toy.toml"), toy_toml("100.0", "")).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "base"]);
        let base = git(&repo, &["rev-parse", "HEAD"]);
        let eval = EvalAgent::new(tmp.path().join("eval"), "eval-1").unwrap();
        let mut bench = BenchService::open(tmp.path().join("home"), &pack, &repo).unwrap();
        let base_artifact = bench.prepare_base(&base, &eval).unwrap().hash;
        let base_id = bench.state().base_ids[&base].clone();
        Self {
            _tmp: tmp,
            repo,
            bench,
            eval,
            base,
            base_id,
            base_artifact,
        }
    }

    fn commit(&self, content: &str) -> String {
        git(&self.repo, &["checkout", "-q", "--detach", &self.base]);
        fs::write(self.repo.join("solver/toy.toml"), content).unwrap();
        git(&self.repo, &["commit", "-q", "-am", "change"]);
        git(&self.repo, &["rev-parse", "HEAD"])
    }

    /// A kept piece of `question`: it changes the line `run_sd`.
    fn piece(&mut self, switch: &str, question: &str) -> PieceEntry {
        let changed = toy_toml("100.0", "").replace("run_sd = 0.02", "run_sd = 0.03");
        let commit = self.commit(&changed);
        let diff = git(&self.repo, &["diff", &self.base, &commit]);
        let request = RegisterPieceRequest {
            switch: switch.to_string(),
            patch_bytes: format!("{diff}\n").into_bytes(),
            state: PieceState::Provisional,
            question: Some(question.to_string()),
            value: Some(1.0),
            se: Some(0.1),
            base: Some(self.base_id.clone()),
            verdict: None,
            class: "private".to_string(),
            sealed_to: None,
            source_commit: Some(commit),
            source_artifact: None,
        };
        StackManager::new(&self.repo)
            .register_piece(&mut self.bench, request)
            .unwrap()
    }

    fn goals(&mut self) {
        for (goal, q) in [("g1", "q1"), ("g2", "q2")] {
            record_charter(self.bench.ledger_mut(), goal, CHARTER, "owner").unwrap();
            ask(self.bench.ledger_mut(), q, Some(goal), &[]);
        }
    }

    fn count(&self) -> usize {
        self.bench.ledger().all_events().unwrap().len()
    }
}

fn refused(result: Result<impl std::fmt::Debug, BenchError>) {
    match result {
        Err(BenchError::Refused(why)) => {
            assert!(why.contains("different goals (g1, g2)"), "{why}");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_stack_holds_the_pieces_of_one_goal() {
    let mut shop = Shop::new();
    shop.goals();
    let pieces = [shop.piece("a", "q1"), shop.piece("b", "q2")];
    let next = shop.commit(&toy_toml("101.0", ""));
    shop.bench.set_goal(Some("g9".to_string()));
    let before = shop.count();
    let mgr = StackManager::new(&shop.repo);
    refused(mgr.confirm_stack(
        &mut shop.bench,
        &shop.eval,
        &shop.base_id,
        &shop.base,
        &shop.base_artifact,
        "main",
        "eval-1",
        &pieces,
    ));
    // Refused before the new base is recorded, not half way.
    let spec = NewPublicBaseSpec {
        public_commit: next,
        lineage: "main".to_string(),
        evaluator_id: "eval-1".to_string(),
        calibration_panel: vec![],
        s_official: 0.5,
    };
    refused(mgr.absorb_base_change(&mut shop.bench, &shop.eval, spec));
    assert_eq!(shop.count(), before);
    assert_eq!(shop.bench.goal(), Some("g9"));
}

#[test]
fn a_new_base_files_its_questions_for_the_goal_of_the_pieces() {
    let mut shop = Shop::new();
    shop.goals();
    shop.piece("a", "q2");
    // The new base changed the same line: the piece cannot be carried over.
    let next = shop.commit(&toy_toml("100.0", "").replace("run_sd = 0.02", "run_sd = 0.04"));
    let spec = NewPublicBaseSpec {
        public_commit: next,
        lineage: "main".to_string(),
        evaluator_id: "eval-1".to_string(),
        calibration_panel: vec![],
        s_official: 0.5,
    };
    let mgr = StackManager::new(&shop.repo);
    let report = mgr
        .absorb_base_change(&mut shop.bench, &shop.eval, spec)
        .unwrap();
    let ledger = shop.bench.ledger();
    let port = report.ported_pieces[0].build_question_id.as_ref().unwrap();
    is_of(ledger, port, "g2");
    is_of(ledger, &report.account_question_id, "g2");
    assert_eq!(shop.bench.goal(), None);
}

// ---------------------------------------------------------------------------
// The file drop
// ---------------------------------------------------------------------------

/// A leg on `question` that asks for one more measure at every call.
struct Asker {
    _tmp: TempDir,
    ctx: LegFileDropContext,
    source: PathBuf,
    asked: usize,
}

impl Asker {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let source = tmp.path().join("source.git");
        let tree = tmp.path().join("tree");
        fs::create_dir_all(&tree).unwrap();
        fs::write(tree.join("a.txt"), "a\n").unwrap();
        let base = seed_bare_repo_from_tree(&source, &tree, "base").unwrap();
        let layout = WorkerZoneLayout::new(tmp.path().join("work"), &source);
        let clone = create_leg_clone(&layout, "l1", &base, None, None).unwrap();
        let ctx = LegFileDropContext {
            leg_id: "l1".to_string(),
            question_id: String::new(),
            question_class: "private".to_string(),
            sealed_to: None,
            leg_family: "claude".to_string(),
            vendor_clearance: "private".to_string(),
            base_id: "b1".to_string(),
            base_commit: base,
            card_allowance: 9,
            clone_dir: clone.clone_dir,
            question_closed: false,
            stale_price: false,
        };
        Self {
            _tmp: tmp,
            ctx,
            source,
            asked: 0,
        }
    }

    /// `queued`, or the reason and the detail of the refusal.
    fn measure(
        &mut self,
        ledger: &mut Ledger,
        question: &str,
        policy: Option<FileDropM5Policy>,
    ) -> String {
        self.asked += 1;
        self.ctx.question_id = question.to_string();
        self.ctx.leg_id = format!("l{}", self.asked);
        let id = format!("m{:03}", self.asked);
        let mut req = FileDropRequest::new(&id, "measure", question);
        req.kind = Some("candidate".to_string());
        fs::write(
            self.ctx.clone_dir.join("outbox").join(format!("{id}.json")),
            serde_json::to_vec(&req).unwrap(),
        )
        .unwrap();
        let mut drop = FileDropProcessor::new(DefaultFileDropHooks::new());
        if let Some(policy) = policy {
            drop = drop.with_m5_policy(policy);
        }
        let done = drop
            .process_outbox(&self.ctx, &self.source, &["**".to_string()], &[], ledger)
            .unwrap();
        let answer = &done[0].answer;
        match &answer.reason {
            None => answer.status.clone(),
            Some(reason) => format!("{reason}: {}", answer.detail.as_deref().unwrap_or("")),
        }
    }
}

#[test]
fn a_leg_measures_only_for_a_goal_with_a_locked_judge() {
    let home = TempDir::new().unwrap();
    let mut asker = Asker::new();
    let mut ledger = Ledger::open(home.path()).unwrap();
    ask(&mut ledger, "q1", None, &[]);
    // Before goals existed: as it was.
    assert_eq!(asker.measure(&mut ledger, "q1", None), "queued");

    for goal in ["g1", "g2"] {
        record_charter(&mut ledger, goal, CHARTER, "owner").unwrap();
    }
    ask(&mut ledger, "q2", Some("g1"), &[]);
    assert_eq!(
        asker.measure(&mut ledger, "q1", None),
        "no_charter: question 'q1' belongs to no goal; nothing is measured for it"
    );
    let no_judge = "no_judge: goal 'g1' has no locked judge; no job runs and no verdict is written";
    assert_eq!(asker.measure(&mut ledger, "q2", None), no_judge);
    // A policy that asks for nothing takes no guard away.
    let policy = Some(FileDropM5Policy::default());
    assert_eq!(asker.measure(&mut ledger, "q2", policy), no_judge);

    let judge = json!({
        "id": "k1", "goal": "g1", "version": 1, "kind": "program", "state": "locked",
        "lock_hash": hx_core::sha256_hex(b"lock"),
    });
    add(&mut ledger, "judge.changed", "owner", judge);
    assert_eq!(asker.measure(&mut ledger, "q2", None), "queued");

    let state = CharterState::Stopped;
    close_charter(&mut ledger, "g1", state, None, None, "owner").unwrap();
    assert_eq!(
        asker.measure(&mut ledger, "q2", None),
        "goal_closed: goal 'g1' is 'stopped'; nothing more is measured for it"
    );
}
